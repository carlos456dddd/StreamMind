use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use tokio::time::Instant;

/// Garantiza que solo un bot responda a la vez y que no hablen entre ellos sin fin.
pub struct TurnController {
    // Un solo candado para todo: comprobar y tomar el turno tiene que ser una operación única
    state: Mutex<TurnState>,
    max_bot_to_bot_turns: u32,
    cooldown: Duration,
}

#[derive(Default)]
struct TurnState {
    speaking_bot: Option<String>,
    bot_to_bot_turns: u32,
    last_response: HashMap<String, Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnDenied {
    OtherBotSpeaking,
    Cooldown,
    BotToBotLimit,
}

impl TurnDenied {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OtherBotSpeaking => "otro bot tiene el turno",
            Self::Cooldown => "en pausa tras su última respuesta",
            Self::BotToBotLimit => "límite de turnos entre bots",
        }
    }
}

impl TurnController {
    pub fn new(max_bot_to_bot_turns: u32, cooldown: Duration) -> Self {
        Self {
            state: Mutex::default(),
            max_bot_to_bot_turns,
            cooldown,
        }
    }

    /// Pide el turno. `bot_to_bot` indica que se responde a otro bot y no a una persona.
    pub fn request_turn(&self, bot_id: &str, bot_to_bot: bool) -> Result<(), TurnDenied> {
        let mut state = self.lock();

        if state.speaking_bot.is_some() {
            return Err(TurnDenied::OtherBotSpeaking);
        }
        if let Some(last) = state.last_response.get(bot_id)
            && last.elapsed() < self.cooldown
        {
            return Err(TurnDenied::Cooldown);
        }
        if bot_to_bot {
            if state.bot_to_bot_turns >= self.max_bot_to_bot_turns {
                return Err(TurnDenied::BotToBotLimit);
            }
            state.bot_to_bot_turns += 1;
        }

        state.speaking_bot = Some(bot_id.to_string());
        Ok(())
    }

    /// Suelta el turno y empieza la pausa del bot. No hace nada si el turno no era suyo.
    pub fn release_turn(&self, bot_id: &str) {
        let mut state = self.lock();
        if state.speaking_bot.as_deref() == Some(bot_id) {
            state.speaking_bot = None;
            state
                .last_response
                .insert(bot_id.to_string(), Instant::now());
        }
    }

    /// Se llama cuando habla una persona.
    pub fn reset_bot_to_bot_counter(&self) {
        self.lock().bot_to_bot_turns = 0;
    }

    fn lock(&self) -> MutexGuard<'_, TurnState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COOLDOWN: Duration = Duration::from_secs(3);

    #[tokio::test(start_paused = true)]
    async fn rechaza_si_otro_bot_tiene_el_turno() {
        let turns = TurnController::new(3, COOLDOWN);
        turns.request_turn("a", false).unwrap();
        assert_eq!(
            turns.request_turn("b", false),
            Err(TurnDenied::OtherBotSpeaking)
        );

        // Soltar un turno ajeno no lo libera
        turns.release_turn("b");
        assert_eq!(
            turns.request_turn("b", false),
            Err(TurnDenied::OtherBotSpeaking)
        );

        turns.release_turn("a");
        turns.request_turn("b", false).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn respeta_la_pausa_entre_respuestas() {
        let turns = TurnController::new(3, COOLDOWN);
        turns.request_turn("a", false).unwrap();
        turns.release_turn("a");
        assert_eq!(turns.request_turn("a", false), Err(TurnDenied::Cooldown));

        tokio::time::advance(COOLDOWN).await;
        turns.request_turn("a", false).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn limita_los_turnos_entre_bots() {
        let turns = TurnController::new(2, Duration::ZERO);
        for bot in ["a", "b"] {
            turns.request_turn(bot, true).unwrap();
            turns.release_turn(bot);
        }
        assert_eq!(
            turns.request_turn("a", true),
            Err(TurnDenied::BotToBotLimit)
        );

        // A una persona sí se le puede responder, y cuando habla se reinicia la cuenta
        turns.request_turn("a", false).unwrap();
        turns.release_turn("a");
        turns.reset_bot_to_bot_counter();
        turns.request_turn("b", true).unwrap();
    }
}
