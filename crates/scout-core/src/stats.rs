use chrono::{Duration, NaiveDate};
use std::collections::BTreeMap;

const BAR_MAX_WIDTH: usize = 20;

/// How wide the display-name column is before it gets truncated. Telegram
/// renders this inside <pre>, so the whole line has to stay narrow enough
/// not to wrap on a phone.
const NAME_WIDTH: usize = 16;

/// Render the /stat report: per-user totals with daily averages plus a
/// per-day Unicode bar chart. `rows` are (user_id, "YYYY-MM-DD", count) —
/// from `Store::usage_stats_for` for an ordinary caller, or
/// `Store::usage_stats_all` when an admin asks. `caller` is the requesting
/// user id, marked `(you)` in the listing; `names` maps ids to Telegram
/// display names, and an id missing from it is shown on its own. The window
/// is the `days` days ending `today`.
pub fn format_stats(
    rows: &[(i64, String, i64)],
    days: u32,
    today: NaiveDate,
    caller: i64,
    names: &BTreeMap<i64, String>,
    flights: &BTreeMap<i64, i64>,
) -> String {
    let total: i64 = rows.iter().map(|(_, _, c)| c).sum();
    if total == 0 {
        return format!("No requests in the last {days} days.");
    }

    let mut per_user: BTreeMap<i64, i64> = BTreeMap::new();
    let mut per_day: BTreeMap<String, i64> = BTreeMap::new();
    for (user, day, count) in rows {
        *per_user.entry(*user).or_default() += count;
        *per_day.entry(day.clone()).or_default() += count;
    }

    let mut out = format!(
        "Requests, last {days} days — total {total}, avg {:.1}/day\n\n",
        total as f64 / days as f64
    );

    // Whether this render covers one person or the whole bot, which only
    // changes how the trailing chart is labelled.
    let just_me = per_user.keys().all(|u| *u == caller);
    let mut users: Vec<(i64, i64)> = per_user.into_iter().collect();
    users.sort_by_key(|(_, c)| std::cmp::Reverse(*c));
    for (user, count) in users {
        out.push_str(&format!(
            "{:<NAME_WIDTH$}  {user:>10}  {count:>4}  ({:.1}/day)\n",
            display_label(user, caller, names),
            count as f64 / days as f64,
        ));
    }

    out.push_str(&format!(
        "\nPer day ({}):\n",
        if just_me { "you" } else { "all users" }
    ));
    let max = per_day.values().copied().max().unwrap_or(1).max(1);
    for offset in (0..days as i64).rev() {
        let date = today - Duration::days(offset);
        let key = date.format("%Y-%m-%d").to_string();
        let count = per_day.get(&key).copied().unwrap_or(0);
        let width = ((count as f64 / max as f64) * BAR_MAX_WIDTH as f64).round() as usize;
        out.push_str(&format!(
            "{}  {}{}  {count}\n",
            date.format("%m-%d"),
            "▇".repeat(width.max(usize::from(count > 0))),
            " ".repeat(BAR_MAX_WIDTH.saturating_sub(width)),
        ));
    }
    out.push_str(&flight_section(flights, caller, names));
    out.trim_end().to_string()
}

/// Flight searches, listed apart from ordinary requests because Duffel
/// charges for each one. Omitted entirely when there are none — most people
/// never ask about a flight, and a permanent zero would be noise on a
/// phone. Users with none are left out for the same reason.
fn flight_section(
    flights: &BTreeMap<i64, i64>,
    caller: i64,
    names: &BTreeMap<i64, String>,
) -> String {
    billed_section("Flight searches", flights, caller, names)
}

/// What fare watches asked of the providers: a daily reading each, and a
/// search to confirm a cheap one. Apart from flight searches because
/// nobody typed these; they are what watching costs. Left out when there
/// are none, as that section is.
pub fn fare_watch_section(requests: &BTreeMap<i64, i64>, caller: i64, names: &BTreeMap<i64, String>) -> String {
    billed_section("Fare-watch requests", requests, caller, names)
}

/// What a search at Nuitee is taken to cost, in euros: its price beyond
/// 1,500 searches a booking, and Scout books nothing.
const NUITEE_SEARCH_EUR: f64 = 0.005;

/// The requests that reached Nuitee: searches, with what they are taken to
/// cost, and requests for an airline's link, whose price Nuitee does not
/// state. Left out when there are none. A sandbox key is said here, since
/// every flight it returned was invented.
pub fn nuitee_section(
    searches: &BTreeMap<i64, i64>,
    links: &BTreeMap<i64, i64>,
    sandbox: bool,
    caller: i64,
    names: &BTreeMap<i64, String>,
) -> String {
    let mut out = billed_section("Nuitee searches", searches, caller, names);
    let total: i64 = searches.values().filter(|c| **c > 0).sum();
    if total > 0 {
        out.push_str(&format!("at €{NUITEE_SEARCH_EUR:.3} each: €{:.2}\n", total as f64 * NUITEE_SEARCH_EUR));
    }
    out.push_str(&billed_section("Nuitee link requests", links, caller, names));
    if sandbox && !out.is_empty() {
        out.push_str("Nuitee is on a sandbox key: the flights it returned are invented.\n");
    }
    out
}

/// One count per user under a heading with their total.
fn billed_section(
    heading: &str,
    flights: &BTreeMap<i64, i64>,
    caller: i64,
    names: &BTreeMap<i64, String>,
) -> String {
    let mut users: Vec<(i64, i64)> = flights.iter().map(|(u, c)| (*u, *c)).filter(|(_, c)| *c > 0).collect();
    if users.is_empty() {
        return String::new();
    }
    users.sort_by_key(|(user, count)| (std::cmp::Reverse(*count), *user));

    let total: i64 = users.iter().map(|(_, c)| c).sum();
    let mut out = format!("\n\n{heading}: {total}\n");
    for (user, count) in users {
        out.push_str(&format!(
            "{:<NAME_WIDTH$}  {user:>10}  {count:>4}\n",
            display_label(user, caller, names),
        ));
    }
    out
}

/// `format_stats`, with the model's tokens appended: what `/stat` sends.
/// Separate from `format_stats` so the thirteen callers of that in the
/// tests above and below stay as they are.
pub fn format_stats_with_tokens(
    rows: &[(i64, String, i64)],
    days: u32,
    today: NaiveDate,
    caller: i64,
    names: &BTreeMap<i64, String>,
    flights: &BTreeMap<i64, i64>,
    tokens: &BTreeMap<i64, crate::store::Tokens>,
) -> String {
    let mut out = format_stats(rows, days, today, caller, names, flights);
    out.push_str(&token_section(tokens, caller, names));
    out
}

/// Model tokens, listed apart because the model bills for them and until
/// now nobody knew what a run cost. Runs only: a thread's title, the
/// continuation check, a mailed booking's reading and a photo's are model
/// calls too, small and uncounted. Omitted when no run in the window
/// reported any — a window of runs from before the counting, or none.
/// The header's cached figure is the part of input the provider served
/// from its own cache: on a provider that does, the thing to watch.
fn token_section(tokens: &BTreeMap<i64, crate::store::Tokens>, caller: i64, names: &BTreeMap<i64, String>) -> String {
    let mut users: Vec<(i64, crate::store::Tokens)> =
        tokens.iter().map(|(u, t)| (*u, *t)).filter(|(_, t)| t.input + t.output > 0).collect();
    if users.is_empty() {
        return String::new();
    }
    users.sort_by_key(|(user, t)| (std::cmp::Reverse(t.input + t.output), *user));
    let (input, cached, output) = users.iter().fold((0, 0, 0), |(i, c, o), (_, t)| (i + t.input, c + t.cached, o + t.output));
    let mut out = format!("\n\nModel tokens, runs only: {} in ({} cached), {} out\n", compact(input), compact(cached), compact(output));
    for (user, t) in users {
        out.push_str(&format!(
            "{:<NAME_WIDTH$}  {user:>10}  {:>7} in  {:>7} out\n",
            display_label(user, caller, names),
            compact(t.input),
            compact(t.output),
        ));
    }
    out
}

/// `12k`, `1.2M`: a token count a phone can read in a column. The bands
/// start where rounding lands, so 9,950 is `10k` and not `10.0k`.
fn compact(n: i64) -> String {
    match n {
        n if n >= 999_950 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 9_950 => format!("{}k", (n + 500) / 1000),
        n if n >= 1_000 => format!("{:.1}k", n as f64 / 1e3),
        n => n.to_string(),
    }
}

/// `Alice (you)`, `Alice`, or `—` when nobody has recorded a name for that
/// id yet. Truncation counts characters, not bytes: plenty of these names
/// are Cyrillic.
fn display_label(user: i64, caller: i64, names: &BTreeMap<i64, String>) -> String {
    let suffix = if user == caller { " (you)" } else { "" };
    let budget = NAME_WIDTH.saturating_sub(suffix.chars().count());
    let name = names.get(&user).map(String::as_str).unwrap_or("—");
    let mut label: String = name.chars().take(budget).collect();
    if name.chars().count() > budget && !label.is_empty() {
        label.pop();
        label.push('…');
    }
    format!("{label}{suffix}")
}

/// Parse the /stat argument: empty → 7 days, otherwise 1..=90.
pub fn parse_days(arg: &str) -> Result<u32, String> {
    let arg = arg.trim();
    if arg.is_empty() {
        return Ok(7);
    }
    match arg.parse::<u32>() {
        Ok(d @ 1..=90) => Ok(d),
        Ok(_) => Err("days must be between 1 and 90".to_string()),
        Err(_) => Err(format!("not a number of days: {arg:?}")),
    }
}

#[cfg(test)]
mod token_tests {
    use super::*;
    use crate::store::Tokens;

    #[test]
    fn model_tokens_get_their_own_section_and_none_means_no_section() {
        let names: BTreeMap<i64, String> = [(1, "Alice".to_string()), (2, "Bob".to_string())].into_iter().collect();
        let tokens: BTreeMap<i64, Tokens> = [
            (1, Tokens { input: 12_345, cached: 4_000, output: 1_500 }),
            (2, Tokens { input: 1_200_000, cached: 0, output: 98 }),
            (3, Tokens::default()),
        ]
        .into_iter()
        .collect();
        let out = token_section(&tokens, 1, &names);
        assert!(out.starts_with("\n\nModel tokens, runs only: 1.2M in (4.0k cached), 1.6k out\n"), "{out}");
        let lines: Vec<&str> = out.trim().lines().skip(1).collect();
        assert_eq!(lines.len(), 2, "an account with nothing counted is left out: {out}");
        assert!(lines[0].starts_with("Bob") && lines[0].contains("1.2M in") && lines[0].contains("98 out"), "the biggest first: {}", lines[0]);
        assert!(lines[1].starts_with("Alice (you)") && lines[1].contains("12k in") && lines[1].contains("1.5k out"), "{}", lines[1]);
        assert_eq!(token_section(&BTreeMap::new(), 1, &names), "");
        assert_eq!([compact(9_950), compact(999_950), compact(1_249), compact(999)], ["10k", "1.0M", "1.2k", "999"]);
    }
}

#[cfg(test)]
mod flight_tests {
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn names(pairs: &[(i64, &str)]) -> BTreeMap<i64, String> {
        pairs.iter().map(|(id, n)| (*id, n.to_string())).collect()
    }

    fn counts(pairs: &[(i64, i64)]) -> BTreeMap<i64, i64> {
        pairs.iter().copied().collect()
    }

    #[test]
    fn flight_searches_get_their_own_section_because_duffel_bills_for_them() {
        let rows = vec![
            (1, "2026-07-27".to_string(), 40),
            (2, "2026-07-27".to_string(), 10),
        ];
        let out = format_stats(
            &rows,
            7,
            date("2026-07-27"),
            1,
            &names(&[(1, "Alice"), (2, "Bob")]),
            &counts(&[(1, 9), (2, 3)]),
        );

        assert!(out.contains("Flight searches"), "got:\n{out}");
        // The total is what maps to the bill.
        assert!(out.contains("12"), "expected a total of 12, got:\n{out}");
        // Per user, most first, labelled like the request table.
        let alice = out.find("Alice (you)").expect("caller labelled");
        let bob = out.find("Bob").expect("other user listed");
        assert!(alice < bob, "busiest user should come first, got:\n{out}");
    }

    #[test]
    fn nuitee_requests_are_counted_priced_and_a_sandbox_is_said() {
        let names = BTreeMap::new();
        let none = BTreeMap::new();
        assert_eq!(nuitee_section(&none, &none, true, 7, &names), "", "nothing asked, nothing said");
        let said = nuitee_section(&BTreeMap::from([(7, 40)]), &BTreeMap::from([(7, 3)]), false, 7, &names);
        assert!(said.contains("Nuitee searches: 40"), "{said}");
        assert!(said.contains("at €0.005 each: €0.20"), "{said}");
        assert!(said.contains("Nuitee link requests: 3"), "{said}");
        assert!(!said.contains("sandbox"), "{said}");
        let said = nuitee_section(&BTreeMap::from([(7, 1)]), &none, true, 7, &names);
        assert!(said.contains("the flights it returned are invented"), "{said}");
    }

    #[test]
    fn fare_watch_requests_are_listed_apart_and_left_out_when_there_are_none() {
        let names = BTreeMap::from([(7, "Ada".to_string())]);
        assert_eq!(fare_watch_section(&BTreeMap::new(), 7, &names), "");
        let said = fare_watch_section(&BTreeMap::from([(7, 12), (9, 0)]), 7, &names);
        assert!(said.starts_with("\n\nFare-watch requests: 12\n"), "got: {said}");
        assert_eq!(said.lines().count(), 4, "the heading and one user, none for the zero: {said}");
    }

    #[test]
    fn no_flight_searches_means_no_section_at_all() {
        // Most people never ask about a flight; an always-present "0" line
        // would be noise in a report read on a phone.
        let rows = vec![(1, "2026-07-27".to_string(), 40)];
        let out = format_stats(&rows, 7, date("2026-07-27"), 1, &no_names(), &counts(&[]));
        assert!(!out.contains("Flight"), "got:\n{out}");
    }

    #[test]
    fn a_user_with_no_flight_searches_is_left_out_of_that_section() {
        let rows = vec![
            (1, "2026-07-27".to_string(), 40),
            (2, "2026-07-27".to_string(), 10),
        ];
        let out = format_stats(
            &rows,
            7,
            date("2026-07-27"),
            1,
            &names(&[(1, "Alice"), (2, "Bob")]),
            &counts(&[(1, 9)]),
        );
        let section = out.split("Flight searches").nth(1).expect("section present");
        assert!(section.contains("Alice"), "got:\n{out}");
        assert!(!section.contains("Bob"), "a zero user should not be listed, got:\n{out}");
    }

    fn no_names() -> BTreeMap<i64, String> {
        BTreeMap::new()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_age_that_has_never_happened_does_not_read_as_a_long_time() {
        use std::time::Duration;
        assert_eq!(describe_age(None), "never");
        assert_eq!(describe_age(Some(Duration::from_secs(120))), "2m ago");
        assert_eq!(describe_age(Some(Duration::from_secs(7200))), "2h ago");
        assert_eq!(describe_age(Some(Duration::from_secs(3 * 86400))), "3d ago");
    }
    use super::*;

    fn date(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn no_names() -> BTreeMap<i64, String> {
        BTreeMap::new()
    }

    fn named(pairs: &[(i64, &str)]) -> BTreeMap<i64, String> {
        pairs.iter().map(|(id, n)| (*id, n.to_string())).collect()
    }

    #[test]
    fn empty_window_reports_no_requests() {
        assert_eq!(
            format_stats(&[], 7, date("2026-07-27"), 1, &no_names(), &BTreeMap::new()),
            "No requests in the last 7 days."
        );
    }

    #[test]
    fn totals_averages_and_ordering() {
        let rows = vec![
            (111, "2026-07-26".to_string(), 2),
            (222, "2026-07-26".to_string(), 5),
            (111, "2026-07-27".to_string(), 1),
        ];
        let out = format_stats(&rows, 2, date("2026-07-27"), 111, &no_names(), &BTreeMap::new());
        assert!(out.starts_with("Requests, last 2 days — total 8, avg 4.0/day"), "got: {out}");
        // busiest user first
        let pos_222 = out.find("222").unwrap();
        let pos_111 = out.find("111").unwrap();
        assert!(pos_222 < pos_111);
        assert!(out.contains("(1.5/day)")); // user 111: 3 requests / 2 days
        // more than the caller in view, so the chart covers everyone
        assert!(out.contains("Per day (all users):"), "got: {out}");
    }

    #[test]
    fn each_row_carries_the_name_and_the_id() {
        let rows = vec![
            (111, "2026-07-27".to_string(), 3),
            (222, "2026-07-27".to_string(), 9),
        ];
        let out = format_stats(
            &rows,
            1,
            date("2026-07-27"),
            111,
            &named(&[(111, "Alice"), (222, "Bob")]), &BTreeMap::new());
        let alice = out.lines().find(|l| l.contains("111")).unwrap();
        // name, then the raw id, then the count — the id is the identity,
        // the name is only a label.
        assert!(alice.starts_with("Alice (you)"), "got: {alice}");
        assert!(alice.contains("111"), "got: {alice}");
        let bob = out.lines().find(|l| l.contains("222")).unwrap();
        assert!(bob.starts_with("Bob "), "got: {bob}");
        assert!(!bob.contains("(you)"), "only the caller is marked: {bob}");
    }

    #[test]
    fn caller_alone_is_marked_you_and_keeps_their_id() {
        // The ordinary (non-admin) render: one user, their own row.
        let rows = vec![(42, "2026-07-27".to_string(), 7)];
        let out = format_stats(&rows, 1, date("2026-07-27"), 42, &named(&[(42, "Alice")]), &BTreeMap::new());
        assert!(out.contains("Alice (you)"), "got: {out}");
        assert!(out.contains("42"), "the id is shown alongside the name: {out}");
        assert!(out.contains("Per day (you):"), "got: {out}");
    }

    #[test]
    fn an_unknown_id_still_renders() {
        // Someone who was allowlisted but has not messaged since the names
        // table existed has no display name.
        let rows = vec![(999, "2026-07-27".to_string(), 2)];
        let out = format_stats(&rows, 1, date("2026-07-27"), 1, &no_names(), &BTreeMap::new());
        let line = out.lines().find(|l| l.contains("999")).unwrap();
        assert!(line.starts_with("—"), "got: {line}");
    }

    #[test]
    fn long_and_non_ascii_names_are_truncated_by_character() {
        let long = "Александра-Валентиновна";
        let out = format_stats(
            &[(7, "2026-07-27".to_string(), 1)],
            1,
            date("2026-07-27"),
            7,
            &named(&[(7, long)]), &BTreeMap::new());
        let line = out.lines().find(|l| l.contains("(you)")).unwrap();
        assert!(line.contains('…'), "long names get an ellipsis: {line}");
        // Truncation must not slice a multi-byte char in half; if it did,
        // building the String above would already have panicked. Check the
        // column still lines up with a short name.
        let short = format_stats(
            &[(7, "2026-07-27".to_string(), 1)],
            1,
            date("2026-07-27"),
            7,
            &named(&[(7, "Al")]), &BTreeMap::new());
        let short_line = short.lines().find(|l| l.contains("(you)")).unwrap();
        assert_eq!(
            line.chars().count(),
            short_line.chars().count(),
            "columns must align regardless of name length"
        );
    }

    #[test]
    fn day_chart_zero_fills_and_scales() {
        let rows = vec![(1, "2026-07-27".to_string(), 10)];
        let out = format_stats(&rows, 3, date("2026-07-27"), 1, &no_names(), &BTreeMap::new());
        // three day lines, oldest first, zero days present with 0
        assert!(out.contains("07-25"), "got: {out}");
        assert!(out.contains("07-26"));
        let full_bar = "▇".repeat(20);
        assert!(out.contains(&format!("07-27  {full_bar}  10")));
    }

    #[test]
    fn tiny_counts_still_show_a_bar() {
        let rows = vec![
            (1, "2026-07-26".to_string(), 100),
            (1, "2026-07-27".to_string(), 1),
        ];
        let out = format_stats(&rows, 2, date("2026-07-27"), 1, &no_names(), &BTreeMap::new());
        // 1/100 rounds to zero width but must still render one block
        let line = out.lines().find(|l| l.starts_with("07-27")).unwrap();
        assert!(line.contains('▇'), "got: {line}");
    }

    #[test]
    fn parse_days_defaults_and_bounds() {
        assert_eq!(parse_days(""), Ok(7));
        assert_eq!(parse_days(" 30 "), Ok(30));
        assert!(parse_days("0").is_err());
        assert!(parse_days("365").is_err());
        assert!(parse_days("tomorrow").is_err());
    }
}


/// The `/stat` answer as text.
///
/// Resolves the caller's Telegram id to an account before querying anything.
/// Everything the store counts is keyed by account, and passing a Telegram id
/// where an account id belongs matches nothing at all — which is exactly what
/// happened between the accounts migration and this function existing.
///
/// `everyone` is refused for a non-admin here rather than in the adapter,
/// because the web app must not be able to ask for it either. Both reads take
/// the same branch, so a non-admin cannot see another person's flight
/// spending either.
/// "never" is not "a long time ago". A backup that has never been taken and
/// one that is a month stale call for different reactions, and a duration
/// cannot express the first.
fn describe_age(age: Option<std::time::Duration>) -> String {
    match age {
        None => "never".to_string(),
        Some(d) if d.as_secs() < 3600 => format!("{}m ago", d.as_secs() / 60),
        Some(d) if d.as_secs() < 86400 => format!("{}h ago", d.as_secs() / 3600),
        Some(d) => format!("{}d ago", d.as_secs() / 86400),
    }
}

/// Appended to `/stat` for admins, because a backup that quietly stopped is
/// only dangerous while nobody notices — and this is where somebody already
/// looks. The off-site age comes from a marker on disk, so asking for it
/// cannot hang on a network call.
fn backup_line(core: &crate::core::Core) -> String {
    let f = crate::backup::freshness(&crate::backup::dir_for(std::path::Path::new(
        &core.cfg.db_path,
    )));
    format!(
        "\nbackups: local {}, off-site {}",
        describe_age(f.newest_local),
        describe_age(f.newest_uploaded),
    )
}

pub async fn report(core: &crate::core::Core, telegram_id: i64, arg: &str) -> String {
    let days = match parse_days(arg) {
        Ok(days) => days,
        Err(e) => return format!("{e} — usage: /stat [1-90]"),
    };
    let store = core.store();
    let account_id = match crate::core::blocking(move || store.account_for_telegram(telegram_id)).await {
        Ok(id) => id,
        Err(e) => {
            tracing::error!(error = %e, telegram_id, "could not resolve an account for /stat");
            return "Sorry, couldn't compute stats.".to_string();
        }
    };

    let admin = core.is_admin(crate::ids::TelegramId(telegram_id));
    let today = chrono::Local::now().date_naive();
    let cutoff = format!(
        "{} 00:00:00",
        today - chrono::Duration::days(i64::from(days) - 1)
    );

    let store = core.store();
    let data = crate::core::blocking(move || {
        // The caller's own unless they are an admin, as every figure here.
        let watched = if admin { store.fare_watch_requests_all(&cutoff)? } else { store.fare_watch_requests_for(&cutoff, account_id)? };
        let whose = if admin { None } else { Some(account_id) };
        let nuitee = (
            store.requests_of_kind(&cutoff, crate::store::Store::NUITEE_SEARCH, whose)?,
            store.requests_of_kind(&cutoff, crate::store::Store::NUITEE_LINKS, whose)?,
        );
        let (rows, flights, tokens) = if admin {
            (store.usage_stats_all(&cutoff)?, store.flight_searches_all(&cutoff)?, store.model_tokens_all(&cutoff)?)
        } else {
            (
                store.usage_stats_for(&cutoff, account_id)?,
                store.flight_searches_for(&cutoff, account_id)?,
                store.model_tokens_for(&cutoff, account_id)?,
            )
        };
        Ok((rows, store.display_names()?, flights, tokens, watched, nuitee))
    })
    .await;

    match data {
        Ok((rows, names, flights, tokens, watched, nuitee)) => {
            let mut out = format_stats_with_tokens(&rows, days, today, account_id, &names, &flights, &tokens);
            out.push_str(&fare_watch_section(&watched, account_id, &names));
            out.push_str(&nuitee_section(&nuitee.0, &nuitee.1, core.nuitee_is_sandbox(), account_id, &names));
            if admin {
                out.push_str(&backup_line(core));
            }
            out
        }
        Err(e) => {
            tracing::error!(error = %e, "usage stats query failed");
            "Sorry, couldn't compute stats.".to_string()
        }
    }
}
