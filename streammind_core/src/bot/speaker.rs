use std::{future::Future, pin::Pin};

pub type SpeechFuture = Pin<Box<dyn Future<Output = Result<(), anyhow::Error>> + Send>>;

/// Quien dice las respuestas en voz alta.
pub trait Speaker: Send + Sync + 'static {
    /// Termina cuando acaba de sonar. Si se cancela, el bot se calla.
    fn speak(&self, text: String, voice: Option<String>) -> SpeechFuture;
}
