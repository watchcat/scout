//! Copies of conversations that have a public link.

use super::Store;
use anyhow::Result;
use duckdb::{params, OptionalExt};

/// One copy, as stored. `turns` is JSON and is not parsed here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SharedThreadRow {
    pub token: String,
    pub title: Option<String>,
    pub turns: String,
    /// RFC 3339, UTC.
    pub created_at: String,
}

const COLUMNS: &str = "token, title, turns, strftime(created_at, '%Y-%m-%dT%H:%M:%SZ')";

fn row(r: &duckdb::Row) -> duckdb::Result<SharedThreadRow> {
    Ok(SharedThreadRow { token: r.get(0)?, title: r.get(1)?, turns: r.get(2)?, created_at: r.get(3)? })
}

impl Store {
    /// Keeps a copy under `token`, unless the account already has `cap`.
    /// `false` is the cap. The count and the insert are under one lock, so
    /// two presses cannot both be the last one allowed.
    pub fn insert_shared_thread(
        &self,
        account_id: i64,
        conversation_id: i64,
        token: &str,
        title: Option<&str>,
        turns: &str,
        cap: i64,
    ) -> Result<bool> {
        let conn = self.conn();
        let have: i64 = conn.query_row(
            "SELECT count(*) FROM shared_threads WHERE account_id = ?",
            params![account_id],
            |r| r.get(0),
        )?;
        if have >= cap {
            return Ok(false);
        }
        conn.execute(
            "INSERT INTO shared_threads (token, account_id, conversation_id, title, turns)
             VALUES (?, ?, ?, ?, ?)",
            params![token, account_id, conversation_id, title, turns],
        )?;
        Ok(true)
    }

    /// The copy a token names. Not owner-checked: the token is the key.
    pub fn shared_thread(&self, token: &str) -> Result<Option<SharedThreadRow>> {
        let conn = self.conn();
        Ok(conn
            .query_row(&format!("SELECT {COLUMNS} FROM shared_threads WHERE token = ?"), params![token], row)
            .optional()?)
    }

    /// An account's copies, newest first.
    pub fn shared_threads_of(&self, account_id: i64) -> Result<Vec<SharedThreadRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM shared_threads WHERE account_id = ? ORDER BY created_at DESC, token"
        ))?;
        let rows = stmt.query_map(params![account_id], row)?;
        rows.map(|r| r.map_err(Into::into)).collect()
    }

    /// Turns a link off: the row goes. `false` when the account has no
    /// such link, which is also what someone else's token looks like.
    pub fn delete_shared_thread(&self, account_id: i64, token: &str) -> Result<bool> {
        let conn = self.conn();
        Ok(conn.execute("DELETE FROM shared_threads WHERE token = ? AND account_id = ?", params![token, account_id])? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_store;
    use duckdb::params;

    const A: &str = "AAAAAAAAAAAAAAAAAAAAAA";
    const B: &str = "BBBBBBBBBBBBBBBBBBBBBB";

    #[test]
    fn a_copy_is_read_back_as_it_was_kept() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let thread = s.start_conversation(me, "direct").unwrap();
        assert!(s.insert_shared_thread(me, thread, A, Some("beans"), "[]", 50).unwrap());

        let row = s.shared_thread(A).unwrap().expect("the copy just kept");
        assert_eq!(row.token, A);
        assert_eq!(row.title.as_deref(), Some("beans"));
        assert_eq!(row.turns, "[]");
        assert!(row.created_at.ends_with('Z'), "not RFC 3339: {}", row.created_at);
        assert_eq!(s.shared_thread(B).unwrap(), None);
    }

    #[test]
    fn the_cap_refuses_the_one_past_it_and_counts_each_account_apart() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let thread = s.start_conversation(me, "direct").unwrap();
        assert!(s.insert_shared_thread(me, thread, A, None, "[]", 1).unwrap());
        assert!(!s.insert_shared_thread(me, thread, B, None, "[]", 1).unwrap(), "past the cap");
        assert_eq!(s.shared_thread(B).unwrap(), None, "a refused copy was kept");
        let theirs = s.start_conversation(other, "direct").unwrap();
        assert!(s.insert_shared_thread(other, theirs, B, None, "[]", 1).unwrap(), "another account's count");
    }

    #[test]
    fn a_list_is_one_accounts_newest_first() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let thread = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, thread, A, None, "[]", 50).unwrap();
        s.insert_shared_thread(me, thread, B, None, "[]", 50).unwrap();
        s.conn()
            .execute("UPDATE shared_threads SET created_at = created_at - INTERVAL 1 DAY WHERE token = ?", params![A])
            .unwrap();
        let theirs = s.start_conversation(other, "direct").unwrap();
        s.insert_shared_thread(other, theirs, "CCCCCCCCCCCCCCCCCCCCCC", None, "[]", 50).unwrap();

        let tokens: Vec<String> = s.shared_threads_of(me).unwrap().into_iter().map(|r| r.token).collect();
        assert_eq!(tokens, vec![B.to_string(), A.to_string()]);
    }

    #[test]
    fn only_its_author_turns_a_link_off() {
        let (s, _d) = test_store();
        let (me, other) = (s.account_for_telegram(1).unwrap(), s.account_for_telegram(2).unwrap());
        let thread = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, thread, A, None, "[]", 50).unwrap();

        assert!(!s.delete_shared_thread(other, A).unwrap(), "a stranger turned it off");
        assert!(s.shared_thread(A).unwrap().is_some());
        assert!(s.delete_shared_thread(me, A).unwrap());
        assert_eq!(s.shared_thread(A).unwrap(), None);
        assert!(!s.delete_shared_thread(me, A).unwrap(), "nothing left to turn off");
    }

    #[test]
    fn a_copy_outlives_its_thread_deleted_or_expired() {
        let (s, _d) = test_store();
        let me = s.account_for_telegram(1).unwrap();
        let deleted = s.start_conversation(me, "direct").unwrap();
        let expired = s.start_conversation(me, "direct").unwrap();
        s.insert_shared_thread(me, deleted, A, None, "[]", 50).unwrap();
        s.insert_shared_thread(me, expired, B, None, "[]", 50).unwrap();

        assert!(s.delete_conversation(me, deleted).unwrap());
        s.conn()
            .execute("UPDATE conversations SET updated_at = updated_at - INTERVAL 3 DAY WHERE id = ?", params![expired])
            .unwrap();
        assert_eq!(s.expire_conversations(48 * 3600, &[]).unwrap(), 1);

        assert!(s.shared_thread(A).unwrap().is_some(), "Delete took the copy with it");
        assert!(s.shared_thread(B).unwrap().is_some(), "expiry took the copy with it");
    }
}
