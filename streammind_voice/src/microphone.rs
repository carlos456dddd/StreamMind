//! Escucha el micrófono y entrega lo que se dijo, ya en texto.

use std::{
    thread,
    time::{Duration, Instant},
};

use anyhow::anyhow;
use rodio::{Source, microphone::MicrophoneBuilder};
use tokio::sync::{mpsc, watch};
use tracing::warn;

use crate::{
    Speaking,
    segmenter::{Resampler, Segmenter},
    whisper::Whisper,
};

/// Frases en espera como mucho. Si Whisper no da abasto se pierden, en vez de
/// contestar a algo que se dijo hace un minuto.
const QUEUE_SIZE: usize = 2;
const RETRY: Duration = Duration::from_secs(3);
/// Espera tras un corte pasajero: uno que llega después de haber escuchado un rato
const REOPEN: Duration = Duration::from_millis(300);
const WORKED: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Default)]
pub enum MicState {
    #[default]
    Off,
    Listening,
    Transcribing,
    Failed(String),
}

pub struct MicOptions {
    pub silence_ms: usize,
    pub min_speech_ms: usize,
    /// Solo tiene sentido con auriculares: si no, los bots se oyen a sí mismos
    pub listen_while_speaking: bool,
}

/// Empieza a escuchar mientras `enabled` sea true. Con false el micrófono queda
/// cerrado de verdad. Llama a `on_text` con cada frase. Hay que llamarlo dentro
/// de un runtime de Tokio.
pub fn spawn_microphone<F>(
    whisper: Whisper,
    options: MicOptions,
    speaking: Speaking,
    enabled: watch::Receiver<bool>,
    on_text: impl Fn(String) -> F + Send + 'static,
) -> watch::Receiver<MicState>
where
    F: Future<Output = ()> + Send,
{
    let (state, state_rx) = watch::channel(MicState::Off);
    let (phrases_tx, mut phrases) = mpsc::channel::<Vec<f32>>(QUEUE_SIZE);

    let listener_state = state.clone();
    thread::spawn(move || {
        listen_forever(&options, &speaking, enabled, &listener_state, phrases_tx)
    });

    tokio::spawn(async move {
        while let Some(phrase) = phrases.recv().await {
            replace(&state, &MicState::Listening, MicState::Transcribing);
            let result = whisper.transcribe(&phrase).await;
            replace(&state, &MicState::Transcribing, MicState::Listening);
            match result {
                Ok(Some(text)) => on_text(text).await,
                Ok(None) => {}
                Err(e) => warn!("no se entendió lo que dijiste: {e:#}"),
            }
        }
    });
    state_rx
}

/// Cambia el estado solo si sigue siendo el esperado: puede que se haya apagado entre medias.
fn replace(state: &watch::Sender<MicState>, from: &MicState, to: MicState) {
    state.send_if_modified(|s| {
        let matches = s == from;
        if matches {
            *s = to;
        }
        matches
    });
}

fn listen_forever(
    options: &MicOptions,
    speaking: &Speaking,
    enabled: watch::Receiver<bool>,
    state: &watch::Sender<MicState>,
    phrases: mpsc::Sender<Vec<f32>>,
) {
    // `enabled` se cierra cuando se cierra la ventana
    while enabled.has_changed().is_ok() && !phrases.is_closed() {
        if !*enabled.borrow() {
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        match listen(options, speaking, &enabled, state, &phrases) {
            Ok(()) => {
                state.send_replace(MicState::Off);
            }
            Err(e) => {
                warn!("micrófono: {e:#}");
                state.send_replace(MicState::Failed(e.to_string()));
                thread::sleep(RETRY);
                if !*enabled.borrow() {
                    state.send_replace(MicState::Off);
                }
            }
        }
    }
}

fn listen(
    options: &MicOptions,
    speaking: &Speaking,
    enabled: &watch::Receiver<bool>,
    state: &watch::Sender<MicState>,
    phrases: &mpsc::Sender<Vec<f32>>,
) -> Result<(), anyhow::Error> {
    let mic = MicrophoneBuilder::new()
        .default_device()
        .and_then(|b| b.default_config())
        .map_err(|e| anyhow!("no hay ningún micrófono disponible: {e}"))?
        .open_stream()
        .map_err(|e| anyhow!("no se pudo abrir el micrófono: {e}"))?;
    state.send_replace(MicState::Listening);
    let opened = Instant::now();

    let mut resampler = Resampler::new(mic.sample_rate().get(), mic.channels().get());
    let mut segmenter = Segmenter::new(options.silence_ms, options.min_speech_ms);
    let mut muted = false;
    for (i, sample) in mic.enumerate() {
        // No en cada muestra: son decenas de miles por segundo
        if i % 512 == 0 {
            if !*enabled.borrow() || enabled.has_changed().is_err() {
                return Ok(());
            }
            muted = !options.listen_while_speaking && speaking.is_active();
            if muted {
                segmenter.reset();
            }
        }
        let (ready, value) = resampler.push(sample);
        if muted {
            continue;
        }
        for _ in 0..ready {
            if let Some(phrase) = segmenter.push(value)
                && phrases.try_send(phrase).is_err()
            {
                warn!("frase perdida: Whisper va más lento que tú");
            }
        }
    }
    // En Windows, un aviso pasajero del sistema de audio también corta la captura. Si de
    // verdad ya no hay micrófono, el fallo saldrá al abrirlo
    if opened.elapsed() >= WORKED {
        warn!("se cortó el micrófono; se abre otra vez");
        thread::sleep(REOPEN);
        return Ok(());
    }
    Err(anyhow!("se desconectó el micrófono"))
}
