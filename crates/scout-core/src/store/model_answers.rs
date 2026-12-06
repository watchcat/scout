//! Answers of side calls, kept to be given again.

use super::Store;
use anyhow::Result;
use duckdb::{params, OptionalExt};

/// One kept answer. The prompt is not here, only its hash.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredAnswer {
    /// SHA-256 of the call, its tier, the preamble and the prompt, in hex.
    pub key: String,
    pub role: String,
    pub tier: String,
    /// Who answered the first time.
    pub provider: String,
    pub model: String,
    pub answer: String,
    /// Input and output tokens the first call spent.
    pub tokens: i64,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub written_at: String,
    pub expires_at: String,
}

impl Store {
    /// Keeps an answer, in place of whatever was under its key.
    pub fn keep_answer(&self, row: &StoredAnswer) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT OR REPLACE INTO model_answers (key, role, tier, provider, model, answer, tokens, written_at, expires_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, CAST(? AS TIMESTAMP), CAST(? AS TIMESTAMP))",
            params![row.key, row.role, row.tier, row.provider, row.model, row.answer, row.tokens, row.written_at, row.expires_at],
        )?;
        Ok(())
    }

    /// The answer under `key`, unless it expired at or before `now`.
    pub fn stored_answer(&self, key: &str, now: &str) -> Result<Option<StoredAnswer>> {
        let conn = self.conn();
        Ok(conn
            .query_row(
                "SELECT key, role, tier, provider, model, answer, tokens,
                        strftime(written_at, '%Y-%m-%d %H:%M:%S.%g'), strftime(expires_at, '%Y-%m-%d %H:%M:%S.%g')
                 FROM model_answers WHERE key = ? AND expires_at > CAST(? AS TIMESTAMP)",
                params![key, now],
                |r| {
                    Ok(StoredAnswer {
                        key: r.get(0)?, role: r.get(1)?, tier: r.get(2)?, provider: r.get(3)?, model: r.get(4)?,
                        answer: r.get(5)?, tokens: r.get(6)?, written_at: r.get(7)?, expires_at: r.get(8)?,
                    })
                },
            )
            .optional()?)
    }

    /// Forgets the answer under `key`. Whether there was one.
    pub fn drop_answer(&self, key: &str) -> Result<bool> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_answers WHERE key = ?", params![key])? > 0)
    }

    /// Drops what expired at or before `now`. Returns how many went.
    pub fn prune_model_answers(&self, now: &str) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM model_answers WHERE expires_at <= CAST(? AS TIMESTAMP)", params![now])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, expires_at: &str) -> StoredAnswer {
        StoredAnswer {
            key: key.into(),
            role: "page".into(),
            tier: "standard".into(),
            provider: "api.minimax.io".into(),
            model: "minimax-m4".into(),
            answer: "Hotel Mashuk\nCheck-in 21.10.2026".into(),
            tokens: 1840,
            written_at: "2026-12-06 10:00:00.250".into(),
            expires_at: expires_at.into(),
        }
    }

    fn store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        (Store::open(dir.path().join("answers.duckdb")).unwrap(), dir)
    }

    #[test]
    fn an_answer_is_found_as_it_was_kept_until_it_expires() {
        let (store, _dir) = store();
        let kept = row("k1", "2026-12-07 10:00:00.250");
        store.keep_answer(&kept).unwrap();

        assert_eq!(store.stored_answer("k1", "2026-12-06 10:00:01.000").unwrap(), Some(kept));
        assert_eq!(store.stored_answer("k2", "2026-12-06 10:00:01.000").unwrap(), None, "another key");
        assert_eq!(store.stored_answer("k1", "2026-12-07 10:00:00.250").unwrap(), None, "at the moment it expires it is gone");
        assert_eq!(store.stored_answer("k1", "2026-12-08 00:00:00.000").unwrap(), None);
    }

    #[test]
    fn keeping_under_a_key_again_replaces_what_was_there() {
        let (store, _dir) = store();
        store.keep_answer(&row("k1", "2026-12-07 10:00:00.250")).unwrap();
        let mut newer = row("k1", "2026-12-09 10:00:00.250");
        newer.answer = "Hotel Elbrus".into();
        newer.tokens = 7;
        store.keep_answer(&newer).unwrap();

        assert_eq!(store.stored_answer("k1", "2026-12-08 00:00:00.000").unwrap(), Some(newer));
    }

    #[test]
    fn a_dropped_answer_is_gone_and_dropping_nothing_says_so() {
        let (store, _dir) = store();
        store.keep_answer(&row("k1", "2026-12-07 10:00:00.250")).unwrap();

        assert!(store.drop_answer("k1").unwrap());
        assert!(!store.drop_answer("k1").unwrap());
        assert_eq!(store.stored_answer("k1", "2026-12-06 10:00:01.000").unwrap(), None);
    }

    #[test]
    fn pruning_takes_what_expired_and_leaves_the_rest() {
        let (store, _dir) = store();
        store.keep_answer(&row("old", "2026-12-06 09:00:00.000")).unwrap();
        store.keep_answer(&row("due", "2026-12-06 12:00:00.000")).unwrap();
        store.keep_answer(&row("new", "2026-12-07 10:00:00.000")).unwrap();

        assert_eq!(store.prune_model_answers("2026-12-06 12:00:00.000").unwrap(), 2);
        assert!(store.stored_answer("new", "2026-12-06 12:00:00.000").unwrap().is_some());
        assert_eq!(store.prune_model_answers("2026-12-06 12:00:00.000").unwrap(), 0);
    }
}
