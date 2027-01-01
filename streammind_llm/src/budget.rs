use std::sync::{Arc, Mutex, PoisonError};

/// Gasto de Claude en esta sesión, en dólares, con un tope que no se supera.
#[derive(Clone)]
pub struct Budget {
    spent: Arc<Mutex<f64>>,
    limit: f64,
}

impl Budget {
    pub fn new(limit: f64) -> Self {
        Self {
            spent: Arc::default(),
            limit,
        }
    }

    pub fn limit(&self) -> f64 {
        self.limit
    }

    pub fn spent(&self) -> f64 {
        *self.spent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Aparta lo máximo que puede costar una petición. Devuelve false si no cabe.
    /// Si luego no se llama a `settle`, por ejemplo porque se agotó el tiempo, se
    /// da por gastado: no se sabe si se cobró.
    pub fn reserve(&self, worst_case: f64) -> bool {
        let mut spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
        if *spent + worst_case > self.limit {
            return false;
        }
        *spent += worst_case;
        true
    }

    /// Cambia lo apartado por lo que costó de verdad.
    pub fn settle(&self, reserved: f64, actual: f64) {
        let mut spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
        *spent = (*spent - reserved + actual).max(0.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_deja_pasar_del_tope() {
        let budget = Budget::new(1.0);
        assert!(budget.reserve(0.6));
        assert!(!budget.reserve(0.6));
        budget.settle(0.6, 0.1);
        assert!(budget.reserve(0.6));
        assert!((budget.spent() - 0.7).abs() < 1e-9);
    }
}
