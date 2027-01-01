use std::{collections::BTreeMap, future::Future, pin::Pin, time::Duration};

use streammind_db::models::{bot_memories::BotMemories, bots::Bot};
use streammind_events::StreamEvent;

/// Todo lo que hace falta para generar una respuesta.
#[derive(Debug, Clone)]
pub struct ReplyRequest {
    pub bot: Bot,
    /// El mensaje al que se responde
    pub event: StreamEvent,
    /// Si el mensaje nombra a este bot
    pub named: bool,
    /// La conversación anterior, de más antigua a más reciente, sin `event`
    pub history: Vec<StreamEvent>,
    pub stream_info: BTreeMap<String, String>,
    /// Recuerdos de antes que tienen que ver con `event`, de más antiguo a más reciente
    pub memories: Vec<BotMemories>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    /// Vacío si el bot prefiere callarse
    pub text: String,
    pub model: String,
}

pub type ResponseFuture = Pin<Box<dyn Future<Output = Result<Reply, anyhow::Error>> + Send>>;

/// Quien genera el texto de una respuesta.
pub trait Responder: Send + Sync + 'static {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture;
}

/// Respuestas de prueba, sin modelo de lenguaje.
pub struct PlaceholderResponder {
    pub delay: Duration,
}

impl Responder for PlaceholderResponder {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            let origen = match request.event {
                StreamEvent::ChatMessage { user_name, .. } => user_name,
                StreamEvent::StreamerVoice { .. } => "el streamer".to_string(),
                StreamEvent::BotMessage { bot_name, .. } => bot_name,
                StreamEvent::StreamInfo { .. } | StreamEvent::Shutdown => "el sistema".to_string(),
            };
            Ok(Reply {
                text: format!("[respuesta de prueba de {} a {}]", request.bot.name, origen),
                model: "prueba".to_string(),
            })
        })
    }
}
