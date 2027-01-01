//! Recuerdos que duran de un stream a otro, guardados en MySQL.
//!
//! Elegir qué recordar lo hace este código, no un modelo: no cuesta dinero y la
//! petición a la IA sigue siendo corta.

use std::{collections::HashSet, sync::Arc};

use chrono::{NaiveDateTime, Utc};
use dashmap::DashMap;
use streammind_db::{
    models::{
        bot_memories::{BotMemories, MemorySource, MemoryType},
        bots::Bot,
        interaction::{Interaction, SenderType},
    },
    queries::{
        count_memories, end_session, get_recent_memories, insert_interaction, insert_memory,
        start_session,
    },
};
use streammind_events::StreamEvent;
use tokio::sync::{mpsc, oneshot};
use tracing::warn;
use uuid::Uuid;

/// Recuerdos que se revisan en cada respuesta, del más nuevo al más antiguo.
const CANDIDATES: u32 = 1000;
/// Escrituras pendientes como mucho. Si MySQL se atasca, se pierden recuerdos, no respuestas.
const QUEUE_SIZE: usize = 256;
const MAX_CHARS: usize = 300;

enum Write {
    Memory(BotMemories),
    Interaction(Interaction),
    Finish(oneshot::Sender<()>),
}

/// Lo que se recuerda entre streams. Cada vez que se abre la aplicación es una sesión.
pub struct MemoryStore {
    pool: sqlx::MySqlPool,
    session_id: String,
    writes: mpsc::Sender<Write>,
    counts: Arc<DashMap<String, u64>>,
}

impl MemoryStore {
    pub async fn open(pool: sqlx::MySqlPool, title: &str) -> Result<Self, anyhow::Error> {
        let session_id = Uuid::new_v4().to_string();
        start_session(&pool, &session_id, &shorten(title, 250)).await?;
        let counts: Arc<DashMap<String, u64>> = Arc::new(
            count_memories(&pool)
                .await?
                .into_iter()
                .map(|(id, n)| (id, n.max(0) as u64))
                .collect(),
        );
        let (writes, rx) = mpsc::channel(QUEUE_SIZE);
        tokio::spawn(writer(pool.clone(), rx, counts.clone()));
        Ok(Self {
            pool,
            session_id,
            writes,
            counts,
        })
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Cuántos recuerdos tiene guardados un bot.
    pub fn count(&self, bot_id: &str) -> u64 {
        self.counts.get(bot_id).map_or(0, |n| *n)
    }

    /// Los recuerdos que más tienen que ver con un mensaje, del más antiguo al más nuevo.
    pub async fn recall(
        &self,
        bot: &Bot,
        event: &StreamEvent,
        history: &[StreamEvent],
    ) -> Result<Vec<BotMemories>, anyhow::Error> {
        let memories = get_recent_memories(&self.pool, &bot.id, CANDIDATES).await?;
        // De 2 a 6, según cuánto retiene el bot
        let amount = 2 + (bot.personality_stats.retention.unwrap_or(0.8) * 4.0).round() as usize;
        Ok(choose(
            memories,
            event,
            history,
            &self.session_id,
            amount,
            Utc::now().naive_utc(),
        ))
    }

    /// Guarda una respuesta junto con el mensaje que la provocó.
    pub fn remember_reply(&self, bot: &Bot, event: &StreamEvent, named: bool, reply: &str) {
        let Some((sender_type, sender_id, name, content)) = sender(event) else {
            return;
        };
        self.write(Write::Interaction(Interaction {
            id: Uuid::new_v4().to_string(),
            session_id: self.session_id.clone(),
            sender_type,
            sender_id,
            sender_name: name.map(|n| shorten(n, 100)),
            content: Some(content.to_string()),
            response_bot_id: Some(bot.id.clone()),
            filter_desition: "accepted".to_string(),
            response_content: Some(reply.to_string()),
            filter_reason: None,
        }));
        // La charla entre bots queda en el historial, pero no vale la pena recordarla
        if event.is_human() {
            let content = format!("{} | Respondí: {}", clean(content), clean(reply));
            self.write_memory(bot, event, if named { 0.8 } else { 0.5 }, content);
        }
    }

    /// Guarda algo que el bot oyó sin contestarlo.
    pub fn remember_heard(&self, bot: &Bot, event: &StreamEvent) {
        if let Some((_, _, _, content)) = sender(event) {
            self.write_memory(bot, event, 0.5, clean(content));
        }
    }

    fn write_memory(&self, bot: &Bot, event: &StreamEvent, relevance: f32, content: String) {
        let (source, name, relevance) = match event {
            StreamEvent::ChatMessage { user_name, .. } => {
                (MemorySource::Chat, Some(shorten(user_name, 100)), relevance)
            }
            StreamEvent::StreamerVoice { .. } => (MemorySource::Streamer, None, 1.0),
            _ => return,
        };
        self.write(Write::Memory(BotMemories {
            id: Uuid::new_v4().to_string(),
            bot_id: Some(bot.id.clone()),
            session_id: Some(self.session_id.clone()),
            content,
            memory_type: MemoryType::Neutral,
            relevance_score: Some(relevance),
            memory_source: source,
            source_name: name,
            created_at: Some(Utc::now().naive_utc()),
        }));
    }

    fn write(&self, write: Write) {
        // Sin esperar: guardar no puede frenar al bot
        if self.writes.try_send(write).is_err() {
            warn!("recuerdo perdido: MySQL va demasiado lento o ya se cerró");
        }
    }

    /// Termina de guardar lo pendiente y cierra la sesión.
    pub async fn finish(&self) -> Result<(), anyhow::Error> {
        let (done, wait) = oneshot::channel();
        if self.writes.send(Write::Finish(done)).await.is_ok() {
            let _ = wait.await;
        }
        end_session(&self.pool, &self.session_id).await
    }
}

async fn writer(
    pool: sqlx::MySqlPool,
    mut rx: mpsc::Receiver<Write>,
    counts: Arc<DashMap<String, u64>>,
) {
    while let Some(write) = rx.recv().await {
        let result = match write {
            Write::Memory(memory) => insert_memory(&pool, &memory).await.map(|_| {
                if let Some(bot_id) = memory.bot_id {
                    *counts.entry(bot_id).or_default() += 1;
                }
            }),
            Write::Interaction(interaction) => {
                insert_interaction(&pool, &interaction).await.map(|_| ())
            }
            Write::Finish(done) => {
                let _ = done.send(());
                return;
            }
        };
        if let Err(e) = result {
            warn!("no se pudo guardar en MySQL: {e:#}");
        }
    }
}

type Sender<'a> = (SenderType, Option<String>, Option<&'a str>, &'a str);

fn sender(event: &StreamEvent) -> Option<Sender<'_>> {
    Some(match event {
        StreamEvent::ChatMessage {
            user_name, content, ..
        } => (SenderType::ChatUser, None, Some(user_name), content),
        StreamEvent::StreamerVoice { content, .. } => (SenderType::Streamer, None, None, content),
        StreamEvent::BotMessage {
            bot_id,
            bot_name,
            content,
            ..
        } => (
            SenderType::Bot,
            Some(bot_id.clone()),
            Some(bot_name),
            content,
        ),
        StreamEvent::StreamInfo { .. } | StreamEvent::Shutdown => return None,
    })
}

/// Una sola línea, corta y sin el separador que se usa para las respuestas.
fn clean(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    shorten(&line.replace('|', "/"), MAX_CHARS)
}

fn shorten(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// Ordena por palabras en común, por quién habla, por importancia y por lo reciente que es.
fn choose(
    memories: Vec<BotMemories>,
    event: &StreamEvent,
    history: &[StreamEvent],
    session_id: &str,
    amount: usize,
    now: NaiveDateTime,
) -> Vec<BotMemories> {
    let Some((_, _, name, content)) = sender(event) else {
        return Vec::new();
    };
    let wanted = keywords(content);
    // Lo que sigue en la conversación ya lo lee la IA
    let in_history: HashSet<String> = history
        .iter()
        .filter_map(sender)
        .map(|(_, _, _, content)| clean(content))
        .collect();

    let mut scored: Vec<(f32, BotMemories)> = memories
        .into_iter()
        .filter(|m| {
            let heard = m.content.split(" | Respondí: ").next().unwrap_or_default();
            m.session_id.as_deref() != Some(session_id) || !in_history.contains(heard)
        })
        .map(|m| {
            let common = keywords(&m.content).intersection(&wanted).count() as f32;
            let same_person = match (&m.memory_source, name) {
                (MemorySource::Chat, Some(name)) => m.source_name.as_deref() == Some(name),
                (MemorySource::Streamer, None) => true,
                _ => false,
            };
            let days = m
                .created_at
                .map_or(365.0, |t| (now - t).num_hours() as f32 / 24.0);
            let score = common
                + if same_person { 0.5 } else { 0.0 }
                + 0.3 * m.relevance_score.unwrap_or(0.5)
                + 0.5 * (-days.max(0.0) / 14.0).exp();
            (score, m)
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(amount);
    let mut chosen: Vec<BotMemories> = scored.into_iter().map(|(_, m)| m).collect();
    chosen.sort_by_key(|m| m.created_at);
    chosen
}

/// Palabras con significado, sin tildes y recortadas para que "programar" y
/// "programando" coincidan.
fn keywords(text: &str) -> HashSet<String> {
    const COMMON: [&str; 24] = [
        "algo", "aqui", "bien", "como", "cuand", "desde", "donde", "ella", "ellos", "entre",
        "esta", "estas", "este", "esto", "hola", "para", "pero", "porqu", "respo", "sobre",
        "tambi", "tengo", "tiene", "todos",
    ];
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 3)
        .map(|w| {
            w.chars()
                .take(5)
                .map(|c| match c {
                    'á' => 'a',
                    'é' => 'e',
                    'í' => 'i',
                    'ó' => 'o',
                    'ú' => 'u',
                    c => c,
                })
                .collect::<String>()
        })
        .filter(|w| !COMMON.contains(&w.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    fn memory(who: Option<&str>, content: &str, days_ago: i64) -> BotMemories {
        BotMemories {
            id: content.to_string(),
            bot_id: None,
            session_id: Some("otra".to_string()),
            content: content.to_string(),
            memory_type: MemoryType::Neutral,
            relevance_score: Some(0.5),
            memory_source: if who.is_some() {
                MemorySource::Chat
            } else {
                MemorySource::Streamer
            },
            source_name: who.map(str::to_string),
            created_at: Some(NaiveDateTime::default() - TimeDelta::days(days_ago)),
        }
    }

    fn chat(user: &str, content: &str) -> StreamEvent {
        StreamEvent::ChatMessage {
            user_name: user.to_string(),
            content: content.to_string(),
            timestamp: Default::default(),
        }
    }

    fn recall(
        memories: &[BotMemories],
        event: StreamEvent,
        history: &[StreamEvent],
        amount: usize,
    ) -> Vec<String> {
        let now = NaiveDateTime::default();
        choose(memories.to_vec(), &event, history, "actual", amount, now)
            .into_iter()
            .map(|m| m.content)
            .collect()
    }

    #[test]
    fn pesan_mas_las_palabras_en_comun_aunque_sea_antiguo() {
        let memories = [
            memory(Some("ana"), "me gusta el café", 0),
            memory(None, "estoy programando un compilador", 90),
            memory(Some("luis"), "buenas noches", 1),
        ];
        let question = chat("eva", "¿Cuándo vuelves a programar el compilador?");
        assert_eq!(
            recall(&memories, question, &[], 1),
            ["estoy programando un compilador"]
        );
    }

    #[test]
    fn a_falta_de_palabras_gana_lo_que_dijo_esa_persona_y_van_en_orden() {
        let memories = [
            memory(Some("ana"), "soy de Cusco", 3),
            memory(Some("luis"), "buenas noches", 1),
            memory(Some("ana"), "tengo un gato", 5),
        ];
        assert_eq!(
            recall(&memories, chat("ana", "hola!"), &[], 2),
            ["tengo un gato", "soy de Cusco"]
        );
    }

    #[test]
    fn no_repite_lo_que_ya_esta_en_la_conversacion() {
        let mut now = memory(Some("ana"), "me gusta Rust | Respondí: a mí también", 0);
        now.session_id = Some("actual".to_string());
        let history = [chat("ana", "me gusta Rust")];
        let question = || chat("ana", "¿y Rust?");
        assert!(recall(&[now.clone()], question(), &history, 3).is_empty());
        assert_eq!(recall(&[now], question(), &[], 3).len(), 1);
    }
}
