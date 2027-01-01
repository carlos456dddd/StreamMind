use chrono::{DateTime, Utc};
use streammind_db::models::bots::PersonalityStats;
use tokio::sync::oneshot;

/// Todo lo que circula por el bus de eventos.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    /// Mensaje del chat de YouTube
    ChatMessage {
        user_name: String,
        content: String,
        timestamp: DateTime<Utc>,
    },
    /// Voz transcrita del streamer
    StreamerVoice {
        content: String,
        timestamp: DateTime<Utc>,
    },
    /// Respuesta generada por un bot (puede disparar respuesta en otros bots)
    BotMessage {
        bot_id: String,
        bot_name: String,
        content: String,
        /// Qué modelo la generó
        model: String,
        /// Nombre de a quién contesta; None si es un aviso
        reply_to: Option<String>,
    },
    /// Información del stream (horario, juego, anuncio), siempre de tipo neutral
    StreamInfo { key: String, value: String },
    /// Señal de apagado limpio
    Shutdown,
}

impl StreamEvent {
    /// Viene de una persona: el chat o el streamer.
    pub fn is_human(&self) -> bool {
        matches!(self, Self::ChatMessage { .. } | Self::StreamerVoice { .. })
    }

    /// Cómo se llama quien lo dice.
    pub fn author(&self) -> Option<&str> {
        match self {
            Self::ChatMessage { user_name, .. } => Some(user_name),
            Self::StreamerVoice { .. } => Some("Streamer"),
            Self::BotMessage { bot_name, .. } => Some(bot_name),
            Self::StreamInfo { .. } | Self::Shutdown => None,
        }
    }
}

/// A quién nombra un mensaje, visto por el bot que lo recibe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Addressing {
    /// No nombra a ningún bot
    Everyone,
    /// Nombra a este bot
    Me,
    /// Nombra a otro bot y a este no
    Other,
}

/// Mensajes que el BotManager envía a cada bot.
#[derive(Debug)]
pub enum BotCommand {
    ProcessEvent(StreamEvent, Addressing),
    /// Para editar la personalidad en vivo desde el panel
    UpdateStats(PersonalityStats),
    GetStatus(oneshot::Sender<BotStatus>),
    /// Decir un texto ya escrito. Contesta si pudo, porque necesita el turno
    Say(String, oneshot::Sender<bool>),
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Saying {
    pub text: String,
    pub model: String,
    pub reply_to: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct BotStatus {
    pub bot_id: String,
    pub bot_name: String,
    pub state: BotState,
    pub ctx_tokens_used: usize,
    pub ctx_tokens_max: usize,
    pub messages_received: u64,
    pub messages_accepted: u64,
    pub messages_rejected: u64,
    pub responses_generated: u64,
    /// Qué falló en la última respuesta; se borra cuando una sale bien
    pub last_error: Option<String>,
    /// Recuerdos guardados en MySQL, si se está usando
    pub memories: Option<u64>,
    /// Lo que está diciendo ahora mismo; al terminar sale como BotMessage
    pub saying: Option<Saying>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum BotState {
    Idle,
    Thinking,
    Speaking,
    /// Reservado para el panel: todavía ningún bot entra en este estado
    Blocked,
}
