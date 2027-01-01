pub mod bot;
pub mod manager;
pub mod memory;

use std::time::Duration;

/// Parámetros del motor. Corresponden a la sección `[bot_manager]` de default.toml.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub max_bots: usize,
    /// Respuestas seguidas de bot a bot antes de esperar a una persona
    pub max_bot_to_bot_turns: u32,
    pub bot_cooldown: Duration,
    pub response_timeout: Duration,
    /// Si es false, los bots no reciben lo que dicen los demás bots
    pub broadcast_bot_messages: bool,
    /// Cuánto dura el estado Speaking cuando no hay voz
    pub speaking_time: Duration,
    /// Lo que puede durar como mucho una respuesta hablada
    pub speech_timeout: Duration,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            max_bots: 10,
            max_bot_to_bot_turns: 3,
            bot_cooldown: Duration::from_secs(3),
            response_timeout: Duration::from_secs(15),
            broadcast_bot_messages: true,
            speaking_time: Duration::from_millis(300),
            speech_timeout: Duration::from_secs(30),
        }
    }
}
