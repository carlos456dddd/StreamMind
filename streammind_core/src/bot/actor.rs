use std::{future::pending, sync::Arc};

use anyhow::{Context as _, anyhow};
use streammind_db::models::bots::Bot;
use streammind_events::{Addressing, BotCommand, BotState, BotStatus, StreamEvent};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};
use tracing::{debug, info, warn};

use crate::{
    EngineConfig,
    bot::{
        context::Context,
        responder::{Reply, ReplyRequest, Responder},
    },
    manager::turn_controller::TurnController,
};

/// Lo que el bot está haciendo ahora mismo. Va aparte del canal de comandos para
/// que el bot siga contestando GetStatus mientras piensa o habla.
enum Job {
    // JoinSet con una sola tarea: si el bot termina, la tarea se cancela sola
    Thinking(JoinSet<Result<Reply, anyhow::Error>>),
    Speaking { until: Instant, reply: Reply },
}

enum JobStep {
    Thought(Result<Reply, anyhow::Error>),
    Spoke,
}

#[derive(Default)]
struct Counters {
    received: u64,
    accepted: u64,
    rejected: u64,
    responses: u64,
}

pub struct BotActor {
    bot: Bot,
    rx: mpsc::Receiver<BotCommand>,
    event_tx: mpsc::Sender<StreamEvent>,
    turns: Arc<TurnController>,
    responder: Arc<dyn Responder>,
    config: EngineConfig,
    job: Option<Job>,
    counters: Counters,
    context: Context,
    last_error: Option<String>,
}

impl BotActor {
    pub fn new(
        bot: Bot,
        rx: mpsc::Receiver<BotCommand>,
        event_tx: mpsc::Sender<StreamEvent>,
        turns: Arc<TurnController>,
        responder: Arc<dyn Responder>,
        config: EngineConfig,
    ) -> Self {
        Self {
            context: Context::new(max_tokens(&bot)),
            bot,
            rx,
            event_tx,
            turns,
            responder,
            config,
            job: None,
            counters: Counters::default(),
            last_error: None,
        }
    }

    pub async fn run(mut self) {
        loop {
            tokio::select! {
                cmd = self.rx.recv() => match cmd {
                    Some(BotCommand::ProcessEvent(event, addressing)) => self.handle_event(event, addressing),
                    Some(BotCommand::UpdateStats(stats)) => self.bot.personality_stats = stats,
                    Some(BotCommand::GetStatus(reply)) => {
                        let _ = reply.send(self.current_status());
                    }
                    Some(BotCommand::Shutdown) | None => break,
                },
                step = next_step(&mut self.job) => self.advance(step).await,
            }
        }

        self.turns.release_turn(&self.bot.id);
        debug!(bot = %self.bot.name, "bot detenido");
    }

    fn handle_event(&mut self, event: StreamEvent, addressing: Addressing) {
        self.counters.received += 1;
        // El bot oye todo, aunque luego decida no contestar
        let history = self.context.messages();
        self.context.push(event.clone());

        // La información del stream siempre se acepta, pero no es algo a lo que responder
        if matches!(event, StreamEvent::StreamInfo { .. }) {
            self.counters.accepted += 1;
            return;
        }

        if self.job.is_some() {
            return self.reject("ocupado con otra respuesta");
        }
        if addressing == Addressing::Other {
            return self.reject("le hablan a otro bot");
        }
        if addressing != Addressing::Me && !self.should_respond(&event) {
            return self.reject("no quiso responder (sociability)");
        }

        let bot_to_bot = matches!(event, StreamEvent::BotMessage { .. });
        if let Err(reason) = self.turns.request_turn(&self.bot.id, bot_to_bot) {
            return self.reject(reason.as_str());
        }

        self.counters.accepted += 1;
        let responder = self.responder.clone();
        let request = ReplyRequest {
            bot: self.bot.clone(),
            event,
            named: addressing == Addressing::Me,
            history,
            stream_info: self.context.stream_info().clone(),
        };
        let limit = self.config.response_timeout;
        let mut task = JoinSet::new();
        task.spawn(async move {
            timeout(limit, responder.respond(request))
                .await
                .context("se agotó el tiempo de respuesta")?
        });
        self.job = Some(Job::Thinking(task));
    }

    /// Cuanto más sociable, más responde. Al streamer también por lealtad, porque
    /// los bots están para acompañarle. Cuando le nombran, responde siempre.
    fn should_respond(&self, event: &StreamEvent) -> bool {
        // 0.6 y 0.7 son los valores por defecto de las columnas en MySQL
        let stats = &self.bot.personality_stats;
        let mut probability = stats.sociability.unwrap_or(0.6);
        if matches!(event, StreamEvent::StreamerVoice { .. }) {
            probability = probability.max(stats.loyalty.unwrap_or(0.7));
        }
        rand::random::<f32>() < probability
    }

    fn reject(&mut self, reason: &str) {
        self.counters.rejected += 1;
        info!(bot = %self.bot.name, reason, "mensaje rechazado");
    }

    async fn advance(&mut self, step: JobStep) {
        match (step, self.job.take()) {
            (JobStep::Thought(Ok(reply)), _) => {
                self.last_error = None;
                self.job = Some(Job::Speaking {
                    until: Instant::now() + self.config.speaking_time,
                    reply,
                });
            }
            (JobStep::Thought(Err(e)), _) => {
                warn!(bot = %self.bot.name, "no se pudo generar la respuesta: {e:#}");
                self.last_error = Some(e.to_string());
                self.turns.release_turn(&self.bot.id);
            }
            (JobStep::Spoke, Some(Job::Speaking { reply, .. })) => {
                self.counters.responses += 1;
                // Primero se suelta el turno: si no, nadie podría contestar a este mensaje
                self.turns.release_turn(&self.bot.id);
                let message = StreamEvent::BotMessage {
                    bot_id: self.bot.id.clone(),
                    bot_name: self.bot.name.clone(),
                    content: reply.text,
                    model: reply.model,
                };
                self.context.push(message.clone());
                if self.event_tx.send(message).await.is_err() {
                    debug!(bot = %self.bot.name, "respuesta descartada: el motor se está apagando");
                }
            }
            (JobStep::Spoke, _) => unreachable!("Spoke solo sale de Job::Speaking"),
        }
    }

    fn current_status(&self) -> BotStatus {
        BotStatus {
            bot_id: self.bot.id.clone(),
            bot_name: self.bot.name.clone(),
            state: match self.job {
                None => BotState::Idle,
                Some(Job::Thinking(_)) => BotState::Thinking,
                Some(Job::Speaking { .. }) => BotState::Speaking,
            },
            ctx_tokens_used: self.context.tokens(),
            ctx_tokens_max: max_tokens(&self.bot),
            messages_received: self.counters.received,
            messages_accepted: self.counters.accepted,
            messages_rejected: self.counters.rejected,
            responses_generated: self.counters.responses,
            last_error: self.last_error.clone(),
        }
    }
}

fn max_tokens(bot: &Bot) -> usize {
    bot.max_ctx_tokens.unwrap_or(4096).max(0) as usize
}

/// Espera a que termine lo que el bot está haciendo; si no hace nada, no termina nunca.
/// Se puede cancelar sin perder nada, así que es seguro dentro de `select!`.
async fn next_step(job: &mut Option<Job>) -> JobStep {
    match job {
        None => pending().await,
        Some(Job::Thinking(task)) => JobStep::Thought(match task.join_next().await {
            Some(Ok(result)) => result,
            Some(Err(e)) => Err(anyhow!("la generación falló: {e}")),
            None => Err(anyhow!("la generación no tenía ninguna tarea")),
        }),
        Some(Job::Speaking { until, .. }) => {
            sleep_until(*until).await;
            JobStep::Spoke
        }
    }
}
