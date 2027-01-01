use anyhow::anyhow;

use crate::models::bots::Comprobations;

#[derive(serde::Deserialize, Clone, Debug)]
pub struct AiConfig {
    pub use_claude: bool,
    pub use_local: bool,
    pub claude_model: String,
    pub claude_for: Vec<ClaudeWork>,
    /// Tope de gasto de Claude, en dólares, cada vez que se abre la aplicación
    pub max_session_usd: f64,
    /// Los bots avisan del gasto y de la carga de la PC
    pub usage_alerts: bool,
}

#[derive(serde::Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum ClaudeWork {
    Streamer,
    Mentions,
    Chat,
    Bots,
}

impl Comprobations for AiConfig {
    fn validate(&self) -> Result<(), Vec<anyhow::Error>> {
        let mut errors = vec![];
        if !self.use_claude && !self.use_local {
            errors.push(anyhow!("use_claude y use_local no pueden ser false a la vez"));
        }
        if !self.max_session_usd.is_finite() || self.max_session_usd < 0.0 {
            errors.push(anyhow!("max_session_usd = {} no es válido", self.max_session_usd));
        }
        match errors.is_empty() {
            true => Ok(()),
            false => Err(errors),
        }
    }
}
