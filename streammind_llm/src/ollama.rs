use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use serde::Deserialize;
use serde_json::json;

use crate::prompt::Prompt;

/// La primera carga tras instalar Ollama o encender la PC puede pasar del minuto.
const LOAD_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone)]
pub struct OllamaOptions {
    pub host: String,
    pub timeout: Duration,
    pub max_tokens: u32,
    pub temperature: f32,
    /// Cuánto tiempo mantiene Ollama el modelo en memoria, por ejemplo "10m"
    pub keep_alive: String,
}

#[derive(Clone)]
pub struct Ollama {
    http: reqwest::Client,
    /// Modelo para todos los bots; sin él, cada bot usa el suyo
    model: Option<String>,
    options: OllamaOptions,
}

#[derive(Deserialize)]
struct ChatResponse {
    message: ChatMessage,
}

#[derive(Deserialize)]
struct ModelList {
    models: Vec<ModelEntry>,
}

#[derive(Deserialize)]
struct ModelEntry {
    name: String,
}

#[derive(Deserialize)]
struct ChatMessage {
    content: String,
}

impl Ollama {
    pub fn new(options: OllamaOptions) -> Result<Self, anyhow::Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(options.timeout)
            // Ollama está en este equipo o en la red local
            .no_proxy()
            .build()?;
        Ok(Self {
            http,
            model: None,
            options,
        })
    }

    /// Usa este modelo para todos los bots.
    pub fn with_model(mut self, model: &str) -> Self {
        self.model = Some(model.to_string());
        self
    }

    pub fn model(&self) -> Option<&str> {
        self.model.as_deref()
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.options.host.trim_end_matches('/'))
    }

    fn unreachable(&self) -> String {
        format!(
            "no se pudo hablar con Ollama en {}; ¿está abierto?",
            self.options.host
        )
    }

    /// Modelos descargados.
    pub async fn models(&self) -> Result<Vec<String>, anyhow::Error> {
        let response = self
            .http
            .get(self.url("/api/tags"))
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .with_context(|| self.unreachable())?;
        let status = response.status();
        if !status.is_success() {
            bail!("Ollama respondió {status}");
        }
        let list: ModelList = response
            .json()
            .await
            .context("lo que contestó en esa dirección no es Ollama")?;
        Ok(list.models.into_iter().map(|m| m.name).collect())
    }

    /// Carga el modelo en memoria sin generar nada. `context_tokens` debe ser el mismo
    /// que se use después, o Ollama lo volverá a cargar.
    pub async fn load(&self, model: &str, context_tokens: usize) -> Result<(), anyhow::Error> {
        let response = self
            .http
            .post(self.url("/api/chat"))
            .timeout(LOAD_TIMEOUT)
            .json(&json!({
                "model": model,
                "messages": [],
                "stream": false,
                "keep_alive": self.options.keep_alive,
                "options": {"num_ctx": context_tokens},
            }))
            .send()
            .await
            .with_context(|| self.unreachable())?;
        let status = response.status();
        if !status.is_success() {
            bail!("Ollama no pudo cargar {model}: {status}");
        }
        Ok(())
    }

    pub async fn generate(
        &self,
        model: &str,
        context_tokens: usize,
        prompt: &Prompt,
    ) -> Result<String, anyhow::Error> {
        let body = json!({
            "model": model,
            "messages": [
                {"role": "system", "content": prompt.system},
                {"role": "user", "content": prompt.user},
            ],
            "stream": false,
            // Qwen 3.5 y otros piensan antes de contestar: aquí tardarían demasiado
            "think": false,
            "keep_alive": self.options.keep_alive,
            "options": {
                "temperature": self.options.temperature,
                "num_predict": self.options.max_tokens,
                "num_ctx": context_tokens,
            },
        });
        let response = self
            .http
            .post(self.url("/api/chat"))
            .json(&body)
            .send()
            .await
            .with_context(|| self.unreachable())?;

        let status = response.status();
        if !status.is_success() {
            let detail = response.text().await.unwrap_or_default();
            // Es lo que devuelve si el modelo no está descargado
            if status == reqwest::StatusCode::NOT_FOUND {
                bail!("Ollama no encontró el modelo {model}; descárgalo con: ollama pull {model}");
            }
            bail!("Ollama respondió {status}: {detail}");
        }

        let reply: ChatResponse = response
            .json()
            .await
            .context("no se entendió la respuesta de Ollama")?;
        let text = reply.message.content.trim();
        if text.is_empty() {
            return Err(anyhow!("Ollama devolvió una respuesta vacía"));
        }
        Ok(text.to_string())
    }
}
