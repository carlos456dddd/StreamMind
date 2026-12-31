use std::{future::Future, pin::Pin, time::Duration};

use streammind_db::models::bots::Bot;
use streammind_events::StreamEvent;

pub type ResponseFuture = Pin<Box<dyn Future<Output = Result<String, anyhow::Error>> + Send>>;

/// Quien genera el texto de una respuesta. Aquí se conectará Ollama.
pub trait Responder: Send + Sync + 'static {
    fn respond(&self, bot: Bot, event: StreamEvent) -> ResponseFuture;
}

/// Respuestas de prueba, sin modelo de lenguaje.
pub struct PlaceholderResponder {
    pub delay: Duration,
}

impl Responder for PlaceholderResponder {
    fn respond(&self, bot: Bot, event: StreamEvent) -> ResponseFuture {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            let origen = match event {
                StreamEvent::ChatMessage { user_name, .. } => user_name,
                StreamEvent::StreamerVoice { .. } => "el streamer".to_string(),
                StreamEvent::BotMessage { bot_name, .. } => bot_name,
                StreamEvent::StreamInfo { .. } | StreamEvent::Shutdown => "el sistema".to_string(),
            };
            Ok(format!(
                "[respuesta de prueba de {} a {}]",
                bot.name, origen
            ))
        })
    }
}
