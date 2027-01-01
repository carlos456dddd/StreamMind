//! Conecta los modelos según los ajustes y permite cambiarlos sin cerrar la aplicación.

use std::{
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{anyhow, bail};
use sqlx::{Connection, MySqlConnection};
use streammind_config::models::{config::AppConfig, model_con::ai::ClaudeWork};
use streammind_core::bot::responder::{ReplyRequest, Responder, ResponseFuture};
use streammind_db::models::bots::Bot;
use streammind_llm::{
    budget::Budget,
    claude::Claude,
    ollama::{Ollama, OllamaOptions},
    router::{Router, Work, context_tokens},
    usage::Usage,
};
use tokio::{sync::watch, time::timeout};

use crate::settings::{Mysql, Settings};

pub struct Hub {
    pub config: AppConfig,
    /// Nombres de todos los bots
    bots: Vec<String>,
    usage: watch::Receiver<Usage>,
    /// Es siempre el mismo: cambiar los ajustes no borra lo gastado
    budget: Budget,
    current: Mutex<Current>,
    /// Cargas del modelo local en marcha
    loading: AtomicUsize,
}

struct Current {
    responder: Option<Arc<dyn Responder>>,
    claude: bool,
    demo: bool,
}

impl Hub {
    /// Con `demo`, contesta ese modelo de prueba hasta que se llame a `apply`.
    pub fn new(
        config: AppConfig,
        bots: Vec<String>,
        usage: watch::Receiver<Usage>,
        demo: Option<Arc<dyn Responder>>,
    ) -> Self {
        Self {
            budget: Budget::new(config.ai.max_session_usd),
            config,
            bots,
            usage,
            current: Mutex::new(Current {
                demo: demo.is_some(),
                responder: demo,
                claude: false,
            }),
            loading: AtomicUsize::new(0),
        }
    }

    fn current(&self) -> MutexGuard<'_, Current> {
        self.current.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_demo(&self) -> bool {
        self.current().demo
    }

    pub fn is_connected(&self) -> bool {
        self.current().responder.is_some()
    }

    pub fn is_loading(&self) -> bool {
        self.loading.load(Ordering::Relaxed) > 0
    }

    /// Carga el modelo local en segundo plano, para que no falle el primer mensaje.
    /// Solo el del primer bot: cargar varios llenaría la tarjeta gráfica.
    pub fn load_local(self: &Arc<Self>, settings: &Settings, first_bot: Option<&Bot>) {
        let (true, Some(bot)) = (settings.use_local, first_bot) else {
            return;
        };
        let ollama = match self.ollama(settings) {
            Ok(ollama) => ollama,
            Err(e) => return tracing::warn!("no se cargó el modelo local: {e:#}"),
        };
        let model = ollama.model().unwrap_or(&bot.model_name).to_string();
        let context = context_tokens(bot);
        let hub = self.clone();
        hub.loading.fetch_add(1, Ordering::Relaxed);
        tokio::spawn(async move {
            if let Err(e) = ollama.load(&model, context).await {
                tracing::warn!("no se cargó el modelo local: {e:#}");
            }
            hub.loading.fetch_sub(1, Ordering::Relaxed);
        });
    }

    /// El gasto, si Claude está conectado.
    pub fn budget(&self) -> Option<Budget> {
        self.current().claude.then(|| self.budget.clone())
    }

    /// Usa estos ajustes desde la próxima respuesta.
    pub fn apply(&self, settings: &Settings) -> Result<(), anyhow::Error> {
        self.budget.set_limit(settings.max_usd);
        let claude = if settings.use_claude && !settings.claude_key.is_empty() {
            Some(self.claude(settings)?)
        } else {
            None
        };
        let local = if settings.use_local {
            Some(self.ollama(settings)?)
        } else {
            None
        };
        let has_claude = claude.is_some();
        let responder = if has_claude || local.is_some() {
            Some(self.router(claude, local, settings)?)
        } else {
            None
        };
        *self.current() = Current {
            responder,
            claude: has_claude,
            demo: false,
        };
        Ok(())
    }

    fn router(
        &self,
        claude: Option<Claude>,
        local: Option<Ollama>,
        settings: &Settings,
    ) -> Result<Arc<dyn Responder>, anyhow::Error> {
        let claude_for = settings
            .claude_for
            .iter()
            .map(|w| match w {
                ClaudeWork::Streamer => Work::Streamer,
                ClaudeWork::Mentions => Work::Mentions,
                ClaudeWork::Chat => Work::Chat,
                ClaudeWork::Bots => Work::Bots,
            })
            .collect();
        // Deja tiempo para que el segundo modelo conteste antes de response_timeout_ms
        let first_attempt =
            Duration::from_millis(self.config.bot_manager.response_timeout_ms.into()).mul_f32(0.6);
        Ok(Arc::new(Router::new(
            claude,
            local,
            claude_for,
            self.config.stream.streamer_name.clone(),
            self.bots.clone(),
            first_attempt,
            Some(self.usage.clone()),
        )?))
    }

    fn claude(&self, settings: &Settings) -> Result<Claude, anyhow::Error> {
        let client = anthropic::Client::builder()
            .api_key(&settings.claude_key)
            .build()?;
        Claude::new(client, &settings.claude_model, self.budget.clone())
    }

    fn ollama(&self, settings: &Settings) -> Result<Ollama, anyhow::Error> {
        let ollama = &self.config.ollama;
        let client = Ollama::new(OllamaOptions {
            host: settings.ollama_host.clone(),
            timeout: Duration::from_secs(ollama.request_timeout_secs.into()),
            max_tokens: ollama.max_tokens.into(),
            temperature: ollama.temperature,
            keep_alive: ollama.keep_alive.clone(),
        })?;
        Ok(match settings.local_model.as_str() {
            "" => client,
            model => client.with_model(model),
        })
    }

    pub async fn check_claude(&self, settings: &Settings) -> Result<String, anyhow::Error> {
        if settings.claude_key.is_empty() {
            bail!("falta la clave");
        }
        timeout(Duration::from_secs(20), self.claude(settings)?.check())
            .await
            .map_err(|_| anyhow!("Claude tardó demasiado en contestar"))??;
        Ok("Conectado: la clave funciona".into())
    }

    /// Devuelve también los modelos descargados. `needed` son los que usan los bots.
    pub async fn check_ollama(
        &self,
        settings: &Settings,
        needed: &[String],
    ) -> Result<(Vec<String>, Result<String, anyhow::Error>), anyhow::Error> {
        let models = self.ollama(settings)?.models().await?;
        let chosen = [settings.local_model.clone()];
        let needed = if settings.local_model.is_empty() {
            needed
        } else {
            &chosen
        };
        let missing = needed.iter().find(|n| {
            !models
                .iter()
                .any(|m| m == *n || *m == format!("{n}:latest"))
        });
        let result = match missing {
            Some(model) => Err(anyhow!(
                "Ollama está abierto, pero falta el modelo {model}. Descárgalo con: ollama pull {model}"
            )),
            None if models.len() == 1 => Ok("Conectado: 1 modelo descargado".into()),
            None => Ok(format!("Conectado: {} modelos descargados", models.len())),
        };
        Ok((models, result))
    }
}

pub async fn check_mysql(mysql: &Mysql) -> Result<String, anyhow::Error> {
    let mut url = mysql.url()?;
    // Sin base de datos: puede que todavía no exista
    url.set_path("");
    let attempt = async {
        let mut connection = MySqlConnection::connect(url.as_str()).await?;
        let exists: Option<i32> =
            sqlx::query_scalar("SELECT 1 FROM information_schema.schemata WHERE schema_name = ?")
                .bind(&mysql.database)
                .fetch_optional(&mut connection)
                .await?;
        connection.close().await?;
        Ok::<_, sqlx::Error>(exists.is_some())
    };
    let exists = timeout(Duration::from_secs(8), attempt)
        .await
        .map_err(|_| anyhow!("MySQL tardó demasiado en contestar"))?
        .map_err(|e| match e {
            sqlx::Error::Io(_) => anyhow!("no hay un MySQL encendido en {}", mysql.host),
            sqlx::Error::Database(e) if e.code().as_deref() == Some("28000") => {
                anyhow!("MySQL no acepta ese usuario o contraseña")
            }
            e => anyhow!(e),
        })?;
    Ok(if exists {
        "Conectado".into()
    } else {
        format!(
            "Conectado. La base «{}» no existe: se creará al abrir la aplicación, si ese usuario tiene permiso",
            mysql.database
        )
    })
}

impl Responder for Hub {
    fn respond(&self, request: ReplyRequest) -> ResponseFuture {
        let responder = self.current().responder.clone();
        match responder {
            Some(responder) => responder.respond(request),
            None => Box::pin(async {
                Err(anyhow!(
                    "no hay ningún modelo conectado; ponlo en Conexiones"
                ))
            }),
        }
    }
}
