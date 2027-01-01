use anyhow::anyhow;

use crate::models::bots::Comprobations;

#[derive(serde::Deserialize, Clone, Debug)]
pub struct TtsConfig {
    pub enabled: bool,
    pub engine: String,
    pub piper_binary: String,
    pub piper_models_dir: String,
    pub elevenlabs_api_key: String,
    pub audio_output_device: String,
    pub audio_queue_timeout_ms: u16,
}

//     engine               = "piper"
// piper_binary         = "/usr/local/bin/piper"     # Ruta al ejecutable de Piper
// piper_models_dir     = "./models/piper"            # Directorio con archivos .onnx y .json
// elevenlabs_api_key   = ""                          # Solo si engine = "elevenlabs"
// audio_output_device  = "default"                   # "default" usa el dispositivo del sistema
// audio_queue_timeout_ms = 30000

impl Comprobations for TtsConfig {
    fn validate(&self) -> Result<(), Vec<anyhow::Error>> {
        let mut errors = vec![];

        // Que falten Piper o las voces no impide abrir la aplicación: sale un aviso en el panel
        if self.engine != "piper" {
            errors.push(anyhow!("engine = {} no está disponible, solo piper", self.engine));
        }

        match errors.is_empty() {
            true => Ok(()),
            false => Err(errors),
        }

        /* OJO para los dispositivos del sistema creo que seran mas importantes despues, sobre todo para usarlos en la parte de default que se dice */
    }
}
