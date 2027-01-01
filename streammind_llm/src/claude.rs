use anthropic::{
    CallError, Client,
    error::RequestError,
    types::messages::{EffortLevel, MessageCreateParams, MessageParam, OutputConfig, StopReason},
};
use anyhow::{Context, anyhow, bail};

use crate::{LlmError, budget::Budget, prompt::Prompt};

/// Incluye lo que el modelo piensa antes de contestar.
const MAX_TOKENS: i64 = 1500;

/// Dólares por millón de tokens, de entrada y de salida.
/// https://platform.claude.com/docs/en/about-claude/pricing
fn price(model: &str) -> Option<(f64, f64)> {
    Some(match model {
        "claude-haiku-5-5" => (0.10, 0.50),
        "claude-sonnet-5-6" => (2.0, 10.0),
        "claude-opus-5-6" => (4.0, 20.0),
        _ => return None,
    })
}

#[derive(Clone)]
pub struct Claude {
    client: Client,
    model: String,
    price: (f64, f64),
    budget: Budget,
}

impl Claude {
    pub fn new(client: Client, model: &str, budget: Budget) -> Result<Self, anyhow::Error> {
        let Some(price) = price(model) else {
            bail!(
                "no se conoce el precio de {model}, así que no se puede limitar el gasto; usa claude-haiku-5-5, claude-sonnet-5-6 o claude-opus-5-6"
            );
        };
        Ok(Self {
            client,
            model: model.to_string(),
            price,
            budget,
        })
    }

    pub fn budget(&self) -> &Budget {
        &self.budget
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Comprueba la clave y que dé acceso al modelo, sin gastar.
    pub async fn check(&self) -> Result<(), anyhow::Error> {
        match self.client.models().retrieve(self.model.as_str()).await {
            Ok(_) => Ok(()),
            Err(CallError::Api(e)) => match e.status().as_u16() {
                401 => bail!("la clave no es válida"),
                403 => bail!("la clave no tiene permiso para usar Claude"),
                404 => bail!("la clave no da acceso a {}", self.model),
                _ => Err(anyhow!(e).context("Claude respondió con un error")),
            },
            Err(e) => Err(anyhow!(e).context("no se pudo hablar con Claude")),
        }
    }

    fn cost(&self, input_tokens: f64, output_tokens: f64) -> f64 {
        (input_tokens * self.price.0 + output_tokens * self.price.1) / 1_000_000.0
    }

    pub async fn generate(&self, prompt: &Prompt) -> Result<String, LlmError> {
        // Un token son bastante más de dos bytes, así que esto se queda por encima
        let input = (prompt.system.len() + prompt.user.len()) as f64 / 2.0 + 100.0;
        let reserved = self.cost(input, MAX_TOKENS as f64);
        if !self.budget.reserve(reserved) {
            return Err(LlmError::OverBudget);
        }

        let params = MessageCreateParams::new(
            self.model.as_str(),
            [MessageParam::user(prompt.user.as_str())],
            MAX_TOKENS,
        )
        .system(prompt.system.as_str())
        .output_config(OutputConfig::new().effort(EffortLevel::Low));

        let message = match self.client.messages().create(params).await {
            Ok(message) => message,
            Err(e) => {
                let no_key = matches!(
                    e,
                    CallError::Request(
                        RequestError::MissingCredentials { .. } | RequestError::Credentials(_)
                    )
                );
                // Ni un error de la API ni una petición sin enviar se cobran; en los
                // demás casos no se sabe
                if no_key || matches!(e, CallError::Api(_)) {
                    self.budget.settle(reserved, 0.0);
                }
                let what = if no_key {
                    "falta la clave de Claude; ponla en Conexiones"
                } else {
                    "falló la petición a Claude"
                };
                return Err(LlmError::Failed(anyhow!(e).context(what)));
            }
        };
        let usage = &message.usage;
        self.budget.settle(
            reserved,
            self.cost(usage.input_tokens as f64, usage.output_tokens as f64),
        );

        if message.stop_reason == Some(StopReason::Refusal) {
            return Err(LlmError::Refused(self.model.clone()));
        }
        let text = message.text().trim().to_string();
        Some(text)
            .filter(|t| !t.is_empty())
            .context("Claude devolvió una respuesta vacía")
            .map_err(LlmError::Failed)
    }
}
