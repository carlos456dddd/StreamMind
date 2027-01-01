//! Respuestas con modelos de lenguaje: Claude por internet y Ollama en local.

pub mod budget;
pub mod claude;
pub mod ollama;
pub mod prompt;
pub mod router;
pub mod usage;

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    /// El modelo no quiso contestar. No se prueba con otro: el bot se calla.
    #[error("{0} no quiso responder a este mensaje")]
    Refused(String),
    #[error("se alcanzó el tope de gasto de la sesión")]
    OverBudget,
    #[error("{0:#}")]
    Failed(#[from] anyhow::Error),
}

impl LlmError {
    /// El motivo en una línea, para el panel. El detalle completo va al registro.
    fn summary(&self) -> String {
        match self {
            Self::Failed(e) => e.to_string(),
            other => other.to_string(),
        }
    }
}
