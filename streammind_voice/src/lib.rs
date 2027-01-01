//! Voz: escuchar al streamer con Whisper y hablar con Piper.
//!
//! Los dos son programas aparte que corren en la PC. El audio no sale de ella.

pub mod microphone;
pub mod piper;
pub mod segmenter;
pub mod speaker;
pub mod whisper;

use std::{
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use tokio::process::Command;

/// Lo que tarda en apagarse el sonido en la habitación.
const ECHO: Duration = Duration::from_millis(400);

/// Dice si algún bot está hablando, para que el micrófono no le escuche a él.
#[derive(Clone, Default)]
pub struct Speaking(Arc<Mutex<SpeakingState>>);

#[derive(Default)]
struct SpeakingState {
    active: usize,
    last_end: Option<Instant>,
}

pub struct SpeakingGuard(Speaking);

impl Speaking {
    pub fn start(&self) -> SpeakingGuard {
        self.lock().active += 1;
        SpeakingGuard(self.clone())
    }

    pub fn is_active(&self) -> bool {
        let state = self.lock();
        state.active > 0 || state.last_end.is_some_and(|t| t.elapsed() < ECHO)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SpeakingState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for SpeakingGuard {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.active -= 1;
        state.last_end = Some(Instant::now());
    }
}

/// Ruta completa de un programa. En Windows añade `.exe` si falta.
fn find_program(path: &Path) -> Result<PathBuf, anyhow::Error> {
    let mut path = std::path::absolute(path)?;
    if path.extension().is_none() && !env::consts::EXE_EXTENSION.is_empty() {
        path.set_extension(env::consts::EXE_EXTENSION);
    }
    find_file(path)
}

fn find_file(path: PathBuf) -> Result<PathBuf, anyhow::Error> {
    if !path.is_file() {
        bail!("no se encuentra {}", path.display());
    }
    Ok(path)
}

/// Un programa auxiliar: sin ventana en Windows, y se cierra si se deja de esperar.
fn command(program: &Path) -> Command {
    let mut command = Command::new(program);
    command.kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    command
}

/// Archivo temporal que se borra solo.
struct TempWav(PathBuf);

impl TempWav {
    fn new(dir: &Path) -> Self {
        Self(dir.join(format!("streammind-{}.wav", uuid::Uuid::new_v4())))
    }

    fn name(&self) -> Result<&str, anyhow::Error> {
        self.0
            .file_name()
            .and_then(|n| n.to_str())
            .context("nombre de archivo temporal no válido")
    }
}

impl Drop for TempWav {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_microfono_sigue_callado_un_momento_despues_de_hablar() {
        let speaking = Speaking::default();
        assert!(!speaking.is_active());
        let guard = speaking.start();
        assert!(speaking.is_active());
        drop(guard);
        assert!(speaking.is_active());
        std::thread::sleep(ECHO + Duration::from_millis(50));
        assert!(!speaking.is_active());
    }
}
