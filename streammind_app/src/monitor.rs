//! Mide el gasto de Claude y la carga de la PC. No lee nada más.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use streammind_core::manager::bot_manager::BotManager;
use streammind_llm::{
    budget::Budget,
    usage::{Alerts, Usage},
};
use sysinfo::{CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};
use tokio::{
    sync::watch,
    time::{MissedTickBehavior, interval},
};

use crate::hub::Hub;

const EVERY: Duration = Duration::from_secs(3);

pub fn spawn_monitor(
    manager: Arc<BotManager>,
    hub: Arc<Hub>,
    usage: watch::Sender<Usage>,
    alerts_enabled: bool,
) {
    tokio::spawn(async move {
        let what = RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::nothing().with_usage())
            .with_memory(MemoryRefreshKind::nothing().with_ram());
        let mut system = match System::new_with_specifics(what) {
            Ok(system) => system,
            Err(e) => return tracing::warn!("no se puede medir la carga de la PC: {e}"),
        };
        let mut alerts = Alerts::default();
        let mut pending: Option<String> = None;
        let mut tick = interval(EVERY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // La primera medida del procesador necesita una anterior con la que comparar
        tick.tick().await;
        while !manager.event_sender().is_closed() {
            tick.tick().await;
            system.refresh_specifics(what);
            let now = measure(&system, hub.budget().as_ref());
            usage.send_replace(now);
            if !alerts_enabled {
                continue;
            }
            if let Some(alert) = alerts.check(&now, Instant::now()) {
                pending = Some(alert);
            }
            // Si todos están ocupados, se vuelve a intentar en la siguiente vuelta
            if let Some(text) = &pending
                && manager.announce(text).await
            {
                pending = None;
            }
        }
    });
}

fn measure(system: &System, budget: Option<&Budget>) -> Usage {
    let percent = |part: f64, total: f64| {
        if total > 0.0 {
            (part / total * 100.0).round().clamp(0.0, 100.0) as u8
        } else {
            0
        }
    };
    Usage {
        claude_percent: budget.map(|b| percent(b.spent(), b.limit())),
        claude_exhausted: budget.is_some_and(Budget::exhausted),
        cpu_percent: percent(system.global_cpu_usage().into(), 100.0),
        memory_percent: percent(system.used_memory() as f64, system.total_memory() as f64),
    }
}
