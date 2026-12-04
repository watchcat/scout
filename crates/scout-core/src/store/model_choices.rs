//! One row per question put to the chooser.

use super::{minutes_ago, Store};
use anyhow::Result;
use duckdb::params;

/// What the chooser was asked for one run, and what came of it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelChoiceRow {
    pub run_id: Option<i64>,
    pub account_id: Option<i64>,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub asked_at: String,
    pub role: String,
    /// `shadow` or `on`.
    pub mode: String,
    /// The tier the role uses when nobody chooses.
    pub default_tier: String,
    /// What the chooser picked; nothing when it never answered.
    pub tier: Option<String>,
    pub confidence: Option<f64>,
    /// Every tier's probability, as the JSON object the chooser sent.
    pub scores: Option<String>,
    /// Whether the run went where the chooser said.
    pub used: bool,
    /// Why not, when it did not: `shadow`, `unsure`, `timeout`, `error`.
    pub reason: Option<String>,
    pub took_ms: i64,
    pub input_tokens: i64,
    pub cost_usd: f64,
}

impl Store {
    pub fn record_model_choice(&self, row: &ModelChoiceRow) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO model_choices (run_id, account_id, asked_at, role, mode, default_tier, tier, confidence, scores,
                                        used, reason, took_ms, input_tokens, cost_usd)
             VALUES (?, ?, CAST(? AS TIMESTAMP), ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.run_id, row.account_id, row.asked_at, row.role, row.mode, row.default_tier, row.tier, row.confidence, row.scores,
                row.used, row.reason, row.took_ms, row.input_tokens, row.cost_usd
            ],
        )?;
        Ok(())
    }

    /// Every row, oldest first.
    pub fn model_choices(&self) -> Result<Vec<ModelChoiceRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT run_id, account_id, strftime(asked_at, '%Y-%m-%d %H:%M:%S.%g'), role, mode, default_tier, tier, confidence, scores,
                    used, reason, took_ms, input_tokens, cost_usd
             FROM model_choices ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ModelChoiceRow {
                run_id: r.get(0)?, account_id: r.get(1)?, asked_at: r.get(2)?, role: r.get(3)?, mode: r.get(4)?,
                default_tier: r.get(5)?, tier: r.get(6)?, confidence: r.get(7)?, scores: r.get(8)?,
                used: r.get(9)?, reason: r.get(10)?, took_ms: r.get(11)?, input_tokens: r.get(12)?, cost_usd: r.get(13)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Drops rows older than `keep_days`. Returns how many went.
    pub fn prune_model_choices(&self, keep_days: i64) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_choices WHERE asked_at < CAST(? AS TIMESTAMP)", params![minutes_ago(keep_days * 1440)])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn row() -> ModelChoiceRow {
        ModelChoiceRow {
            run_id: Some(7),
            account_id: Some(3),
            asked_at: "2026-12-04 10:00:00.250".into(),
            role: "main".into(),
            mode: "shadow".into(),
            default_tier: "standard".into(),
            tier: Some("cheap".into()),
            confidence: Some(0.82),
            scores: Some(r#"{"cheap":0.82,"standard":0.18}"#.into()),
            used: false,
            reason: Some("shadow".into()),
            took_ms: 190,
            input_tokens: 394,
            cost_usd: 0.0000165,
        }
    }

    #[test]
    fn a_choice_is_kept_as_it_was_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("choices.duckdb")).unwrap();

        store.record_model_choice(&row()).unwrap();
        let mut silent = row();
        (silent.tier, silent.confidence, silent.scores, silent.reason) = (None, None, None, Some("timeout".into()));
        silent.run_id = None;
        store.record_model_choice(&silent).unwrap();

        let kept = store.model_choices().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], row(), "in the order they were written");
        assert_eq!((kept[1].tier.as_deref(), kept[1].reason.as_deref(), kept[1].run_id), (None, Some("timeout"), None));
    }

    #[test]
    fn choices_past_their_keep_are_pruned_and_the_rest_stay() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("choices.duckdb")).unwrap();
        let mut old = row();
        old.asked_at = "2020-01-01 00:00:00.000".into();
        store.record_model_choice(&old).unwrap();
        let mut fresh = row();
        fresh.asked_at = chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string();
        store.record_model_choice(&fresh).unwrap();

        assert_eq!(store.prune_model_choices(90).unwrap(), 1);
        assert_eq!(store.model_choices().unwrap().len(), 1);
    }
}
