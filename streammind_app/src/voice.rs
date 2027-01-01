//! Conecta el micrófono y el altavoz. Si falta algo, los bots siguen por escrito.

use std::{path::Path, sync::Arc};

use chrono::Utc;
use streammind_config::models::config::AppConfig;
use streammind_core::{bot::speaker::Speaker, manager::bot_manager::BotManager};
use streammind_db::models::bots::Bot;
use streammind_events::StreamEvent;
use streammind_voice::{
    Speaking,
    microphone::{MicOptions, MicState, spawn_microphone},
    piper::Piper,
    speaker::PiperSpeaker,
    whisper::Whisper,
};
use tokio::sync::watch;

const DEFAULT_VOICE: &str = "es_ES-sharvard-medium";

/// Lo que el panel necesita para mostrar y apagar el micrófono.
pub struct Mic {
    pub enabled: watch::Sender<bool>,
    pub state: watch::Receiver<MicState>,
}

pub struct Voice {
    pub speaker: Option<Arc<dyn Speaker>>,
    whisper: Option<Whisper>,
    speaking: Speaking,
    /// Por qué no se puede usar la voz, si es el caso
    pub problems: Vec<String>,
}

impl Voice {
    pub fn new(config: &AppConfig, bots: &[Bot]) -> Self {
        let mut voice = Self {
            speaker: None,
            whisper: None,
            speaking: Speaking::default(),
            problems: Vec::new(),
        };
        if config.tts.enabled {
            match speaker(config, bots, voice.speaking.clone()) {
                Ok(speaker) => voice.speaker = Some(Arc::new(speaker)),
                Err(e) => voice
                    .problems
                    .push(format!("Los bots no pueden hablar: {e}")),
            }
        }
        if config.stt.enabled {
            let names: Vec<String> = bots.iter().map(|b| b.name.clone()).collect();
            // Con una frase parecida a lo que se dirá, Whisper escribe bien esas palabras
            let hint = format!(
                "Charla en directo con {}. Tema: {}. {}",
                names.join(" y "),
                config.stream.game_or_topic,
                config.stt.hint
            );
            let whisper = Whisper::new(
                Path::new(&config.stt.whisper_binary),
                Path::new(&config.stt.whisper_models_dir),
                config.stt.whisper_model.file_name(),
                &config.stt.language,
                &hint,
            );
            match whisper {
                Ok(whisper) => voice.whisper = Some(whisper),
                Err(e) => voice.problems.push(format!("No pueden oírte: {e}")),
            }
        }
        voice
    }

    /// Empieza a escuchar. Hay que llamarlo dentro del runtime de Tokio.
    pub fn listen(&mut self, config: &AppConfig, manager: &BotManager) -> Option<Mic> {
        let whisper = self.whisper.take()?;
        let (enabled, enabled_rx) = watch::channel(true);
        let options = MicOptions {
            silence_ms: config.stt.silence_threshold_ms.into(),
            min_speech_ms: config.stt.min_speech_ms.into(),
            listen_while_speaking: config.stt.listen_while_speaking,
        };
        let events = manager.event_sender();
        let state = spawn_microphone(
            whisper,
            options,
            self.speaking.clone(),
            enabled_rx,
            move |content| {
                let events = events.clone();
                async move {
                    let event = StreamEvent::StreamerVoice {
                        content,
                        timestamp: Utc::now(),
                    };
                    if events.send(event).await.is_err() {
                        tracing::debug!("frase descartada: el motor se está apagando");
                    }
                }
            },
        );
        Some(Mic { enabled, state })
    }
}

fn speaker(
    config: &AppConfig,
    bots: &[Bot],
    speaking: Speaking,
) -> Result<PiperSpeaker, anyhow::Error> {
    let piper = Piper::new(
        Path::new(&config.tts.piper_binary),
        Path::new(&config.tts.piper_models_dir),
    )?;
    for bot in bots {
        piper.check_voice(bot.voice_id.as_deref().unwrap_or(DEFAULT_VOICE))?;
    }
    Ok(PiperSpeaker::new(
        piper,
        DEFAULT_VOICE.to_string(),
        speaking,
    ))
}
