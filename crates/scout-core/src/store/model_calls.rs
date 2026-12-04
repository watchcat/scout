//! One row per target a model call tried.

use super::{minutes_ago, Store};
use anyhow::Result;
use duckdb::params;

/// A model call on one target, as `llm::record` writes it. Tokens and
/// cost are zero on a row that never got an answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelCallRow {
    pub run_id: Option<i64>,
    pub account_id: Option<i64>,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub started_at: String,
    pub role: String,
    pub tier: String,
    /// How the tier was picked: `jev`, `default`, `fallback` or `fixed`.
    pub picked: String,
    pub provider: String,
    pub model: String,
    pub api: String,
    /// Where this target came in the order tried, from zero.
    pub hop: i64,
    /// `ok`, `cached`, `empty`, `failed` or `timeout`.
    pub outcome: String,
    pub error_kind: Option<String>,
    pub tries: i64,
    pub first_byte_ms: Option<i64>,
    pub total_ms: i64,
    pub input_tokens: i64,
    pub cached_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub tokens_saved: i64,
    pub cost_usd: f64,
}

impl Store {
    pub fn record_model_call(&self, row: &ModelCallRow) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO model_calls (run_id, account_id, started_at, role, tier, picked, provider, model, api, hop,
                                      outcome, error_kind, tries, first_byte_ms, total_ms,
                                      input_tokens, cached_tokens, output_tokens, reasoning_tokens, tokens_saved, cost_usd)
             VALUES (?, ?, CAST(? AS TIMESTAMP), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.run_id, row.account_id, row.started_at, row.role, row.tier, row.picked, row.provider, row.model, row.api, row.hop,
                row.outcome, row.error_kind, row.tries, row.first_byte_ms, row.total_ms,
                row.input_tokens, row.cached_tokens, row.output_tokens, row.reasoning_tokens, row.tokens_saved, row.cost_usd
            ],
        )?;
        Ok(())
    }

    /// Every row, oldest first. For tests and for `/stat`, which will ask
    /// with a window of its own.
    pub fn model_calls(&self) -> Result<Vec<ModelCallRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT run_id, account_id, strftime(started_at, '%Y-%m-%d %H:%M:%S.%g'), role, tier, picked, provider, model, api, hop,
                    outcome, error_kind, tries, first_byte_ms, total_ms,
                    input_tokens, cached_tokens, output_tokens, reasoning_tokens, tokens_saved, cost_usd
             FROM model_calls ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ModelCallRow {
                run_id: r.get(0)?, account_id: r.get(1)?, started_at: r.get(2)?, role: r.get(3)?, tier: r.get(4)?,
                picked: r.get(5)?, provider: r.get(6)?, model: r.get(7)?, api: r.get(8)?, hop: r.get(9)?,
                outcome: r.get(10)?, error_kind: r.get(11)?, tries: r.get(12)?, first_byte_ms: r.get(13)?, total_ms: r.get(14)?,
                input_tokens: r.get(15)?, cached_tokens: r.get(16)?, output_tokens: r.get(17)?, reasoning_tokens: r.get(18)?,
                tokens_saved: r.get(19)?, cost_usd: r.get(20)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Drops rows older than `keep_days`. Returns how many went.
    pub fn prune_model_calls(&self, keep_days: i64) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_calls WHERE started_at < CAST(? AS TIMESTAMP)", params![minutes_ago(keep_days * 1440)])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn row(outcome: &str) -> ModelCallRow {
        ModelCallRow {
            run_id: Some(7),
            account_id: Some(3),
            started_at: "2026-12-04 10:00:00.250".into(),
            role: "main".into(),
            tier: "standard".into(),
            picked: "default".into(),
            provider: "api.minimax.io".into(),
            model: "minimax-m3".into(),
            api: "chat".into(),
            hop: 0,
            outcome: outcome.into(),
            error_kind: None,
            tries: 1,
            first_byte_ms: Some(420),
            total_ms: 1800,
            input_tokens: 1000,
            cached_tokens: 800,
            output_tokens: 50,
            reasoning_tokens: 10,
            tokens_saved: 0,
            cost_usd: 0.0125,
        }
    }

    #[test]
    fn a_call_is_kept_as_it_was_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("calls.duckdb")).unwrap();

        store.record_model_call(&row("ok")).unwrap();
        let mut failed = row("failed");
        failed.error_kind = Some("5xx".into());
        failed.run_id = None;
        failed.first_byte_ms = None;
        store.record_model_call(&failed).unwrap();

        let kept = store.model_calls().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], row("ok"), "in the order they were written");
        assert_eq!((kept[1].outcome.as_str(), kept[1].error_kind.as_deref(), kept[1].run_id, kept[1].first_byte_ms), ("failed", Some("5xx"), None, None));
    }

    #[test]
    fn rows_past_their_keep_are_pruned_and_the_rest_stay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("calls.duckdb")).unwrap();
        let mut old = row("ok");
        old.started_at = "2020-01-01 00:00:00.000".into();
        store.record_model_call(&old).unwrap();
        let mut fresh = row("ok");
        fresh.started_at = chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
        store.record_model_call(&fresh).unwrap();

        assert_eq!(store.prune_model_calls(90).unwrap(), 1);
        assert_eq!(store.model_calls().unwrap().len(), 1);
    }
}
