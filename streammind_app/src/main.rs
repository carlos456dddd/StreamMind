//! Aplicación de escritorio de StreamMind.
//!
//! - Sin opciones usa MySQL y los modelos de lenguaje.
//! - `--sin-mysql` usa los modelos, pero no guarda nada.
//! - `--demo` contesta con textos de prueba: no necesita MySQL, claves ni modelos.

mod monitor;
mod panel;
mod voice;

use std::{env, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use eframe::egui;
use monitor::spawn_monitor;
use panel::{Panel, spawn_status_updates};
use streammind_config::{
    loader::{load_all_bot_configs, load_app_config, read_app_config},
    models::{
        bots::Comprobations,
        config::AppConfig,
        model_con::{ai::ClaudeWork, log::Level, monitor::Theme},
    },
    sync::{new_bot_from_config, sync_bots_to_db},
};
use streammind_core::{
    EngineConfig,
    bot::responder::{PlaceholderResponder, Responder},
    manager::bot_manager::BotManager,
    memory::MemoryStore,
};
use streammind_db::{
    models::bots::Bot,
    pool::{create_pool, prepare_database},
};
use streammind_events::StreamEvent;
use streammind_llm::{
    budget::Budget,
    claude::Claude,
    ollama::{Ollama, OllamaOptions},
    router::{Router, Work},
    usage::Usage,
};
use tokio::sync::watch;
use voice::Voice;

#[derive(Clone)]
struct Database {
    pool: sqlx::MySqlPool,
    memory: Arc<MemoryStore>,
}

struct Setup {
    config: AppConfig,
    bots: Vec<Bot>,
    responder: Arc<dyn Responder>,
    /// Solo si Claude está activo
    budget: Option<Budget>,
    usage: watch::Sender<Usage>,
    db: Option<Database>,
    demo: bool,
}

fn main() -> Result<(), anyhow::Error> {
    // Permite lanzar la aplicación desde la raíz del repositorio
    if !Path::new("config/default.toml").exists() && Path::new("streammind_config/config").exists()
    {
        env::set_current_dir("streammind_config")?;
    }
    // El archivo .env es opcional
    dotenvy::dotenv().ok();

    let has_flag = |flag: &str| env::args().any(|a| a == flag);
    let runtime = tokio::runtime::Runtime::new()?;
    let setup = if has_flag("--demo") {
        setup_without_db(true)?
    } else if has_flag("--sin-mysql") {
        setup_without_db(false)?
    } else {
        runtime
            .block_on(full_setup())
            .context("no se pudo iniciar; para probar sin MySQL usa --sin-mysql o --demo")?
    };
    let config = setup.config;

    tracing_subscriber::fmt()
        .with_max_level(match config.log.level {
            Level::Trace => tracing::Level::TRACE,
            Level::Debug => tracing::Level::DEBUG,
            Level::Info => tracing::Level::INFO,
            Level::Warn => tracing::Level::WARN,
            Level::Error => tracing::Level::ERROR,
        })
        .init();

    // El motor lanza tareas de Tokio, así que necesita estar dentro del runtime
    let _guard = runtime.enter();
    let limits = &config.bot_manager;
    let engine = EngineConfig {
        max_bots: limits.max_bots.into(),
        max_bot_to_bot_turns: limits.max_bot_to_bot_turns.into(),
        bot_cooldown: Duration::from_millis(limits.bot_cooldown_ms.into()),
        response_timeout: Duration::from_millis(limits.response_timeout_ms.into()),
        broadcast_bot_messages: limits.broadcast_bot_messages,
        speaking_time: Duration::from_millis(1200),
        speech_timeout: Duration::from_millis(config.tts.audio_queue_timeout_ms.into()),
    };
    let mut voice = Voice::new(&config, &setup.bots);
    let mut manager = BotManager::new(engine, setup.responder);
    if let Some(speaker) = voice.speaker.take() {
        manager = manager.with_speaker(speaker);
    }
    if let Some(db) = &setup.db {
        manager = manager.with_memory(db.memory.clone());
    }
    let manager = Arc::new(manager);
    for bot in setup.bots {
        manager.spawn_bot(bot)?;
    }

    let window = [
        config.monitor.window_width.into(),
        config.monitor.window_height.into(),
    ];
    let theme = match config.monitor.theme {
        Theme::Dark => egui::ThemePreference::Dark,
        Theme::Light => egui::ThemePreference::Light,
        Theme::System => egui::ThemePreference::System,
    };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("StreamMind")
            .with_inner_size(window)
            .with_min_inner_size([640.0, 400.0]),
        ..Default::default()
    };
    let (app_manager, db, budget, usage, alerts, demo) = (
        manager.clone(),
        setup.db.clone(),
        setup.budget,
        setup.usage,
        config.ai.usage_alerts,
        setup.demo,
    );
    let mic = voice.listen(&config, &manager);
    let result = eframe::run_native(
        "StreamMind",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(theme);
            let storage = match (demo, db.is_some()) {
                (true, _) => "Modo demo: respuestas de prueba",
                (false, false) => "Sin MySQL: no se guarda nada",
                (false, true) => "Conectado a MySQL",
            };
            let pool = db.map(|db| (db.pool, db.memory.session_id().to_string()));
            let statuses = spawn_status_updates(app_manager.clone(), pool, cc.egui_ctx.clone());
            let panel = Panel::new(
                &app_manager,
                statuses,
                storage,
                budget.clone(),
                usage.subscribe(),
                mic,
                voice.problems,
            );
            spawn_monitor(app_manager.clone(), budget, usage, alerts);
            // Después de crear el panel, para que también lo muestre
            for (key, value) in [
                ("título", config.stream.stream_title.clone()),
                ("tema", config.stream.game_or_topic.clone()),
                ("horario", config.stream.schedule.join(", ")),
            ] {
                let key = key.to_string();
                app_manager
                    .event_sender()
                    .try_send(StreamEvent::StreamInfo { key, value })?;
            }
            Ok(Box::new(panel))
        }),
    );

    // Al cerrar la ventana: guardar lo último y esperar a que terminen los bots
    runtime.block_on(async {
        if let Some(db) = &setup.db
            && let Err(e) = manager
                .save_metrics(&db.pool, Some(db.memory.session_id()))
                .await
        {
            tracing::warn!("no se guardaron las últimas métricas: {e:#}");
        }
        manager.shutdown().await;
        if let Some(db) = setup.db {
            if let Err(e) = db.memory.finish().await {
                tracing::warn!("no se cerró bien la sesión: {e:#}");
            }
            db.pool.close().await;
        }
    });
    result.map_err(|e| anyhow!("no se pudo abrir la ventana: {e}"))
}

fn setup_without_db(demo: bool) -> Result<Setup, anyhow::Error> {
    let config = read_app_config()?;
    let bots = load_all_bot_configs(Path::new(&config.bot_manager.bots_config_dir))?;
    let usage = watch::Sender::default();
    let (responder, budget): (Arc<dyn Responder>, _) = if demo {
        let delay = Duration::from_millis(1200);
        (Arc::new(PlaceholderResponder { delay }), None)
    } else {
        config
            .ai
            .validate()
            .map_err(|e| anyhow!("configuración inválida en [ai]: {e:?}"))?;
        models(&config, usage.subscribe())?
    };
    Ok(Setup {
        bots: bots.iter().map(new_bot_from_config).collect(),
        config,
        responder,
        budget,
        usage,
        db: None,
        demo,
    })
}

async fn full_setup() -> Result<Setup, anyhow::Error> {
    let config = load_app_config().map_err(|e| anyhow!("configuración inválida: {e:?}"))?;
    let usage = watch::Sender::default();
    let (responder, budget) = models(&config, usage.subscribe())?;
    if config.database.run_migrations {
        prepare_database()
            .await
            .context("si las tablas ya existen, pon run_migrations = false en default.toml")?;
    }
    let pool = create_pool().await?;
    let bot_configs = load_all_bot_configs(Path::new(&config.bot_manager.bots_config_dir))?;
    let mut bots = sync_bots_to_db(&pool, &bot_configs)
        .await
        .map_err(|e| anyhow!("no se pudieron sincronizar los bots: {e:?}"))?;
    // La sincronización no actualiza la voz de los bots que ya existían
    for bot in &mut bots {
        if let Some(c) = bot_configs.iter().find(|c| c.bot.name == bot.name) {
            bot.voice_id = Some(c.bot.voice_id.clone());
        }
    }
    let memory = Arc::new(MemoryStore::open(pool.clone(), &config.stream.stream_title).await?);
    Ok(Setup {
        config,
        bots,
        responder,
        budget,
        usage,
        db: Some(Database { pool, memory }),
        demo: false,
    })
}

/// Prepara Claude y Ollama según la sección `[ai]`.
fn models(
    config: &AppConfig,
    usage: watch::Receiver<Usage>,
) -> Result<(Arc<dyn Responder>, Option<Budget>), anyhow::Error> {
    let ai = &config.ai;
    let claude = match ai.use_claude.then(anthropic::Client::from_env) {
        Some(Ok(client)) => {
            let budget = Budget::new(ai.max_session_usd);
            Some(Claude::new(client, &ai.claude_model, budget)?)
        }
        Some(Err(e)) => {
            eprintln!(
                "Claude desactivado: {e}. Define ANTHROPIC_API_KEY en el archivo .env para usarlo."
            );
            None
        }
        None => None,
    };

    let local = if ai.use_local {
        Some(Ollama::new(OllamaOptions {
            // En default.toml, host es el nombre de una variable de entorno
            host: env::var(&config.ollama.host)
                .unwrap_or_else(|_| "http://localhost:11434".to_string()),
            timeout: Duration::from_secs(config.ollama.request_timeout_secs.into()),
            max_tokens: config.ollama.max_tokens.into(),
            temperature: config.ollama.temperature,
            keep_alive: config.ollama.keep_alive.clone(),
        })?)
    } else {
        None
    };

    let claude_for = ai
        .claude_for
        .iter()
        .map(|w| match w {
            ClaudeWork::Streamer => Work::Streamer,
            ClaudeWork::Mentions => Work::Mentions,
            ClaudeWork::Chat => Work::Chat,
            ClaudeWork::Bots => Work::Bots,
        })
        .collect();
    let budget = claude.as_ref().map(|c| c.budget().clone());
    // Deja tiempo para que el segundo modelo conteste antes de response_timeout_ms
    let first_attempt =
        Duration::from_millis(config.bot_manager.response_timeout_ms.into()).mul_f32(0.6);
    let router = Router::new(
        claude,
        local,
        claude_for,
        config.stream.streamer_name.clone(),
        first_attempt,
        Some(usage),
    )?;
    Ok((Arc::new(router), budget))
}
