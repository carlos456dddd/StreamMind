//! Aplicación de escritorio de StreamMind.
//!
//! Con `--demo` funciona sin MySQL ni claves: carga los bots de los TOML y no guarda nada.

mod panel;

use std::{env, path::Path, sync::Arc, time::Duration};

use anyhow::{Context, anyhow};
use eframe::egui;
use panel::{Panel, spawn_status_updates};
use streammind_config::{
    loader::{load_all_bot_configs, load_app_config},
    models::model_con::{log::Level, monitor::Theme},
    sync::{new_bot_from_config, sync_bots_to_db},
};
use streammind_core::{
    EngineConfig, bot::responder::PlaceholderResponder, manager::bot_manager::BotManager,
};
use streammind_db::{models::bots::Bot, pool::create_pool};

struct Setup {
    bots: Vec<Bot>,
    engine: EngineConfig,
    pool: Option<sqlx::MySqlPool>,
    log_level: tracing::Level,
    window: [f32; 2],
    theme: egui::ThemePreference,
}

fn main() -> Result<(), anyhow::Error> {
    // Permite lanzar la aplicación desde la raíz del repositorio
    if !Path::new("config/default.toml").exists() && Path::new("streammind_config/config").exists()
    {
        env::set_current_dir("streammind_config")?;
    }

    let runtime = tokio::runtime::Runtime::new()?;
    let setup = if env::args().any(|a| a == "--demo") {
        demo_setup()?
    } else {
        runtime
            .block_on(full_setup())
            .context("no se pudo iniciar; para probar sin MySQL ni claves usa --demo")?
    };

    tracing_subscriber::fmt()
        .with_max_level(setup.log_level)
        .init();

    // El motor lanza tareas de Tokio, así que necesita estar dentro del runtime
    let _guard = runtime.enter();
    let responder = PlaceholderResponder {
        delay: Duration::from_millis(1200),
    };
    let manager = Arc::new(BotManager::new(setup.engine, Arc::new(responder)));
    for bot in setup.bots {
        manager.spawn_bot(bot)?;
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("StreamMind")
            .with_inner_size(setup.window)
            .with_min_inner_size([640.0, 400.0]),
        ..Default::default()
    };
    let (app_manager, pool) = (manager.clone(), setup.pool.clone());
    let result = eframe::run_native(
        "StreamMind",
        options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(setup.theme);
            let demo = pool.is_none();
            let statuses = spawn_status_updates(app_manager.clone(), pool, cc.egui_ctx.clone());
            Ok(Box::new(Panel::new(app_manager, statuses, demo)))
        }),
    );

    // Al cerrar la ventana: guardar lo último y esperar a que terminen los bots
    runtime.block_on(async {
        if let Some(pool) = &setup.pool
            && let Err(e) = manager.save_metrics(pool, None).await
        {
            tracing::warn!("no se guardaron las últimas métricas: {e:#}");
        }
        manager.shutdown().await;
        if let Some(pool) = setup.pool {
            pool.close().await;
        }
    });
    result.map_err(|e| anyhow!("no se pudo abrir la ventana: {e}"))
}

fn demo_setup() -> Result<Setup, anyhow::Error> {
    let bots = load_all_bot_configs(Path::new("config/bots"))?;
    Ok(Setup {
        bots: bots.iter().map(new_bot_from_config).collect(),
        engine: EngineConfig {
            speaking_time: Duration::from_millis(1200),
            ..Default::default()
        },
        pool: None,
        log_level: tracing::Level::INFO,
        window: [1000.0, 640.0],
        theme: egui::ThemePreference::Dark,
    })
}

async fn full_setup() -> Result<Setup, anyhow::Error> {
    let config = load_app_config().map_err(|e| anyhow!("configuración inválida: {e:?}"))?;
    let pool = create_pool().await?;
    let bot_configs = load_all_bot_configs(Path::new(&config.bot_manager.bots_config_dir))?;
    let bots = sync_bots_to_db(&pool, &bot_configs)
        .await
        .map_err(|e| anyhow!("no se pudieron sincronizar los bots: {e:?}"))?;

    let limits = &config.bot_manager;
    Ok(Setup {
        bots,
        engine: EngineConfig {
            max_bots: limits.max_bots.into(),
            max_bot_to_bot_turns: limits.max_bot_to_bot_turns.into(),
            bot_cooldown: Duration::from_millis(limits.bot_cooldown_ms.into()),
            response_timeout: Duration::from_millis(limits.response_timeout_ms.into()),
            broadcast_bot_messages: limits.broadcast_bot_messages,
            speaking_time: Duration::from_millis(1200),
        },
        pool: Some(pool),
        log_level: match config.log.level {
            Level::Trace => tracing::Level::TRACE,
            Level::Debug => tracing::Level::DEBUG,
            Level::Info => tracing::Level::INFO,
            Level::Warn => tracing::Level::WARN,
            Level::Error => tracing::Level::ERROR,
        },
        window: [
            config.monitor.window_width.into(),
            config.monitor.window_height.into(),
        ],
        theme: match config.monitor.theme {
            Theme::Dark => egui::ThemePreference::Dark,
            Theme::Light => egui::ThemePreference::Light,
            Theme::System => egui::ThemePreference::System,
        },
    })
}
