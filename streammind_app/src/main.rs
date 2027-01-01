//! Aplicación de escritorio de StreamMind.
//!
//! - Sin opciones usa lo que esté configurado en «Conexiones».
//! - `--sin-mysql` usa los modelos, pero no guarda nada.
//! - `--demo` contesta con textos de prueba: no necesita MySQL, claves ni modelos.

mod connections;
mod hub;
mod monitor;
mod panel;
mod settings;
mod voice;

use std::{env, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use connections::Connections;
use eframe::egui;
use hub::Hub;
use monitor::spawn_monitor;
use panel::{Panel, spawn_status_updates};
use settings::Settings;
use streammind_config::{
    loader::{load_all_bot_configs, read_app_config},
    models::{
        bots::{BotConfig, Comprobations},
        config::AppConfig,
        model_con::{log::Level, monitor::Theme},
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
use streammind_llm::usage::Usage;
use tokio::sync::watch;
use voice::Voice;

#[derive(Clone)]
struct Database {
    pool: sqlx::MySqlPool,
    memory: Arc<MemoryStore>,
}

fn main() -> Result<(), anyhow::Error> {
    // Permite lanzar la aplicación desde la raíz del repositorio
    if !Path::new("config/default.toml").exists() && Path::new("streammind_config/config").exists()
    {
        env::set_current_dir("streammind_config")?;
    }
    // El archivo .env es opcional. Manda sobre las variables del sistema: es lo que se
    // guarda desde la aplicación
    let env_file = settings::env_file();
    if env_file.exists() {
        dotenvy::from_path_override(&env_file)
            .with_context(|| format!("no se pudo leer {}", env_file.display()))?;
    }

    let has_flag = |flag: &str| env::args().any(|a| a == flag);
    let runtime = tokio::runtime::Runtime::new()?;
    let config = read_app_config()?;
    config
        .ai
        .validate()
        .map_err(|e| anyhow!("configuración inválida en [ai]: {e:?}"))?;
    let bot_configs = load_all_bot_configs(Path::new(&config.bot_manager.bots_config_dir))?;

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
    let demo = has_flag("--demo");
    let settings = Settings::load(&config);
    let usage = watch::Sender::<Usage>::default();
    let placeholder = demo.then(|| {
        let delay = Duration::from_millis(1200);
        Arc::new(PlaceholderResponder { delay }) as Arc<dyn Responder>
    });
    let hub = Arc::new(Hub::new(
        config.clone(),
        bot_configs.iter().map(|c| c.bot.name.clone()).collect(),
        usage.subscribe(),
        placeholder,
    ));
    let mut problems = Vec::new();
    if !demo && let Err(e) = hub.apply(&settings) {
        problems.push(format!("No se pudieron conectar los modelos: {e:#}"));
    }

    // Sin base de datos la aplicación funciona igual, pero no recuerda nada
    let mut db = None;
    let mut bots: Vec<Bot> = bot_configs.iter().map(new_bot_from_config).collect();
    if settings.mysql.enabled && !demo && !has_flag("--sin-mysql") {
        match runtime.block_on(open_database(&config, &bot_configs)) {
            Ok((database, saved)) => (db, bots) = (Some(database), saved),
            Err(e) => problems.push(format!(
                "MySQL no está conectado y no se guarda nada: {e:#}. Revísalo en Conexiones"
            )),
        }
    }
    if !demo {
        hub.load_local(&settings, bots.first());
    }
    let connections = Connections::new(hub.clone(), settings, env_file, &bots);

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
    let mut voice = Voice::new(&config, &bots);
    let mut manager = BotManager::new(engine, hub.clone());
    if let Some(speaker) = voice.speaker.take() {
        manager = manager.with_speaker(speaker);
    }
    if let Some(db) = &db {
        manager = manager.with_memory(db.memory.clone());
    }
    let manager = Arc::new(manager);
    for bot in bots {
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
    problems.append(&mut voice.problems);
    let (app_manager, app_db, alerts) = (manager.clone(), db.clone(), config.ai.usage_alerts);
    let mic = voice.listen(&config, &manager);
    let result = eframe::run_native(
        "StreamMind",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(theme);
            let storage = match app_db {
                Some(_) => "Conectado a MySQL",
                None => "Sin MySQL: no se guarda nada",
            };
            let pool = app_db.map(|db| (db.pool, db.memory.session_id().to_string()));
            let statuses = spawn_status_updates(app_manager.clone(), pool, cc.egui_ctx.clone());
            let panel = Panel::new(
                &app_manager,
                statuses,
                storage,
                hub.clone(),
                connections,
                usage.subscribe(),
                mic,
                problems,
            );
            spawn_monitor(app_manager.clone(), hub, usage, alerts);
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
        if let Some(db) = &db
            && let Err(e) = manager
                .save_metrics(&db.pool, Some(db.memory.session_id()))
                .await
        {
            tracing::warn!("no se guardaron las últimas métricas: {e:#}");
        }
        manager.shutdown().await;
        if let Some(db) = db {
            if let Err(e) = db.memory.finish().await {
                tracing::warn!("no se cerró bien la sesión: {e:#}");
            }
            db.pool.close().await;
        }
    });
    result.map_err(|e| anyhow!("no se pudo abrir la ventana: {e}"))
}

/// Abre la base de datos y prepara los bots guardados en ella.
async fn open_database(
    config: &AppConfig,
    bot_configs: &Vec<BotConfig>,
) -> Result<(Database, Vec<Bot>), anyhow::Error> {
    config
        .database
        .validate()
        .map_err(|e| anyhow!("configuración inválida en [database]: {e:?}"))?;
    if config.database.run_migrations {
        prepare_database().await?;
    }
    let pool = create_pool().await?;
    let mut bots = sync_bots_to_db(&pool, bot_configs)
        .await
        .map_err(|e| anyhow!("no se pudieron sincronizar los bots: {e:?}"))?;
    // La sincronización no actualiza la voz de los bots que ya existían
    for bot in &mut bots {
        if let Some(c) = bot_configs.iter().find(|c| c.bot.name == bot.name) {
            bot.voice_id = Some(c.bot.voice_id.clone());
        }
    }
    let memory = Arc::new(MemoryStore::open(pool.clone(), &config.stream.stream_title).await?);
    Ok((Database { pool, memory }, bots))
}
