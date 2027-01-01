//! Texto a voz con Piper.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, bail};
use tokio::{io::AsyncWriteExt, time::timeout};

use crate::{TempWav, command, find_file, find_program};

const TIMEOUT: Duration = Duration::from_secs(20);

pub struct Piper {
    program: PathBuf,
    voices_dir: PathBuf,
}

impl Piper {
    pub fn new(program: &Path, voices_dir: &Path) -> Result<Self, anyhow::Error> {
        Ok(Self {
            program: find_program(program)?,
            voices_dir: std::path::absolute(voices_dir)?,
        })
    }

    /// Comprueba que la voz esté descargada.
    pub fn check_voice(&self, voice: &str) -> Result<(), anyhow::Error> {
        let (name, _) = split_voice(voice)?;
        find_file(self.voices_dir.join(format!("{name}.onnx")))?;
        find_file(self.voices_dir.join(format!("{name}.onnx.json")))?;
        Ok(())
    }

    /// Devuelve el audio en formato WAV, o None si no hay nada que pronunciar.
    /// La voz se escribe como `nombre` o `nombre#hablante`.
    pub async fn synthesize(
        &self,
        text: &str,
        voice: &str,
    ) -> Result<Option<Vec<u8>>, anyhow::Error> {
        let text = speakable(text);
        if !text.contains(char::is_alphanumeric) {
            return Ok(None);
        }
        self.check_voice(voice)?;
        let (name, speaker) = split_voice(voice)?;
        // Rutas cortas dentro de la carpeta de voces: Piper falla en Windows si la
        // ruta completa tiene tildes
        let wav = TempWav::new(&self.voices_dir);
        let mut child = command(&self.program)
            .current_dir(&self.voices_dir)
            .args(["--model", &format!("{name}.onnx")])
            .args(["--speaker", &speaker.to_string()])
            .args(["--output_file", wav.name()?])
            .arg("--quiet")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("no se pudo abrir Piper")?;
        let mut stdin = child.stdin.take().context("Piper no acepta texto")?;
        // Si Piper ya se cerró, el motivo sale abajo
        let _ = stdin.write_all(format!("{text}\n").as_bytes()).await;
        drop(stdin);
        let output = timeout(TIMEOUT, child.wait_with_output())
            .await
            .context("Piper tardó demasiado")??;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            bail!(
                "Piper falló: {}",
                detail.lines().last().unwrap_or("sin detalles")
            );
        }
        Ok(Some(
            std::fs::read(&wav.0).context("Piper no generó audio")?,
        ))
    }
}

fn split_voice(voice: &str) -> Result<(&str, u32), anyhow::Error> {
    match voice.split_once('#') {
        None => Ok((voice, 0)),
        Some((name, speaker)) => Ok((
            name,
            speaker
                .parse()
                .with_context(|| format!("la voz {voice} no es válida"))?,
        )),
    }
}

/// Deja solo lo que se puede leer en voz alta: fuera emojis y marcas de formato.
fn speakable(text: &str) -> String {
    text.chars()
        .map(|c| {
            let keep = c.is_alphanumeric() || ".,;:¿?¡!'\"%$€+-/=".contains(c);
            if keep { c } else { ' ' }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_lee_emojis_ni_formato() {
        assert_eq!(speakable("¡Qué **bien**! 🎉\n#Rust"), "¡Qué bien ! Rust");
        assert!(!speakable("🎉🎉").contains(char::is_alphanumeric));
    }

    #[test]
    fn elige_hablante() {
        assert_eq!(split_voice("es_ES-x").unwrap(), ("es_ES-x", 0));
        assert_eq!(split_voice("es_ES-x#1").unwrap(), ("es_ES-x", 1));
        assert!(split_voice("es_ES-x#a").is_err());
    }
}
