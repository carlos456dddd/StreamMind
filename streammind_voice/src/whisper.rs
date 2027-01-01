//! Voz a texto con `whisper-cli`, de whisper.cpp.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, bail};
use tokio::time::timeout;

use crate::{TempWav, command, find_file, find_program, segmenter::RATE};

const TIMEOUT: Duration = Duration::from_secs(30);

/// Lo que Whisper se inventa cuando solo hay ruido.
const INVENTED: [&str; 5] = [
    "amara.org",
    "subtítulos por la comunidad",
    "subtítulos realizados por",
    "gracias por ver el video",
    "suscríbete al canal",
];

pub struct Whisper {
    program: PathBuf,
    model: PathBuf,
    language: String,
    /// Nombres y palabras del tema, para que los escriba bien
    hint: String,
}

impl Whisper {
    pub fn new(
        program: &Path,
        models_dir: &Path,
        model: &str,
        language: &str,
        hint: &str,
    ) -> Result<Self, anyhow::Error> {
        let model = std::path::absolute(models_dir)?.join(format!("ggml-{model}.bin"));
        Ok(Self {
            program: find_program(program)?,
            model: find_file(model)?,
            language: language.to_string(),
            hint: hint.to_string(),
        })
    }

    /// Devuelve None si no había nada que entender.
    pub async fn transcribe(&self, samples: &[f32]) -> Result<Option<String>, anyhow::Error> {
        let wav = TempWav::new(&std::env::temp_dir());
        write_wav(&wav.0, samples)?;
        // La mitad de los núcleos como mucho: la otra mitad es para el stream
        let threads = std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(1, 4));
        let run = command(&self.program)
            .arg("--model")
            .arg(&self.model)
            .arg("--file")
            .arg(&wav.0)
            .args(["--language", &self.language])
            .args(["--threads", &threads.to_string()])
            .args(["--audio-ctx", &audio_context(samples.len()).to_string()])
            .args(["--prompt", &self.hint])
            .args(["--no-timestamps", "--no-prints", "--suppress-nst"])
            .output();
        let output = timeout(TIMEOUT, run)
            .await
            .context("Whisper tardó demasiado")?
            .context("no se pudo abrir Whisper")?;
        if !output.status.success() {
            let detail = String::from_utf8_lossy(&output.stderr);
            bail!(
                "Whisper falló: {}",
                detail.lines().last().unwrap_or("sin detalles")
            );
        }
        // Con ruido, a veces repite la pista
        let text = clean(&String::from_utf8_lossy(&output.stdout));
        Ok(text.filter(|t| !self.hint.contains(t.trim_end_matches('.')) || t.len() < 25))
    }
}

/// Cuánto sonido mira Whisper. Siempre procesa 30 segundos, 1500 unidades, aunque la frase
/// dure tres: con lo justo y un margen tarda menos de la mitad y entiende igual.
fn audio_context(samples: usize) -> usize {
    let needed = samples.div_ceil(RATE / 50) + 256;
    needed.next_multiple_of(64).clamp(512, 1500)
}

fn write_wav(path: &Path, samples: &[f32]) -> Result<(), anyhow::Error> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: RATE as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for s in samples {
        writer.write_sample((s.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16)?;
    }
    writer.finalize()?;
    Ok(())
}

/// Quita las acotaciones, como `[Música]` o `(risas)`, y los textos inventados.
fn clean(output: &str) -> Option<String> {
    let mut text = String::new();
    let mut depth = 0;
    for c in output.chars() {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = (depth - 1).max(0),
            _ if depth == 0 => text.push(c),
            _ => {}
        }
    }
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = text.to_lowercase();
    let useless =
        !text.contains(char::is_alphanumeric) || INVENTED.iter().any(|i| lower.contains(i));
    (!useless).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_contexto_cubre_toda_la_frase() {
        assert_eq!(audio_context(RATE), 512);
        for seconds in 1..=25 {
            let context = audio_context(seconds * RATE);
            assert!(context >= (seconds * 50).min(1500), "{seconds}: {context}");
        }
        assert_eq!(audio_context(30 * RATE), 1500);
    }

    #[test]
    fn limpia_lo_que_no_se_dijo() {
        assert_eq!(
            clean(" Hola, Aria.\n ¿Qué tal? [Música]\n").as_deref(),
            Some("Hola, Aria. ¿Qué tal?")
        );
        for noise in [
            "",
            " [Música] ",
            "(risas)",
            " ... ",
            "¡Gracias por ver el video!",
            "Subtítulos realizados por la comunidad de Amara.org",
        ] {
            assert_eq!(clean(noise), None, "{noise}");
        }
    }
}
