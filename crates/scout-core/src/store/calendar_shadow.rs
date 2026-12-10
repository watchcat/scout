//! One row per calendar read beside a searched window.

use super::Store;
use anyhow::Result;
use duckdb::params;

/// What a calendar said of a window in which every day was also searched.
/// Written while the calendar is only being measured; nothing reads it but
/// the person deciding whether the calendar may choose the days.
#[derive(Debug, Clone, PartialEq)]
pub struct CalendarShadowRow {
    pub account_id: i64,
    /// UTC, `YYYY-MM-DD HH:MM:SS.mmm`.
    pub asked_at: String,
    /// The search's own label: `AMS-LIS 2027-01-14 ±3`.
    pub route: String,
    /// `ok`, `failed` or `timeout`.
    pub outcome: String,
    /// The provider's error, when it failed.
    pub detail: Option<String>,
    pub took_ms: i64,
    /// The dates the calendar would have sent to an exact search, in date
    /// order, joined by commas.
    pub would_confirm: Option<String>,
    /// How much dearer the cheapest flight on those dates is than the
    /// cheapest flight of the whole window. Zero when the calendar's
    /// dates held it. Nothing when no day had a flight, and also when
    /// none of the calendar's dates had one though another day did: a
    /// miss with no price to put on it, to be counted from `days`.
    pub cheapest_miss: Option<f64>,
    /// The same, among prices that can be paid.
    pub bookable_miss: Option<f64>,
    /// Every day both ways, as a JSON array: the calendar's estimate
    /// beside what the searches found.
    pub days: Option<String>,
}

impl Store {
    pub fn record_calendar_shadow(&self, row: &CalendarShadowRow) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO flight_calendar_shadow (account_id, asked_at, route, outcome, detail, took_ms,
                                                 would_confirm, cheapest_miss, bookable_miss, days)
             VALUES (?, CAST(? AS TIMESTAMP), ?, ?, ?, ?, ?, ?, ?, ?)",
            params![
                row.account_id, row.asked_at, row.route, row.outcome, row.detail, row.took_ms,
                row.would_confirm, row.cheapest_miss, row.bookable_miss, row.days
            ],
        )?;
        Ok(())
    }

    /// Every row, oldest first.
    pub fn calendar_shadows(&self) -> Result<Vec<CalendarShadowRow>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT account_id, strftime(asked_at, '%Y-%m-%d %H:%M:%S.%g'), route, outcome, detail, took_ms,
                    would_confirm, cheapest_miss, bookable_miss, days
             FROM flight_calendar_shadow ORDER BY id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CalendarShadowRow {
                account_id: r.get(0)?, asked_at: r.get(1)?, route: r.get(2)?, outcome: r.get(3)?, detail: r.get(4)?,
                took_ms: r.get(5)?, would_confirm: r.get(6)?, cheapest_miss: r.get(7)?, bookable_miss: r.get(8)?,
                days: r.get(9)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn row() -> CalendarShadowRow {
        CalendarShadowRow {
            account_id: 7,
            asked_at: "2026-12-12 10:00:00.250".into(),
            route: "AMS-LIS 2027-01-14 ±3".into(),
            outcome: "ok".into(),
            detail: None,
            took_ms: 840,
            would_confirm: Some("2027-01-13,2027-01-14,2027-01-16".into()),
            cheapest_miss: Some(0.0),
            bookable_miss: Some(12.5),
            days: Some(r#"[{"date":"2027-01-13","estimate":118.0,"exact":121.4}]"#.into()),
        }
    }

    #[test]
    fn a_shadow_calendar_is_kept_as_it_was_written() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("shadow.duckdb")).unwrap();

        store.record_calendar_shadow(&row()).unwrap();
        let mut failed = row();
        (failed.outcome, failed.detail) = ("failed".into(), Some("ignav api error (status 424)".into()));
        (failed.would_confirm, failed.cheapest_miss, failed.bookable_miss, failed.days) = (None, None, None, None);
        store.record_calendar_shadow(&failed).unwrap();

        let kept = store.calendar_shadows().unwrap();
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], row(), "in the order they were written");
        assert_eq!(kept[1], failed);
    }

    #[test]
    fn a_database_from_before_the_shadow_gets_its_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shadow.duckdb");
        {
            let store = Store::open(&path).unwrap();
            // As step 32 left it.
            store.conn().execute_batch("DROP TABLE flight_calendar_shadow; DROP SEQUENCE flight_calendar_shadow_id_seq; UPDATE schema_version SET version = 32").unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.schema_version().unwrap(), 33);
        store.record_calendar_shadow(&row()).unwrap();
        assert_eq!(store.calendar_shadows().unwrap(), vec![row()]);
    }
}
