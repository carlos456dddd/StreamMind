use std::{future::pending, sync::Arc, time::Duration};

use anyhow::{Context as _, anyhow};
use streammind_db::models::bots::Bot;
use streammind_events::{Addressing, BotCommand, BotState, BotStatus, Saying, StreamEvent};
use tokio::{
    sync::mpsc,
    task::JoinSet,
    time::{sleep, timeout},
};
use tracing::{debug, info, warn};

use crate::{
    EngineConfig,
    bot::{
        context::Context,
        responder::{Reply, ReplyRequest, Responder},
        speaker::{Speaker, spoken},
    },
    manager::turn_controller::TurnController,
    memory::MemoryStore,
};

/// Si MySQL tarda más, se responde sin recuerdos.
const RECALL_TIMEOUT: Duration = Duration::from_secs(1);

/// Lo que el bot está haciendo ahora mismo. Va aparte del canal de comandos para
/// que el bot siga contestando GetStatus mientras piensa o habla.
enum Job {
    // JoinSet con una sola tarea: si el bot termina, la tarea se cancela sola
    Thinking(JoinSet<Result<Reply, anyhow::Error>>),
    Speaking {
        speech: JoinSet<Result<(), anyhow::Error>>,
        reply: Reply,
    },
}

enum JobStep {
    Thought(Result<Reply, anyhow::Error>),
    Spoke(Result<(), anyhow::Error>),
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
    memory: Option<Arc<MemoryStore>>,
    speaker: Option<Arc<dyn Speaker>>,
    config: EngineConfig,
    job: Option<Job>,
    /// A qué se está respondiendo, y si nombraba a este bot
    answering: Option<(StreamEvent, bool)>,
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
        memory: Option<Arc<MemoryStore>>,
        speaker: Option<Arc<dyn Speaker>>,
        config: EngineConfig,
    ) -> Self {
        Self {
            context: Context::new(max_tokens(&bot)),
            bot,
            rx,
            event_tx,
            turns,
            responder,
            memory,
            speaker,
            config,
            job: None,
            answering: None,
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
                    Some(BotCommand::Say(text, reply)) => {
                        let _ = reply.send(self.say(text));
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
            return self.reject(&event, "ocupado con otra respuesta");
        }
        if addressing == Addressing::Other {
            return self.reject(&event, "le hablan a otro bot");
        }
        if addressing != Addressing::Me && !self.should_respond(&event) {
            return self.reject(&event, "no quiso responder (sociability)");
        }

        let bot_to_bot = matches!(event, StreamEvent::BotMessage { .. });
        if let Err(reason) = self.turns.request_turn(&self.bot.id, bot_to_bot) {
            return self.reject(&event, reason.as_str());
        }

        self.counters.accepted += 1;
        let responder = self.responder.clone();
        let named = addressing == Addressing::Me;
        self.answering = Some((event.clone(), named));
        let memory = self.memory.clone();
        let mut request = ReplyRequest {
            bot: self.bot.clone(),
            event,
            named,
            history,
            stream_info: self.context.stream_info().clone(),
            memories: Vec::new(),
        };
        let limit = self.config.response_timeout;
        let mut task = JoinSet::new();
        task.spawn(async move {
            if let Some(memory) = memory {
                let recall = memory.recall(&request.bot, &request.event, &request.history);
                let result = timeout(RECALL_TIMEOUT, recall).await;
                match result.unwrap_or_else(|_| Err(anyhow!("MySQL tardó demasiado"))) {
                    Ok(memories) => request.memories = memories,
                    Err(e) => warn!(bot = %request.bot.name, "responde sin recuerdos: {e:#}"),
                }
            }
            timeout(limit, responder.respond(request))
                .await
                .context("se agotó el tiempo de respuesta")?
        });
        self.job = Some(Job::Thinking(task));
    }

    /// Dice un texto ya escrito, sin pasar por ningún modelo.
    fn say(&mut self, text: String) -> bool {
        if self.job.is_some() || self.turns.request_turn(&self.bot.id, false).is_err() {
            return false;
        }
        self.answering = None;
        self.speak(Reply {
            text,
            model: "aviso".to_string(),
        });
        true
    }

    fn speak(&mut self, reply: Reply) {
        let mut speech = JoinSet::new();
        match &self.speaker {
            Some(speaker) => {
                let limit = self.config.speech_timeout;
                let speaking = speaker.speak(spoken(&reply.text), self.bot.voice_id.clone());
                speech.spawn(async move {
                    timeout(limit, speaking)
                        .await
                        .context("la voz tardó demasiado")?
                });
            }
            None => {
                let time = self.config.speaking_time;
                speech.spawn(async move {
                    sleep(time).await;
                    Ok(())
                });
            }
        }
        self.job = Some(Job::Speaking { speech, reply });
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

    fn reject(&mut self, event: &StreamEvent, reason: &str) {
        self.counters.rejected += 1;
        self.maybe_remember(event);
        info!(bot = %self.bot.name, reason, "mensaje rechazado");
    }

    /// Lo que dice el streamer se guarda aunque no se conteste, según `retention`.
    /// Del chat solo se recuerda lo contestado: el resto es demasiado.
    fn maybe_remember(&self, event: &StreamEvent) {
        let (Some(memory), StreamEvent::StreamerVoice { content, .. }) = (&self.memory, event)
        else {
            return;
        };
        let retention = self.bot.personality_stats.retention.unwrap_or(0.8);
        // Las frases de una o dos palabras no dicen nada que valga la pena recordar
        if content.split_whitespace().count() > 2 && rand::random::<f32>() < retention {
            memory.remember_heard(&self.bot, event);
        }
    }

    async fn advance(&mut self, step: JobStep) {
        match (step, self.job.take()) {
            (JobStep::Thought(Ok(reply)), _) if reply.text.is_empty() => {
                debug!(bot = %self.bot.name, "no tenía nada nuevo que decir");
                self.last_error = None;
                if let Some((event, _)) = self.answering.take() {
                    self.maybe_remember(&event);
                }
                self.turns.release_turn(&self.bot.id);
            }
            (JobStep::Thought(Ok(reply)), _) => {
                self.last_error = None;
                self.speak(reply);
            }
            (JobStep::Thought(Err(e)), _) => {
                warn!(bot = %self.bot.name, "no se pudo generar la respuesta: {e:#}");
                self.last_error = Some(format!("No pudo responder.\n{e}"));
                if let Some((event, _)) = self.answering.take() {
                    self.maybe_remember(&event);
                }
                self.turns.release_turn(&self.bot.id);
            }
            (JobStep::Spoke(speech), Some(Job::Speaking { reply, .. })) => {
                // Sin voz, la respuesta se publica igual por escrito
                if let Err(e) = speech {
                    warn!(bot = %self.bot.name, "no se pudo hablar: {e:#}");
                    self.last_error = Some(format!("No pudo hablar, respondió por escrito.\n{e}"));
                }
                self.counters.responses += 1;
                let answered = self.answering.take();
                let reply_to = author(answered.as_ref());
                if let (Some(memory), Some((event, named))) = (&self.memory, answered) {
                    memory.remember_reply(&self.bot, &event, named, &reply.text);
                }
                // Primero se suelta el turno: si no, nadie podría contestar a este mensaje
                self.turns.release_turn(&self.bot.id);
                let message = StreamEvent::BotMessage {
                    bot_id: self.bot.id.clone(),
                    bot_name: self.bot.name.clone(),
                    content: reply.text,
                    model: reply.model,
                    reply_to,
                };
                self.context.push(message.clone());
                if self.event_tx.send(message).await.is_err() {
                    debug!(bot = %self.bot.name, "respuesta descartada: el motor se está apagando");
                }
            }
            (JobStep::Spoke(_), _) => unreachable!("Spoke solo sale de Job::Speaking"),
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
            memories: self.memory.as_ref().map(|m| m.count(&self.bot.id)),
            saying: match &self.job {
                Some(Job::Speaking { reply, .. }) => Some(Saying {
                    text: reply.text.clone(),
                    model: reply.model.clone(),
                    reply_to: author(self.answering.as_ref()),
                }),
                _ => None,
            },
        }
    }
}

fn author(answering: Option<&(StreamEvent, bool)>) -> Option<String> {
    answering
        .and_then(|(event, _)| event.author())
        .map(str::to_string)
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
        Some(Job::Speaking { speech, .. }) => JobStep::Spoke(match speech.join_next().await {
            Some(Ok(result)) => result,
            Some(Err(e)) => Err(anyhow!("la voz falló: {e}")),
            None => Err(anyhow!("la voz no tenía ninguna tarea")),
        }),
    }
}
