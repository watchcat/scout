//! Fares somebody asked to be told about: the rows `fare_watch.rs` reads
//! and writes. A fare watch is a price watch with a route where the
//! address would be; see `price_watches` in `store.rs` for the columns
//! the two share and what each means.

use super::{stamp, unstamp, Store};
use anyhow::Result;
use duckdb::{params, OptionalExt, Row};

const COLUMNS: &str = "id, account_id, channel, address, origin, destination,
    strftime(depart_from, '%Y-%m-%d'), strftime(depart_to, '%Y-%m-%d'), strftime(return_date, '%Y-%m-%d'),
    stay_days, adults, cabin_class, max_connections, currency, target,
    first_price, last_price, lowest_price, strftime(lowest_on, '%Y-%m-%d'),
    range_provider, confirmed_price, confirmed_by,
    CAST(offered_at AS VARCHAR), strftime(offered_on, '%Y-%m-%d'), offered_price,
    CAST(last_checked_at AS VARCHAR), CAST(last_read_at AS VARCHAR), unreadable_streak,
    CAST(unreached_since AS VARCHAR), CAST(created_at AS VARCHAR), CAST(expires_at AS VARCHAR),
    CAST(ended_at AS VARCHAR), ended_why, market";

fn date(d: chrono::NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

/// A row of `fare_watches`. Times are UTC.
#[derive(Debug, Clone, PartialEq)]
pub struct FareWatch {
    pub id: i64,
    pub account_id: i64,
    pub channel: String,
    pub address: String,
    pub origin: String,
    pub destination: String,
    /// Equal for a watch on exact dates.
    pub depart_from: chrono::NaiveDate,
    pub depart_to: chrono::NaiveDate,
    /// Exact dates only; `None` there is a one-way.
    pub return_date: Option<chrono::NaiveDate>,
    /// A window only; `None` there is a one-way.
    pub stay_days: Option<i64>,
    pub adults: i64,
    pub cabin_class: Option<String>,
    pub max_connections: Option<i64>,
    pub currency: String,
    /// `None` is a drop watch.
    pub target: Option<f64>,
    pub first_price: f64,
    pub last_price: f64,
    pub lowest_price: f64,
    /// A window: the departure date `last_price` was read on.
    pub lowest_on: Option<chrono::NaiveDate>,
    /// Who reads this watch each day: a `RangeFares::name`. Never changes.
    pub range_provider: String,
    /// The two-letter market the fares are asked in, which decides their
    /// currency: the traveller's as it stood when the watch began. `None`
    /// is the provider's own default. Kept on the row because the daily
    /// pass has no run and no profile to work it out from, and a fare in
    /// another currency than the first is no fare to this watch.
    pub market: Option<String>,
    pub confirmed_price: Option<f64>,
    /// The `ExactFares::name` that confirmed the hit.
    pub confirmed_by: Option<String>,
    /// The other-dates message: when it was sent, for which departure, at what price.
    pub offered: Option<(chrono::NaiveDateTime, chrono::NaiveDate, f64)>,
    pub last_checked_at: chrono::NaiveDateTime,
    pub last_read_at: chrono::NaiveDateTime,
    pub unreadable_streak: i64,
    pub unreached_since: Option<chrono::NaiveDateTime>,
    pub created_at: chrono::NaiveDateTime,
    pub expires_at: chrono::NaiveDateTime,
    pub ended: Option<(chrono::NaiveDateTime, String)>,
}

impl FareWatch {
    /// Exact dates, as against a window.
    pub fn is_exact(&self) -> bool { self.depart_from == self.depart_to }
}

#[derive(Debug, Clone)]
pub struct NewFareWatch<'a> {
    pub account_id: i64,
    pub channel: &'a str,
    pub address: &'a str,
    pub origin: &'a str,
    pub destination: &'a str,
    pub depart_from: chrono::NaiveDate,
    pub depart_to: chrono::NaiveDate,
    pub return_date: Option<chrono::NaiveDate>,
    pub stay_days: Option<i64>,
    pub adults: i64,
    pub cabin_class: Option<&'a str>,
    pub max_connections: Option<i64>,
    pub currency: &'a str,
    pub target: Option<f64>,
    pub price: f64,
    pub lowest_on: Option<chrono::NaiveDate>,
    pub range_provider: &'a str,
    pub market: Option<&'a str>,
    pub now: chrono::NaiveDateTime,
    pub expires_at: chrono::NaiveDateTime,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FareWatchStarted {
    Started(FareWatch),
    /// The account holds `cap` live watches of both kinds together.
    Full,
    /// The account holds `fare_cap` live fare watches.
    FullOfFares,
    /// The same route, dates, stay and party is watched already.
    Already(FareWatch),
}

/// What one daily check came to, for `record_fare_check`.
#[derive(Debug, Clone)]
pub struct FareCheck<'a> {
    pub id: i64,
    pub now: chrono::NaiveDateTime,
    pub depart_from: chrono::NaiveDate,
    pub last_price: f64,
    pub lowest_price: f64,
    pub lowest_on: Option<chrono::NaiveDate>,
    pub last_read_at: chrono::NaiveDateTime,
    pub unreadable_streak: i64,
    pub unreached_since: Option<chrono::NaiveDateTime>,
    pub confirmed_price: Option<f64>,
    pub confirmed_by: Option<&'a str>,
    /// `(why, body)`: ends the watch and queues the message.
    pub ended: Option<(&'a str, &'a str)>,
    /// `(departure, price, body)`: the other-dates message; the watch stays live.
    pub offered: Option<(chrono::NaiveDate, f64, &'a str)>,
}

fn row(r: &Row) -> duckdb::Result<FareWatch> {
    // A date or time that will not read is the column's failure, in the
    // row's own kind of error, so that one `?` serves the row.
    let time = |column: usize, text: String| {
        unstamp(&text).map_err(|e| duckdb::Error::FromSqlConversionFailure(column, duckdb::types::Type::Text, e.into()))
    };
    let day = |column: usize, text: String| {
        chrono::NaiveDate::parse_from_str(&text, "%Y-%m-%d")
            .map_err(|e| duckdb::Error::FromSqlConversionFailure(column, duckdb::types::Type::Text, e.into()))
    };
    let return_date: Option<String> = r.get(8)?;
    let lowest_on: Option<String> = r.get(18)?;
    let offered_at: Option<String> = r.get(22)?;
    let offered_on: Option<String> = r.get(23)?;
    let offered_price: Option<f64> = r.get(24)?;
    let unreached_since: Option<String> = r.get(28)?;
    let ended_at: Option<String> = r.get(31)?;
    let ended_why: Option<String> = r.get(32)?;
    Ok(FareWatch {
        id: r.get(0)?,
        account_id: r.get(1)?,
        channel: r.get(2)?,
        address: r.get(3)?,
        origin: r.get(4)?,
        destination: r.get(5)?,
        depart_from: day(6, r.get(6)?)?,
        depart_to: day(7, r.get(7)?)?,
        return_date: return_date.map(|d| day(8, d)).transpose()?,
        stay_days: r.get(9)?,
        adults: r.get(10)?,
        cabin_class: r.get(11)?,
        max_connections: r.get(12)?,
        currency: r.get(13)?,
        target: r.get(14)?,
        first_price: r.get(15)?,
        last_price: r.get(16)?,
        lowest_price: r.get(17)?,
        lowest_on: lowest_on.map(|d| day(18, d)).transpose()?,
        range_provider: r.get(19)?,
        market: r.get(33)?,
        confirmed_price: r.get(20)?,
        confirmed_by: r.get(21)?,
        offered: match (offered_at, offered_on, offered_price) {
            (Some(at), Some(on), Some(price)) => Some((time(22, at)?, day(23, on)?, price)),
            _ => None,
        },
        last_checked_at: time(25, r.get(25)?)?,
        last_read_at: time(26, r.get(26)?)?,
        unreadable_streak: r.get(27)?,
        unreached_since: unreached_since.map(|since| time(28, since)).transpose()?,
        created_at: time(29, r.get(29)?)?,
        expires_at: time(30, r.get(30)?)?,
        ended: match (ended_at, ended_why) {
            (Some(at), Some(why)) => Some((time(31, at)?, why)),
            _ => None,
        },
    })
}

/// Queues one message under `key`, unless a row is already there under
/// it. The outbox's own key is the last fence: a row there is the
/// message, sent or waiting.
fn queue(
    conn: &duckdb::Connection,
    account_id: i64,
    channel: &str,
    address: &str,
    body: &str,
    key: &str,
    now: chrono::NaiveDateTime,
) -> Result<()> {
    let said: i64 = conn.query_row(
        "SELECT count(*) FROM outbox WHERE account_id = ? AND channel = ? AND turn_key = ?",
        params![account_id, channel, key],
        |r| r.get(0),
    )?;
    if said == 0 {
        // Dated by the check and not by the table's default, which is the
        // server's local clock: how long the message has waited decides
        // when it is tried again.
        conn.execute(
            "INSERT INTO outbox (id, account_id, channel, address, body, turn_key, created_at)
             VALUES (nextval('outbox_id_seq'), ?, ?, ?, ?, ?, CAST(? AS TIMESTAMP))",
            params![account_id, channel, address, body, key, stamp(now)],
        )?;
    }
    Ok(())
}

impl Store {
    /// Starts a fare watch, unless the account watches this journey
    /// already, holds `fare_cap` live fare watches, or holds `cap` live
    /// watches of both kinds together.
    ///
    /// All three are checked here, under the lock the insert holds, and
    /// not only by whoever calls: a model does ask twice for one thing,
    /// and two watches on one journey are two messages the day it is hit.
    pub fn start_fare_watch(&self, new: &NewFareWatch<'_>, cap: i64, fare_cap: i64) -> Result<FareWatchStarted> {
        let conn = self.conn();
        let there = conn
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM fare_watches
                     WHERE account_id = ? AND origin = ? AND destination = ?
                       AND depart_from = CAST(? AS DATE) AND depart_to = CAST(? AS DATE)
                       AND return_date IS NOT DISTINCT FROM CAST(? AS DATE)
                       AND stay_days IS NOT DISTINCT FROM ?
                       AND adults = ?
                       AND cabin_class IS NOT DISTINCT FROM ?
                       AND max_connections IS NOT DISTINCT FROM ?
                       AND ended_at IS NULL"
                ),
                params![
                    new.account_id, new.origin, new.destination,
                    date(new.depart_from), date(new.depart_to),
                    new.return_date.map(date),
                    new.stay_days,
                    new.adults,
                    new.cabin_class,
                    new.max_connections,
                ],
                row,
            )
            .optional()?;
        if let Some(there) = there {
            return Ok(FareWatchStarted::Already(there));
        }
        let fares: i64 = conn.query_row(
            "SELECT count(*) FROM fare_watches WHERE account_id = ? AND ended_at IS NULL",
            params![new.account_id],
            |r| r.get(0),
        )?;
        if fares >= fare_cap {
            return Ok(FareWatchStarted::FullOfFares);
        }
        let prices: i64 = conn.query_row(
            "SELECT count(*) FROM price_watches WHERE account_id = ? AND ended_at IS NULL",
            params![new.account_id],
            |r| r.get(0),
        )?;
        if fares + prices >= cap {
            return Ok(FareWatchStarted::Full);
        }
        let id: i64 = conn.query_row(
            "INSERT INTO fare_watches (account_id, channel, address, origin, destination,
                                        depart_from, depart_to, return_date, stay_days,
                                        adults, cabin_class, max_connections, currency, target,
                                        first_price, last_price, lowest_price, lowest_on,
                                        range_provider, market, last_checked_at, last_read_at, created_at, expires_at)
             VALUES (?, ?, ?, ?, ?,
                     CAST(? AS DATE), CAST(? AS DATE), CAST(? AS DATE), ?,
                     ?, ?, ?, ?, ?,
                     ?, ?, ?, CAST(? AS DATE),
                     ?, ?, CAST(? AS TIMESTAMP), CAST(? AS TIMESTAMP), CAST(? AS TIMESTAMP), CAST(? AS TIMESTAMP))
             RETURNING id",
            params![
                new.account_id, new.channel, new.address, new.origin, new.destination,
                date(new.depart_from), date(new.depart_to), new.return_date.map(date), new.stay_days,
                new.adults, new.cabin_class, new.max_connections, new.currency, new.target,
                new.price, new.price, new.price, new.lowest_on.map(date),
                new.range_provider, new.market, stamp(new.now), stamp(new.now), stamp(new.now), stamp(new.expires_at)
            ],
            |r| r.get(0),
        )?;
        // Read back and not built from what was handed in: the table keeps
        // time to the second, and the watch handed out is the one a later
        // read will find.
        let watch = conn.query_row(
            &format!("SELECT {COLUMNS} FROM fare_watches WHERE id = ?"),
            params![id],
            row,
        )?;
        Ok(FareWatchStarted::Started(watch))
    }

    /// An account's live fare watches, oldest first.
    pub fn live_fare_watches(&self, account_id: i64) -> Result<Vec<FareWatch>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM fare_watches WHERE account_id = ? AND ended_at IS NULL ORDER BY id"
        ))?;
        let rows = stmt.query_map(params![account_id], row)?;
        rows.map(|r| r.map_err(Into::into)).collect()
    }

    /// Ends a live fare watch on its owner's word and hands it back, or
    /// `None` when this account has no live fare watch of that id. It
    /// queues no message: whoever stopped it was told so in the
    /// conversation.
    pub fn stop_fare_watch(&self, account_id: i64, id: i64, now: chrono::NaiveDateTime) -> Result<Option<FareWatch>> {
        let conn = self.conn();
        let stopped = conn.execute(
            "UPDATE fare_watches SET ended_at = CAST(? AS TIMESTAMP), ended_why = 'stopped'
             WHERE id = ? AND account_id = ? AND ended_at IS NULL",
            params![stamp(now), id, account_id],
        )?;
        if stopped == 0 {
            return Ok(None);
        }
        let watch = conn.query_row(
            &format!("SELECT {COLUMNS} FROM fare_watches WHERE id = ?"),
            params![id],
            row,
        )?;
        Ok(Some(watch))
    }

    /// Every account's live fare watches that are due a check: last
    /// checked at or before `checked_before`, or past their own end. The
    /// longest unchecked come first, so a pass that runs out of time
    /// leaves the ones that have waited least.
    pub fn due_fare_watches(&self, now: chrono::NaiveDateTime, checked_before: chrono::NaiveDateTime) -> Result<Vec<FareWatch>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {COLUMNS} FROM fare_watches
             WHERE ended_at IS NULL
               AND (last_checked_at <= CAST(? AS TIMESTAMP) OR expires_at <= CAST(? AS TIMESTAMP))
             ORDER BY last_checked_at, id"
        ))?;
        let rows = stmt.query_map(params![stamp(checked_before), stamp(now)], row)?;
        rows.map(|r| r.map_err(Into::into)).collect()
    }

    /// Notes that a fare watch is being checked now, before its fare is
    /// asked for. Returns whether the watch is still live to be checked.
    ///
    /// The time of the check is written first because the read may never
    /// come back to write it: a provider the request panics on, or a
    /// process that dies mid-read, would otherwise leave the watch first
    /// in line for the next pass, and the next. Stamped, it has had its day.
    pub fn mark_fare_watch_checking(&self, id: i64, now: chrono::NaiveDateTime) -> Result<bool> {
        let conn = self.conn();
        let live = conn.execute(
            "UPDATE fare_watches SET last_checked_at = CAST(? AS TIMESTAMP) WHERE id = ? AND ended_at IS NULL",
            params![stamp(now), id],
        )?;
        Ok(live > 0)
    }

    /// Writes what a check came to, and queues the messages that go with
    /// it, in the same transaction: a watch that ended without its message
    /// would never be heard of, and a message whose watch stayed live
    /// would be sent again the next day.
    ///
    /// Returns whether the watch was still live to be written to. The fare
    /// was read with this lock let go, and its owner may have stopped the
    /// watch meanwhile; then nothing is written and nothing is said.
    ///
    /// An ending goes out under `watch:<id>:<why>`, and the other-dates
    /// message under `watch:<id>:offer`, each to the chat the watch was
    /// asked for in. The offer is written only the first time: the row
    /// keeps when it went, and a later check names nothing more. Both are
    /// check-then-insert on `(account_id, channel, turn_key)`; a row
    /// already under that key is the message.
    pub fn record_fare_check(&self, check: &FareCheck<'_>) -> Result<bool> {
        let conn = self.conn();
        conn.execute_batch("BEGIN")?;
        let written = (|| -> Result<bool> {
            let (ended_at, why) = match check.ended {
                Some((why, _)) => (Some(stamp(check.now)), Some(why)),
                None => (None, None),
            };
            let live = conn.execute(
                "UPDATE fare_watches
                 SET last_checked_at = CAST(? AS TIMESTAMP), depart_from = CAST(? AS DATE),
                     last_price = ?, lowest_price = ?, lowest_on = CAST(? AS DATE),
                     last_read_at = CAST(? AS TIMESTAMP), unreadable_streak = ?,
                     unreached_since = CAST(? AS TIMESTAMP), confirmed_price = ?, confirmed_by = ?,
                     ended_at = CAST(? AS TIMESTAMP), ended_why = ?
                 WHERE id = ? AND ended_at IS NULL",
                params![
                    stamp(check.now), date(check.depart_from),
                    check.last_price, check.lowest_price, check.lowest_on.map(date),
                    stamp(check.last_read_at), check.unreadable_streak,
                    check.unreached_since.map(stamp), check.confirmed_price, check.confirmed_by,
                    ended_at, why, check.id
                ],
            )?;
            if live == 0 {
                return Ok(false);
            }
            if check.offered.is_none() && check.ended.is_none() {
                return Ok(true);
            }
            let (account_id, channel, address): (i64, String, String) = conn.query_row(
                "SELECT account_id, channel, address FROM fare_watches WHERE id = ?",
                params![check.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            if let Some((on, price, body)) = check.offered {
                let offered_at: Option<String> = conn.query_row(
                    "SELECT CAST(offered_at AS VARCHAR) FROM fare_watches WHERE id = ?",
                    params![check.id],
                    |r| r.get(0),
                )?;
                if offered_at.is_none() {
                    conn.execute(
                        "UPDATE fare_watches
                         SET offered_at = CAST(? AS TIMESTAMP), offered_on = CAST(? AS DATE), offered_price = ?
                         WHERE id = ?",
                        params![stamp(check.now), date(on), price, check.id],
                    )?;
                    queue(&conn, account_id, &channel, &address, body, &format!("watch:{}:offer", check.id), check.now)?;
                }
            }
            if let Some((why, body)) = check.ended {
                queue(&conn, account_id, &channel, &address, body, &format!("watch:{}:{why}", check.id), check.now)?;
            }
            Ok(true)
        })();
        match written {
            Ok(written) => {
                conn.execute_batch("COMMIT")?;
                Ok(written)
            }
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    /// How many fare watches are live, everyone's together.
    pub fn count_live_fare_watches(&self) -> Result<i64> {
        let conn = self.conn();
        Ok(conn.query_row("SELECT count(*) FROM fare_watches WHERE ended_at IS NULL", [], |r| r.get(0))?)
    }

    /// Drops fare watches that ended before `ended_before`. Returns how
    /// many went. A live watch stays whatever its age: ending one is the
    /// daily check's to do, with the message that goes with it.
    pub fn prune_fare_watches(&self, ended_before: chrono::NaiveDateTime) -> Result<usize> {
        let conn = self.conn();
        Ok(conn.execute(
            "DELETE FROM fare_watches WHERE ended_at IS NOT NULL AND ended_at < CAST(? AS TIMESTAMP)",
            params![stamp(ended_before)],
        )?)
    }

    /// One fare watch, live or ended, for a test to look at what became
    /// of it.
    #[cfg(test)]
    pub(crate) fn fare_watch_for_tests(&self, id: i64) -> Result<Option<FareWatch>> {
        let conn = self.conn();
        Ok(conn
            .query_row(&format!("SELECT {COLUMNS} FROM fare_watches WHERE id = ?"), params![id], row)
            .optional()?)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{NewWatch, WatchStarted};
    use super::*;

    /// Midday, well before the May departures below, so no date here is
    /// passed by the calendar. The store never reads the clock itself;
    /// every time is handed in.
    fn clock() -> chrono::NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2027, 3, 1).unwrap().and_hms_opt(12, 0, 0).unwrap()
    }

    fn day(year: i32, month: u32, d: u32) -> chrono::NaiveDate {
        chrono::NaiveDate::from_ymd_opt(year, month, d).unwrap()
    }

    /// AMS–LIS, out 12 May 2027 and back the 16th, two adults, wanted at
    /// 120 EUR and read at 158, asked for in chat 4242.
    fn new(now: chrono::NaiveDateTime) -> NewFareWatch<'static> {
        NewFareWatch {
            account_id: 1,
            channel: "telegram",
            address: "4242",
            origin: "AMS",
            destination: "LIS",
            depart_from: day(2027, 5, 12),
            depart_to: day(2027, 5, 12),
            return_date: Some(day(2027, 5, 16)),
            stay_days: None,
            adults: 2,
            cabin_class: None,
            max_connections: None,
            currency: "EUR",
            target: Some(120.0),
            price: 158.0,
            lowest_on: None,
            range_provider: "ignav",
            market: Some("NL"),
            now,
            expires_at: now + chrono::Duration::days(60),
        }
    }

    fn started(s: &Store, new: &NewFareWatch<'_>) -> FareWatch {
        match s.start_fare_watch(new, 10, 5).unwrap() {
            FareWatchStarted::Started(watch) => watch,
            other => panic!("the watch did not start: {other:?}"),
        }
    }

    /// A check that read the watch's own prices and ends nothing.
    fn read(watch: &FareWatch, now: chrono::NaiveDateTime) -> FareCheck<'static> {
        FareCheck {
            id: watch.id,
            now,
            depart_from: watch.depart_from,
            last_price: watch.last_price,
            lowest_price: watch.lowest_price,
            lowest_on: watch.lowest_on,
            last_read_at: now,
            unreadable_streak: 0,
            unreached_since: None,
            confirmed_price: None,
            confirmed_by: None,
            ended: None,
            offered: None,
        }
    }

    /// The outbox as (account, channel, address, body, key, sent).
    fn queued(s: &Store) -> Vec<(i64, String, String, String, String, bool)> {
        let conn = s.conn();
        let mut stmt = conn
            .prepare("SELECT account_id, channel, address, body, turn_key, sent_at IS NOT NULL FROM outbox ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    #[test]
    fn a_watch_started_is_read_back_as_it_was_asked_for() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let w = started(&s, &new(now));
        assert!(w.is_exact(), "out and back on one date is exact dates");
        assert_eq!(w.first_price, 158.0);
        assert_eq!((w.origin.as_str(), w.destination.as_str()), ("AMS", "LIS"));
        assert_eq!((w.depart_from, w.depart_to), (day(2027, 5, 12), day(2027, 5, 12)));
        assert_eq!(w.return_date, Some(day(2027, 5, 16)));
        assert_eq!(w.stay_days, None);
        assert_eq!(w.adults, 2);
        assert_eq!(w.cabin_class, None);
        assert_eq!(w.max_connections, None);
        assert_eq!(w.currency.as_str(), "EUR");
        assert_eq!(w.target, Some(120.0));
        // Reading the fare to start from was the first check, so the next
        // is a day on.
        assert_eq!((w.last_price, w.lowest_price), (158.0, 158.0));
        assert_eq!(w.lowest_on, None);
        assert_eq!(w.range_provider.as_str(), "ignav");
        assert_eq!(w.confirmed_price, None);
        assert_eq!(w.confirmed_by, None);
        assert_eq!(w.offered, None);
        assert_eq!((w.last_checked_at, w.last_read_at, w.created_at), (now, now, now));
        assert_eq!(w.unreadable_streak, 0);
        assert_eq!(w.unreached_since, None);
        assert_eq!(w.expires_at, now + chrono::Duration::days(60));
        assert_eq!(w.ended, None);
        assert_eq!((w.channel.as_str(), w.address.as_str()), ("telegram", "4242"));

        assert_eq!(s.live_fare_watches(1).unwrap(), vec![w.clone()]);
        assert!(s.live_fare_watches(2).unwrap().is_empty(), "another account's list is its own");
    }

    #[test]
    fn the_same_route_dates_and_party_is_one_watch() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let first = started(&s, &new(now));
        match s.start_fare_watch(&new(now), 10, 5).unwrap() {
            FareWatchStarted::Already(there) => assert_eq!(there, first, "the watch there is, as it was"),
            other => panic!("a second watch on one journey: {other:?}"),
        }
        assert_eq!(s.live_fare_watches(1).unwrap().len(), 1);

        // Another party is another question at another price.
        let third_seat = NewFareWatch { adults: 3, ..new(now) };
        match s.start_fare_watch(&third_seat, 10, 5).unwrap() {
            FareWatchStarted::Started(_) => {}
            other => panic!("a party of three was refused: {other:?}"),
        }
        assert_eq!(s.live_fare_watches(1).unwrap().len(), 2);
    }

    #[test]
    fn a_one_way_and_a_return_on_the_same_day_are_two_watches() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        started(&s, &new(now));
        let one_way = NewFareWatch { return_date: None, ..new(now) };
        match s.start_fare_watch(&one_way, 10, 5).unwrap() {
            FareWatchStarted::Started(_) => {}
            other => panic!("a one way beside a return: {other:?}"),
        }
        assert_eq!(s.live_fare_watches(1).unwrap().len(), 2);
    }

    #[test]
    fn five_fares_are_as_many_as_an_account_holds_and_ten_watches_of_both_kinds() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        for destination in ["LIS", "BCN"] {
            let ask = NewFareWatch { destination, ..new(now) };
            assert!(matches!(s.start_fare_watch(&ask, 10, 2).unwrap(), FareWatchStarted::Started(_)));
        }
        let third = NewFareWatch { destination: "OPO", ..new(now) };
        assert!(
            matches!(s.start_fare_watch(&third, 10, 2).unwrap(), FareWatchStarted::FullOfFares),
            "a third fare at a fare cap of two"
        );
        assert_eq!(s.live_fare_watches(1).unwrap().len(), 2, "and nothing was written for it");

        // Nine shop watches leave room for one fare of ten watches together.
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        for n in 0..9 {
            let url = format!("https://shop.example/p/{n}");
            let ask = NewWatch {
                account_id: 1,
                channel: "telegram",
                address: "4242",
                url: &url,
                title: "Widget",
                currency: "EUR",
                target: 300.0,
                price: 329.0,
                now,
                expires_at: now + chrono::Duration::days(60),
            };
            assert!(matches!(s.start_watch(&ask, 10).unwrap(), WatchStarted::Started(_)));
        }
        let first = NewFareWatch { destination: "LIS", ..new(now) };
        assert!(matches!(s.start_fare_watch(&first, 10, 5).unwrap(), FareWatchStarted::Started(_)));
        let second = NewFareWatch { destination: "BCN", ..new(now) };
        assert!(
            matches!(s.start_fare_watch(&second, 10, 5).unwrap(), FareWatchStarted::Full),
            "nine prices and a fare are ten"
        );
    }

    #[test]
    fn a_check_writes_its_reading_and_shrinks_the_window() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let ask = NewFareWatch {
            depart_from: day(2027, 5, 1),
            depart_to: day(2027, 5, 31),
            return_date: None,
            stay_days: Some(4),
            ..new(now)
        };
        let w = started(&s, &ask);
        assert!(!w.is_exact(), "a span of departures is a window");

        let later = now + chrono::Duration::hours(21);
        let check = FareCheck {
            depart_from: day(2027, 5, 3),
            last_price: 141.0,
            lowest_price: 139.0,
            lowest_on: Some(day(2027, 5, 9)),
            ..read(&w, later)
        };
        assert!(s.record_fare_check(&check).unwrap());
        let after = s.fare_watch_for_tests(w.id).unwrap().expect("live, not gone");
        assert_eq!(after.depart_from, day(2027, 5, 3), "the days gone by fall off the front");
        assert_eq!(after.depart_to, day(2027, 5, 31), "the far end stands");
        assert_eq!((after.last_price, after.lowest_price), (141.0, 139.0));
        assert_eq!(after.lowest_on, Some(day(2027, 5, 9)));
        assert_eq!((after.last_checked_at, after.last_read_at), (later, later));
        assert_eq!(after.first_price, 158.0, "what the watch started from stays");
        assert_eq!(after.ended, None);
        assert!(queued(&s).is_empty(), "a watch that goes on says nothing");
    }

    #[test]
    fn an_ending_queues_one_message_and_a_second_write_finds_no_live_watch() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let w = started(&s, &new(now - chrono::Duration::hours(21)));
        let hit = FareCheck {
            last_price: 112.40,
            lowest_price: 112.40,
            confirmed_price: Some(112.40),
            confirmed_by: Some("duffel+ignav"),
            ended: Some(("hit", "AMS–LIS, 12–16 May is €112.40, bookable now")),
            ..read(&w, now)
        };
        assert!(s.record_fare_check(&hit).unwrap());

        assert!(s.live_fare_watches(1).unwrap().is_empty());
        let ended = s.fare_watch_for_tests(w.id).unwrap().expect("ended, not gone");
        assert_eq!(ended.ended, Some((now, "hit".to_string())));
        assert_eq!(ended.confirmed_price, Some(112.40));
        assert_eq!(ended.confirmed_by.as_deref(), Some("duffel+ignav"));
        // To the chat the watch was asked for in, under a key of its own.
        let key = format!("watch:{}:hit", w.id);
        assert_eq!(
            queued(&s),
            vec![(
                1,
                "telegram".to_string(),
                "4242".to_string(),
                "AMS–LIS, 12–16 May is €112.40, bookable now".to_string(),
                key,
                false
            )]
        );

        // An ended watch takes no further check, under this ending or another.
        assert!(!s.record_fare_check(&hit).unwrap());
        assert_eq!(queued(&s).len(), 1);
    }

    #[test]
    fn the_other_dates_message_is_queued_once_and_leaves_the_watch_live() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let w = started(&s, &new(now - chrono::Duration::hours(21)));
        let offer = FareCheck {
            offered: Some((day(2027, 5, 9), 112.40, "Leaving 9 May is €112.40")),
            ..read(&w, now)
        };
        assert!(s.record_fare_check(&offer).unwrap());

        let after = s.fare_watch_for_tests(w.id).unwrap().expect("live, not gone");
        assert_eq!(after.offered, Some((now, day(2027, 5, 9), 112.40)));
        assert_eq!(after.ended, None);
        assert_eq!(s.live_fare_watches(1).unwrap().len(), 1);
        assert_eq!(queued(&s).len(), 1);
        assert_eq!(queued(&s)[0].4, format!("watch:{}:offer", w.id));

        // A later check names another date: the first offer stands, and no
        // second message goes.
        let later = now + chrono::Duration::hours(21);
        let again = FareCheck {
            offered: Some((day(2027, 5, 8), 99.0, "Leaving 8 May is €99.00")),
            ..read(&w, later)
        };
        assert!(s.record_fare_check(&again).unwrap(), "the watch is live, so the check is written");
        let after = s.fare_watch_for_tests(w.id).unwrap().unwrap();
        assert_eq!(after.offered, Some((now, day(2027, 5, 9), 112.40)), "the first offer stands");
        assert_eq!(after.ended, None);
        assert_eq!(queued(&s).len(), 1);
    }

    #[test]
    fn a_stopped_watch_is_not_due_not_written_to_and_says_nothing() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let old = now - chrono::Duration::hours(21);
        let w = started(&s, &new(old));
        let going = started(&s, &NewFareWatch { destination: "BCN", ..new(old) });

        let stopped_at = now - chrono::Duration::minutes(1);
        assert_eq!(s.stop_fare_watch(2, w.id, stopped_at).unwrap(), None, "not theirs to stop");
        let stopped = s.stop_fare_watch(1, w.id, stopped_at).unwrap().expect("its owner stops it");
        assert_eq!(stopped.ended, Some((stopped_at, "stopped".to_string())));
        assert_eq!(s.stop_fare_watch(1, w.id, stopped_at).unwrap(), None, "a second stop finds nothing live");

        let due: Vec<i64> = s
            .due_fare_watches(now, now - chrono::Duration::hours(20))
            .unwrap()
            .iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(due, vec![going.id]);
        assert!(!s.mark_fare_watch_checking(w.id, now).unwrap(), "an ended watch is not stamped for a check");

        // The fare was read with the store's lock let go, and its owner
        // stopped the watch meanwhile. A hit reported after that would be
        // a message about a watch they had already ended.
        let hit = FareCheck {
            last_price: 99.0,
            lowest_price: 99.0,
            ended: Some(("hit", "too late")),
            ..read(&w, now)
        };
        assert!(!s.record_fare_check(&hit).unwrap());
        assert!(queued(&s).is_empty(), "whoever stopped it knows, and is sent nothing");
        let row = s.fare_watch_for_tests(w.id).unwrap().unwrap();
        assert_eq!(row.ended, Some((stopped_at, "stopped".to_string())));
        assert_eq!(row.last_price, 158.0, "nor is the fare of a stopped watch moved");
    }

    #[test]
    fn only_ended_watches_old_enough_are_pruned() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let ago = |days: i64| now - chrono::Duration::days(days);
        let ask = |destination: &'static str, at: chrono::NaiveDateTime| NewFareWatch { destination, ..new(at) };
        let long_over = started(&s, &ask("LIS", ago(120)));
        let lately_over = started(&s, &ask("BCN", ago(120)));
        // However old: ending a watch is the daily check's to do, not the sweep's.
        let live = started(&s, &ask("OPO", ago(200)));
        s.stop_fare_watch(1, long_over.id, ago(91)).unwrap();
        s.stop_fare_watch(1, lately_over.id, ago(89)).unwrap();
        assert_eq!(s.count_live_fare_watches().unwrap(), 1);

        assert_eq!(s.prune_fare_watches(ago(90)).unwrap(), 1);
        assert_eq!(s.fare_watch_for_tests(long_over.id).unwrap(), None);
        assert!(s.fare_watch_for_tests(lately_over.id).unwrap().is_some());
        assert_eq!(s.live_fare_watches(1).unwrap().iter().map(|w| w.id).collect::<Vec<_>>(), vec![live.id]);
        assert_eq!(s.prune_fare_watches(ago(90)).unwrap(), 0);
    }

    #[test]
    fn an_id_is_never_shared_with_a_price_watch() {
        let dir = tempfile::TempDir::new().unwrap();
        let s = Store::open(dir.path().join("t.duckdb")).unwrap();
        let now = clock();
        let shop_url = |n: i64| format!("https://shop.example/p/{n}");
        let shop = |store: &Store, n: i64| {
            let url = shop_url(n);
            let ask = NewWatch {
                account_id: 1,
                channel: "telegram",
                address: "4242",
                url: &url,
                title: "Widget",
                currency: "EUR",
                target: 300.0,
                price: 329.0,
                now,
                expires_at: now + chrono::Duration::days(60),
            };
            match store.start_watch(&ask, 10).unwrap() {
                WatchStarted::Started(watch) => watch.id,
                other => panic!("the shop watch did not start: {other:?}"),
            }
        };
        let a = shop(&s, 1);
        let b = started(&s, &new(now)).id;
        let c = shop(&s, 2);
        assert!(a < b && b < c, "three ids in order, none shared: {a}, {b}, {c}");
    }
}
