use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, bail};
use streammind_core::bot::responder::{Reply, ReplyRequest, Responder, ResponseFuture};
use streammind_db::models::bots::Bot;
use streammind_events::StreamEvent;
use tokio::{sync::watch, time::timeout};
use tracing::warn;

use crate::{
    LlmError,
    claude::Claude,
    ollama::Ollama,
    prompt::{self, Prompt},
    usage::Usage,
};

/// Tipos de respuesta que se pueden asignar a Claude o al modelo local.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    /// Contestar al streamer
    Streamer,
    /// Contestar a alguien del chat que nombra al bot
    Mentions,
    /// Contestar al resto del chat
    Chat,
    /// Charla entre bots
    Bots,
}

impl Work {
    fn of(request: &ReplyRequest) -> Self {
        match request.event {
            StreamEvent::StreamerVoice { .. } => Self::Streamer,
            StreamEvent::BotMessage { .. } => Self::Bots,
            _ if request.named => Self::Mentions,
            _ => Self::Chat,
        }
    }
}

/// Contexto que se pide al modelo local para este bot.
pub fn context_tokens(bot: &Bot) -> usize {
    bot.max_ctx_tokens.unwrap_or(4096).max(512) as usize
}

/// Reparte las respuestas entre Claude y el modelo local. Si el elegido falla,
/// prueba con el otro.
#[derive(Clone)]
pub struct Router(Arc<Inner>);

struct Inner {
    claude: Option<Claude>,
    local: Option<Ollama>,
    claude_for: Vec<Work>,
    streamer_name: String,
    /// Nombres de todos los bots
    bots: Vec<String>,
    /// Cuánto se espera al primero antes de pasar al otro
    first_attempt: Duration,
    usage: Option<watch::Receiver<Usage>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Provider {
    Claude,
    Local,
}

impl Router {
    pub fn new(
        claude: Option<Claude>,
        local: Option<Ollama>,
        claude_for: Vec<Work>,
        streamer_name: String,
        bots: Vec<String>,
        first_attempt: Duration,
        usage: Option<watch::Receiver<Usage>>,
    ) -> Result<Self, anyhow::Error> {
        if claude.is_none() && local.is_none() {
            bail!(
                "no hay ningún modelo disponible: falta la clave de Claude y el modelo local está desactivado"
            );
        }
        Ok(Self(Arc::new(Inner {
            claude,
            local,
            claude_for,
            streamer_name,
            bots,
            first_attempt,
            usage,
        })))
    }
}

impl Responder for Router {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture {
        let inner = self.0.clone();
        Box::pin(async move { inner.respond(request).await })
    }
}

impl Inner {
    async fn respond(&self, request: ReplyRequest) -> Result<Reply, anyhow::Error> {
        let usage = self.usage.as_ref().map(|u| *u.borrow());
        let prompt = prompt::build(&request, &self.streamer_name, &self.bots, usage.as_ref());
        let mut order = if self.claude_for.contains(&Work::of(&request)) {
            vec![Provider::Claude, Provider::Local]
        } else {
            vec![Provider::Local, Provider::Claude]
        };
        order.retain(|p| match p {
            Provider::Claude => self.claude.is_some(),
            Provider::Local => self.local.is_some(),
        });

        let mut errors = Vec::new();
        for (i, provider) in order.iter().enumerate() {
            let attempt = self.fresh_reply(*provider, &request, &prompt);
            // El último no lleva límite propio: ya lo pone el bot con response_timeout
            let result = if i + 1 < order.len() {
                timeout(self.first_attempt, attempt)
                    .await
                    .unwrap_or_else(|_| Err(LlmError::Failed(anyhow!("tardó demasiado"))))
            } else {
                attempt.await
            };
            match result {
                Ok(reply) => return Ok(reply),
                Err(e @ LlmError::Refused(_)) => return Err(e.into()),
                Err(e) => {
                    let name = if *provider == Provider::Claude {
                        "Claude"
                    } else {
                        "El modelo local"
                    };
                    warn!(bot = %request.bot.name, "{name} no respondió: {e}");
                    errors.push(format!("{name}: {}", e.summary()));
                }
            }
        }
        Err(anyhow!(errors.join("\n")))
    }

    /// Limpia la respuesta y, si repite otra reciente, pide una distinta. Si insiste, la
    /// deja vacía: mejor callarse que repetir.
    async fn fresh_reply(
        &self,
        provider: Provider,
        request: &ReplyRequest,
        prompt: &Prompt,
    ) -> Result<Reply, LlmError> {
        let clean = |mut reply: Reply| {
            reply.text = prompt::clean_reply(&reply.text, request, &self.streamer_name, &self.bots);
            reply
        };
        let reply = clean(self.generate(provider, request, prompt).await?);
        let Some(old) = prompt::repeated(&reply.text, request) else {
            return Ok(reply);
        };
        let mut prompt = prompt.clone();
        prompt.user.push_str(&format!(
            "\n\nEsto ya se dijo y no puedes repetirlo: «{old}». Di algo distinto."
        ));
        let mut reply = clean(self.generate(provider, request, &prompt).await?);
        if prompt::repeated(&reply.text, request).is_some() {
            reply.text.clear();
        }
        Ok(reply)
    }

    async fn generate(
        &self,
        provider: Provider,
        request: &ReplyRequest,
        prompt: &Prompt,
    ) -> Result<Reply, LlmError> {
        match (provider, &self.claude, &self.local) {
            (Provider::Claude, Some(claude), _) => Ok(Reply {
                text: claude.generate(prompt).await?,
                model: claude.model().to_string(),
            }),
            (Provider::Local, _, Some(local)) => {
                let model = local.model().unwrap_or(&request.bot.model_name);
                let context = context_tokens(&request.bot);
                Ok(Reply {
                    text: local.generate(model, context, prompt).await?,
                    model: model.to_string(),
                })
            }
            _ => Err(LlmError::Failed(anyhow!("modelo no disponible"))),
        }
    }
}
