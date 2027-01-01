//! Separa el sonido del micrófono en frases.

use std::collections::VecDeque;

/// Muestras por segundo que espera Whisper.
pub const RATE: usize = 16_000;
const FRAME: usize = RATE / 50; // 20 ms
const FRAME_MS: usize = 20;
/// Sonido previo que se conserva para no comerse la primera sílaba.
const PREROLL_FRAMES: usize = 15;
/// Trozos seguidos con voz que hacen falta para empezar una frase.
const START_FRAMES: usize = 3;
const MAX_FRAMES: usize = 25 * 1000 / FRAME_MS;
/// Por debajo de este volumen se considera silencio aunque la habitación sea muy callada.
const MIN_LEVEL: f32 = 0.008;

pub struct Segmenter {
    silence_frames: usize,
    min_voiced_frames: usize,
    partial: Vec<f32>,
    preroll: VecDeque<Vec<f32>>,
    /// Ruido de fondo, aprendido mientras no se habla
    noise: f32,
    voiced_in_a_row: usize,
    phrase: Option<Phrase>,
}

#[derive(Default)]
struct Phrase {
    samples: Vec<f32>,
    frames: usize,
    voiced: usize,
    silent_in_a_row: usize,
    quietest: f32,
}

impl Segmenter {
    /// `silence_ms` es la pausa que termina una frase; lo que dure menos de
    /// `min_speech_ms` se descarta.
    pub fn new(silence_ms: usize, min_speech_ms: usize) -> Self {
        Self {
            silence_frames: (silence_ms / FRAME_MS).max(1),
            min_voiced_frames: min_speech_ms.div_ceil(FRAME_MS).max(START_FRAMES),
            partial: Vec::with_capacity(FRAME),
            preroll: VecDeque::new(),
            noise: MIN_LEVEL / 3.0,
            voiced_in_a_row: 0,
            phrase: None,
        }
    }

    /// Recibe una muestra a 16 kHz. Devuelve la frase cuando termina.
    pub fn push(&mut self, sample: f32) -> Option<Vec<f32>> {
        self.partial.push(sample);
        if self.partial.len() < FRAME {
            return None;
        }
        let frame = std::mem::replace(&mut self.partial, Vec::with_capacity(FRAME));
        self.push_frame(frame)
    }

    /// Olvida la frase a medias.
    pub fn reset(&mut self) {
        self.partial.clear();
        self.preroll.clear();
        self.voiced_in_a_row = 0;
        self.phrase = None;
    }

    fn push_frame(&mut self, frame: Vec<f32>) -> Option<Vec<f32>> {
        let level = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
        let voiced = level > (self.noise * 3.0).max(MIN_LEVEL);

        let Some(phrase) = &mut self.phrase else {
            self.voiced_in_a_row = if voiced { self.voiced_in_a_row + 1 } else { 0 };
            if !voiced {
                // Baja rápido y sube despacio, para no aprenderse la voz como ruido
                let speed = if level < self.noise { 0.3 } else { 0.05 };
                self.noise += (level - self.noise) * speed;
            }
            self.preroll.push_back(frame);
            if self.preroll.len() > PREROLL_FRAMES {
                self.preroll.pop_front();
            }
            if self.voiced_in_a_row >= START_FRAMES {
                self.phrase = Some(Phrase {
                    samples: self.preroll.drain(..).flatten().collect(),
                    voiced: self.voiced_in_a_row,
                    quietest: level,
                    ..Default::default()
                });
                self.voiced_in_a_row = 0;
            }
            return None;
        };

        phrase.samples.extend(frame);
        phrase.frames += 1;
        phrase.quietest = phrase.quietest.min(level);
        if voiced {
            phrase.voiced += 1;
            phrase.silent_in_a_row = 0;
        } else {
            phrase.silent_in_a_row += 1;
        }

        let too_long = phrase.frames >= MAX_FRAMES;
        if phrase.silent_in_a_row < self.silence_frames && !too_long {
            return None;
        }
        let phrase = self.phrase.take()?;
        if too_long {
            // Ni una pausa en todo este tiempo: seguramente es ruido de fondo nuevo
            self.noise = phrase.quietest;
        }
        (phrase.voiced >= self.min_voiced_frames).then_some(phrase.samples)
    }
}

/// Convierte a mono y a 16 kHz promediando las muestras que caen en cada hueco.
pub struct Resampler {
    channels: usize,
    step: f64,
    position: f64,
    sum: f32,
    count: usize,
    channel: usize,
}

impl Resampler {
    pub fn new(rate: u32, channels: u16) -> Self {
        Self {
            channels: channels.max(1).into(),
            step: RATE as f64 / f64::from(rate.max(1)),
            position: 0.0,
            sum: 0.0,
            count: 0,
            channel: 0,
        }
    }

    /// Cuántas muestras de salida produce esta entrada, y su valor.
    pub fn push(&mut self, sample: f32) -> (usize, f32) {
        self.sum += sample;
        self.count += 1;
        self.channel += 1;
        if self.channel < self.channels {
            return (0, 0.0);
        }
        self.channel = 0;
        self.position += self.step;
        let ready = self.position as usize;
        if ready == 0 {
            return (0, 0.0);
        }
        self.position -= ready as f64;
        let mean = self.sum / self.count as f32;
        (self.sum, self.count) = (0.0, 0);
        (ready, mean)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(ms: usize, volume: f32) -> Vec<f32> {
        (0..RATE * ms / 1000)
            .map(|i| (i as f32 * 0.2).sin() * volume)
            .collect()
    }

    fn phrases(s: &mut Segmenter, parts: &[Vec<f32>]) -> Vec<usize> {
        parts
            .iter()
            .flatten()
            .filter_map(|x| s.push(*x))
            .map(|p| p.len() * 1000 / RATE)
            .collect()
    }

    #[test]
    fn corta_las_frases_por_las_pausas() {
        let mut s = Segmenter::new(800, 300);
        let found = phrases(
            &mut s,
            &[
                tone(1000, 0.001),
                tone(1000, 0.2),
                tone(400, 0.001), // una pausa corta no corta la frase
                tone(500, 0.2),
                tone(1500, 0.001),
                tone(700, 0.2),
                tone(1000, 0.001),
            ],
        );
        assert_eq!(found.len(), 2, "{found:?}");
        assert!((2700..3100).contains(&found[0]), "{found:?}");
        assert!((1500..1900).contains(&found[1]), "{found:?}");
    }

    #[test]
    fn ignora_golpes_y_se_acostumbra_al_ruido_constante() {
        let mut s = Segmenter::new(800, 300);
        assert!(phrases(&mut s, &[tone(100, 0.3), tone(1500, 0.001)]).is_empty());
        // Un ventilador: como mucho sale una frase, al cortarse por larga
        assert!(phrases(&mut s, &[tone(60_000, 0.05)]).len() <= 1);
        // Y la voz se sigue oyendo por encima
        assert_eq!(
            phrases(&mut s, &[tone(1000, 0.4), tone(1500, 0.05)]).len(),
            1
        );
    }

    #[test]
    fn convierte_de_48000_estereo_y_de_44100() {
        for (rate, channels) in [(48_000, 2), (44_100, 1), (8_000, 1)] {
            let mut r = Resampler::new(rate, channels);
            let out: usize = (0..rate * u32::from(channels)).map(|_| r.push(0.5).0).sum();
            assert!(out.abs_diff(RATE) <= 1, "{rate}: {out}");
        }
    }
}
