//! Lo único que los bots saben de la PC: cuánto se ha gastado y cómo va de carga.

use std::time::{Duration, Instant};

/// Cuánto tiempo seguido tiene que ir cargada la PC para avisar.
const BUSY_FOR: Duration = Duration::from_secs(30);
/// Pausa entre avisos de carga, para no repetirse.
const REPEAT_AFTER: Duration = Duration::from_secs(600);
const BUSY_PERCENT: u8 = 90;
const SPENT_PERCENT: u8 = 80;

/// Solo porcentajes: ni archivos, ni programas, ni nombres.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Usage {
    /// Parte del tope de gasto de Claude ya usada; None si Claude no está activo
    pub claude_percent: Option<u8>,
    /// Ya no queda presupuesto para otra respuesta de Claude
    pub claude_exhausted: bool,
    pub cpu_percent: u8,
    pub memory_percent: u8,
}

impl Usage {
    /// Para que el bot pueda contestar si el streamer pregunta.
    pub fn describe(&self) -> String {
        let claude = match (self.claude_percent, self.claude_exhausted) {
            (None, _) => "Claude no se está usando".to_string(),
            (Some(_), true) => "el presupuesto de Claude de esta sesión se acabó".to_string(),
            (Some(p), false) => format!("gastado el {p}% del presupuesto de Claude"),
        };
        format!(
            "{claude}; procesador al {}%; memoria al {}%",
            self.cpu_percent, self.memory_percent
        )
    }
}

/// Decide cuándo avisar sin que nadie pregunte. El texto es fijo: avisar no gasta.
#[derive(Default)]
pub struct Alerts {
    spending: bool,
    exhausted: bool,
    busy_since: Option<Instant>,
    last_busy_alert: Option<Instant>,
}

impl Alerts {
    pub fn check(&mut self, usage: &Usage, now: Instant) -> Option<String> {
        if usage.claude_exhausted && !self.exhausted {
            self.exhausted = true;
            self.spending = true;
            return Some(
                "Aviso: se acabó el presupuesto de Claude para esta sesión. Sigo sin él."
                    .to_string(),
            );
        }
        if let Some(percent) = usage.claude_percent
            && percent >= SPENT_PERCENT
            && !self.spending
        {
            self.spending = true;
            return Some(format!(
                "Aviso: ya usamos el {percent}% del presupuesto de Claude de esta sesión."
            ));
        }

        let busy = match (
            usage.cpu_percent >= BUSY_PERCENT,
            usage.memory_percent >= BUSY_PERCENT,
        ) {
            (true, true) => "el procesador y la memoria",
            (true, false) => "el procesador",
            (false, true) => "la memoria",
            (false, false) => {
                self.busy_since = None;
                return None;
            }
        };
        let since = *self.busy_since.get_or_insert(now);
        let recent = self
            .last_busy_alert
            .is_some_and(|last| now.duration_since(last) < REPEAT_AFTER);
        if now.duration_since(since) < BUSY_FOR || recent {
            return None;
        }
        self.last_busy_alert = Some(now);
        Some(format!(
            "Aviso: tu PC va muy cargada, {busy} por encima del {BUSY_PERCENT}%."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avisa_una_vez_al_llegar_al_80_y_otra_al_agotarse() {
        let (mut alerts, now) = (Alerts::default(), Instant::now());
        let mut usage = Usage {
            claude_percent: Some(79),
            ..Default::default()
        };
        assert_eq!(alerts.check(&usage, now), None);
        usage.claude_percent = Some(81);
        assert!(alerts.check(&usage, now).unwrap().contains("81%"));
        assert_eq!(alerts.check(&usage, now), None);
        usage.claude_exhausted = true;
        assert!(alerts.check(&usage, now).unwrap().contains("se acabó"));
        assert_eq!(alerts.check(&usage, now), None);
    }

    #[test]
    fn avisa_de_la_pc_solo_si_sigue_cargada_y_sin_repetirse() {
        let (mut alerts, start) = (Alerts::default(), Instant::now());
        let at = |s| start + Duration::from_secs(s);
        let busy = Usage {
            cpu_percent: 97,
            ..Default::default()
        };
        assert_eq!(alerts.check(&busy, at(0)), None);
        assert_eq!(alerts.check(&Usage::default(), at(20)), None);
        assert_eq!(alerts.check(&busy, at(25)), None);
        assert_eq!(alerts.check(&busy, at(40)), None);
        assert!(alerts.check(&busy, at(55)).unwrap().contains("procesador"));
        assert_eq!(alerts.check(&busy, at(300)), None);
        assert!(alerts.check(&busy, at(700)).is_some());
    }
}
