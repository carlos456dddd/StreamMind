use std::{
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, bail};
use dashmap::{DashMap, mapref::entry::Entry};
use futures_util::future::join_all;
use streammind_db::{
    models::{
        bot_metrics::BotMetrics,
        bots::{Bot, PersonalityStats},
    },
    queries::insert_bot_metrics,
};
use streammind_events::{Addressing, BotCommand, BotStatus, StreamEvent};
use tokio::{
    sync::{broadcast, mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};
use tracing::{error, warn};

use crate::{
    EngineConfig,
    bot::{actor::BotActor, responder::Responder, speaker::Speaker},
    manager::turn_controller::TurnController,
    memory::MemoryStore,
};

const CHANNEL_SIZE: usize = 256;
const STATUS_TIMEOUT: Duration = Duration::from_secs(1);

type Actors = Arc<DashMap<String, ActorHandle>>;

#[derive(Clone)]
struct ActorHandle {
    name: String,
    tx: mpsc::Sender<BotCommand>,
}

/// Orquestador: recibe los eventos por un bus único y los reparte a todos los bots.
pub struct BotManager {
    actors: Actors,
    /// Entrada del bus: aquí escriben los conectores y los propios bots
    event_tx: mpsc::Sender<StreamEvent>,
    /// Copia de todo lo que pasa por el bus, para el panel y los registros
    observers: broadcast::Sender<StreamEvent>,
    turns: Arc<TurnController>,
    responder: Arc<dyn Responder>,
    memory: Option<Arc<MemoryStore>>,
    speaker: Option<Arc<dyn Speaker>>,
    config: EngineConfig,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl BotManager {
    /// Arranca el reparto de eventos. Hay que llamarlo dentro de un runtime de Tokio.
    pub fn new(config: EngineConfig, responder: Arc<dyn Responder>) -> Self {
        let (event_tx, event_rx) = mpsc::channel(CHANNEL_SIZE);
        let (observers, _) = broadcast::channel(CHANNEL_SIZE);
        let actors: Actors = Arc::default();
        let turns = Arc::new(TurnController::new(
            config.max_bot_to_bot_turns,
            config.bot_cooldown,
        ));

        let dispatcher = tokio::spawn(dispatch(
            event_rx,
            actors.clone(),
            observers.clone(),
            turns.clone(),
            config.broadcast_bot_messages,
        ));

        Self {
            actors,
            event_tx,
            observers,
            turns,
            responder,
            memory: None,
            speaker: None,
            config,
            tasks: Mutex::new(vec![dispatcher]),
        }
    }

    /// Da memoria entre streams a los bots que se añadan después.
    pub fn with_memory(mut self, memory: Arc<MemoryStore>) -> Self {
        self.memory = Some(memory);
        self
    }

    /// Da voz a los bots que se añadan después.
    pub fn with_speaker(mut self, speaker: Arc<dyn Speaker>) -> Self {
        self.speaker = Some(speaker);
        self
    }

    pub fn spawn_bot(&self, bot: Bot) -> Result<(), anyhow::Error> {
        // El candado hace que comprobar el límite y registrar el bot sea una sola operación
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);

        if self.event_tx.is_closed() {
            bail!("el motor ya está apagado");
        }
        if self.actors.len() >= self.config.max_bots {
            bail!(
                "no se puede añadir {}: el máximo es de {} bots",
                bot.name,
                self.config.max_bots
            );
        }

        let (tx, rx) = mpsc::channel(CHANNEL_SIZE);
        let id = bot.id.clone();
        let name = bot.name.clone();
        match self.actors.entry(id.clone()) {
            Entry::Occupied(_) => bail!("el bot {name} ya está en marcha"),
            Entry::Vacant(slot) => slot.insert(ActorHandle {
                name: name.clone(),
                tx,
            }),
        };

        let actor = tokio::spawn(
            BotActor::new(
                bot,
                rx,
                self.event_tx.clone(),
                self.turns.clone(),
                self.responder.clone(),
                self.memory.clone(),
                self.speaker.clone(),
                self.config.clone(),
            )
            .run(),
        );

        // Vigila al bot: si falla, el resto sigue y el turno no se queda bloqueado
        let actors = self.actors.clone();
        let turns = self.turns.clone();
        tasks.push(tokio::spawn(async move {
            if let Err(e) = actor.await {
                error!(bot = %name, "el bot falló: {e}");
            }
            actors.remove(&id);
            turns.release_turn(&id);
        }));
        Ok(())
    }

    /// Entrada del bus para los conectores (YouTube, micrófono).
    pub fn event_sender(&self) -> mpsc::Sender<StreamEvent> {
        self.event_tx.clone()
    }

    pub async fn broadcast_event(&self, event: StreamEvent) -> Result<(), anyhow::Error> {
        self.event_tx
            .send(event)
            .await
            .context("el motor está apagado")
    }

    /// Todo lo que pasa por el bus a partir de ahora.
    pub fn subscribe(&self) -> broadcast::Receiver<StreamEvent> {
        self.observers.subscribe()
    }

    pub async fn update_stats(
        &self,
        bot_id: &str,
        stats: PersonalityStats,
    ) -> Result<(), anyhow::Error> {
        // Se clona para no retener el mapa durante el await
        let tx = self.actors.get(bot_id).map(|a| a.tx.clone());
        tx.with_context(|| format!("no hay ningún bot con id {bot_id}"))?
            .send(BotCommand::UpdateStats(stats))
            .await
            .context("el bot se detuvo")
    }

    /// Estado de todos los bots, ordenado por nombre. Omite a los que no contesten a tiempo.
    pub async fn get_all_statuses(&self) -> Vec<BotStatus> {
        let mut statuses: Vec<BotStatus> = join_all(senders(&self.actors).into_iter().map(
            |(id, ActorHandle { tx, .. })| async move {
                let (reply_tx, reply_rx) = oneshot::channel();
                let ask = async {
                    tx.send(BotCommand::GetStatus(reply_tx)).await.ok()?;
                    reply_rx.await.ok()
                };
                let status = timeout(STATUS_TIMEOUT, ask).await.ok().flatten();
                if status.is_none() {
                    warn!(bot_id = %id, "el bot no informó de su estado");
                }
                status
            },
        ))
        .await
        .into_iter()
        .flatten()
        .collect();
        statuses.sort_by(|a, b| a.bot_name.cmp(&b.bot_name));
        statuses
    }

    /// Hace que un bot libre diga un texto ya escrito. Devuelve false si ninguno podía.
    pub async fn announce(&self, text: &str) -> bool {
        let mut actors = senders(&self.actors);
        actors.sort_by(|a, b| a.1.name.cmp(&b.1.name));
        for (_, actor) in actors {
            let (reply_tx, reply_rx) = oneshot::channel();
            let say = BotCommand::Say(text.to_string(), reply_tx);
            if actor.tx.send(say).await.is_ok()
                && matches!(timeout(STATUS_TIMEOUT, reply_rx).await, Ok(Ok(true)))
            {
                return true;
            }
        }
        false
    }

    /// Guarda en MySQL una muestra de las métricas de cada bot.
    pub async fn save_metrics(
        &self,
        pool: &sqlx::MySqlPool,
        session_id: Option<&str>,
    ) -> Result<(), anyhow::Error> {
        let recorded_at = chrono::Utc::now().naive_utc();
        for s in self.get_all_statuses().await {
            let metrics = BotMetrics {
                id: 0, // lo genera la base de datos
                bot_id: s.bot_id,
                session_id: session_id.map(str::to_string),
                ctx_tokens_used: Some(s.ctx_tokens_used as u32),
                ctx_tokens_max: Some(s.ctx_tokens_max as u32),
                messages_received: s.messages_received as u32,
                messages_accepted: s.messages_accepted as u32,
                messages_rejected: s.messages_rejected as u32,
                responses_generated: s.responses_generated as u32,
                recorded_at,
            };
            insert_bot_metrics(pool, &metrics).await?;
        }
        Ok(())
    }

    /// Apaga todos los bots y espera a que terminen. Llamarlo dos veces no hace daño.
    pub async fn shutdown(&self) {
        // Si falla es que el bus ya se cerró con un StreamEvent::Shutdown anterior
        let _ = self.event_tx.send(StreamEvent::Shutdown).await;
        // El bus tiene que estar cerrado antes de recoger las tareas, para que no entre un bot nuevo
        self.event_tx.closed().await;
        let tasks = std::mem::take(&mut *self.tasks.lock().unwrap_or_else(PoisonError::into_inner));
        join_all(tasks).await;
    }
}

fn senders(actors: &Actors) -> Vec<(String, ActorHandle)> {
    actors
        .iter()
        .map(|a| (a.key().clone(), a.value().clone()))
        .collect()
}

async fn dispatch(
    mut events: mpsc::Receiver<StreamEvent>,
    actors: Actors,
    observers: broadcast::Sender<StreamEvent>,
    turns: Arc<TurnController>,
    broadcast_bot_messages: bool,
) {
    while let Some(event) = events.recv().await {
        // Falla solo si no hay nadie mirando
        let _ = observers.send(event.clone());

        if event == StreamEvent::Shutdown {
            // Cerrar primero: así ningún bot se queda esperando sitio en el bus
            events.close();
            for (_, actor) in senders(&actors) {
                let _ = actor.tx.send(BotCommand::Shutdown).await;
            }
            return;
        }
        if event.is_human() {
            turns.reset_bot_to_bot_counter();
        }

        let author = match &event {
            StreamEvent::BotMessage { .. } if !broadcast_bot_messages => continue,
            StreamEvent::BotMessage { bot_id, .. } => Some(bot_id.clone()),
            _ => None,
        };
        let targets: Vec<(String, ActorHandle, bool)> = senders(&actors)
            .into_iter()
            .filter(|(id, _)| author.as_ref() != Some(id))
            .map(|(id, actor)| {
                let named = names(&event, &actor.name);
                (id, actor, named)
            })
            .collect();
        let anyone_named = targets.iter().any(|(_, _, named)| *named);

        for (id, actor, named) in targets {
            let addressing = match (named, anyone_named) {
                (true, _) => Addressing::Me,
                (false, true) => Addressing::Other,
                (false, false) => Addressing::Everyone,
            };
            // Sin await: un bot atascado no puede frenar a los demás
            if actor
                .tx
                .try_send(BotCommand::ProcessEvent(event.clone(), addressing))
                .is_err()
            {
                warn!(bot_id = %id, "evento perdido: el bot está saturado o detenido");
            }
        }
    }
}

/// Si una persona nombra al bot. Entre bots no cuenta: se nombran a menudo al
/// conversar y se obligarían a contestar unos a otros.
fn names(event: &StreamEvent, bot_name: &str) -> bool {
    let (StreamEvent::ChatMessage { content, .. } | StreamEvent::StreamerVoice { content, .. }) =
        event
    else {
        return false;
    };
    let words = |text: &str| -> Vec<String> {
        text.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    };
    let name = words(bot_name);
    !name.is_empty() && words(content).windows(name.len()).any(|w| w == name)
}
