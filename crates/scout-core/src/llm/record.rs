//! One model call on one target, from its first try to however it ends.

use super::target::Price;
use crate::metrics::Metrics;
use crate::store::{ModelCallRow, Store};
use rig::completion::Usage;
use std::time::Instant;

/// Now, in the form `model_calls.started_at` is written in.
pub fn now_text() -> String {
    chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string()
}

/// A call on one target, open until `finish`. Dropped unfinished — the
/// caller's own deadline cancelled it — it writes itself as a `timeout`,
/// so no way out of a model call leaves no row.
pub struct OpenCall {
    row: ModelCallRow,
    price: Price,
    started: Instant,
    store: Option<Store>,
    metrics: &'static Metrics,
    done: bool,
}

impl OpenCall {
    pub fn new(store: Option<Store>, metrics: &'static Metrics, row: ModelCallRow, price: Price) -> Self {
        Self { row, price, started: Instant::now(), store, metrics, done: false }
    }

    /// One more try on this target.
    pub fn tried(&mut self) {
        self.row.tries += 1;
    }

    /// The first chunk of a stream arrived.
    pub fn first_byte(&mut self) {
        let took = self.started.elapsed();
        self.row.first_byte_ms = Some(took.as_millis().min(i64::MAX as u128) as i64);
        self.metrics.model_first_byte(took);
    }

    /// Ends the call and writes its row. Never fails the call over the
    /// write: the answer is already on its way.
    pub async fn finish(mut self, outcome: &str, error_kind: Option<&str>, used: Usage) {
        self.close(outcome, error_kind, used);
        if let Some(store) = self.store.clone() {
            let row = self.row.clone();
            if let Err(e) = crate::core::blocking(move || store.record_model_call(&row)).await {
                tracing::warn!(error = %e, "could not record a model call");
            }
        }
    }

    fn close(&mut self, outcome: &str, error_kind: Option<&str>, used: Usage) {
        let clamp = |n: u64| i64::try_from(n).unwrap_or(i64::MAX);
        let took = self.started.elapsed();
        self.row.outcome = outcome.to_string();
        self.row.error_kind = error_kind.map(str::to_string);
        self.row.total_ms = took.as_millis().min(i64::MAX as u128) as i64;
        self.row.input_tokens = clamp(used.input_tokens);
        self.row.cached_tokens = clamp(used.cached_input_tokens);
        self.row.output_tokens = clamp(used.output_tokens);
        self.row.reasoning_tokens = clamp(used.reasoning_tokens);
        self.row.cost_usd = self.price.cost(&used);
        self.metrics.model_call(&self.row.role, &self.row.provider, &self.row.model, outcome, took, used, self.row.cost_usd);
        self.done = true;
    }
}

impl Drop for OpenCall {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        self.close("timeout", None, Usage::new());
        let (Some(store), Ok(runtime)) = (self.store.clone(), tokio::runtime::Handle::try_current()) else {
            return;
        };
        let row = self.row.clone();
        runtime.spawn_blocking(move || {
            if let Err(e) = store.record_model_call(&row) {
                tracing::warn!(error = %e, "could not record an abandoned model call");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn blank() -> ModelCallRow {
        ModelCallRow {
            run_id: None, account_id: None, started_at: now_text(),
            role: "title".into(), tier: "legacy".into(), picked: "fixed".into(),
            provider: "p".into(), model: "m".into(), api: "chat".into(), hop: 0,
            outcome: String::new(), error_kind: None, tries: 0, first_byte_ms: None, total_ms: 0,
            input_tokens: 0, cached_tokens: 0, output_tokens: 0, reasoning_tokens: 0, tokens_saved: 0, cost_usd: 0.0,
        }
    }

    fn used() -> rig::completion::Usage {
        let mut usage = rig::completion::Usage::new();
        usage.input_tokens = 1_000_000;
        usage.output_tokens = 1_000_000;
        usage
    }

    #[tokio::test]
    async fn a_finished_call_is_written_with_its_tokens_its_cost_and_its_count() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("r.duckdb")).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        let price = Price { input: 1.0, cached: 0.0, output: 2.0 };

        let mut open = OpenCall::new(Some(store.clone()), metrics, blank(), price);
        open.tried();
        open.first_byte();
        open.finish("ok", None, used()).await;

        let rows = store.model_calls().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].outcome.as_str(), rows[0].tries, rows[0].input_tokens, rows[0].output_tokens), ("ok", 1, 1_000_000, 1_000_000));
        assert!((rows[0].cost_usd - 3.0).abs() < 1e-9);
        assert!(rows[0].first_byte_ms.is_some());
        assert!(metrics.render().contains("scout_model_calls_total{role=\"title\",provider=\"p\",model=\"m\",outcome=\"ok\"} 1\n"));
    }

    #[tokio::test]
    async fn a_call_dropped_before_it_ended_is_written_as_a_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("r.duckdb")).unwrap();
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());

        let mut open = OpenCall::new(Some(store.clone()), metrics, blank(), Price::default());
        open.tried();
        drop(open);

        // The write is handed to the blocking pool; give it a moment.
        let mut rows = Vec::new();
        for _ in 0..50 {
            rows = store.model_calls().unwrap();
            if !rows.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(rows.len(), 1, "a caller's deadline must still leave a row");
        assert_eq!(rows[0].outcome, "timeout");
    }

    #[tokio::test]
    async fn with_no_store_the_call_is_still_counted() {
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        let mut open = OpenCall::new(None, metrics, blank(), Price::default());
        open.tried();
        open.finish("failed", Some("5xx"), rig::completion::Usage::new()).await;
        assert!(metrics.render().contains("outcome=\"failed\"} 1\n"));
    }
}
