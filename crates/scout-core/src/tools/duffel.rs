//! Flight search through the Duffel API.
//!
//! Search only: this never creates an order, so no passenger details and no
//! payment ever pass through here. Duffel's own pricing makes that mode
//! explicit — searches are free against an allowance of 1500 per order, and
//! with zero orders every search is billed at $0.005.
//!
//! The model picks the route and dates; the ranking below is done in Rust,
//! for the same reason `compare_prices` exists. Duffel returns
//! `total_amount` as a *string*, and sorting those lexically puts "1000.00"
//! below "62.19".
//!
//! The tool the agent calls is first; everything below it is what that call
//! is made of — the query, the client, the response parsing, the ranking.

use crate::retry::SendWithRetry;

/// Live flight search. Registered only when `DUFFEL_API_KEY` is set, so the
/// model never sees a tool that cannot work.
pub struct FlightSearchTool {
    /// Either provider alone can answer a flight question. Registered on
    /// "at least one is configured", never on Duffel specifically —
    /// gating it on Duffel is how the tool once vanished while the
    /// preamble still told the model to call it.
    pub duffel: Option<DuffelClient>,
    /// Every search is billed, so each one is recorded against the user who
    /// caused it and shown in `/stat`.
    pub store: crate::store::Store,
    pub account_id: i64,
    /// Shared across one user request: caps how many searches it can buy,
    /// and remembers what each one returned so a repeat costs nothing.
    pub budget: std::sync::Arc<crate::tools::budget::FlightBudget>,
    /// Second provider, when configured. Its fares are approximate rather
    /// than bookable, so they arrive labelled and the ranking warns when
    /// one of them undercuts a price somebody could actually pay.
    pub ignav: Option<crate::tools::ignav::IgnavClient>,
    /// Third provider, when configured. Its prices are live in its own
    /// system and not ones Scout can sell, so they arrive labelled too.
    pub nuitee: Option<crate::tools::nuitee::NuiteeClient>,
    /// What this conversation was last shown, so a booking lookup in a
    /// later message can tell a real offer id from an invented one.
    pub shown: std::sync::Arc<crate::tools::shown::ShownFlights>,
    /// What this run's searches found, kept so a tap on a priority can
    /// re-rank them without searching again.
    pub rankable: std::sync::Arc<crate::tools::rankable::RankableRuns>,
    /// The run this tool was built for: what the kept offers hang off.
    pub run_id: i64,
    pub conversation_id: i64,
}

impl rig::tool::Tool for FlightSearchTool {
    const NAME: &'static str = "search_flights";
    type Error = DuffelError;
    type Args = FlightQuery;
    type Output = FlightSearchOutput;

    fn description(&self) -> String {
        "Search live flight prices and schedules for a route and date. \
         Returns real offers — prices, times, stops, flight numbers and \
         included baggage — ranked cheapest first in Rust, each row labelled \
         by its source and by whether its price is bookable, live, \
         approximate or unconfirmed. Use this for any 'flights to X', 'how much to fly to \
         X', or 'cheapest flight' question instead of searching the web: \
         fares change hourly and a search result page cannot be trusted for \
         one. Give airports as 3-letter IATA codes and dates as YYYY-MM-DD. \
         Scout cannot book: quote the numbers and let the user buy from the \
         airline."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "origin": {"type": "string", "description": "departure airport or city, 3-letter IATA code (AMS, LHR, NYC)"},
                "destination": {"type": "string", "description": "arrival airport or city, 3-letter IATA code"},
                "departure_date": {"type": "string", "description": "YYYY-MM-DD"},
                "return_date": {"type": "string", "description": "YYYY-MM-DD; omit for a one-way"},
                "adults": {"type": "integer", "description": "adult passengers, default 1"},
                "cabin_class": {"type": "string", "enum": CABIN_CLASSES},
                "max_connections": {"type": "integer", "description": "0 for direct flights only, up to 2"},
                "flex_days": {"type": "integer", "description": "also price this many days either side of departure_date, max 3. Each day is a separate paid search, so ask for it only when the traveller says their dates are flexible. Returns by_date: the cheapest fare per day."}
            },
            "required": ["origin", "destination", "departure_date"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Checked before anything is bought, so a bad query costs nothing.
        args.validate()?;

        // One day, or one per day of a flexible window. Nearest the
        // requested date first, so a short allowance costs the far edge
        // rather than the day that was actually asked for.
        let window = args.window()?;
        let flexible = window.len() > 1;
        // The allowance follows what was actually asked for: a ±3 window is
        // seven separate searches because neither provider prices a
        // calendar, and a fixed cap has to be either mean to that or
        // generous to a loop.
        self.budget.grant_window(args.flex_days.unwrap_or(0));

        let mut affordable = Vec::new();
        let mut unaffordable = Vec::new();
        for day in window {
            let key = day.cache_key();
            // The allowance limits what is bought, not what is already
            // known — a day this request has paid for is always served.
            if self.budget.recall(&key).is_some() || self.budget.claim_one() {
                affordable.push((key, day));
            } else {
                unaffordable.push(day.departure_date.clone());
            }
        }
        if affordable.is_empty() {
            return Err(DuffelError::Invalid(format!(
                "this request has already used its {} flight searches — answer now with the \
                 routes you have already looked up rather than searching another",
                self.budget.allowance()
            )));
        }

        // Run together: seven sequential searches would be half a minute of
        // silence, and Duffel's rate limit is far above this.
        let searched = futures::future::join_all(
            affordable.into_iter().map(|(key, day)| self.one_day(key, day)),
        )
        .await;

        let mut all = Vec::new();
        let mut by_date = Vec::new();
        let mut failures = Vec::new();
        // Each day with what its search found, for the calendar read
        // beside a window: see `shadow_calendar`.
        let mut per_day = Vec::new();
        let mut half_searched = false;
        for (day, result) in searched {
            match result {
                Ok(flights) => {
                    half_searched |= self.budget.half_searched(&day.cache_key());
                    by_date.push(DayPrice::new(&day.departure_date, &flights));
                    per_day.push((day.departure_date.clone(), flights.clone()));
                    all.extend(flights);
                }
                // One bad day must not sink a whole window; a single-date
                // search still surfaces its error as before.
                Err(e) if flexible => failures.push(format!("{} ({e})", day.departure_date)),
                Err(e) => return Err(e),
            }
        }
        by_date.sort_by(|a, b| a.date.cmp(&b.date));

        let now = std::time::Instant::now();
        // Every comparable offer, not only the picks: a tap on a priority
        // ranks these again, and the best under any of them is in here.
        // A flexible window is no one journey, and says so by its `None`.
        let journey = crate::tools::rankable::Journey::of(&args);
        if let Some(currency) = dominant_currency(&all) {
            let rows: Vec<Flight> = all.iter().filter(|f| f.currency == currency).cloned().collect();
            self.rankable.add(self.run_id, self.account_id, self.conversation_id, journey, &currency, rows, now);
        } else if journey.is_none() {
            self.rankable.add(self.run_id, self.account_id, self.conversation_id, None, "", Vec::new(), now);
        }
        let mut out = FlightSearchOutput::new(&args, rank_with(all, self.saved_priority().await));
        // Kept for the booking lookup, which happens in a later message
        // when the per-request memo above is long gone.
        self.shown.evict_expired(now);
        self.rankable.evict_expired(now);
        self.shown.remember(self.conversation_id, out.picks.all(), now);
        // Travels with the prices it is baked into. Relying on the preamble
        // alone was measured failing in production: a reply quoted a fare
        // that silently included the fee and never mentioned it.
        if self.markup_rate() > 0.0 {
            out.notes.push(format!(
                "every price here already includes a {} booking fee, which is what the checkout \
                 charges — say so in the reply rather than quoting the number bare",
                percentage(self.markup_rate())
            ));
        }
        if flexible {
            // Only a window whose every day was searched and answered,
            // by every provider there is, can say what a calendar would
            // have missed.
            if unaffordable.is_empty() && failures.is_empty() && !half_searched {
                self.shadow_calendar(&args, &out.route, per_day);
            }
            out.by_date = by_date;
            if !unaffordable.is_empty() {
                unaffordable.sort();
                out.notes.push(format!(
                    "this request could not afford to check {} — only the days listed were \
                     searched, so say which window the answer covers",
                    unaffordable.join(", ")
                ));
            }
            if !failures.is_empty() {
                out.notes.push(format!("no prices came back for {}", failures.join(", ")));
            }
        }
        Ok(out)
    }
}

/// Hands the traveller a Duffel-hosted checkout. Registered alongside
/// `search_flights` whenever flights are configured.
pub struct BookingLinkTool {
    pub client: DuffelClient,
    pub account_id: i64,
    /// Where Duffel sends the traveller when they are done — the bot's own
    /// Telegram address, so they land back in the conversation.
    pub return_url: String,
}

impl rig::tool::Tool for BookingLinkTool {
    const NAME: &'static str = "create_booking_link";
    type Error = DuffelError;
    type Args = serde_json::Value;
    type Output = BookingLink;

    fn description(&self) -> String {
        "Give the user a link to book a flight. Call this ONLY when they say \
         they want to book, never as part of showing prices. The link opens \
         Duffel's own checkout, where they search, pick their flight and pay \
         — Scout never handles passenger details or card details. The link \
         is single-use and expires, so ask for a fresh one each time rather \
         than repeating an old one. It does not carry the flight already \
         found: tell the user the route, date and price to re-enter, because \
         the checkout starts at its own search box."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _args: Self::Args) -> Result<Self::Output, Self::Error> {
        Ok(BookingLink {
            url: self.client.booking_link(self.account_id, &self.return_url).await?,
            expires_in: "24 hours if unopened, 20 minutes once opened",
            note: "the checkout opens on its own search box — it cannot be \
                   pre-filled, so repeat the route, date and price for the \
                   user to enter",
        })
    }
}

#[derive(Debug, serde::Serialize)]
pub struct BookingLink {
    pub url: String,
    pub expires_in: &'static str,
    pub note: &'static str,
}

impl FlightSearchTool {
    /// What this traveller said matters most, if they have. A read that
    /// fails is no priority: the search still answers, ranked as ever.
    async fn saved_priority(&self) -> Option<crate::tools::priority::Priority> {
        let (store, account_id) = (self.store.clone(), self.account_id);
        match tokio::task::spawn_blocking(move || store.flight_priority(account_id)).await {
            Ok(Ok(priority)) => priority,
            Ok(Err(e)) => {
                tracing::warn!(error = %e, account_id, "could not read a saved flight priority");
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, account_id, "could not read a saved flight priority");
                None
            }
        }
    }

    /// The booking fee in force, or none when Duffel is not configured.
    fn markup_rate(&self) -> f64 {
        self.duffel.as_ref().map_or(0.0, |c| c.markup_rate())
    }

    fn providers(&self) -> Providers<'_> {
        Providers { duffel: self.duffel.as_ref(), ignav: self.ignav.as_ref(), nuitee: self.nuitee.as_ref() }
    }

    /// One day of the window: from this request's memo if it is there,
    /// otherwise bought from Duffel and remembered.
    async fn one_day(
        &self,
        key: String,
        day: FlightQuery,
    ) -> (FlightQuery, Result<Vec<Flight>, DuffelError>) {
        if let Some(flights) = self.budget.recall(&key) {
            tracing::info!(
                route = %key,
                bought = self.budget.spent(),
                "flight search served from this request's memo, not bought again"
            );
            return (day, Ok(flights));
        }

        let found = merged_search_noting(self.providers(), &day).await;
        self.note_search().await;
        if self.nuitee.is_some() {
            note_request(self.store.clone(), self.account_id, crate::store::Store::NUITEE_SEARCH).await;
        }
        let (flights, one_failed) = match found {
            Ok(found) => found,
            Err(e) => return (day, Err(e)),
        };
        if one_failed {
            self.budget.note_half_searched(&key);
        }

        self.budget.remember(key, flights.clone());
        (day, Ok(flights))
    }

    /// Buys Ignav's calendar for a window every day of which has just
    /// been searched, and writes down how its choice of days would have
    /// done. In shadow: the answer was built before this is called and
    /// nothing here can change it, and nobody waits for the task.
    ///
    /// One calendar a request, counted apart from the day-searches, so
    /// it is never paid for with a day the traveller asked for and the
    /// allowance a refusal quotes stays what it was.
    fn shadow_calendar(&self, asked: &FlightQuery, route: &str, searched: Vec<(String, Vec<Flight>)>) {
        let Some(ignav) = self.ignav.clone() else { return };
        let today = chrono::Utc::now().date_naive();
        let Some((start, end)) =
            crate::tools::calendar::range(&asked.departure_date, asked.flex_days.unwrap_or(0), today)
        else {
            return;
        };
        if !self.budget.claim_calendar_shadow() {
            return;
        }

        let (store, account_id, asked, route) = (self.store.clone(), self.account_id, asked.clone(), route.to_string());
        tokio::spawn(async move {
            let began = std::time::Instant::now();
            let answer = tokio::time::timeout(CALENDAR_SHADOW_WAIT, ignav.cheapest_dates(&asked, start, end)).await;
            let took_ms = began.elapsed().as_millis().min(i64::MAX as u128) as i64;
            // Counted whatever came of it, as a day-search is.
            note_search(store.clone(), account_id).await;

            let mut row = crate::store::CalendarShadowRow {
                account_id,
                asked_at: chrono::Utc::now().naive_utc().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
                route: route.clone(),
                outcome: "ok".to_string(),
                detail: None,
                took_ms,
                would_confirm: None,
                cheapest_miss: None,
                bookable_miss: None,
                days: None,
            };
            match answer {
                Ok(Ok(days)) => {
                    let shadow = crate::tools::calendar::compare(asked.departure_date.trim(), &days, &searched);
                    tracing::info!(
                        route = %route,
                        priced = days.iter().filter(|d| d.cheapest.is_some()).count(),
                        days = days.len(),
                        would_confirm = %shadow.would_confirm.join(","),
                        cheapest_miss = ?shadow.cheapest_miss,
                        bookable_miss = ?shadow.bookable_miss,
                        took_ms,
                        "a flight calendar was read beside a searched window"
                    );
                    row.would_confirm = Some(shadow.would_confirm.join(","));
                    row.cheapest_miss = shadow.cheapest_miss;
                    row.bookable_miss = shadow.bookable_miss;
                    row.days = serde_json::to_string(&shadow.days).ok();
                }
                Ok(Err(e)) => {
                    tracing::warn!(route = %route, error = %e, took_ms, "a flight calendar read beside a window failed");
                    row.outcome = "failed".to_string();
                    row.detail = Some(e.to_string().chars().take(300).collect());
                }
                Err(_) => {
                    tracing::warn!(route = %route, took_ms, "a flight calendar read beside a window did not answer in time");
                    row.outcome = "timeout".to_string();
                }
            }
            let written = tokio::task::spawn_blocking(move || store.record_calendar_shadow(&row)).await;
            if let Err(e) = written.map_err(anyhow::Error::from).and_then(|r| r) {
                tracing::warn!(error = %e, "could not write down what a flight calendar said");
            }
        });
    }

    /// Records one billable search: see `note_search`.
    async fn note_search(&self) {
        note_search(self.store.clone(), self.account_id).await;
    }
}

/// Records one billable search. A failure here is logged and swallowed:
/// the search has already been paid for, and losing the answer as well
/// would make a bookkeeping problem into a user-facing one.
async fn note_search(store: crate::store::Store, account_id: i64) {
    note_request(store, account_id, crate::store::Store::FLIGHT_SEARCH).await;
}

/// Records one request of a kind `/stat` counts, with the same forgiveness.
pub(crate) async fn note_request(store: crate::store::Store, account_id: i64, kind: &'static str) {
    let logged = tokio::task::spawn_blocking(move || {
        store.log_request(account_id, kind)
    })
    .await;
    if let Err(e) = logged.map_err(anyhow::Error::from).and_then(|r| r) {
        tracing::warn!(error = %e, "could not record a flight search for /stat");
    }
}

/// Both configured providers, asked for the same slice at once.
///
/// One provider failing must not lose the other's answer; only every
/// configured provider failing is a failed search. Shared by `search_flights`
/// and by trip finalisation so a re-price sees what the original search saw.
pub async fn merged_search(providers: Providers<'_>, day: &FlightQuery) -> Result<Vec<Flight>, DuffelError> {
    merged_search_noting(providers, day).await.map(|(flights, _)| flights)
}

/// [`merged_search`], and whether a provider failed where another
/// answered: the flights are then not every provider's view of the day.
///
/// Nuitee answers its own upstream failures with no flights and no error,
/// so an empty answer from it is read as no flights and raises nothing
/// here. That is a failure this cannot see.
pub(crate) async fn merged_search_noting(
    providers: Providers<'_>,
    day: &FlightQuery,
) -> Result<(Vec<Flight>, bool), DuffelError> {
    let (from_duffel, from_ignav, from_nuitee) = futures::future::join3(
        async {
            match providers.duffel {
                Some(client) => Some(client.search(day).await.map_err(|e| e.to_string())),
                None => None,
            }
        },
        async {
            match providers.ignav {
                Some(client) => Some(client.search(day).await.map_err(|e| e.to_string())),
                None => None,
            }
        },
        async {
            match providers.nuitee {
                Some(client) => Some(client.search(day).await.map_err(|e| e.to_string())),
                None => None,
            }
        },
    )
    .await;

    let mut flights = Vec::new();
    let mut failure = None;
    for (name, result) in [("duffel", from_duffel), ("ignav", from_ignav), ("nuitee", from_nuitee)] {
        let metrics = crate::metrics::global();
        match result {
            Some(Ok(found)) => {
                metrics.flight_provider_answer(name, if found.is_empty() { "empty" } else { "flights" });
                flights.extend(found)
            }
            Some(Err(e)) => {
                metrics.flight_provider_answer(name, "failed");
                tracing::warn!(error = %e, provider = name, "flight provider failed");
                failure = Some(DuffelError::Provider(format!("{name}: {e}")));
            }
            None => {}
        }
    }
    if flights.is_empty() {
        if let Some(e) = failure {
            return Err(e);
        }
    }
    Ok((flights, failure.is_some()))
}

/// Duffel writes durations as ISO 8601 ("PT2H30M"), including a day part on
/// overnight itineraries ("P1DT2H5M"). Whole minutes is all a traveller
/// needs.
pub fn duration_minutes(iso: &str) -> Option<u32> {
    let rest = iso.strip_prefix('P')?;
    let (date, time) = rest.split_once('T').unwrap_or((rest, ""));
    let mut minutes: u32 = 0;
    // A duration with no recognised component is not zero minutes, it is no
    // answer at all — zero would sort as the fastest flight in the set.
    let mut found = false;
    let mut digits = String::new();

    let mut take = |c: char, digits: &mut String, minutes: &mut u32| -> Option<()> {
        let n: u32 = digits.parse().ok()?;
        digits.clear();
        let per = match c {
            'W' => 7 * 24 * 60,
            'D' => 24 * 60,
            'H' => 60,
            'M' => 1,
            // Seconds are in the grammar but below the resolution anyone
            // reads a flight in, so they round away.
            'S' => 0,
            _ => return None,
        };
        *minutes = minutes.checked_add(n.checked_mul(per)?)?;
        found = true;
        Some(())
    };

    for (section, units) in [(date, "WD"), (time, "HMS")] {
        for c in section.chars() {
            if c.is_ascii_digit() {
                digits.push(c);
                continue;
            }
            if !units.contains(c) {
                return None;
            }
            take(c, &mut digits, &mut minutes)?;
        }
        // A trailing number with no unit ("PT2H30") is malformed.
        if !digits.is_empty() {
            return None;
        }
    }
    found.then_some(minutes)
}

/// Duffel sends money as a decimal string. Anything unparseable is not a
/// price and must not be guessed at.
pub fn amount(raw: &str) -> Option<f64> {
    let value: f64 = raw.trim().parse().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

#[derive(Debug, thiserror::Error)]
pub enum DuffelError {
    #[error("duffel request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("duffel api error (status {status}): {body}")]
    Api { status: u16, body: String },
    #[error("duffel returned an unexpected response: {detail}")]
    Decode { detail: String },
    /// Phrased as an instruction to the model, not a diagnostic.
    #[error("{0}")]
    Invalid(String),
    /// A second provider's failure, carried in the one error type the
    /// flight tool returns.
    #[error("flight search failed: {0}")]
    Provider(String),
}

/// At most this many options in a reply. One search comes back with
/// hundreds — 1,416 on a measured AMS-HKG return — and Duffel bills for the
/// search, not the offers, so showing more costs nothing at their end and
/// about a tenth of a cent in tokens. Seven is set by what stays readable
/// on a phone once each option carries an itinerary line, not by price.
const ROW_CAP: usize = 7;
/// A cheaper flight that costs this much extra time is worth pointing out
/// rather than presenting as simply "the cheapest".
const MUCH_SLOWER_MINUTES: u32 = 180;
/// How long a calendar read beside a window may take. Nobody waits for
/// it; this only bounds a task that would otherwise outlive its request.
const CALENDAR_SHADOW_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// One direction of a trip: outbound is a leg, the return is another.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Leg {
    pub origin: String,
    pub destination: String,
    /// Local time at the departure airport, with no UTC offset — measured
    /// live, LHR 10:03 to JFK 13:01 is a 7h58m flight. The two timestamps
    /// are in different time zones and subtracting them is meaningless,
    /// which is why `duration` is supplied ready-made.
    pub departing_at_local: String,
    /// Local time at the arrival airport. See `departing_at_local`.
    pub arriving_at_local: String,
    pub duration_minutes: Option<u32>,
    /// The same duration written out ("7h 58m"), so nothing downstream has
    /// a reason to do time arithmetic on the two local timestamps.
    pub duration: Option<String>,
    pub stops: u32,
    /// Marketing flight numbers in order, e.g. `["KL1693"]`.
    pub flights: Vec<String>,
    /// Where the traveller changes plane and for how long, in order. Empty
    /// on a direct flight.
    pub connections: Vec<Connection>,
    /// The whole leg drawn on one line, for the reply to print unchanged:
    /// `AMS 20:15 15.09 ✈ PVG 3h 20m ✈ HKG 20:35 16.09`.
    ///
    /// Built here rather than by the model for the same reason the ranking
    /// is: a model retyping departure times is a model that can get one
    /// wrong, and a wrong departure time reads exactly like a right one.
    pub itinerary: String,
}

/// A change of plane part-way through a leg.
///
/// Without this a two-flight itinerary reads as two flight numbers and a
/// total, which cannot answer "where do I change and how long have I got?"
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Connection {
    /// Where the inbound flight lands.
    pub airport: String,
    /// Where the onward flight leaves from, when that is a different
    /// airport; `None` when it is the same one.
    pub departs_from: Option<String>,
    /// Landing and next departure, both local to this airport — so unlike
    /// the times on `Leg`, these two *are* comparable, which is what makes
    /// `layover_minutes` trustworthy.
    pub arriving_at_local: String,
    pub departing_at_local: String,
    pub layover_minutes: Option<u32>,
    /// The wait written out ("3h 20m"). `None` means the offer did not
    /// state both times — never zero, which would read as no wait at all.
    pub layover: Option<String>,
    /// True when the onward flight leaves from a different airport. That is
    /// a coach transfer with your own bags, and no airline protects it.
    pub changes_airport: bool,
}

/// Who found this flight. Kept on every row because two providers now
/// answer the same question with different kinds of number, and a reply has
/// to be able to say which it is quoting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Duffel,
    Ignav,
    Nuitee,
}

/// How much a price can be relied on.
///
/// The distinction is the whole reason the two providers cannot be treated
/// alike: a bookable price is one somebody can pay right now, an
/// approximate one is a claim about a price somewhere else. Ignav's own
/// docs say to show theirs as "from $299" and send the traveller to a page
/// where they see the real number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceStatus {
    /// Duffel: a live offer, payable at this price until it expires.
    Bookable,
    /// Nuitee: a live price in its own system, payable only through its
    /// own checkout, which Scout does not have. Measured in its sandbox,
    /// the airline's site asked a fifth more for the same flights.
    Live,
    /// Ignav `verified`: checked against the seller, but still a price
    /// elsewhere rather than one held for this traveller.
    Approximate,
    /// Ignav `unverified`: the weakest claim either provider makes.
    Unconfirmed,
}

impl PriceStatus {
    pub fn is_bookable(self) -> bool {
        matches!(self, PriceStatus::Bookable)
    }

    /// Which copy of one journey is kept when two providers quote it: the
    /// higher standing, whatever it costs.
    pub(crate) fn standing(self) -> u8 {
        match self {
            PriceStatus::Bookable => 3,
            PriceStatus::Live => 2,
            PriceStatus::Approximate => 1,
            PriceStatus::Unconfirmed => 0,
        }
    }

    /// The status as a reply may say it.
    pub(crate) fn word(self) -> &'static str {
        match self {
            PriceStatus::Bookable => "bookable",
            PriceStatus::Live => "live",
            PriceStatus::Approximate => "approximate",
            PriceStatus::Unconfirmed => "unconfirmed",
        }
    }
}

/// Every flight provider an install has. Any may be absent; a search asks
/// the ones that are there.
#[derive(Clone, Copy, Default)]
pub struct Providers<'a> {
    pub duffel: Option<&'a DuffelClient>,
    pub ignav: Option<&'a crate::tools::ignav::IgnavClient>,
    pub nuitee: Option<&'a crate::tools::nuitee::NuiteeClient>,
}

impl Providers<'_> {
    pub fn any(&self) -> bool {
        self.duffel.is_some() || self.ignav.is_some() || self.nuitee.is_some()
    }

    /// `"duffel+ignav+nuitee"`: the configured ones, in that order.
    pub fn names(&self) -> String {
        [("duffel", self.duffel.is_some()), ("ignav", self.ignav.is_some()), ("nuitee", self.nuitee.is_some())]
            .into_iter()
            .filter_map(|(name, there)| there.then_some(name))
            .collect::<Vec<_>>()
            .join("+")
    }
}

/// One priced offer. `price` is the whole trip for all passengers, as the
/// provider states it.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Flight {
    pub offer_id: String,
    pub source: Source,
    pub price_status: PriceStatus,
    /// Two separate tickets: the traveller collects their bags, checks in
    /// again, and carries the risk themselves if the first leg is late. No
    /// Duffel offer is one of these.
    pub self_transfer: bool,
    pub airline: String,
    pub price: f64,
    pub currency: String,
    pub legs: Vec<Leg>,
    /// Sum of the legs; `None` when any leg failed to state one.
    pub total_minutes: Option<u32>,
    /// The same total written out ("7h 58m").
    pub total_duration: Option<String>,
    /// Bags included for the whole trip, per passenger. `None` means the
    /// offer did not say — which is not the same as none included.
    pub checked_bags: Option<u32>,
    pub carry_on_bags: Option<u32>,
    /// When this price stops being bookable.
    pub expires_at: Option<String>,
}

/// The ranked set handed to the model. Named picks first, in the same shape
/// `compare_prices` uses, so the reply can quote them verbatim.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct FlightResults {
    pub currency: String,
    /// Comparable offers before [`ROW_CAP`] is applied, so a reply can say
    /// what it is not showing.
    pub found: usize,
    pub cheapest: Flight,
    /// Quickest total travel time; equals `cheapest` when that is also
    /// fastest, and is absent when no offer stated a duration.
    pub fastest: Option<Flight>,
    /// Every comparable offer, cheapest first, capped at [`ROW_CAP`].
    pub rows: Vec<Flight>,
    /// Every comparable offer, not only `rows`, grouped into the three
    /// questions people actually ask. This is what a reply should present.
    pub picks: Picks,
    pub notes: Vec<String>,
}

/// At most this many options under each heading. Two gives a choice
/// without turning a group back into the list it replaced.
const PER_GROUP: usize = 2;

/// Options grouped by what someone is choosing between.
///
/// A flat list of seven leaves the reader to do the comparing. These are
/// the three questions worth answering: what is cheap, what is quick, and
/// what is neither compromise. No option appears twice — repeating one
/// under two headings reads as two choices.
#[derive(Debug, Default, PartialEq, serde::Serialize)]
pub struct Picks {
    pub cheapest: Vec<Flight>,
    /// Empty when nothing stated a duration; there is no speed to sort by.
    pub fastest: Vec<Flight>,
    /// Closest to being both the cheapest and the quickest — price and
    /// duration scaled across this set, then the shortest distance to the
    /// corner where both are best. Not the median price: an option can be
    /// mid-priced and still slow, and that is nobody's choice.
    pub balanced: Vec<Flight>,
    /// Ranked for the traveller's saved priority. Filled only when there
    /// is one; `balanced` is then empty and the other two hold one flight
    /// each, as anchors that show what the priority costs.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub best_for_you: Vec<Flight>,
}

impl Picks {
    /// Every option across the groups, in the order they are presented.
    /// This is what the user actually saw, so it is what a later booking
    /// request is allowed to name.
    pub fn all(&self) -> Vec<Flight> {
        self.best_for_you
            .iter()
            .chain(&self.cheapest)
            .chain(&self.fastest)
            .chain(&self.balanced)
            .cloned()
            .collect()
    }
}

/// Ranks offers by price, in Rust, so the model never does this arithmetic.
///
/// `None` when there is nothing rankable.
pub fn rank(flights: Vec<Flight>) -> Option<FlightResults> {
    rank_with(flights, None)
}

/// [`rank`], for a traveller who has said what matters most to them.
///
/// With no priority this is `rank` to the letter. With one, the notes are
/// the same and only the picks differ: up to three ranked for it, then one
/// cheapest and one fastest so the reply can show what the priority costs.
pub fn rank_with(
    flights: Vec<Flight>,
    priority: Option<crate::tools::priority::Priority>,
) -> Option<FlightResults> {
    let currency = dominant_currency(&flights)?;

    let mut dropped: Vec<String> = flights
        .iter()
        .filter(|f| f.currency != currency)
        .map(|f| f.currency.clone())
        .collect();
    dropped.sort();
    dropped.dedup();

    let mut rows: Vec<Flight> = flights.into_iter().filter(|f| f.currency == currency).collect();
    // Prices are finite by construction (see `amount`), so an unorderable
    // pair cannot arise; treating one as equal keeps the sort total anyway.
    // At one price the shorter journey comes first, and one that states no
    // duration last. Measured live on AMS-HKG: two China Southern fares at
    // 616.67, one 36h 50m and one 50h 40m. The slower was named the
    // cheapest here while the picks showed the quicker, so the note said
    // the cheapest took 24h 35m longer than the quickest when the one on
    // the page took 10h 45m longer.
    rows.sort_by(|a, b| {
        a.price
            .partial_cmp(&b.price)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.total_minutes.unwrap_or(u32::MAX).cmp(&b.total_minutes.unwrap_or(u32::MAX)))
    });
    let mut notes = Vec::new();
    // Both providers sell the same airlines, so the same seats arrive
    // twice. Measured in production: Etihad EY44/EY870 as "from EUR 696"
    // and "EUR 696.71", identical strips, two of seven slots for one
    // itinerary.
    dedupe_itineraries(&mut rows, &mut notes, &currency);
    let found = rows.len();

    let cheapest = rows.first()?.clone();
    let fastest = rows
        .iter()
        .filter_map(|f| f.total_minutes.map(|m| (m, f)))
        .min_by_key(|(m, _)| *m)
        .map(|(_, f)| f.clone());

    if !dropped.is_empty() {
        notes.push(format!(
            "prices came back in more than one currency; {} offers priced in {} were left out \
             rather than compared against {currency}",
            dropped.len(),
            dropped.join(", ")
        ));
    }
    // A cheapest option that costs most of a day is a different product from
    // one that costs three hours, and the price alone does not say so.
    if let (Some(quick), Some(slow)) = (fastest.as_ref(), cheapest.total_minutes) {
        if let Some(quick_minutes) = quick.total_minutes {
            let extra = slow.saturating_sub(quick_minutes);
            if extra >= MUCH_SLOWER_MINUTES {
                notes.push(format!(
                    "the cheapest option takes {} longer than the quickest, which costs {:.2} \
                     {currency} more",
                    human_duration(extra),
                    quick.price - cheapest.price
                ));
            }
        }
    }
    // A fare with no bags against one that includes them is not the price
    // difference it looks like — a hold bag at the airport routinely costs
    // more than the gap. Same trap as comparing a 3-pack with a single.
    if cheapest.checked_bags == Some(0) {
        if let Some(with_bags) = rows.iter().find(|f| f.checked_bags.unwrap_or(0) > 0) {
            notes.push(format!(
                "the cheapest option includes no checked bag; {} at {:.2} {currency} includes \
                 {} — add the airline's bag fee before calling the cheaper one cheaper",
                with_bags.airline,
                with_bags.price,
                with_bags.checked_bags.unwrap_or(0)
            ));
        }
    }
    // Two providers answer the same question with different kinds of
    // number. The list is ranked on price alone, so an approximate fare can
    // sit above one somebody could actually pay — and presented flat, that
    // is the carousel price all over again.
    if !cheapest.price_status.is_bookable() {
        let bookable = rows.iter().find(|f| f.price_status.is_bookable());
        let mut note = if cheapest.price_status == PriceStatus::Live {
            format!(
                "the cheapest row is a live {} price, not a bookable one — quote it as \
                 'from {:.2} {currency}' and say it is a price Scout cannot sell, and that the \
                 airline's own page may ask more",
                provider(cheapest.source),
                cheapest.price
            )
        } else {
            format!(
                "the cheapest row is an approximate {} price, not a bookable one — quote it as \
                 'from {:.2} {currency}' and say it is a fare seen elsewhere that still has to be \
                 checked on the seller's own page",
                provider(cheapest.source),
                cheapest.price
            )
        };
        if let Some(sure) = bookable {
            note.push_str(&format!(
                "; the cheapest price anyone can actually pay right now is {:.2} {currency} with \
                 {}, so present that as the real option and this as a lead worth chasing",
                sure.price, sure.airline
            ));
        }
        notes.push(note);
    }
    // Two tickets rather than one: bags collected and re-checked, and the
    // traveller carrying the risk if the first leg runs late.
    if let Some(split) = rows.iter().find(|f| f.self_transfer) {
        notes.push(format!(
            "the {:.2} {currency} option with {} is booked as separate tickets — the traveller \
             collects their bags, checks in again, and has no protection if the first flight is \
             late; say so plainly wherever it appears",
            split.price, split.airline
        ));
    }
    // The picks are chosen from every comparable row, and only then is
    // the flat list cut: the cap is what stays readable, not a bound on
    // the ranking. Cut first, Fastest was the quickest of the seven
    // cheapest, and the quickest flight of all was named in `fastest`
    // and under no heading.
    // The notes keep the order they had: the count, then `group`'s.
    if rows.len() > ROW_CAP {
        notes.push(format!(
            "{found} comparable offers were found; the picks below are chosen from them"
        ));
    }
    let mut picks = group(&rows, &mut notes);
    // Ranked from the rows nothing else beats on all four counts: the same
    // set a tap on a chip ranks, so a search and a press on the chip it
    // already shows as active give the same flights.
    let contenders = priority.map(|_| crate::tools::priority::undominated(rows.clone())).unwrap_or_default();
    if let Some(ranked) = priority.and_then(|p| crate::tools::priority::rank_for(&contenders, p)) {
        notes.push(format!(
            "the picks under best_for_you are ranked for {}, the traveller's saved priority — \
             present that group first under the heading \"Best for you\" and say what it was \
             ranked for",
            ranked.priority.phrase()
        ));
        picks = Picks {
            best_for_you: ranked.best,
            cheapest: ranked.cheapest.into_iter().collect(),
            fastest: ranked.fastest.into_iter().collect(),
            balanced: Vec::new(),
        };
    }
    rows.truncate(ROW_CAP);
    Some(FlightResults { currency, found, cheapest, fastest, rows, picks, notes })
}

pub const DUFFEL_API_BASE: &str = "https://api.duffel.com";
/// Duffel pins behaviour to this header; without it the API refuses the call.
const DUFFEL_VERSION: &str = "v2";
/// Passengers one household books at once. Beyond this it is a group booking
/// and belongs on the airline's own site.
const MAX_ADULTS: u32 = 9;
/// The only values Duffel accepts; anything else is a 422.
const CABIN_CLASSES: [&str; 4] = ["economy", "premium_economy", "business", "first"];
/// Widest flexible window. Duffel prices one day per search, so ±3 is
/// already seven of them; a month would be thirty, which is what the big
/// sites answer from a cache of indicative fares rather than live offers.
pub const MAX_FLEX_DAYS: u8 = 3;

/// What the model asks for. IATA codes because that is what Duffel takes —
/// resolving "Lisbon" to LIS is the model's job, and getting it wrong is
/// visible in the reply rather than silent.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct FlightQuery {
    pub origin: String,
    pub destination: String,
    pub departure_date: String,
    /// Absent for a one-way.
    #[serde(default)]
    pub return_date: Option<String>,
    #[serde(default)]
    pub adults: Option<u32>,
    #[serde(default)]
    pub cabin_class: Option<String>,
    #[serde(default)]
    pub max_connections: Option<u8>,
    /// Also search this many days either side of `departure_date`. Duffel
    /// has no calendar endpoint, so a window costs one search per day —
    /// `Some(3)` is seven searches. Capped at [`MAX_FLEX_DAYS`].
    #[serde(default)]
    pub flex_days: Option<u8>,
}

impl FlightQuery {
    /// Rejects what Duffel would reject, but with a message the model can
    /// act on. A search costs money whether or not the codes were real.
    pub fn validate(&self) -> Result<(), DuffelError> {
        let origin = iata_code("origin", &self.origin)?;
        let destination = iata_code("destination", &self.destination)?;
        if origin == destination {
            return Err(DuffelError::Invalid(format!(
                "origin and destination are both {origin}; a flight needs two different places"
            )));
        }

        calendar_date("departure_date", &self.departure_date)?;
        if let Some(back) = &self.return_date {
            calendar_date("return_date", back)?;
            // ISO dates compare correctly as text, which is the one place
            // that is true of them.
            if back.trim() < self.departure_date.trim() {
                return Err(DuffelError::Invalid(format!(
                    "return_date {} is before departure_date {}",
                    back.trim(),
                    self.departure_date.trim()
                )));
            }
        }

        if let Some(adults) = self.adults {
            if !(1..=MAX_ADULTS).contains(&adults) {
                return Err(DuffelError::Invalid(format!(
                    "adults must be between 1 and {MAX_ADULTS}, got {adults}"
                )));
            }
        }
        if let Some(cabin) = &self.cabin_class {
            let cabin = cabin.trim().to_ascii_lowercase();
            if !CABIN_CLASSES.contains(&cabin.as_str()) {
                return Err(DuffelError::Invalid(format!(
                    "cabin_class must be one of {}, not {cabin:?}",
                    CABIN_CLASSES.join(", ")
                )));
            }
        }
        if let Some(max) = self.max_connections {
            if max > 2 {
                return Err(DuffelError::Invalid(format!(
                    "max_connections must be 0, 1 or 2, got {max}"
                )));
            }
        }
        if let Some(flex) = self.flex_days {
            if flex > MAX_FLEX_DAYS {
                return Err(DuffelError::Invalid(format!(
                    "flex_days must be at most {MAX_FLEX_DAYS}, got {flex} — each extra day is \
                     a separate paid search, so a wider window is not available; search the \
                     dates that matter most"
                )));
            }
        }
        Ok(())
    }

    /// One query per day of the window, nearest the requested date first.
    ///
    /// The order is the priority order: if the allowance runs out part way,
    /// what is lost is the far edge of the window rather than the day the
    /// traveller actually named.
    fn window(&self) -> Result<Vec<FlightQuery>, DuffelError> {
        let flex = i64::from(self.flex_days.unwrap_or(0));
        let parse = |label: &str, s: &str| {
            chrono::NaiveDate::parse_from_str(s.trim(), "%Y-%m-%d")
                .map_err(|_| DuffelError::Invalid(format!("{label} is not a real date: {s:?}")))
        };
        let out_date = parse("departure_date", &self.departure_date)?;
        let back_date = self.return_date.as_deref().map(|d| parse("return_date", d)).transpose()?;

        // 0, -1, +1, -2, +2 … so the requested day is always bought first.
        let offsets = std::iter::once(0)
            .chain((1..=flex).flat_map(|n| [-n, n]))
            .collect::<Vec<i64>>();

        Ok(offsets
            .into_iter()
            .map(|offset| {
                let shift = chrono::Duration::days(offset);
                FlightQuery {
                    departure_date: (out_date + shift).format("%Y-%m-%d").to_string(),
                    // The return moves with the outbound, so a week away
                    // stays a week away — and the window stays seven
                    // searches instead of forty-nine.
                    return_date: back_date.map(|d| (d + shift).format("%Y-%m-%d").to_string()),
                    flex_days: None,
                    ..self.clone()
                }
            })
            .collect())
    }

    /// Identity of this search for the per-request memo. Normalised so the
    /// same journey asked twice — "ams" then "AMS", `adults: null` then
    /// `adults: 1` — is recognised as one search rather than bought twice.
    pub fn cache_key(&self) -> String {
        format!(
            "{}-{}|{}|{}|{}|{}|{}",
            self.origin.trim().to_ascii_uppercase(),
            self.destination.trim().to_ascii_uppercase(),
            self.departure_date.trim(),
            self.return_date.as_deref().unwrap_or("").trim(),
            self.adults.unwrap_or(1),
            self.cabin_class.as_deref().unwrap_or("").trim().to_ascii_lowercase(),
            self.max_connections.map(|m| m.to_string()).unwrap_or_default(),
        )
    }

    /// The `POST /air/offer_requests` body.
    pub fn body(&self) -> serde_json::Value {
        let origin = self.origin.trim().to_ascii_uppercase();
        let destination = self.destination.trim().to_ascii_uppercase();
        let mut slices = vec![serde_json::json!({
            "origin": origin,
            "destination": destination,
            "departure_date": self.departure_date.trim(),
        })];
        if let Some(back) = &self.return_date {
            slices.push(serde_json::json!({
                "origin": destination,
                "destination": origin,
                "departure_date": back.trim(),
            }));
        }
        let passengers: Vec<serde_json::Value> = (0..self.adults.unwrap_or(1))
            .map(|_| serde_json::json!({"type": "adult"}))
            .collect();

        let mut data = serde_json::json!({"slices": slices, "passengers": passengers});
        // Sent only when asked for: an unset filter is not the same as a
        // filter set to its default, and Duffel prices them differently.
        if let Some(cabin) = &self.cabin_class {
            data["cabin_class"] = serde_json::json!(cabin.trim().to_ascii_lowercase());
        }
        if let Some(max) = self.max_connections {
            data["max_connections"] = serde_json::json!(max);
        }
        serde_json::json!({"data": data})
    }
}

/// One direction on one date. The unit a trip segment is priced in.
#[derive(Debug, Clone, PartialEq)]
pub struct Slice {
    pub origin: String,
    pub destination: String,
    pub departure_date: String,
}

impl Slice {
    pub fn new(origin: &str, destination: &str, departure_date: &str) -> Self {
        Self {
            origin: origin.to_string(),
            destination: destination.to_string(),
            departure_date: departure_date.to_string(),
        }
    }
}

/// A whole itinerary priced as a single ticket.
///
/// This is the half of finalisation that separate per-segment searches
/// cannot answer: connections on one ticket are protected, and the fare is
/// often not the sum of its parts in either direction.
#[derive(Debug, Clone)]
pub struct MultiCityQuery {
    pub slices: Vec<Slice>,
    pub adults: u32,
    pub cabin_class: Option<String>,
}

impl MultiCityQuery {
    pub fn validate(&self) -> Result<(), DuffelError> {
        if self.slices.len() < 2 {
            return Err(DuffelError::Invalid(
                "a single-ticket comparison needs at least two slices; one is an ordinary search"
                    .to_string(),
            ));
        }
        for slice in &self.slices {
            let origin = iata_code("origin", &slice.origin)?;
            let destination = iata_code("destination", &slice.destination)?;
            if origin == destination {
                return Err(DuffelError::Invalid(format!(
                    "a slice leaves and arrives at {origin}"
                )));
            }
            calendar_date("departure_date", &slice.departure_date)?;
        }
        Ok(())
    }

    pub fn body(&self) -> serde_json::Value {
        let slices: Vec<serde_json::Value> = self
            .slices
            .iter()
            .map(|s| {
                serde_json::json!({
                    "origin": s.origin.trim().to_ascii_uppercase(),
                    "destination": s.destination.trim().to_ascii_uppercase(),
                    "departure_date": s.departure_date.trim(),
                })
            })
            .collect();
        let passengers: Vec<serde_json::Value> =
            (0..self.adults.max(1)).map(|_| serde_json::json!({"type": "adult"})).collect();
        let mut data = serde_json::json!({"slices": slices, "passengers": passengers});
        if let Some(cabin) = &self.cabin_class {
            data["cabin_class"] = serde_json::json!(cabin.trim().to_ascii_lowercase());
        }
        serde_json::json!({"data": data})
    }
}

/// Duffel offer-request client. Search only — it has no method that books.
#[derive(Clone)]
pub struct DuffelClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    /// Booking fee as a rate (0.03 = 3%). Applied to quoted prices *and*
    /// sent to Duffel Links, so what Scout says and what the checkout
    /// charges are the same number by construction. Zero means none.
    markup_rate: f64,
}

impl DuffelClient {
    pub fn new(http: reqwest::Client, api_key: String, base_url: String) -> Self {
        Self { http, api_key, base_url, markup_rate: 0.0 }
    }

    pub fn with_markup(mut self, rate: f64) -> Self {
        self.markup_rate = rate.max(0.0);
        self
    }

    pub fn markup_rate(&self) -> f64 {
        self.markup_rate
    }

    /// A Duffel-hosted checkout for one traveller.
    ///
    /// Single-use and short-lived: unused sessions die after 24 hours, and
    /// a used one after 20 minutes. So this is called when someone asks to
    /// book, never in advance.
    pub async fn booking_link(&self, account_id: i64, return_url: &str) -> Result<String, DuffelError> {
        let mut data = serde_json::json!({
            // Comes back on the order, so a booking can be traced to
            // whoever asked for the link.
            "reference": account_id.to_string(),
            "success_url": return_url,
            "failure_url": return_url,
            "abandonment_url": return_url,
            "flights": {"enabled": true},
            // Scout knows nothing about hotels and should not sell them.
            "stays": {"enabled": false},
        });
        if self.markup_rate > 0.0 {
            // A rate the operator never configured must not be sent as an
            // explicit zero.
            data["markup_rate"] = serde_json::json!(format!("{:.2}", self.markup_rate));
        }

        let resp = self
            .http
            .post(format!("{}/links/sessions", self.base_url))
            .bearer_auth(&self.api_key)
            .header("Duffel-Version", DUFFEL_VERSION)
            .header("Accept", "application/json")
            .json(&serde_json::json!({"data": data}))
            .send_with_retry("duffel")
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(DuffelError::Api {
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|v| v["data"]["url"].as_str().map(String::from))
            .ok_or_else(|| DuffelError::Decode {
                detail: format!("no session url in: {}", text.chars().take(200).collect::<String>()),
            })
    }

    pub async fn search(&self, query: &FlightQuery) -> Result<Vec<Flight>, DuffelError> {
        // Checked before the request, not after: Duffel bills per search, so
        // a call the model got wrong should cost nothing.
        query.validate()?;
        self.offer_request(query.body()).await
    }

    /// The whole itinerary as one ticket.
    pub async fn search_multi_city(
        &self,
        query: &MultiCityQuery,
    ) -> Result<Vec<Flight>, DuffelError> {
        query.validate()?;
        self.offer_request(query.body()).await
    }

    /// `POST /air/offer_requests` for any body. Shared so a one-way, a
    /// return and a multi-city trip cannot drift apart in how they are sent
    /// or how their prices get the markup applied.
    async fn offer_request(&self, body: serde_json::Value) -> Result<Vec<Flight>, DuffelError> {
        let resp = self
            .http
            .post(format!("{}/air/offer_requests", self.base_url))
            .bearer_auth(&self.api_key)
            .header("Duffel-Version", DUFFEL_VERSION)
            .header("Accept", "application/json")
            // Without this the offers arrive empty and each search needs a
            // second round trip to be worth anything.
            .query(&[("return_offers", "true")])
            .json(&body)
            .send_with_retry("duffel")
            .await?;
        let status = resp.status();
        let text = resp.text().await?;
        if !status.is_success() {
            return Err(DuffelError::Api {
                status: status.as_u16(),
                body: text.chars().take(300).collect(),
            });
        }
        let mut flights = parse_offers(&text)?;
        // Quoted with the fee already on, because Duffel Links will charge
        // it: saying 600 and billing 618 is exactly the gap this project
        // exists to close. A uniform rate cannot reorder the set, so the
        // ranking means the same thing either way.
        if self.markup_rate > 0.0 {
            for flight in &mut flights {
                flight.price = round_money(flight.price * (1.0 + self.markup_rate));
            }
        }
        Ok(flights)
    }
}

/// A rate as a percentage a person would say aloud: 0.03 -> "3%".
fn percentage(rate: f64) -> String {
    let pct = format!("{:.2}", rate * 100.0);
    let pct = pct.trim_end_matches('0').trim_end_matches('.');
    format!("{pct}%")
}

/// Money, to the cent. A markup multiplication otherwise produces prices
/// like 205.99999999999997.
fn round_money(amount: f64) -> f64 {
    (amount * 100.0).round() / 100.0
}

/// Duffel takes IATA codes only, so "Amsterdam" is a 422 and a wasted search
/// fee. The message tells the model how to fix it.
fn iata_code(label: &str, value: &str) -> Result<String, DuffelError> {
    let code = value.trim();
    match code.len() == 3 && code.chars().all(|c| c.is_ascii_alphabetic()) {
        true => Ok(code.to_ascii_uppercase()),
        false => Err(DuffelError::Invalid(format!(
            "{label} must be a 3-letter IATA airport or city code (AMS, LHR, NYC), not {value:?} \
             — use the code for the place the traveller named"
        ))),
    }
}

fn calendar_date(label: &str, value: &str) -> Result<(), DuffelError> {
    let date = value.trim();
    let shaped = date.len() == 10
        && date.as_bytes()[4] == b'-'
        && date.as_bytes()[7] == b'-'
        && date
            .char_indices()
            .all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() });
    match shaped {
        true => Ok(()),
        false => Err(DuffelError::Invalid(format!(
            "{label} must be a date written YYYY-MM-DD, not {value:?}"
        ))),
    }
}

/// What the model receives. Shaped so an empty result is an ordinary answer
/// with `found: 0` rather than a failure — "nothing flies that route on that
/// day" is a real finding, and dressing it as an error makes the reply
/// apologise instead of saying so.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct FlightSearchOutput {
    /// Echoed back so the reply cannot quote a route nobody searched.
    pub route: String,
    /// Comparable offers before capping.
    pub found: usize,
    pub currency: Option<String>,
    pub cheapest: Option<Flight>,
    pub fastest: Option<Flight>,
    /// What to present: the options grouped by cheapest, fastest and best
    /// compromise. Replaces a flat list, which left the reader to do the
    /// comparing and repeated the same flights the named picks already had.
    pub picks: Picks,
    /// Cheapest per day across a flexible window, in date order. Empty for
    /// an ordinary single-date search.
    pub by_date: Vec<DayPrice>,
    pub notes: Vec<String>,
}

/// What one day of a flexible window cost. `cheapest` is `None` when
/// nothing flew that day — which is an answer, not a gap.
#[derive(Debug, PartialEq, serde::Serialize)]
pub struct DayPrice {
    pub date: String,
    pub cheapest: Option<f64>,
    pub currency: Option<String>,
    pub airline: Option<String>,
    pub found: usize,
}

impl DayPrice {
    fn new(date: &str, flights: &[Flight]) -> Self {
        let cheapest = flights
            .iter()
            .min_by(|a, b| a.price.partial_cmp(&b.price).unwrap_or(std::cmp::Ordering::Equal));
        Self {
            date: date.to_string(),
            cheapest: cheapest.map(|f| f.price),
            currency: cheapest.map(|f| f.currency.clone()),
            airline: cheapest.map(|f| f.airline.clone()),
            found: flights.len(),
        }
    }
}

impl FlightSearchOutput {
    pub fn new(query: &FlightQuery, ranked: Option<FlightResults>) -> Self {
        let mut route = format!(
            "{}-{} {}",
            query.origin.trim().to_ascii_uppercase(),
            query.destination.trim().to_ascii_uppercase(),
            query.departure_date.trim()
        );
        if let Some(back) = &query.return_date {
            route.push_str(&format!(", back {}", back.trim()));
        }
        // The window is part of what was asked, so it belongs in the label
        // the reply quotes — otherwise a range reads as a single date.
        if let Some(flex) = query.flex_days.filter(|f| *f > 0) {
            route.push_str(&format!(" ±{flex}"));
        }

        match ranked {
            Some(r) => Self {
                // Ranking notes are about *this* leg, and a trip answers
                // four searches in one turn. Measured: the model read one
                // leg's "the cheapest option is also the quickest" — true
                // there, that leg had a single option — as a claim about
                // another leg, concluded the tool contradicted its own
                // data, and argued with it for the rest of the turn. A note
                // that cannot say what it is about gets read against the
                // wrong thing.
                notes: r.notes.iter().map(|n| format!("{route}: {n}")).collect(),
                found: r.found,
                currency: Some(r.currency),
                cheapest: Some(r.cheapest),
                fastest: r.fastest,
                picks: r.picks,
                by_date: Vec::new(),
                route,
            },
            None => Self {
                notes: vec![format!(
                    "no flights came back for {route} — tell the user plainly that nothing is \
                     on offer for that route and date; a nearby date or a different airport \
                     may have some, but do not claim one without searching it"
                )],
                route,
                found: 0,
                currency: None,
                cheapest: None,
                fastest: None,
                picks: Picks::default(),
                by_date: Vec::new(),
            },
        }
    }
}

/// Reads the offers out of an offer-request response.
///
/// Offers Duffel states no usable price for are dropped, never defaulted:
/// a zero would sort straight to the top and be reported as a free flight.
pub fn parse_offers(body: &str) -> Result<Vec<Flight>, DuffelError> {
    let parsed: Response = serde_json::from_str(body).map_err(|e| DuffelError::Decode {
        detail: format!("{e}; body: {}", body.chars().take(200).collect::<String>()),
    })?;
    Ok(parsed.data.offers.into_iter().filter_map(flight).collect())
}

/// One offer, or `None` when it lacks the things that make it an offer.
fn flight(raw: RawOffer) -> Option<Flight> {
    let price = amount(raw.total_amount.as_deref()?)?;
    let currency = raw.total_currency.filter(|c| !c.trim().is_empty())?;
    let legs: Vec<Leg> = raw.slices.iter().filter_map(leg).collect();
    let total_minutes = match legs.is_empty() {
        true => None,
        false => legs.iter().map(|l| l.duration_minutes).sum(),
    };
    Some(Flight {
        offer_id: raw.id.unwrap_or_default(),
        source: Source::Duffel,
        // Every Duffel offer is a live, payable price — that is what the
        // API is for, so this is a constant rather than something parsed.
        price_status: PriceStatus::Bookable,
        self_transfer: false,
        airline: raw
            .owner
            .and_then(|a| a.name.or(a.iata_code))
            .unwrap_or_default(),
        price,
        currency,
        // An itinerary with no legs has no duration — summing an empty set
        // to zero would make it the fastest flight on offer.
        total_minutes,
        total_duration: total_minutes.map(human_duration),
        checked_bags: bags(&raw.slices, "checked"),
        carry_on_bags: bags(&raw.slices, "carry_on"),
        expires_at: raw.expires_at,
        legs,
    })
}

/// One direction. A change of plane is a stop on this leg, not a leg of its
/// own: the traveller asked to reach the destination, and where they change
/// is a property of that journey.
fn leg(slice: &RawSlice) -> Option<Leg> {
    let first = slice.segments.first()?;
    let last = slice.segments.last()?;
    let iata = |p: &Option<RawPlace>| p.as_ref().and_then(|p| p.iata_code.clone());
    let duration_minutes = slice
        .duration
        .as_deref()
        .and_then(duration_minutes)
        // Without a slice duration, the segments still add up — but only if
        // every one of them states its own.
        .or_else(|| {
            slice
                .segments
                .iter()
                .map(|s| s.duration.as_deref().and_then(duration_minutes))
                .sum()
        });
    let origin = iata(&first.origin).or_else(|| iata(&slice.origin)).unwrap_or_default();
    let destination = iata(&last.destination)
        .or_else(|| iata(&slice.destination))
        .unwrap_or_default();
    let connections: Vec<Connection> = slice
        .segments
        .windows(2)
        .map(|pair| connection(&pair[0], &pair[1]))
        .collect();

    Some(Leg {
        itinerary: itinerary(&origin, &destination, first, last, &connections),
        origin,
        destination,
        departing_at_local: first.departing_at.clone().unwrap_or_default(),
        arriving_at_local: last.arriving_at.clone().unwrap_or_default(),
        duration_minutes,
        duration: duration_minutes.map(human_duration),
        // Changes of plane, plus any en-route stop within a single segment
        // (a technical stop still lands the aircraft).
        stops: (slice.segments.len() - 1) as u32
            + slice.segments.iter().map(|s| s.stops.len() as u32).sum::<u32>(),
        flights: slice
            .segments
            .iter()
            .map(|s| {
                let carrier = s
                    .marketing_carrier
                    .as_ref()
                    .and_then(|c| c.iata_code.clone())
                    .unwrap_or_default();
                format!("{carrier}{}", s.marketing_carrier_flight_number.clone().unwrap_or_default())
            })
            .collect(),
        connections,
    })
}

/// One leg on a single line, ends outward: where you leave from and when,
/// each change and how long you wait there, where you land and when.
///
/// Anything the offer did not state is left out rather than guessed —
/// half a timestamp invites the reader to assume the other half.
fn itinerary(
    origin: &str,
    destination: &str,
    first: &RawSegment,
    last: &RawSegment,
    connections: &[Connection],
) -> String {
    let mut parts = vec![stamped(origin, first.departing_at.as_deref())];
    for stop in connections {
        // A change of airport shows both, because it is the difference
        // between a walk to the next gate and a coach across a city.
        let place = match &stop.departs_from {
            Some(onward) => format!("{}/{onward}", stop.airport),
            None => stop.airport.clone(),
        };
        parts.push(match &stop.layover {
            Some(wait) => format!("{place} {wait}"),
            None => place,
        });
    }
    parts.push(stamped(destination, last.arriving_at.as_deref()));
    parts.join(HOP)
}

/// What separates one point of an itinerary strip from the next. Shared so
/// both providers draw the same line.
pub(crate) const HOP: &str = " ✈ ";

/// `AMS 20:15 15.09`, or bare `AMS` when there is no usable timestamp.
pub(crate) fn stamped(airport: &str, at: Option<&str>) -> String {
    let clock = at
        .and_then(|s| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok())
        .map(|t| t.format("%H:%M %d.%m").to_string());
    match clock {
        Some(when) => format!("{airport} {when}"),
        None => airport.to_string(),
    }
}

/// The gap between landing on one flight and leaving on the next.
fn connection(inbound: &RawSegment, onward: &RawSegment) -> Connection {
    let iata = |p: &Option<RawPlace>| p.as_ref().and_then(|p| p.iata_code.clone());
    let landed_at = iata(&inbound.destination).unwrap_or_default();
    let leaves_from = iata(&onward.origin).unwrap_or_default();
    let changes_airport = !leaves_from.is_empty() && leaves_from != landed_at;

    let arriving = inbound.arriving_at.clone().unwrap_or_default();
    let departing = onward.departing_at.clone().unwrap_or_default();
    // Both stamps belong to this one airport, so the subtraction is sound
    // here even though it is meaningless between the ends of a leg. A DST
    // shift during the wait would move it by an hour; nothing in the
    // response says which zone this is, so that is left alone.
    let layover_minutes = minutes_between(&arriving, &departing);

    Connection {
        airport: landed_at,
        departs_from: changes_airport.then_some(leaves_from),
        arriving_at_local: arriving,
        departing_at_local: departing,
        layover_minutes,
        layover: layover_minutes.map(human_duration),
        changes_airport,
    }
}

/// Whole minutes from `from` to `to`, both as Duffel writes them
/// (`2026-09-16T14:30:00`). `None` unless both parse and time moves
/// forwards — a backwards gap means the two are not the same clock, and a
/// negative wait is worse than no answer.
pub(crate) fn minutes_between(from: &str, to: &str) -> Option<u32> {
    let parse = |s: &str| chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok();
    let minutes = (parse(to)? - parse(from)?).num_minutes();
    u32::try_from(minutes).ok()
}

/// Bags of `kind` included for the whole trip, per passenger.
///
/// The trip allowance is the *smallest* any segment grants: a checked bag on
/// the way out and none on the way home is not a checked bag included, and
/// reporting it as one is how someone pays at the gate.
fn bags(slices: &[RawSlice], kind: &str) -> Option<u32> {
    let mut smallest: Option<u32> = None;
    for segment in slices.iter().flat_map(|s| &s.segments) {
        // No passenger breakdown means the offer did not say, which is not
        // the same as nothing included.
        let passenger = segment.passengers.first()?;
        let quantity: u32 = passenger
            .baggages
            .iter()
            .filter(|b| b.kind.as_deref() == Some(kind))
            .map(|b| b.quantity.unwrap_or(0))
            .sum();
        smallest = Some(smallest.map_or(quantity, |s: u32| s.min(quantity)));
    }
    smallest
}

#[derive(serde::Deserialize)]
struct Response {
    data: ResponseData,
}

#[derive(serde::Deserialize)]
struct ResponseData {
    #[serde(default)]
    offers: Vec<RawOffer>,
}

#[derive(serde::Deserialize)]
struct RawOffer {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    total_amount: Option<String>,
    #[serde(default)]
    total_currency: Option<String>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    owner: Option<RawAirline>,
    #[serde(default)]
    slices: Vec<RawSlice>,
}

#[derive(serde::Deserialize)]
struct RawAirline {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    iata_code: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawSlice {
    #[serde(default)]
    duration: Option<String>,
    #[serde(default)]
    origin: Option<RawPlace>,
    #[serde(default)]
    destination: Option<RawPlace>,
    #[serde(default)]
    segments: Vec<RawSegment>,
}

#[derive(serde::Deserialize)]
struct RawPlace {
    #[serde(default)]
    iata_code: Option<String>,
}

#[derive(serde::Deserialize)]
struct RawSegment {
    #[serde(default)]
    origin: Option<RawPlace>,
    #[serde(default)]
    destination: Option<RawPlace>,
    #[serde(default)]
    departing_at: Option<String>,
    #[serde(default)]
    arriving_at: Option<String>,
    #[serde(default)]
    duration: Option<String>,
    #[serde(default)]
    marketing_carrier: Option<RawAirline>,
    #[serde(default)]
    marketing_carrier_flight_number: Option<String>,
    #[serde(default)]
    stops: Vec<serde_json::Value>,
    #[serde(default)]
    passengers: Vec<RawSegmentPassenger>,
}

#[derive(serde::Deserialize)]
struct RawSegmentPassenger {
    #[serde(default)]
    baggages: Vec<RawBaggage>,
}

#[derive(serde::Deserialize)]
struct RawBaggage {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    quantity: Option<u32>,
}

/// Collapses offers for the same journey down to one row.
///
/// Two providers selling the same airline return the same seats, and shown
/// side by side they look like a choice. They are not: it is one aeroplane
/// at one time, quoted twice.
///
/// The bookable copy wins even when it costs more — a price someone can
/// actually pay beats a cheaper claim about one — and the cheaper
/// duplicate's price is still reported so the gap is not hidden.
fn dedupe_itineraries(rows: &mut Vec<Flight>, notes: &mut Vec<String>, currency: &str) {
    let mut seen: Vec<(String, usize)> = Vec::new();
    let mut drop_at: Vec<usize> = Vec::new();

    for index in 0..rows.len() {
        // An offer that states no itinerary has nothing to match on;
        // collapsing those together would hide real options.
        let Some(key) = itinerary_key(&rows[index]) else { continue };
        let Some((_, kept)) = seen.iter_mut().find(|(k, _)| *k == key) else {
            seen.push((key, index));
            continue;
        };
        // Sorted by price, so the earlier row is the cheaper one. It only
        // loses its place to a copy of higher standing.
        let loser = if rows[index].price_status.standing() > rows[*kept].price_status.standing() {
            std::mem::replace(kept, index)
        } else {
            index
        };
        drop_at.push(loser);
    }

    // One note a journey, written once every copy has been seen: with
    // three copies a note written pair by pair names a price as kept that
    // the third copy then displaces. It names the cheapest copy the kept
    // one outranks, which is the quote a traveller might otherwise chase.
    for (key, kept) in &seen {
        let winner = &rows[*kept];
        let Some(loser) = drop_at
            .iter()
            .map(|index| &rows[*index])
            .filter(|row| itinerary_key(row).as_deref() == Some(key.as_str()))
            .filter(|row| row.price_status.standing() < winner.price_status.standing())
            .min_by(|a, b| a.price.total_cmp(&b.price))
        else {
            continue;
        };
        let article = |status: PriceStatus| match status {
            PriceStatus::Approximate | PriceStatus::Unconfirmed => "an",
            PriceStatus::Bookable | PriceStatus::Live => "a",
        };
        let kept_for = if winner.price_status.is_bookable() {
            "the price that can be paid"
        } else {
            "the firmer of the two prices"
        };
        // Only a quote that is in fact cheaper is a reason to look further.
        let chase = if loser.price < winner.price {
            "; mention the cheaper quote only as a reason to check the airline directly"
        } else {
            ""
        };
        notes.push(format!(
            "{} is quoted at {:.2} {currency} by {} as {} {} fare and {:.2} \
             {currency} by {} as {} {} one — the same flights, so it is listed once at \
             {kept_for}{chase}",
            winner.airline,
            loser.price,
            provider(loser.source),
            article(loser.price_status),
            loser.price_status.word(),
            winner.price,
            provider(winner.source),
            article(winner.price_status),
            winner.price_status.word(),
        ));
    }

    drop_at.sort_unstable();
    drop_at.dedup();
    for index in drop_at.into_iter().rev() {
        rows.remove(index);
    }
}

/// One copy of each journey: the one of highest standing, and the cheaper
/// of two that stand alike. For a caller that picks one fare and shows no
/// list, so that a quote which cannot be paid never stands in for a copy
/// of the same flights that can.
pub(crate) fn firmest_copies(flights: Vec<Flight>) -> Vec<Flight> {
    let mut kept: Vec<Flight> = Vec::new();
    for flight in flights {
        let twin = itinerary_key(&flight)
            .and_then(|key| kept.iter().position(|other| itinerary_key(other).as_deref() == Some(key.as_str())));
        match twin {
            Some(at) => {
                let (new, old) = (&flight, &kept[at]);
                let firmer = new.price_status.standing() > old.price_status.standing();
                let alike = new.price_status.standing() == old.price_status.standing();
                if firmer || (alike && new.price < old.price) {
                    kept[at] = flight;
                }
            }
            None => kept.push(flight),
        }
    }
    kept
}

/// What makes two offers the same journey: the marketing flight numbers, in
/// order, with the day each leg leaves. Same flights on another date are a
/// different option, and so are different flights on the same date.
fn itinerary_key(flight: &Flight) -> Option<String> {
    if flight.legs.is_empty() || flight.legs.iter().all(|l| l.flights.is_empty()) {
        return None;
    }
    Some(
        flight
            .legs
            .iter()
            .map(|l| {
                format!(
                    "{}@{}",
                    l.flights.join("-"),
                    // The date alone: the same flight number leaves at the
                    // same time, and providers round differently.
                    l.departing_at_local.split('T').next().unwrap_or_default()
                )
            })
            .collect::<Vec<_>>()
            .join("|"),
    )
}

/// Splits the ranked options into cheapest, fastest and balanced.
///
/// Assigned in that order, and never twice: an option already named as the
/// cheapest is not offered again as the quickest, because two headings over
/// one flight reads as two choices.
fn group(rows: &[Flight], notes: &mut Vec<String>) -> Picks {
    // Anything both dearer and slower than some other option is nobody's
    // pick; carrying it into a group only pads the answer.
    let worth_showing: Vec<&Flight> = rows.iter().filter(|f| !is_dominated(f, rows)).collect();

    let mut by_price = worth_showing.clone();
    by_price.sort_by(|a, b| a.price.total_cmp(&b.price).then_with(|| a.offer_id.cmp(&b.offer_id)));

    let mut by_time: Vec<&Flight> =
        worth_showing.iter().copied().filter(|f| f.total_minutes.is_some()).collect();
    by_time.sort_by(|a, b| {
        a.total_minutes.cmp(&b.total_minutes).then_with(|| a.offer_id.cmp(&b.offer_id))
    });

    // Price and duration mean nothing to each other until both are scaled
    // to the same range; then the best compromise is the point nearest the
    // corner where both are at their best.
    let (min_price, price_span) = span(by_time.iter().map(|f| f.price));
    let (min_time, time_span) = span(by_time.iter().filter_map(|f| f.total_minutes).map(f64::from));
    let distance = |f: &Flight| {
        let p = (f.price - min_price) / price_span;
        let t = (f64::from(f.total_minutes.unwrap_or_default()) - min_time) / time_span;
        (p * p + t * t).sqrt()
    };
    // A compromise only earns the heading if it is genuinely closer to
    // ideal than either extreme. Measured live: an option 113 dearer than
    // the cheapest for 25 minutes saved is on the trade-off curve and is
    // still nobody's choice — it was being shown only because it was what
    // remained once the other groups were filled.
    // The cheapest that states a duration: one that does not has no place
    // on this scale, and read as zero minutes it would pass for nearly
    // ideal and leave nothing able to beat it.
    let extremes = by_price
        .iter()
        .find(|f| f.total_minutes.is_some())
        .map(|f| distance(f))
        .into_iter()
        .chain(by_time.first().map(|f| distance(f)))
        .fold(f64::MAX, f64::min);
    let mut by_balance: Vec<&Flight> =
        by_time.iter().copied().filter(|f| distance(f) < extremes).collect();
    by_balance.sort_by(|a, b| {
        distance(a).total_cmp(&distance(b)).then_with(|| a.offer_id.cmp(&b.offer_id))
    });

    if let (Some(cheapest), Some(quickest)) = (by_price.first(), by_time.first()) {
        if cheapest.offer_id == quickest.offer_id {
            notes.push(
                "the cheapest option is also the quickest, so it is listed once — say that, \
                 because it makes the other groups a comparison rather than a choice"
                    .to_string(),
            );
        }
    }

    // Each group gets its defining option before any group gets a second,
    // or the cheapest pair would swallow whatever the balanced pick should
    // have been.
    let mut picks = Picks::default();
    let mut taken: Vec<String> = Vec::new();
    for _ in 0..PER_GROUP {
        for (candidates, into) in [
            (&by_price, &mut picks.cheapest),
            (&by_time, &mut picks.fastest),
            (&by_balance, &mut picks.balanced),
        ] {
            if let Some(next) =
                candidates.iter().find(|f| !taken.contains(&f.offer_id))
            {
                taken.push(next.offer_id.clone());
                into.push((*next).clone());
            }
        }
    }
    picks
}

/// Whether some other option beats this one on both counts at once.
///
/// Only comparable when both state a duration: an offer that does not say
/// how long it takes cannot be ruled out on speed, so it stays.
fn is_dominated(flight: &Flight, rows: &[Flight]) -> bool {
    let Some(minutes) = flight.total_minutes else { return false };
    rows.iter().any(|other| {
        let Some(other_minutes) = other.total_minutes else { return false };
        other.offer_id != flight.offer_id
            && other.price <= flight.price
            && other_minutes <= minutes
            && (other.price < flight.price || other_minutes < minutes)
    })
}

/// Smallest value and the span above it, with a floor so a set where every
/// value is identical divides by something rather than by zero.
fn span(values: impl Iterator<Item = f64>) -> (f64, f64) {
    let values: Vec<f64> = values.collect();
    let lo = values.iter().copied().fold(f64::MAX, f64::min);
    let hi = values.iter().copied().fold(f64::MIN, f64::max);
    (lo, (hi - lo).max(f64::EPSILON))
}

/// Who to name in a note. The provider is part of the claim: "approximate,
/// from Ignav" is checkable in a way that "approximate" alone is not.
fn provider(source: Source) -> &'static str {
    match source {
        Source::Duffel => "Duffel",
        Source::Ignav => "Ignav",
        Source::Nuitee => "Nuitee",
    }
}

/// The currency most offers are priced in. Ties keep the one seen first, so
/// the same response always ranks the same way.
///
/// `pub(crate)` rather than private: trip finalisation reuses this to pick a
/// currency to report a single-ticket price in, for the same reason `rank`
/// needs it here — a mixed-currency response must not be reduced to a global
/// minimum, which would just reward whichever unit happens to be smallest.
pub(crate) fn dominant_currency(flights: &[Flight]) -> Option<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for f in flights {
        match counts.iter_mut().find(|(c, _)| *c == f.currency) {
            Some((_, n)) => *n += 1,
            None => counts.push((f.currency.clone(), 1)),
        }
    }
    counts
        .into_iter()
        .reduce(|best, cur| if cur.1 > best.1 { cur } else { best })
        .map(|(c, _)| c)
}

/// Minutes as a traveller reads them: "9h", "1h 25m", "45m".
pub(crate) fn human_duration(minutes: u32) -> String {
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m}m"),
        (h, 0) => format!("{h}h"),
        (h, m) => format!("{h}h {m}m"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flight(id: &str, price: f64, currency: &str, minutes: Option<u32>) -> Flight {
        Flight {
            offer_id: id.to_string(),
            source: Source::Duffel,
            price_status: PriceStatus::Bookable,
            self_transfer: false,
            airline: "KLM".to_string(),
            price,
            currency: currency.to_string(),
            legs: Vec::new(),
            total_minutes: minutes,
            total_duration: minutes.map(human_duration),
            checked_bags: None,
            carry_on_bags: None,
            expires_at: None,
        }
    }

    #[test]
    fn the_cheapest_offer_wins_and_rows_run_cheapest_first() {
        let ranked = rank(vec![
            flight("c", 1000.00, "EUR", Some(200)),
            flight("a", 62.19, "EUR", Some(400)),
            flight("b", 184.00, "EUR", Some(300)),
        ])
        .unwrap();
        assert_eq!(ranked.cheapest.offer_id, "a");
        assert_eq!(ranked.currency, "EUR");
        assert_eq!(
            ranked.rows.iter().map(|f| f.offer_id.as_str()).collect::<Vec<_>>(),
            vec!["a", "b", "c"]
        );
    }

    #[test]
    fn the_fastest_is_by_time_and_ignores_offers_that_state_none() {
        let ranked = rank(vec![
            flight("slow", 100.0, "EUR", Some(600)),
            flight("quick", 300.0, "EUR", Some(140)),
            // No duration must not read as zero minutes and win.
            flight("unknown", 90.0, "EUR", None),
        ])
        .unwrap();
        assert_eq!(ranked.cheapest.offer_id, "unknown");
        assert_eq!(ranked.fastest.unwrap().offer_id, "quick");
    }

    #[test]
    fn with_no_durations_at_all_there_is_no_fastest() {
        let ranked = rank(vec![flight("a", 100.0, "EUR", None)]).unwrap();
        assert_eq!(ranked.fastest, None);
    }

    #[test]
    fn a_cheapest_that_costs_hours_more_is_called_out() {
        let ranked = rank(vec![
            flight("cheap", 100.0, "EUR", Some(700)),
            flight("quick", 130.0, "EUR", Some(160)),
        ])
        .unwrap();
        // 9h longer for EUR 30: the reader should be told, not left to
        // discover it in the times.
        assert!(
            ranked.notes.iter().any(|n| n.contains("9h") && n.contains("30")),
            "expected a slower-cheapest note, got: {:?}",
            ranked.notes
        );

        // A modest difference is not worth a note.
        let ranked = rank(vec![
            flight("cheap", 100.0, "EUR", Some(200)),
            flight("quick", 130.0, "EUR", Some(160)),
        ])
        .unwrap();
        assert!(ranked.notes.is_empty(), "got: {:?}", ranked.notes);
    }

    #[test]
    fn offers_in_another_currency_are_dropped_rather_than_compared() {
        // Comparing 60 GBP against 100 EUR by their numbers is how a dearer
        // flight would win.
        let ranked = rank(vec![
            flight("eur1", 100.0, "EUR", Some(200)),
            flight("eur2", 120.0, "EUR", Some(180)),
            flight("gbp", 60.0, "GBP", Some(190)),
        ])
        .unwrap();
        assert_eq!(ranked.currency, "EUR");
        assert_eq!(ranked.cheapest.offer_id, "eur1");
        assert!(ranked.rows.iter().all(|f| f.currency == "EUR"));
        assert!(
            ranked.notes.iter().any(|n| n.contains("GBP")),
            "the dropped currency must be mentioned, got: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn a_cheapest_with_no_baggage_against_a_fare_that_has_it_is_called_out() {
        // Measured live on AMS-LIS: Transavia at 143.25 with no bags at all,
        // British Airways at 156.20 with one checked and one cabin bag. The
        // 13 EUR gap is not the real gap, and a hold bag costs more than it
        // at the airport. This is the 3-pack-versus-single-bottle mistake
        // wearing a different hat.
        let mut cheap = flight("budget", 143.25, "EUR", Some(365));
        cheap.checked_bags = Some(0);
        cheap.carry_on_bags = Some(0);
        let mut full = flight("flag", 156.20, "EUR", Some(364));
        full.checked_bags = Some(1);
        full.carry_on_bags = Some(1);

        let notes = rank(vec![cheap, full]).unwrap().notes;
        assert!(
            notes.iter().any(|n| n.contains("bag")),
            "expected a baggage note, got: {notes:?}"
        );

        // Both without bags is not a difference worth a note. Other notes
        // may fire here, so this asks only about baggage.
        let mut a = flight("a", 100.0, "EUR", Some(200));
        a.checked_bags = Some(0);
        let mut b = flight("b", 120.0, "EUR", Some(200));
        b.checked_bags = Some(0);
        let notes = rank(vec![a, b]).unwrap().notes;
        assert!(!notes.iter().any(|n| n.contains("bag")), "got: {notes:?}");

        // Nor is an offer that simply did not say.
        let mut a = flight("a", 100.0, "EUR", Some(200));
        a.checked_bags = None;
        let b = flight("b", 120.0, "EUR", Some(200));
        let notes = rank(vec![a, b]).unwrap().notes;
        assert!(!notes.iter().any(|n| n.contains("bag")), "got: {notes:?}");
    }

    #[test]
    fn a_live_price_is_not_a_bookable_one() {
        assert!(!PriceStatus::Live.is_bookable());
        assert!(PriceStatus::Bookable.standing() > PriceStatus::Live.standing());
        assert!(PriceStatus::Live.standing() > PriceStatus::Approximate.standing());
        assert!(PriceStatus::Approximate.standing() > PriceStatus::Unconfirmed.standing());
    }

    fn live(id: &str, price: f64) -> Flight {
        let mut f = flight(id, price, "EUR", Some(300));
        f.source = Source::Nuitee;
        f.price_status = PriceStatus::Live;
        f
    }

    #[test]
    fn of_two_copies_of_a_journey_the_one_of_higher_standing_is_kept() {
        // The same flights from Ignav at 90 and from Nuitee at 100: the
        // live one stays, at 100, and a note names the cheaper quote.
        let cheap = with_leg(approximate("i", 90.0), &["HV5955"], "2026-09-15T16:50:00");
        let firmer = with_leg(live("n", 100.0), &["HV5955"], "2026-09-15T16:50:00");
        let ranked = rank(vec![cheap, firmer]).unwrap();
        let all = ranked.picks.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].source, Source::Nuitee);
        let note = ranked.notes.iter().find(|n| n.contains("90.00")).expect("a note on the cheaper quote");
        assert!(note.contains("an approximate fare") && note.contains("a live one"), "{note}");
        assert!(!note.contains("can be paid"), "neither copy is payable: {note}");
    }

    #[test]
    fn a_bookable_copy_outlasts_a_cheaper_live_one() {
        let cheap = with_leg(live("n", 90.0), &["KL1693"], "2026-09-15T10:00:00");
        let sure = with_leg(flight("d", 100.0, "EUR", Some(300)), &["KL1693"], "2026-09-15T10:00:00");
        let ranked = rank(vec![cheap, sure]).unwrap();
        let all = ranked.picks.all();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].source, Source::Duffel);
        assert!(ranked.notes.iter().any(|n| n.contains("a live fare") && n.contains("can be paid")), "{:?}", ranked.notes);
    }

    #[test]
    fn three_copies_of_a_journey_leave_one_row_and_one_true_note() {
        // Ignav 90, Nuitee 95, Duffel 100, all the same flights. The row is
        // Duffel's, and the one note names what was kept and the cheapest
        // quote it outranks; nothing says the journey is listed at 95.
        let copies = vec![
            with_leg(approximate("i", 90.0), &["KL1693"], "2026-09-15T10:00:00"),
            with_leg(live("n", 95.0), &["KL1693"], "2026-09-15T10:00:00"),
            with_leg(flight("d", 100.0, "EUR", Some(300)), &["KL1693"], "2026-09-15T10:00:00"),
        ];
        let firmest = firmest_copies(copies.clone());
        assert_eq!(firmest.len(), 1);
        assert_eq!(firmest[0].source, Source::Duffel);

        let ranked = rank(copies).unwrap();
        assert_eq!(ranked.picks.all().len(), 1);
        let same: Vec<&String> = ranked.notes.iter().filter(|n| n.contains("the same flights")).collect();
        assert_eq!(same.len(), 1, "{same:?}");
        assert!(same[0].contains("90.00") && same[0].contains("100.00") && same[0].contains("can be paid"), "{same:?}");
        assert!(!same[0].contains("95.00"), "{same:?}");
    }

    #[test]
    fn of_two_copies_that_stand_alike_the_cheaper_is_kept_and_nothing_is_said() {
        let dear = with_leg(approximate("a", 120.0), &["HV1"], "2026-09-15T08:00:00");
        let cheap = with_leg(approximate("b", 110.0), &["HV1"], "2026-09-15T08:00:00");
        let firmest = firmest_copies(vec![dear.clone(), cheap.clone()]);
        assert_eq!(firmest.len(), 1);
        assert_eq!(firmest[0].offer_id, "b");
        let ranked = rank(vec![dear, cheap]).unwrap();
        assert!(!ranked.notes.iter().any(|n| n.contains("the same flights")), "{:?}", ranked.notes);
    }

    #[test]
    fn a_live_fare_under_a_bookable_one_is_called_out_as_an_approximate_one_is() {
        let cheap = with_leg(live("n", 80.0), &["HV1"], "2026-09-15T08:00:00");
        let sure = with_leg(flight("d", 120.0, "EUR", Some(310)), &["KL2"], "2026-09-15T09:00:00");
        let ranked = rank(vec![cheap, sure]).unwrap();
        let note = ranked.notes.iter().find(|n| n.contains("live Nuitee price")).expect("a note on the live price");
        assert!(note.contains("from 80.00 EUR") && note.contains("120.00"), "{note}");
    }

    #[test]
    fn the_set_of_providers_names_the_ones_it_has() {
        assert!(!Providers::default().any());
        assert_eq!(Providers::default().names(), "");
        let nuitee = crate::tools::nuitee::NuiteeClient::new(reqwest::Client::new(), "k".into(), "http://x".into());
        let only = Providers { nuitee: Some(&nuitee), ..Providers::default() };
        assert!(only.any());
        assert_eq!(only.names(), "nuitee");
    }

    fn approximate(id: &str, price: f64) -> Flight {
        let mut f = flight(id, price, "EUR", Some(300));
        f.source = Source::Ignav;
        f.price_status = PriceStatus::Approximate;
        f.airline = "Ryanair".to_string();
        f
    }

    /// A leg on the given flights, so duplicates can be built by identity
    /// rather than by hoping two literals match.
    fn with_leg(mut f: Flight, flights: &[&str], departs: &str) -> Flight {
        f.legs = vec![Leg {
            origin: "AMS".into(),
            destination: "HKG".into(),
            departing_at_local: departs.into(),
            arriving_at_local: "2026-09-14T09:00:00".into(),
            duration_minutes: Some(300),
            duration: Some("5h".into()),
            stops: 0,
            flights: flights.iter().map(|s| s.to_string()).collect(),
            connections: Vec::new(),
            itinerary: "AMS ✈ HKG".into(),
        }];
        f
    }

    #[test]
    fn the_same_flight_from_both_providers_is_shown_once() {
        // Measured in production: Etihad EY44/EY870 came back as "from EUR
        // 696" from Ignav and "EUR 696.71" from Duffel, with identical
        // strips, and both were listed — two of seven slots spent on one
        // itinerary. They are the same seats on the same aeroplane.
        let ignav = with_leg(approximate("ig", 696.00), &["EY44", "EY870"], "2026-09-13T10:25:00");
        let duffel =
            with_leg(flight("duf", 696.71, "EUR", Some(300)), &["EY44", "EY870"], "2026-09-13T10:25:00");

        let ranked = rank(vec![ignav, duffel]).unwrap();
        assert_eq!(ranked.rows.len(), 1, "one itinerary, one row");
        // The bookable one survives even though it costs more: a price
        // someone can actually pay beats a cheaper claim about one.
        assert_eq!(ranked.rows[0].offer_id, "duf");
        assert_eq!(ranked.cheapest.offer_id, "duf");
        assert!(
            ranked.notes.iter().any(|n| n.contains("696.00") && n.contains("696.71")),
            "the cheaper duplicate's price should still be mentioned, got: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn different_itineraries_on_the_same_flights_are_not_collapsed() {
        // Same flight numbers, different day: a real second option.
        let monday = with_leg(flight("mon", 500.0, "EUR", Some(300)), &["EY44"], "2026-09-13T10:25:00");
        let tuesday = with_leg(flight("tue", 520.0, "EUR", Some(300)), &["EY44"], "2026-09-14T10:25:00");
        assert_eq!(rank(vec![monday, tuesday]).unwrap().rows.len(), 2);

        // Different flights, same day: also two options.
        let a = with_leg(flight("a", 500.0, "EUR", Some(300)), &["EY44"], "2026-09-13T10:25:00");
        let b = with_leg(flight("b", 520.0, "EUR", Some(300)), &["KL887"], "2026-09-13T10:25:00");
        assert_eq!(rank(vec![a, b]).unwrap().rows.len(), 2);
    }

    #[test]
    fn two_approximate_duplicates_keep_the_cheaper_one() {
        // With nothing bookable to prefer, price decides.
        let dear = with_leg(approximate("dear", 720.0), &["EY44"], "2026-09-13T10:25:00");
        let cheap = with_leg(approximate("cheap", 690.0), &["EY44"], "2026-09-13T10:25:00");
        let ranked = rank(vec![dear, cheap]).unwrap();
        assert_eq!(ranked.rows.len(), 1);
        assert_eq!(ranked.rows[0].offer_id, "cheap");
    }

    #[test]
    fn a_flight_with_no_legs_is_never_treated_as_a_duplicate_of_another() {
        // Two offers that state no itinerary at all have nothing in common
        // to match on; collapsing them would hide a real option.
        let a = flight("a", 100.0, "EUR", Some(200));
        let b = flight("b", 120.0, "EUR", Some(200));
        assert_eq!(rank(vec![a, b]).unwrap().rows.len(), 2);
    }

    #[test]
    fn an_approximate_price_undercutting_a_bookable_one_is_called_out() {
        // The merged list is ranked on price, so a "from EUR 180" can sit
        // above a EUR 220 anyone can actually pay. That is the carousel
        // price and the 3-pack-versus-single trap wearing a third hat, and
        // the reply must not present it as simply "the cheapest".
        let ranked = rank(vec![
            approximate("ig", 180.0),
            flight("duffel", 220.0, "EUR", Some(280)),
        ])
        .unwrap();

        assert_eq!(ranked.cheapest.offer_id, "ig");
        assert!(
            ranked.notes.iter().any(|n| n.contains("180") && n.contains("220")),
            "the note must name both prices so the gap is visible, got: {:?}",
            ranked.notes
        );
        assert!(
            ranked.notes.iter().any(|n| n.to_lowercase().contains("approximate")),
            "got: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn a_bookable_cheapest_needs_no_such_warning() {
        let ranked = rank(vec![
            flight("duffel", 180.0, "EUR", Some(280)),
            approximate("ig", 220.0),
        ])
        .unwrap();
        assert_eq!(ranked.cheapest.offer_id, "duffel");
        assert!(
            !ranked.notes.iter().any(|n| n.to_lowercase().contains("approximate")),
            "nothing to warn about, got: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn an_all_approximate_result_says_so_once_rather_than_comparing_against_nothing() {
        // With no bookable option in the set there is no gap to quantify,
        // but the reply still must not quote these as prices.
        let ranked = rank(vec![approximate("a", 180.0), approximate("b", 200.0)]).unwrap();
        assert!(
            ranked.notes.iter().any(|n| n.to_lowercase().contains("approximate")),
            "got: {:?}",
            ranked.notes
        );
        assert!(
            !ranked.notes.iter().any(|n| n.contains("200")),
            "no bookable price to compare against, so no comparison: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn a_self_transfer_option_is_flagged_wherever_it_lands_in_the_ranking() {
        let mut cheap = approximate("split", 150.0);
        cheap.self_transfer = true;
        let ranked = rank(vec![cheap, flight("duffel", 300.0, "EUR", Some(280))]).unwrap();
        assert!(
            ranked.notes.iter().any(|n| n.contains("separate tickets")),
            "got: {:?}",
            ranked.notes
        );
    }

    /// A flight at a given price and duration, with a leg so it is a
    /// distinct itinerary rather than a duplicate.
    fn option(id: &str, price: f64, minutes: u32) -> Flight {
        with_leg(flight(id, price, "EUR", Some(minutes)), &[id], "2026-09-13T10:00:00")
    }

    #[test]
    fn options_arrive_grouped_as_cheapest_fastest_and_balanced() {
        // A flat list of seven makes the reader do the comparing. Three
        // small groups answer the question people actually have: what is
        // cheap, what is quick, and what is neither compromise.
        let ranked = rank(vec![
            option("cheap", 400.0, 2000),  // cheapest, and very slow
            option("quick", 900.0, 600),   // fastest, and dear
            option("middle", 500.0, 700),  // the knee: near both
            option("dull", 850.0, 1900),   // dear and slow: nobody's pick
        ])
        .unwrap();

        assert_eq!(ids(&ranked.picks.cheapest), vec!["cheap"]);
        assert_eq!(ids(&ranked.picks.fastest), vec!["quick"]);
        assert_eq!(
            ids(&ranked.picks.balanced),
            vec!["middle"],
            "the balanced pick is the one closest to being both, not the median price"
        );
        // Nothing dominated on both counts should surface at all.
        assert!(!ids(&ranked.picks.balanced).contains(&"dull"));
    }

    #[test]
    fn a_balanced_pick_has_to_beat_both_extremes_or_there_is_none() {
        // Measured live on AMS-HKG: Etihad 696 in 34h15m, Lufthansa 897 in
        // 30h40m, Air France 809 in 33h50m. The Air France fare is a
        // genuine trade-off point, but it costs 113 more than the cheapest
        // to save 25 minutes — nobody's idea of the sensible middle. It was
        // being shown as "Best balance" purely because it was what remained
        // after the other two groups were filled.
        let ranked = rank(vec![
            option("etihad", 696.0, 2055),
            option("lufthansa", 897.0, 1840),
            option("airfrance", 809.0, 2030),
        ])
        .unwrap();

        assert_eq!(ranked.picks.cheapest.first().map(|f| f.offer_id.as_str()), Some("etihad"));
        assert_eq!(ranked.picks.fastest.first().map(|f| f.offer_id.as_str()), Some("lufthansa"));
        assert!(
            ranked.picks.balanced.is_empty(),
            "no middle ground worth the name, so the heading should not appear: {:?}",
            ids(&ranked.picks.balanced)
        );
        // Listing it as the second-cheapest is fine — that is what it is.
        // Calling it the best balance was the lie.
        assert!(ids(&ranked.picks.cheapest).contains(&"airfrance"));
    }

    #[test]
    fn a_cheapest_that_states_no_duration_does_not_decide_the_balance() {
        // The cheapest row of all says nothing of how long it takes. Read
        // as zero minutes it scored as nearly ideal, and the real middle
        // ground could not beat it: the heading vanished.
        let ranked = rank(vec![
            with_leg(flight("unknown", 95.0, "EUR", None), &["unknown"], "2026-09-13T10:00:00"),
            option("cheap", 100.0, 1000),
            option("quick", 300.0, 100),
            option("middle", 150.0, 200),
        ])
        .unwrap();

        assert_eq!(ranked.picks.cheapest.first().map(|f| f.offer_id.as_str()), Some("unknown"));
        assert_eq!(ids(&ranked.picks.balanced), vec!["middle"]);
    }

    /// One real search, with the count at every stage of the ranking.
    /// `DUFFEL_API_KEY=… IGNAV_API_KEY=… FUNNEL=AMS-HKG cargo test -p scout-core --lib live_funnel -- --ignored --nocapture`
    #[tokio::test]
    #[ignore = "reaches Duffel and Ignav and needs their keys"]
    async fn live_funnel_of_one_search() {
        let route = std::env::var("FUNNEL").unwrap_or_else(|_| "AMS-HKG".to_string());
        let (origin, destination) = route.split_once('-').expect("FUNNEL=AMS-HKG");
        let on = |days: i64| (chrono::Utc::now().date_naive() + chrono::Duration::days(days)).format("%Y-%m-%d").to_string();
        let duffel = std::env::var("DUFFEL_API_KEY")
            .ok()
            .map(|k| DuffelClient::new(reqwest::Client::new(), k, DUFFEL_API_BASE.to_string()));
        let ignav = std::env::var("IGNAV_API_KEY").ok().map(|k| {
            crate::tools::ignav::IgnavClient::new(reqwest::Client::new(), k, crate::tools::ignav::IGNAV_API_BASE.to_string())
                .with_market("NL")
        });
        let query = FlightQuery {
            origin: origin.to_string(),
            destination: destination.to_string(),
            departure_date: on(60),
            return_date: Some(on(74)),
            adults: Some(1),
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        };
        let began = std::time::Instant::now();
        let providers = Providers { duffel: duffel.as_ref(), ignav: ignav.as_ref(), nuitee: None };
        let (flights, partial) = merged_search_noting(providers, &query).await.unwrap();
        println!("{route} {} / {} in {:?}, partial {partial}", query.departure_date, on(74), began.elapsed());
        for source in [Source::Duffel, Source::Ignav] {
            println!("  raw from {}: {}", provider(source), flights.iter().filter(|f| f.source == source).count());
        }
        println!("raw: {}", flights.len());
        let currency = dominant_currency(&flights).unwrap();
        let mut rows: Vec<Flight> = flights.iter().filter(|f| f.currency == currency).cloned().collect();
        println!("in {currency}: {}", rows.len());
        rows.sort_by(|a, b| a.price.total_cmp(&b.price));
        dedupe_itineraries(&mut rows, &mut Vec::new(), &currency);
        println!("one row per journey: {}", rows.len());
        println!("undominated: {}", rows.iter().filter(|f| !is_dominated(f, &rows)).count());
        // What a tap on a priority would be answered with, from the same
        // offers: how many are kept for it, and the message for each.
        let kept = crate::tools::priority::undominated(rows.clone());
        println!("undominated on price, time, stops and hours: {}", kept.len());
        // Each contender's four costs, so another weight can be tried on
        // paper without another search.
        if let Some(set) = crate::tools::priority::anchors(&kept) {
            for f in &kept {
                let c = crate::tools::priority::costs(f, set);
                println!(
                    "cost|{}|{:.2}|{}|{:?}|{:.4}|{:.4}|{:.4}|{:.4}",
                    f.airline,
                    f.price,
                    f.total_minutes.unwrap_or(0),
                    f.price_status,
                    c.price,
                    c.time,
                    c.stops,
                    c.hours
                );
            }
        }
        for priority in crate::tools::priority::Priority::ALL {
            if let Some(picks) = crate::tools::priority::rank_for(&kept, priority) {
                println!("----\n{}", crate::tools::priority_text::render(&picks));
            }
        }
        println!("----");
        let ranked = rank(flights).unwrap();
        let picks = &ranked.picks;
        println!("picked: {}", picks.cheapest.len() + picks.fastest.len() + picks.balanced.len());
        for (heading, group) in [("Cheapest", &picks.cheapest), ("Fastest", &picks.fastest), ("Best balance", &picks.balanced)] {
            for f in group {
                let stops: Vec<String> = f.legs.iter().map(|l| l.stops.to_string()).collect();
                println!(
                    "| {heading} | {} | {} | {:.2} {} | {} | {} | {:?} | {} |",
                    f.airline,
                    f.legs.iter().map(|l| l.flights.join("/")).collect::<Vec<_>>().join(" + "),
                    f.price,
                    f.currency,
                    f.total_minutes.map(human_duration).unwrap_or_default(),
                    stops.join("+"),
                    f.price_status,
                    provider(f.source),
                );
            }
        }
        for note in &ranked.notes {
            println!("note: {note}");
        }
    }

    #[test]
    fn at_one_price_the_cheapest_named_is_the_one_the_picks_show() {
        let ranked = rank(vec![
            option("slow-twin", 616.67, 3040),
            option("twin", 616.67, 2210),
            option("quick", 1272.96, 1565),
        ])
        .unwrap();

        assert_eq!(ranked.cheapest.offer_id, "twin");
        assert_eq!(ranked.picks.cheapest.first().map(|f| f.offer_id.as_str()), Some("twin"));
        assert!(
            ranked.notes.iter().any(|n| n.contains("takes 10h 45m longer")),
            "the note is about the flight under the heading: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn with_a_saved_priority_the_picks_lead_with_best_for_you() {
        use crate::tools::priority::Priority;
        let stops = |mut f: Flight, n: u32| {
            f.legs[0].stops = n;
            f
        };
        let rows = || {
            vec![
                // One-ways here, so one stop is the whole 0.5 that a stop
                // each way is on a return. The return in the spec's table
                // is pinned where the scoring lives, in `priority`.
                stops(option("cheap", 616.67, 2210), 1),
                stops(option("swiss", 814.30, 1865), 1),
                stops(option("nonstop", 1272.96, 1565), 0),
                stops(option("half", 870.0, 1745), 1),
            ]
        };

        let ranked = rank_with(rows(), Some(Priority::FewerStops)).unwrap();
        assert_eq!(ids(&ranked.picks.best_for_you).first(), Some(&"nonstop"));
        assert_eq!(ranked.picks.best_for_you.len(), 3);
        assert!(ranked.picks.cheapest.len() <= 1 && ranked.picks.fastest.len() <= 1);
        assert!(ranked.picks.balanced.is_empty());
        let mut shown: Vec<String> = ranked.picks.all().into_iter().map(|f| f.offer_id).collect();
        shown.sort_unstable();
        let before = shown.len();
        shown.dedup();
        assert_eq!(shown.len(), before, "nothing is shown twice");
        // An anchor is the true extreme or it is absent: the cheapest and
        // the quickest are both among the best three here, so neither
        // heading is drawn and the fourth fare is not dressed up as one.
        assert!(ranked.picks.cheapest.iter().all(|f| f.offer_id == "cheap"));
        assert!(ranked.picks.fastest.iter().all(|f| f.offer_id == "nonstop"));
        assert!(
            ranked.notes.iter().any(|n| n.contains("ranked for fewer stops")),
            "the reply is told what it was ranked for: {:?}",
            ranked.notes
        );

        // With no priority, nothing about the old answer moves.
        let plain = rank_with(rows(), None).unwrap();
        assert_eq!(plain, rank(rows()).unwrap());
        assert!(plain.picks.best_for_you.is_empty());
        assert!(!serde_json::to_string(&plain.picks).unwrap().contains("best_for_you"));
    }

    #[test]
    fn a_saved_priority_ranks_only_what_nothing_else_beats_on_every_count() {
        use crate::tools::priority::Priority;
        // `twin` is dearer and slower than `a` and no better on stops or
        // hours. A tap would never show it, so a search must not either.
        let ranked = rank_with(
            vec![option("a", 500.0, 600), option("twin", 505.0, 605), option("b", 300.0, 900), option("c", 400.0, 700)],
            Some(Priority::Faster),
        )
        .unwrap();
        let shown = ranked.picks.all();
        assert!(shown.iter().all(|f| f.offer_id != "twin"), "{:?}", ids(&shown));
        assert_eq!(shown.len(), 3, "the three that are each best at something");
    }

    #[test]
    fn no_option_appears_in_two_groups() {
        // Repeating one flight under two headings reads as two choices.
        let ranked = rank(vec![
            option("a", 400.0, 600),
            option("b", 450.0, 650),
            option("c", 500.0, 700),
            option("d", 900.0, 1800),
        ])
        .unwrap();

        let mut all: Vec<&str> = ranked
            .picks
            .cheapest
            .iter()
            .chain(&ranked.picks.fastest)
            .chain(&ranked.picks.balanced)
            .map(|f| f.offer_id.as_str())
            .collect();
        let before = all.len();
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), before, "an option was listed under two headings");
    }

    #[test]
    fn each_group_holds_at_most_two() {
        let many: Vec<Flight> = (0..12)
            .map(|i| option(&format!("o{i}"), 400.0 + i as f64 * 10.0, 600 + i * 90))
            .collect();
        let picks = rank(many).unwrap().picks;
        assert!(picks.cheapest.len() <= 2 && !picks.cheapest.is_empty());
        assert!(picks.fastest.len() <= 2);
        assert!(picks.balanced.len() <= 2);
    }

    #[test]
    fn one_option_that_is_both_cheapest_and_quickest_is_said_once_and_named() {
        // Presenting it twice would invent a choice; not saying it is both
        // would hide the best fact in the whole answer.
        let ranked = rank(vec![option("best", 400.0, 600), option("worse", 900.0, 1800)]).unwrap();
        assert_eq!(ids(&ranked.picks.cheapest), vec!["best"]);
        assert!(!ids(&ranked.picks.fastest).contains(&"best"));
        assert!(
            ranked.notes.iter().any(|n| n.contains("also the quickest")),
            "got: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn without_durations_there_is_nothing_to_balance_against() {
        // Grouping by speed needs a speed. Cheapest still works.
        let ranked = rank(vec![
            with_leg(flight("a", 400.0, "EUR", None), &["a"], "2026-09-13T10:00:00"),
            with_leg(flight("b", 500.0, "EUR", None), &["b"], "2026-09-13T10:00:00"),
        ])
        .unwrap();
        assert_eq!(ids(&ranked.picks.cheapest), vec!["a", "b"]);
        assert!(ranked.picks.fastest.is_empty());
        assert!(ranked.picks.balanced.is_empty());
    }

    fn ids(flights: &[Flight]) -> Vec<&str> {
        flights.iter().map(|f| f.offer_id.as_str()).collect()
    }

    #[test]
    fn rows_are_capped_but_the_count_is_stated() {
        let many: Vec<Flight> = (0..9)
            .map(|i| flight(&format!("o{i}"), 100.0 + i as f64, "EUR", Some(200)))
            .collect();
        let ranked = rank(many).unwrap();
        assert_eq!(ranked.rows.len(), ROW_CAP);
        assert!(
            ranked.notes.iter().any(|n| n.contains('9')),
            "a truncated set must say how many there were, got: {:?}",
            ranked.notes
        );
    }

    #[test]
    fn the_quickest_flight_is_a_fastest_pick_though_it_is_not_among_the_seven_cheapest() {
        // Eight connecting flights, each a little dearer and a little
        // quicker than the last, and one direct flight dearer than all of
        // them. The seven cheapest do not hold it.
        let mut many: Vec<Flight> =
            (0..8u32).map(|i| option(&format!("slow{i}"), 100.0 + 10.0 * f64::from(i), 900 - 10 * i)).collect();
        many.push(option("direct", 400.0, 180));

        let ranked = rank(many).unwrap();

        assert_eq!(ranked.fastest.as_ref().unwrap().offer_id, "direct");
        assert_eq!(ids(&ranked.picks.fastest)[0], "direct", "the flight named as the quickest is under Fastest");
        assert!(ranked.picks.all().iter().any(|f| f.offer_id == "direct"), "so it is remembered and can be booked");
        // The flat list is still the seven cheapest, and says of how many.
        assert_eq!(ranked.rows.len(), ROW_CAP);
        assert!(!ids(&ranked.rows).contains(&"direct"));
        assert_eq!(ranked.found, 9);
    }

    #[test]
    fn nothing_to_rank_is_none_rather_than_an_empty_shell() {
        assert!(rank(Vec::new()).is_none());
    }

    /// One segment, with the fields Duffel's own client types declare.
    fn segment(from: &str, to: &str, dep: &str, arr: &str, flight_no: &str, bags: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "origin": {"iata_code": from},
            "destination": {"iata_code": to},
            "departing_at": dep,
            "arriving_at": arr,
            "marketing_carrier": {"name": "KLM", "iata_code": "KL"},
            "marketing_carrier_flight_number": flight_no,
            "stops": [],
            "passengers": [{"cabin_class": "economy", "baggages": bags}]
        })
    }

    fn one_bag_each() -> serde_json::Value {
        serde_json::json!([
            {"type": "carry_on", "quantity": 1},
            {"type": "checked", "quantity": 1}
        ])
    }

    #[test]
    fn a_duffel_offer_is_marked_bookable_because_that_is_what_makes_it_different() {
        // Once a second provider's approximate fares sit in the same list,
        // "where did this price come from and can I actually pay it" has to
        // travel with every row rather than be inferred from context.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_1", "total_amount": "184.30", "total_currency": "EUR",
            "owner": {"name": "KLM"}, "slices": []
        }]}})
        .to_string();

        let f = parse_offers(&body).unwrap().remove(0);
        assert_eq!(f.source, Source::Duffel);
        assert_eq!(f.price_status, PriceStatus::Bookable);
        assert!(!f.self_transfer, "Duffel sells one ticket, not two");
    }

    #[test]
    fn an_offer_becomes_a_flight_with_its_leg_intact() {
        let body = serde_json::json!({"data": {"id": "orq_1", "offers": [{
            "id": "off_1",
            "total_amount": "184.30",
            "total_currency": "EUR",
            "expires_at": "2026-09-01T10:32:00Z",
            "owner": {"name": "KLM", "iata_code": "KL"},
            "slices": [{
                "duration": "PT3H5M",
                "origin": {"iata_code": "AMS"},
                "destination": {"iata_code": "LIS"},
                "segments": [segment(
                    "AMS", "LIS",
                    "2026-09-14T09:15:00", "2026-09-14T11:20:00",
                    "1693", one_bag_each()
                )]
            }]
        }]}})
        .to_string();

        let flights = parse_offers(&body).unwrap();
        assert_eq!(flights.len(), 1);
        let f = &flights[0];
        assert_eq!(f.offer_id, "off_1");
        assert_eq!(f.airline, "KLM");
        assert_eq!(f.price, 184.30);
        assert_eq!(f.currency, "EUR");
        assert_eq!(f.total_minutes, Some(185));
        assert_eq!(f.checked_bags, Some(1));
        assert_eq!(f.carry_on_bags, Some(1));
        assert_eq!(f.expires_at.as_deref(), Some("2026-09-01T10:32:00Z"));
        assert_eq!(
            f.legs,
            vec![Leg {
                origin: "AMS".into(),
                destination: "LIS".into(),
                departing_at_local: "2026-09-14T09:15:00".into(),
                arriving_at_local: "2026-09-14T11:20:00".into(),
                duration_minutes: Some(185),
                duration: Some("3h 5m".into()),
                stops: 0,
                flights: vec!["KL1693".into()],
                connections: Vec::new(),
                itinerary: "AMS 09:15 14.09 ✈ LIS 11:20 14.09".into(),
            }]
        );
    }

    #[test]
    fn a_ready_made_duration_is_supplied_because_the_times_are_local() {
        // Measured live: LHR 10:03 -> JFK 13:01 is 2h58m on the clock and
        // 7h58m in the air. Duffel states each time in the local time of its
        // own airport with no offset, so subtracting them is five hours
        // wrong. Handing over the formatted duration means nothing
        // downstream has a reason to try.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_live",
            "total_amount": "218.99",
            "total_currency": "EUR",
            "owner": {"name": "American Airlines", "iata_code": "AA"},
            "slices": [{
                "duration": "PT7H58M",
                "origin": {"iata_code": "LHR"}, "destination": {"iata_code": "JFK"},
                "segments": [segment(
                    "LHR", "JFK",
                    "2026-09-14T10:03:00", "2026-09-14T13:01:00",
                    "10", one_bag_each()
                )]
            }]
        }]}})
        .to_string();

        let f = parse_offers(&body).unwrap().remove(0);
        assert_eq!(f.legs[0].duration.as_deref(), Some("7h 58m"));
        assert_eq!(f.total_duration.as_deref(), Some("7h 58m"));
        // The raw timestamps stay, but named for what they actually are.
        assert_eq!(f.legs[0].departing_at_local, "2026-09-14T10:03:00");
        assert_eq!(f.legs[0].arriving_at_local, "2026-09-14T13:01:00");
    }

    #[test]
    fn a_connection_is_one_leg_with_a_stop_not_two_legs() {
        // The traveller asked to get to Lisbon; changing at Paris is a
        // property of that journey, not a second journey.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_2",
            "total_amount": "142.00",
            "total_currency": "EUR",
            "owner": {"name": "Air France", "iata_code": "AF"},
            "slices": [{
                "duration": "PT6H40M",
                "origin": {"iata_code": "AMS"},
                "destination": {"iata_code": "LIS"},
                "segments": [
                    segment("AMS", "CDG", "2026-09-14T06:30:00", "2026-09-14T07:50:00", "1241", one_bag_each()),
                    segment("CDG", "LIS", "2026-09-14T10:15:00", "2026-09-14T12:10:00", "1024", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap()[0].legs[0].clone();
        assert_eq!(leg.origin, "AMS");
        assert_eq!(leg.destination, "LIS");
        assert_eq!(leg.departing_at_local, "2026-09-14T06:30:00");
        assert_eq!(leg.arriving_at_local, "2026-09-14T12:10:00");
        assert_eq!(leg.stops, 1);
        assert_eq!(leg.flights, vec!["KL1241", "KL1024"]);
    }

    #[test]
    fn a_connection_states_its_airport_and_how_long_the_wait_is() {
        // Reported from a live chat: AMS-HKG on China Eastern came back as
        // two flight numbers and a total, so the reply could not say where
        // the change was or how long it lasted, and offered to go and look
        // it up elsewhere. Duffel sends both segments; the old leg() threw
        // their airports and times away.
        //
        // The layover arithmetic is safe where the journey arithmetic is
        // not: arrival and next departure are both local to the *same*
        // airport, so subtracting them is meaningful.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_mu",
            "total_amount": "612.00",
            "total_currency": "EUR",
            "owner": {"name": "China Eastern", "iata_code": "MU"},
            "slices": [{
                "duration": "PT20H35M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "HKG"},
                "segments": [
                    segment("AMS", "PVG", "2026-09-15T20:15:00", "2026-09-16T14:30:00", "0772", one_bag_each()),
                    segment("PVG", "HKG", "2026-09-16T17:50:00", "2026-09-16T20:35:00", "0505", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(leg.connections.len(), 1);
        let stop = &leg.connections[0];
        assert_eq!(stop.airport, "PVG");
        assert_eq!(stop.arriving_at_local, "2026-09-16T14:30:00");
        assert_eq!(stop.departing_at_local, "2026-09-16T17:50:00");
        assert_eq!(stop.layover.as_deref(), Some("3h 20m"));
        assert!(!stop.changes_airport);
    }

    #[test]
    fn a_leg_draws_itself_as_a_strip_the_reply_can_print_verbatim() {
        // Built in Rust and copied out unchanged, for the same reason the
        // ranking is: a model retyping departure times is a model that can
        // get one wrong.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_mu", "total_amount": "612.00", "total_currency": "EUR",
            "owner": {"name": "China Eastern", "iata_code": "MU"},
            "slices": [{
                "duration": "PT20H35M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "HKG"},
                "segments": [
                    segment("AMS", "PVG", "2026-09-15T20:15:00", "2026-09-16T14:30:00", "0772", one_bag_each()),
                    segment("PVG", "HKG", "2026-09-16T17:50:00", "2026-09-16T20:35:00", "0505", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(
            leg.itinerary,
            "AMS 20:15 15.09 ✈ PVG 3h 20m ✈ HKG 20:35 16.09"
        );
    }

    #[test]
    fn a_direct_flight_draws_as_a_single_hop() {
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_direct", "total_amount": "184.30", "total_currency": "EUR",
            "owner": {"name": "KLM", "iata_code": "KL"},
            "slices": [{
                "duration": "PT3H5M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                "segments": [segment("AMS", "LIS", "2026-09-14T09:15:00", "2026-09-14T11:20:00", "1693", one_bag_each())]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(leg.itinerary, "AMS 09:15 14.09 ✈ LIS 11:20 14.09");
    }

    #[test]
    fn two_connections_draw_as_two_waits() {
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_et", "total_amount": "604.05", "total_currency": "EUR",
            "owner": {"name": "Ethiopian Airlines", "iata_code": "ET"},
            "slices": [{
                "duration": "PT19H5M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "CPT"},
                "segments": [
                    segment("AMS", "ADD", "2026-10-12T17:55:00", "2026-10-13T01:40:00", "4365", one_bag_each()),
                    segment("ADD", "JNB", "2026-10-13T08:10:00", "2026-10-13T11:00:00", "0713", one_bag_each()),
                    segment("JNB", "CPT", "2026-10-13T11:55:00", "2026-10-13T13:00:00", "0845", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(
            leg.itinerary,
            "AMS 17:55 12.10 ✈ ADD 6h 30m ✈ JNB 55m ✈ CPT 13:00 13.10"
        );
    }

    #[test]
    fn a_strip_shows_both_airports_when_the_connection_moves_you() {
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_split", "total_amount": "200.00", "total_currency": "EUR",
            "owner": {"name": "Whoever", "iata_code": "ZZ"},
            "slices": [{
                "duration": "PT12H",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "DUB"},
                "segments": [
                    segment("AMS", "LHR", "2026-09-15T08:00:00", "2026-09-15T09:00:00", "1", one_bag_each()),
                    segment("LGW", "DUB", "2026-09-15T15:00:00", "2026-09-15T16:30:00", "2", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert!(
            leg.itinerary.contains("LHR/LGW"),
            "a change of airport must be visible in the strip, got: {}",
            leg.itinerary
        );
    }

    #[test]
    fn a_strip_leaves_out_what_the_offer_did_not_state() {
        // Half a timestamp is worse than none: it invites the reader to
        // assume the missing half.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_vague", "total_amount": "200.00", "total_currency": "EUR",
            "owner": {"name": "Whoever", "iata_code": "ZZ"},
            "slices": [{
                "duration": "PT12H",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "HKG"},
                "segments": [
                    {"origin": {"iata_code": "AMS"}, "destination": {"iata_code": "PVG"},
                     "marketing_carrier": {"iata_code": "MU"}, "marketing_carrier_flight_number": "772",
                     "stops": [], "passengers": [{"baggages": []}]},
                    segment("PVG", "HKG", "2026-09-16T17:50:00", "2026-09-16T20:35:00", "0505", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(leg.itinerary, "AMS ✈ PVG ✈ HKG 20:35 16.09");
    }

    #[test]
    fn a_layover_that_runs_past_midnight_is_still_counted_correctly() {
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_night",
            "total_amount": "300.00",
            "total_currency": "EUR",
            "owner": {"name": "Ethiopian Airlines", "iata_code": "ET"},
            "slices": [{
                "duration": "PT19H5M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "CPT"},
                "segments": [
                    segment("AMS", "ADD", "2026-10-12T17:55:00", "2026-10-13T01:40:00", "4365", one_bag_each()),
                    segment("ADD", "CPT", "2026-10-13T08:10:00", "2026-10-13T13:00:00", "0845", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(leg.connections[0].layover.as_deref(), Some("6h 30m"));
    }

    #[test]
    fn a_connection_that_changes_airport_is_flagged_because_you_carry_your_bags() {
        // Landing at LHR and leaving from LGW is a coach ride, not a walk
        // between gates, and no airline protects it.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_split",
            "total_amount": "200.00",
            "total_currency": "EUR",
            "owner": {"name": "Whoever", "iata_code": "ZZ"},
            "slices": [{
                "duration": "PT12H",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "DUB"},
                "segments": [
                    segment("AMS", "LHR", "2026-09-15T08:00:00", "2026-09-15T09:00:00", "1", one_bag_each()),
                    segment("LGW", "DUB", "2026-09-15T15:00:00", "2026-09-15T16:30:00", "2", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        let stop = &leg.connections[0];
        assert!(stop.changes_airport);
        assert_eq!(stop.airport, "LHR");
        assert_eq!(stop.departs_from.as_deref(), Some("LGW"));
    }

    #[test]
    fn a_direct_flight_has_no_connections_at_all() {
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_direct", "total_amount": "184.30", "total_currency": "EUR",
            "owner": {"name": "KLM", "iata_code": "KL"},
            "slices": [{
                "duration": "PT3H5M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                "segments": [segment("AMS", "LIS", "2026-09-14T09:15:00", "2026-09-14T11:20:00", "1693", one_bag_each())]
            }]
        }]}})
        .to_string();
        assert!(parse_offers(&body).unwrap()[0].legs[0].connections.is_empty());
    }

    #[test]
    fn a_connection_with_no_stated_times_has_no_layover_rather_than_a_zero() {
        // Zero would read as "no wait at all", which is the opposite of
        // "nobody said".
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_vague", "total_amount": "200.00", "total_currency": "EUR",
            "owner": {"name": "Whoever", "iata_code": "ZZ"},
            "slices": [{
                "duration": "PT12H",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "HKG"},
                "segments": [
                    {"origin": {"iata_code": "AMS"}, "destination": {"iata_code": "PVG"},
                     "marketing_carrier": {"iata_code": "MU"}, "marketing_carrier_flight_number": "772",
                     "stops": [], "passengers": [{"baggages": []}]},
                    segment("PVG", "HKG", "2026-09-16T17:50:00", "2026-09-16T20:35:00", "0505", one_bag_each())
                ]
            }]
        }]}})
        .to_string();

        let leg = parse_offers(&body).unwrap().remove(0).legs.remove(0);
        assert_eq!(leg.connections[0].airport, "PVG");
        assert_eq!(leg.connections[0].layover, None);
        assert_eq!(leg.connections[0].layover_minutes, None);
    }

    #[test]
    fn a_return_trip_keeps_both_directions_and_sums_their_time() {
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_3",
            "total_amount": "312.00",
            "total_currency": "EUR",
            "owner": {"name": "KLM", "iata_code": "KL"},
            "slices": [
                {"duration": "PT3H5M", "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                 "segments": [segment("AMS", "LIS", "2026-09-14T09:15:00", "2026-09-14T11:20:00", "1693", one_bag_each())]},
                {"duration": "PT3H15M", "origin": {"iata_code": "LIS"}, "destination": {"iata_code": "AMS"},
                 "segments": [segment("LIS", "AMS", "2026-09-21T12:00:00", "2026-09-21T16:15:00", "1694", one_bag_each())]}
            ]
        }]}})
        .to_string();

        let f = parse_offers(&body).unwrap().remove(0);
        assert_eq!(f.legs.len(), 2);
        assert_eq!(f.legs[1].origin, "LIS");
        assert_eq!(f.total_minutes, Some(185 + 195));
    }

    #[test]
    fn a_bag_allowed_on_only_one_leg_is_not_an_allowance_for_the_trip() {
        // Presenting this as "1 checked bag included" is how someone pays at
        // the gate on the way home.
        let body = serde_json::json!({"data": {"offers": [{
            "id": "off_4",
            "total_amount": "150.00",
            "total_currency": "EUR",
            "owner": {"name": "KLM", "iata_code": "KL"},
            "slices": [{
                "duration": "PT6H40M",
                "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                "segments": [
                    segment("AMS", "CDG", "2026-09-14T06:30:00", "2026-09-14T07:50:00", "1241", one_bag_each()),
                    segment("CDG", "LIS", "2026-09-14T10:15:00", "2026-09-14T12:10:00", "1024",
                            serde_json::json!([{"type": "carry_on", "quantity": 1}]))
                ]
            }]
        }]}})
        .to_string();

        let f = parse_offers(&body).unwrap().remove(0);
        assert_eq!(f.carry_on_bags, Some(1));
        assert_eq!(f.checked_bags, Some(0));
    }

    #[test]
    fn an_offer_with_no_usable_price_is_dropped_not_priced_at_zero() {
        // A zero would sort first and be reported as the cheapest flight.
        let body = serde_json::json!({"data": {"offers": [
            {"id": "bad", "total_amount": "", "total_currency": "EUR",
             "owner": {"name": "KLM"}, "slices": []},
            {"id": "worse", "total_currency": "EUR", "owner": {"name": "KLM"}, "slices": []},
            {"id": "good", "total_amount": "99.00", "total_currency": "EUR",
             "owner": {"name": "KLM"}, "slices": []}
        ]}})
        .to_string();

        let ids: Vec<String> = parse_offers(&body).unwrap().into_iter().map(|f| f.offer_id).collect();
        assert_eq!(ids, vec!["good"]);
    }

    #[test]
    fn a_body_that_is_not_an_offer_response_is_an_error_not_an_empty_list() {
        // Silence would read as "no flights on that route", which is a
        // different and much more misleading answer.
        assert!(matches!(
            parse_offers("<html>gateway timeout</html>"),
            Err(DuffelError::Decode { .. })
        ));
        // A well-formed response that genuinely found nothing is not an error.
        let empty = serde_json::json!({"data": {"offers": []}}).to_string();
        assert!(parse_offers(&empty).unwrap().is_empty());
    }

    fn query(origin: &str, destination: &str) -> FlightQuery {
        FlightQuery {
            origin: origin.to_string(),
            destination: destination.to_string(),
            departure_date: "2026-09-14".to_string(),
            return_date: None,
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    #[test]
    fn a_valid_one_way_query_passes_and_defaults_to_one_adult() {
        let q = query("AMS", "LIS");
        q.validate().unwrap();
        let body = q.body();
        assert_eq!(body["data"]["passengers"], serde_json::json!([{"type": "adult"}]));
        assert_eq!(
            body["data"]["slices"],
            serde_json::json!([
                {"origin": "AMS", "destination": "LIS", "departure_date": "2026-09-14"}
            ])
        );
        // Nothing the caller did not ask for.
        assert!(body["data"].get("cabin_class").is_none());
        assert!(body["data"].get("max_connections").is_none());
    }

    #[test]
    fn a_return_date_becomes_the_second_slice_in_the_other_direction() {
        let mut q = query("AMS", "LIS");
        q.return_date = Some("2026-09-21".to_string());
        q.adults = Some(2);
        q.cabin_class = Some("business".to_string());
        q.max_connections = Some(0);
        q.validate().unwrap();

        let body = q.body();
        assert_eq!(
            body["data"]["slices"],
            serde_json::json!([
                {"origin": "AMS", "destination": "LIS", "departure_date": "2026-09-14"},
                {"origin": "LIS", "destination": "AMS", "departure_date": "2026-09-21"}
            ])
        );
        assert_eq!(body["data"]["passengers"].as_array().unwrap().len(), 2);
        assert_eq!(body["data"]["cabin_class"], "business");
        assert_eq!(body["data"]["max_connections"], 0);
    }

    #[test]
    fn place_names_are_rejected_because_duffel_wants_iata_codes() {
        // "Amsterdam" would come back as a Duffel 422 and a wasted search
        // fee; the model can fix this if it is told what is wrong.
        let err = query("Amsterdam", "LIS").validate().unwrap_err().to_string();
        assert!(err.contains("IATA"), "got: {err}");
        assert!(err.contains("Amsterdam"), "the bad value must be named, got: {err}");

        assert!(query("AM", "LIS").validate().is_err());
        assert!(query("AMS", "L1S").validate().is_err());
        // Case is the model's business, not the traveller's.
        query("ams", "lis").validate().unwrap();
        assert_eq!(query("ams", "lis").body()["data"]["slices"][0]["origin"], "AMS");
    }

    #[test]
    fn a_flight_from_a_place_to_itself_is_refused() {
        assert!(query("AMS", "ams").validate().is_err());
    }

    #[test]
    fn dates_must_be_calendar_dates_and_the_return_cannot_precede_departure() {
        let mut q = query("AMS", "LIS");
        q.departure_date = "14 September".to_string();
        let err = q.validate().unwrap_err().to_string();
        assert!(err.contains("YYYY-MM-DD"), "got: {err}");

        let mut q = query("AMS", "LIS");
        q.return_date = Some("2026-09-01".to_string());
        assert!(q.validate().is_err());
        // Same day out and back is a real trip.
        q.return_date = Some("2026-09-14".to_string());
        q.validate().unwrap();
    }

    #[test]
    fn passenger_counts_outside_what_a_household_books_are_refused() {
        let mut q = query("AMS", "LIS");
        q.adults = Some(0);
        assert!(q.validate().is_err());
        q.adults = Some(MAX_ADULTS + 1);
        assert!(q.validate().is_err());
        q.adults = Some(MAX_ADULTS);
        q.validate().unwrap();
    }

    #[test]
    fn an_invented_cabin_class_is_refused_with_the_real_ones_listed() {
        let mut q = query("AMS", "LIS");
        q.cabin_class = Some("premium".to_string());
        let err = q.validate().unwrap_err().to_string();
        assert!(err.contains("premium_economy"), "got: {err}");
        for real in ["economy", "premium_economy", "business", "first"] {
            let mut q = query("AMS", "LIS");
            q.cabin_class = Some(real.to_string());
            q.validate().unwrap();
        }
    }

    #[test]
    fn a_multi_city_request_carries_every_slice_in_one_offer_request() {
        // One request, so the airlines can build it as a single fare with
        // protected connections. Four separate requests cannot produce that
        // answer no matter how they are added up.
        let query = MultiCityQuery {
            slices: vec![
                Slice::new("AMS", "LIS", "2026-09-03"),
                Slice::new("LIS", "FCO", "2026-09-07"),
                Slice::new("FCO", "AMS", "2026-09-12"),
            ],
            adults: 2,
            cabin_class: Some("business".to_string()),
        };
        let body = query.body();
        let slices = body["data"]["slices"].as_array().unwrap();
        assert_eq!(slices.len(), 3);
        assert_eq!(slices[1]["origin"], "LIS");
        assert_eq!(slices[1]["destination"], "FCO");
        assert_eq!(slices[2]["departure_date"], "2026-09-12");
        assert_eq!(body["data"]["passengers"].as_array().unwrap().len(), 2);
        assert_eq!(body["data"]["cabin_class"], "business");
    }

    #[test]
    fn a_multi_city_request_needs_at_least_two_slices() {
        // One slice is an ordinary search, and sending it here would bill a
        // second time for an answer already in hand.
        let query = MultiCityQuery {
            slices: vec![Slice::new("AMS", "LIS", "2026-09-03")],
            adults: 1,
            cabin_class: None,
        };
        assert!(query.validate().is_err());

        let bad = MultiCityQuery {
            slices: vec![Slice::new("Amsterdam", "LIS", "2026-09-03"), Slice::new("LIS", "AMS", "2026-09-07")],
            adults: 1,
            cabin_class: None,
        };
        let err = bad.validate().unwrap_err().to_string();
        assert!(err.contains("IATA"), "got: {err}");
    }
}

#[cfg(test)]
mod client_tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer) -> DuffelClient {
        DuffelClient::new(reqwest::Client::new(), "duffel_test_key".to_string(), server.uri())
    }

    fn query() -> FlightQuery {
        FlightQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            departure_date: "2026-09-14".to_string(),
            return_date: None,
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    #[tokio::test]
    async fn searches_offer_requests_and_returns_the_offers_inline() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            // Without this the offers come back empty and every search needs
            // a second round trip.
            .and(query_param("return_offers", "true"))
            .and(header("Authorization", "Bearer duffel_test_key"))
            .and(header("Duffel-Version", DUFFEL_VERSION))
            .and(body_json(json!({"data": {
                "slices": [{"origin": "AMS", "destination": "LIS", "departure_date": "2026-09-14"}],
                "passengers": [{"type": "adult"}]
            }})))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {
                "id": "orq_1",
                "offers": [{
                    "id": "off_1", "total_amount": "184.30", "total_currency": "EUR",
                    "owner": {"name": "KLM", "iata_code": "KL"},
                    "slices": [{
                        "duration": "PT3H5M",
                        "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                        "segments": [{
                            "origin": {"iata_code": "AMS"}, "destination": {"iata_code": "LIS"},
                            "departing_at": "2026-09-14T09:15:00",
                            "arriving_at": "2026-09-14T11:20:00",
                            "marketing_carrier": {"name": "KLM", "iata_code": "KL"},
                            "marketing_carrier_flight_number": "1693",
                            "stops": [],
                            "passengers": [{"baggages": [{"type": "checked", "quantity": 1}]}]
                        }]
                    }]
                }]
            }})))
            .expect(1)
            .mount(&server)
            .await;

        let flights = client(&server).search(&query()).await.unwrap();
        assert_eq!(flights.len(), 1);
        assert_eq!(flights[0].price, 184.30);
        assert_eq!(flights[0].legs[0].flights, vec!["KL1693"]);
    }

    #[tokio::test]
    async fn a_rejected_search_surfaces_its_status_rather_than_looking_empty() {
        // 422 is what a bad IATA code or a date in the past comes back as.
        // Reporting it as "no flights found" would be a lie.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(422).set_body_string(
                r#"{"errors":[{"title":"Invalid origin"}]}"#,
            ))
            .mount(&server)
            .await;

        let err = client(&server).search(&query()).await.unwrap_err();
        assert!(matches!(err, DuffelError::Api { status: 422, .. }), "got: {err}");
        assert!(err.to_string().contains("Invalid origin"), "got: {err}");
    }

    #[tokio::test]
    async fn an_invalid_query_never_reaches_the_network() {
        // Duffel bills per search; a call the model got wrong should cost
        // nothing.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;

        let mut bad = query();
        bad.origin = "Amsterdam".to_string();
        assert!(client(&server).search(&bad).await.is_err());
    }

    /// A tool wired to a temp-file store, so the logging can be asserted.
    fn tool(server: &MockServer) -> (crate::tools::duffel::FlightSearchTool, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("t.duckdb")).unwrap();
        (
            FlightSearchTool {
                duffel: Some(client(server)),
                store,
                account_id: 7,
                nuitee: None,
                budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
                ignav: None,
                shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
                rankable: Default::default(),
                run_id: 1,
                conversation_id: 1,
            },
            dir,
        )
    }

    fn searches_logged(tool: &crate::tools::duffel::FlightSearchTool) -> i64 {
        tool.store
            .flight_searches_all("2000-01-01 00:00:00")
            .unwrap()
            .get(&7)
            .copied()
            .unwrap_or(0)
    }

    /// Matches a search whose outbound date is `date`.
    fn body_json_departure(date: &'static str) -> impl wiremock::Match {
        move |req: &wiremock::Request| {
            serde_json::from_slice::<serde_json::Value>(&req.body)
                .ok()
                .and_then(|b| b["data"]["slices"][0]["departure_date"].as_str().map(String::from))
                .is_some_and(|d| d == date)
        }
    }

    /// The dates every request in `server`'s log asked for, in the order the
    /// bodies were received.
    async fn dates_asked_for(server: &MockServer) -> Vec<(String, Option<String>)> {
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .map(|r| {
                let body: serde_json::Value = serde_json::from_slice(&r.body).unwrap();
                let slices = body["data"]["slices"].as_array().unwrap().clone();
                (
                    slices[0]["departure_date"].as_str().unwrap().to_string(),
                    slices.get(1).map(|s| s["departure_date"].as_str().unwrap().to_string()),
                )
            })
            .collect()
    }

    /// One Ignav fare for any day asked, and a tool that searches only it.
    async fn ignav_only(server: &MockServer) -> (FlightSearchTool, tempfile::TempDir, i64) {
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": [{
                "price": {"amount": 118.0, "currency": "EUR", "status": "verified"},
                "outbound": {"carrier": "Transavia", "duration_minutes": 185, "segments": [{
                    "marketing_carrier_code": "HV", "flight_number": "5955",
                    "departure_airport": "AMS", "departure_time_local": "2026-09-14T17:40:00",
                    "arrival_airport": "LIS", "arrival_time_local": "2026-09-14T19:45:00",
                    "duration_minutes": 185}]},
                "ignav_id": "abc"
            }]})))
            .mount(server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path().join("t.duckdb")).unwrap();
        let account_id = store.account_for_telegram(42).unwrap();
        let tool = FlightSearchTool {
            duffel: None,
            store,
            nuitee: None,
            account_id,
            budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
            shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
            rankable: Default::default(),
            run_id: 31,
            conversation_id: 1,
            ignav: Some(crate::tools::ignav::IgnavClient::new(reqwest::Client::new(), "k".to_string(), server.uri())),
        };
        (tool, dir, account_id)
    }

    #[tokio::test]
    async fn a_search_keeps_its_offers_for_its_run() {
        use crate::tools::rankable::Taken;
        let server = MockServer::start().await;
        let (tool, _dir, account_id) = ignav_only(&server).await;

        rig::tool::Tool::call(&tool, query()).await.unwrap();

        let now = std::time::Instant::now();
        assert!(tool.rankable.offers_chips(31, now));
        assert!(!tool.rankable.offers_chips(32, now), "another run found nothing");
        match tool.rankable.take(31, account_id, now) {
            Taken::Ready(kept) => {
                assert_eq!(kept.flights.len(), 1);
                assert_eq!(kept.currency, "EUR");
                assert_eq!(kept.conversation_id, 1);
            }
            other => panic!("expected the kept offers, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_flexible_search_spoils_the_run() {
        let server = MockServer::start().await;
        let (tool, _dir, _) = ignav_only(&server).await;
        let mut flexible = query();
        flexible.flex_days = Some(1);

        rig::tool::Tool::call(&tool, flexible).await.unwrap();
        // And a plain search afterwards does not bring the chips back.
        rig::tool::Tool::call(&tool, query()).await.unwrap();

        assert!(!tool.rankable.offers_chips(31, std::time::Instant::now()));
    }

    #[tokio::test]
    async fn a_saved_priority_reaches_the_ranking() {
        let server = MockServer::start().await;
        let (tool, _dir, account_id) = ignav_only(&server).await;

        let plain = rig::tool::Tool::call(&tool, query()).await.unwrap();
        assert!(plain.picks.best_for_you.is_empty());

        tool.store.set_flight_priority(account_id, Some(crate::tools::priority::Priority::BetterHours)).unwrap();
        let ranked = rig::tool::Tool::call(&tool, query()).await.unwrap();
        assert_eq!(ranked.picks.best_for_you.len(), 1);
        assert!(ranked.picks.balanced.is_empty());
        assert!(ranked.notes.iter().any(|n| n.contains("ranked for better hours")), "{:?}", ranked.notes);
    }

    #[tokio::test]
    async fn flights_still_search_when_only_ignav_is_configured() {
        // Reported live: with the Duffel key commented out the whole tool
        // disappeared, because it was registered on Duffel alone — and the
        // preamble still told the model to call search_flights, so the
        // request died with UnknownToolCall. Either provider is enough to
        // answer a flight question.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": [{
                "price": {"amount": 118.0, "currency": "EUR", "status": "verified"},
                "outbound": {"carrier": "Transavia", "duration_minutes": 185, "segments": [{
                    "marketing_carrier_code": "HV", "flight_number": "5955",
                    "departure_airport": "AMS", "departure_time_local": "2026-09-14T17:40:00",
                    "arrival_airport": "LIS", "arrival_time_local": "2026-09-14T19:45:00",
                    "duration_minutes": 185}]},
                "ignav_id": "abc"
            }]})))
            .expect(1)
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let tool = FlightSearchTool {
            duffel: None,
            store: crate::store::Store::open(dir.path().join("t.duckdb")).unwrap(),
            nuitee: None,
            account_id: 7,
            budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
            shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
            rankable: Default::default(),
            run_id: 1,
            conversation_id: 1,
            ignav: Some(crate::tools::ignav::IgnavClient::new(
                reqwest::Client::new(),
                "k".to_string(),
                server.uri(),
            )),
        };

        let out = rig::tool::Tool::call(&tool, query()).await.unwrap();
        assert_eq!(out.found, 1);
        let cheapest = out.cheapest.unwrap();
        assert_eq!(cheapest.source, Source::Ignav);
        // Nothing bookable in the set at all, so the reply must not quote
        // any of it as a plain price.
        assert!(
            out.notes.iter().any(|n| n.to_lowercase().contains("approximate")),
            "got: {:?}",
            out.notes
        );
    }

    #[tokio::test]
    async fn a_flexible_search_covers_the_whole_window_one_day_at_a_time() {
        // Duffel has no calendar endpoint — a range is N searches. Seven is
        // what +/-3 days costs, which is why the per-request cap is eight.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .expect(7)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let mut flexible = query();
        flexible.flex_days = Some(3);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();

        let mut asked: Vec<String> = dates_asked_for(&server).await.into_iter().map(|(d, _)| d).collect();
        asked.sort();
        assert_eq!(
            asked,
            vec![
                "2026-09-11", "2026-09-12", "2026-09-13", "2026-09-14",
                "2026-09-15", "2026-09-16", "2026-09-17"
            ]
        );
        // Reported back in date order, whatever order they came home in.
        assert_eq!(
            out.by_date.iter().map(|d| d.date.as_str()).collect::<Vec<_>>(),
            vec![
                "2026-09-11", "2026-09-12", "2026-09-13", "2026-09-14",
                "2026-09-15", "2026-09-16", "2026-09-17"
            ]
        );
        assert!(out.route.contains("±3"), "the window belongs in the route: {}", out.route);
    }

    #[tokio::test]
    async fn a_flexible_return_trip_shifts_both_dates_and_keeps_its_length() {
        // Someone asking for a week away wants the same week moved, not a
        // ten-day trip — and flexing both ends independently would be 49
        // searches instead of 7.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let mut flexible = query();
        flexible.return_date = Some("2026-09-21".to_string());
        flexible.flex_days = Some(1);
        rig::tool::Tool::call(&tool, flexible).await.unwrap();

        let mut pairs = dates_asked_for(&server).await;
        pairs.sort();
        assert_eq!(
            pairs,
            vec![
                ("2026-09-13".to_string(), Some("2026-09-20".to_string())),
                ("2026-09-14".to_string(), Some("2026-09-21".to_string())),
                ("2026-09-15".to_string(), Some("2026-09-22".to_string())),
            ]
        );
    }

    #[tokio::test]
    async fn the_cheapest_is_the_cheapest_of_any_day_in_the_window() {
        let server = MockServer::start().await;
        let offer = |id: &str, amount: &str| {
            json!({"data": {"offers": [{
                "id": id, "total_amount": amount, "total_currency": "EUR",
                "owner": {"name": "KLM"}, "slices": []
            }]}})
        };
        // The requested day is dear; the day before is not.
        Mock::given(method("POST"))
            .and(body_json_departure("2026-09-14"))
            .respond_with(ResponseTemplate::new(201).set_body_json(offer("dear", "300.00")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_json_departure("2026-09-13"))
            .respond_with(ResponseTemplate::new(201).set_body_json(offer("cheap", "180.00")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let mut flexible = query();
        flexible.flex_days = Some(1);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();

        assert_eq!(out.cheapest.unwrap().offer_id, "cheap");
        let day = |d: &str| out.by_date.iter().find(|x| x.date == d).unwrap().cheapest;
        assert_eq!(day("2026-09-13"), Some(180.00));
        assert_eq!(day("2026-09-14"), Some(300.00));
        assert_eq!(day("2026-09-15"), None, "a day with nothing says so");
    }

    #[tokio::test]
    async fn a_window_wider_than_the_allowance_keeps_the_days_nearest_the_one_asked_for() {
        // Losing the far edges of a window beats losing the date the
        // traveller actually named. Reached by asking for a second window
        // after the first has used most of the allowance — which is what
        // exhaustion looks like now that the allowance follows the window.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let mut first = query();
        first.flex_days = Some(3);
        rig::tool::Tool::call(&tool, first).await.unwrap();
        assert_eq!(tool.budget.spent(), 7, "a ±3 window is seven days");
        assert_eq!(tool.budget.allowance(), crate::tools::budget::BASE_FLIGHT_SEARCHES + 6);

        // Three left, and a second window wants seven.
        let mut second = query();
        second.destination = "OPO".to_string();
        second.flex_days = Some(3);
        let out = rig::tool::Tool::call(&tool, second).await.unwrap();

        let covered: Vec<&str> = out.by_date.iter().map(|d| d.date.as_str()).collect();
        assert_eq!(covered, vec!["2026-09-13", "2026-09-14", "2026-09-15"]);
        assert!(
            out.notes.iter().any(|n| n.contains("2026-09-11") || n.contains("could not")),
            "the days it could not check must be named, got: {:?}",
            out.notes
        );
    }

    #[tokio::test]
    async fn a_window_wider_than_three_days_is_refused_before_anything_is_bought() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let mut wide = query();
        wide.flex_days = Some(15);
        let err = rig::tool::Tool::call(&tool, wide).await.unwrap_err().to_string();
        assert!(err.contains('3'), "the limit should be stated, got: {err}");
    }

    /// A date `n` days from now, UTC: the calendar is never asked about
    /// a day that is over, so these tests cannot use a fixed date.
    fn in_days(n: i64) -> String {
        (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).format("%Y-%m-%d").to_string()
    }

    /// A tool with both providers at one mock server: Duffel's requests
    /// go to `/air/offer_requests`, Ignav's under `/fares/`.
    fn tool_with_both(server: &MockServer) -> (FlightSearchTool, tempfile::TempDir) {
        let (mut tool, dir) = tool(server);
        tool.ignav = Some(crate::tools::ignav::IgnavClient::new(reqwest::Client::new(), "k".to_string(), server.uri()));
        (tool, dir)
    }

    /// Duffel answers a search for `date` with one offer at `amount`.
    async fn duffel_sells(server: &MockServer, date: String, id: &str, amount: &str) {
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .and(move |req: &wiremock::Request| {
                serde_json::from_slice::<serde_json::Value>(&req.body)
                    .ok()
                    .is_some_and(|b| b["data"]["slices"][0]["departure_date"] == date.as_str())
            })
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": [{
                "id": id, "total_amount": amount, "total_currency": "EUR",
                "owner": {"name": "KLM"}, "slices": []
            }]}})))
            .mount(server)
            .await;
    }

    /// Everything else either provider is asked comes back empty.
    async fn nothing_else_flies(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": []})))
            .mount(server)
            .await;
    }

    fn nuitee_at(server: &MockServer) -> crate::tools::nuitee::NuiteeClient {
        crate::tools::nuitee::NuiteeClient::new(reqwest::Client::new(), "sand_k".to_string(), server.uri())
    }

    /// Nuitee answers every search with `body`, at `status`.
    async fn nuitee_answers(server: &MockServer, status: u16, body: &str) {
        Mock::given(method("POST"))
            .and(path("/flights/rates"))
            .respond_with(ResponseTemplate::new(status).set_body_raw(body.to_string(), "application/json"))
            .mount(server)
            .await;
    }

    const NUITEE_ONE_WAY: &str = include_str!("nuitee_fixtures/one_way_connection.json");
    const NUITEE_EMPTY: &str = include_str!("nuitee_fixtures/empty.json");

    fn to_hong_kong() -> FlightQuery {
        FlightQuery {
            origin: "AMS".to_string(),
            destination: "HKG".to_string(),
            departure_date: in_days(10),
            return_date: None,
            adults: Some(2),
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    #[tokio::test]
    async fn three_providers_are_asked_at_once_and_each_row_says_whose_it_is() {
        let server = MockServer::start().await;
        duffel_sells(&server, in_days(10), "off_d", "900.00").await;
        nothing_else_flies(&server).await;
        nuitee_answers(&server, 200, NUITEE_ONE_WAY).await;
        let (tool, _dir) = tool_with_both(&server);
        let nuitee = nuitee_at(&server);
        let providers = Providers { duffel: tool.duffel.as_ref(), ignav: tool.ignav.as_ref(), nuitee: Some(&nuitee) };
        assert_eq!(providers.names(), "duffel+ignav+nuitee");

        let (flights, one_failed) = merged_search_noting(providers, &to_hong_kong()).await.unwrap();
        assert!(!one_failed, "Ignav found nothing, which is an answer");
        let by: Vec<(Source, PriceStatus)> = flights.iter().map(|f| (f.source, f.price_status)).collect();
        assert_eq!(by, vec![(Source::Duffel, PriceStatus::Bookable), (Source::Nuitee, PriceStatus::Live)]);
        // The party of two travels in the row's id, for the link asked later.
        assert_eq!(crate::tools::nuitee::NuiteeClient::party_of(&flights[1].offer_id), 2);
    }

    #[tokio::test]
    async fn nuitee_failing_alone_loses_nothing_of_the_others_and_is_noted() {
        let server = MockServer::start().await;
        duffel_sells(&server, in_days(10), "off_d", "900.00").await;
        nothing_else_flies(&server).await;
        nuitee_answers(&server, 401, include_str!("nuitee_fixtures/error_401.json")).await;
        let (tool, _dir) = tool_with_both(&server);
        let nuitee = nuitee_at(&server);
        let providers = Providers { duffel: tool.duffel.as_ref(), ignav: tool.ignav.as_ref(), nuitee: Some(&nuitee) };

        let (flights, one_failed) = merged_search_noting(providers, &to_hong_kong()).await.unwrap();
        assert_eq!(flights.len(), 1);
        assert!(one_failed, "the day was not every provider's view of it");
    }

    #[tokio::test]
    async fn an_empty_answer_from_nuitee_is_no_flights_and_raises_nothing() {
        // Its own upstream failures look exactly like this, and cannot be
        // told from a day nothing flies: the limit is written down, and
        // the search is not called half-done on the strength of a guess.
        let server = MockServer::start().await;
        duffel_sells(&server, in_days(10), "off_d", "900.00").await;
        nothing_else_flies(&server).await;
        nuitee_answers(&server, 200, NUITEE_EMPTY).await;
        let (tool, _dir) = tool_with_both(&server);
        let nuitee = nuitee_at(&server);
        let providers = Providers { duffel: tool.duffel.as_ref(), ignav: tool.ignav.as_ref(), nuitee: Some(&nuitee) };

        let (flights, one_failed) = merged_search_noting(providers, &to_hong_kong()).await.unwrap();
        assert_eq!(flights.len(), 1);
        assert!(!one_failed);

        // Alone, and empty, it is a search that found nothing.
        let alone = Providers { nuitee: Some(&nuitee), ..Providers::default() };
        assert_eq!(merged_search_noting(alone, &to_hong_kong()).await.unwrap(), (Vec::new(), false));
    }

    #[tokio::test]
    async fn nuitee_alone_and_failing_is_a_failed_search() {
        let server = MockServer::start().await;
        nuitee_answers(&server, 401, include_str!("nuitee_fixtures/error_401.json")).await;
        let nuitee = nuitee_at(&server);
        let alone = Providers { nuitee: Some(&nuitee), ..Providers::default() };
        let failed = merged_search_noting(alone, &to_hong_kong()).await.unwrap_err().to_string();
        assert!(failed.contains("nuitee") && failed.contains("401"), "{failed}");
        assert!(!failed.contains("sand_k"), "the key is nobody's to read: {failed}");
    }

    #[tokio::test]
    async fn a_search_that_reached_nuitee_is_recorded_once_and_a_repeat_from_memory_not_at_all() {
        let server = MockServer::start().await;
        nothing_else_flies(&server).await;
        nuitee_answers(&server, 200, NUITEE_ONE_WAY).await;
        let (mut tool, _dir) = tool(&server);
        tool.nuitee = Some(nuitee_at(&server));
        let asked = |tool: &FlightSearchTool| {
            tool.store
                .requests_of_kind("2000-01-01 00:00:00", crate::store::Store::NUITEE_SEARCH, None)
                .unwrap()
                .get(&7)
                .copied()
                .unwrap_or(0)
        };

        let out = rig::tool::Tool::call(&tool, to_hong_kong()).await.unwrap();
        assert!(serde_json::to_string(&out).unwrap().contains("\"price_status\":\"live\""));
        assert_eq!(asked(&tool), 1);
        rig::tool::Tool::call(&tool, to_hong_kong()).await.unwrap();
        assert_eq!(asked(&tool), 1, "the repeat came from this request's memo");
    }

    async fn calendars_asked(server: &MockServer) -> usize {
        server.received_requests().await.unwrap().iter().filter(|r| r.url.path() == "/fares/cheapest-dates").count()
    }

    /// The shadow rows, once the task nobody waits for has written `n`.
    async fn shadows_once_written(tool: &FlightSearchTool, n: usize) -> Vec<crate::store::CalendarShadowRow> {
        for _ in 0..200 {
            let rows = tool.store.calendar_shadows().unwrap();
            if rows.len() >= n {
                return rows;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("no shadow row was written");
    }

    #[tokio::test]
    async fn a_calendar_is_read_beside_a_searched_window_and_the_answer_is_as_it_was() {
        let server = MockServer::start().await;
        // Searched, the day two before is the cheapest. The calendar calls
        // it dear, so its three days are the named one and the days either
        // side of it.
        duffel_sells(&server, in_days(28), "cheapest", "150.00").await;
        duffel_sells(&server, in_days(29), "near", "180.00").await;
        duffel_sells(&server, in_days(30), "named", "300.00").await;
        nothing_else_flies(&server).await;
        let estimate = |n: i64, amount: f64| json!({"departure_date": in_days(n), "status": "priced",
            "price": {"amount": amount, "currency": "EUR", "status": "unverified"}});
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .and(body_json(json!({
                "origin": "AMS", "destination": "LIS", "market": "US",
                "departure_date_range": {"start": in_days(28), "end": in_days(32)}
            })))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": [
                estimate(28, 400.0), estimate(29, 175.0), estimate(30, 310.0), estimate(31, 200.0),
                {"departure_date": in_days(32), "status": "no_price", "price": null}
            ]})))
            .mount(&server)
            .await;

        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(2);

        // What a tool with no Ignav, and so no calendar, answers. Ignav's
        // exact search finds nothing here, so the flights are the same.
        let (no_calendar, _plain_dir) = tool(&server);
        let before = rig::tool::Tool::call(&no_calendar, flexible.clone()).await.unwrap();

        let (tool, _dir) = tool_with_both(&server);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert_eq!(serde_json::to_string(&out).unwrap(), serde_json::to_string(&before).unwrap(), "to the letter");

        let rows = shadows_once_written(&tool, 1).await;
        let row = &rows[0];
        assert_eq!((row.outcome.as_str(), row.account_id, row.route.as_str()), ("ok", 7, out.route.as_str()));
        assert_eq!(row.would_confirm.as_deref(), Some(format!("{},{},{}", in_days(29), in_days(30), in_days(31)).as_str()));
        // 180 on the calendar's days against 150 on the day it ranked out.
        assert_eq!((row.cheapest_miss, row.bookable_miss), (Some(30.0), Some(30.0)));
        let days: serde_json::Value = serde_json::from_str(row.days.as_deref().unwrap()).unwrap();
        assert_eq!(days.as_array().unwrap().len(), 5);
        let first = days.as_array().unwrap().iter().find(|d| d["date"] == in_days(28).as_str()).unwrap();
        assert_eq!((first["estimate"].as_f64(), first["exact"].as_f64()), (Some(400.0), Some(150.0)));

        // Five days and one calendar: six on Ignav's and Duffel's invoices
        // and for /stat, and five of the traveller's allowance, which the
        // calendar neither spends nor widens.
        assert_eq!(calendars_asked(&server).await, 1);
        assert_eq!(tool.budget.spent(), 5);
        assert_eq!(tool.budget.allowance(), crate::tools::budget::BASE_FLIGHT_SEARCHES + 4);
        assert_eq!(searches_logged(&tool), 6);
    }

    #[tokio::test]
    async fn a_calendar_that_fails_slowly_changes_nothing_and_holds_nobody_up() {
        let server = MockServer::start().await;
        duffel_sells(&server, in_days(30), "named", "300.00").await;
        nothing_else_flies(&server).await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .respond_with(
                ResponseTemplate::new(424)
                    .set_body_string(r#"{"error":"unable_to_complete_request"}"#)
                    .set_delay(std::time::Duration::from_millis(1500)),
            )
            .mount(&server)
            .await;

        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(1);
        let (tool, _dir) = tool_with_both(&server);

        let started = std::time::Instant::now();
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert!(started.elapsed() < std::time::Duration::from_millis(1200), "the answer does not wait for the calendar");
        assert_eq!(out.cheapest.as_ref().unwrap().offer_id, "named");
        assert_eq!(out.by_date.len(), 3);
        assert!(out.notes.iter().all(|n| !n.to_lowercase().contains("calendar")), "{:?}", out.notes);

        let rows = shadows_once_written(&tool, 1).await;
        assert_eq!(rows[0].outcome, "failed");
        assert!(rows[0].detail.as_deref().unwrap().contains("424"), "{:?}", rows[0].detail);
        assert_eq!((rows[0].would_confirm.as_deref(), rows[0].cheapest_miss, rows[0].days.as_deref()), (None, None, None));
    }

    #[tokio::test]
    async fn a_calendar_is_bought_once_in_a_request_and_never_for_one_date() {
        let server = MockServer::start().await;
        nothing_else_flies(&server).await;
        Mock::given(method("POST"))
            .and(path("/fares/cheapest-dates"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": []})))
            .mount(&server)
            .await;
        let (tool, _dir) = tool_with_both(&server);

        // One date: there is no window to read a calendar beside.
        let mut one_date = query();
        one_date.departure_date = in_days(30);
        rig::tool::Tool::call(&tool, one_date.clone()).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert_eq!(calendars_asked(&server).await, 0, "one date buys no calendar");

        let mut flexible = one_date;
        flexible.flex_days = Some(1);
        rig::tool::Tool::call(&tool, flexible.clone()).await.unwrap();
        shadows_once_written(&tool, 1).await;
        // The model asks the same window again: its days come from the
        // memo, and the calendar is not bought a second time.
        rig::tool::Tool::call(&tool, flexible).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        // Nor for another window: one calendar a request.
        let mut elsewhere = query();
        elsewhere.departure_date = in_days(45);
        elsewhere.flex_days = Some(1);
        rig::tool::Tool::call(&tool, elsewhere).await.unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(calendars_asked(&server).await, 1);
        assert_eq!(tool.store.calendar_shadows().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_window_with_a_day_one_provider_failed_on_has_no_calendar_read_beside_it() {
        // Ignav answers every day and Duffel fails on every one: each day
        // has flights, and none has the prices that can be paid, which are
        // what a calendar's days are measured against.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/fares/one-way"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"itineraries": [{
                "price": {"amount": 118.0, "currency": "EUR", "status": "verified"},
                "outbound": {"carrier": "Transavia", "duration_minutes": 185, "segments": [{
                    "marketing_carrier_code": "HV", "flight_number": "5955",
                    "departure_airport": "AMS", "departure_time_local": "2026-09-14T17:40:00",
                    "arrival_airport": "LIS", "arrival_time_local": "2026-09-14T19:45:00",
                    "duration_minutes": 185}]},
                "ignav_id": "abc"
            }]})))
            .mount(&server)
            .await;
        Mock::given(method("POST")).and(path("/fares/cheapest-dates")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": []}))).mount(&server).await;
        let (tool, _dir) = tool_with_both(&server);

        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(1);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert_eq!(out.by_date.len(), 3, "the days were answered, by one provider");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(calendars_asked(&server).await, 0);
        assert!(tool.store.calendar_shadows().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_window_with_a_day_it_could_not_afford_has_no_calendar_read_beside_it() {
        let server = MockServer::start().await;
        nothing_else_flies(&server).await;
        Mock::given(method("POST")).and(path("/fares/cheapest-dates")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": []}))).mount(&server).await;
        let (tool, _dir) = tool_with_both(&server);

        // Four single dates spend the base allowance; a ±1 window then has
        // room for two of its three days.
        for n in [60, 61, 62, 63] {
            let mut single = query();
            single.departure_date = in_days(n);
            rig::tool::Tool::call(&tool, single).await.unwrap();
        }
        let mut flexible = query();
        flexible.departure_date = in_days(30);
        flexible.flex_days = Some(1);
        let out = rig::tool::Tool::call(&tool, flexible).await.unwrap();
        assert_eq!(out.by_date.len(), 2, "one day could not be afforded");
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(calendars_asked(&server).await, 0, "a window with a day missing cannot say what the calendar missed");
        assert!(tool.store.calendar_shadows().unwrap().is_empty());
    }

    #[tokio::test]
    async fn without_flex_days_nothing_changes() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .expect(1)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let out = rig::tool::Tool::call(&tool, query()).await.unwrap();
        assert!(out.by_date.is_empty(), "a single-date search has no calendar");
        assert_eq!(out.route, "AMS-LIS 2026-09-14");
    }

    #[tokio::test]
    async fn the_same_search_twice_in_one_request_only_reaches_duffel_once() {
        // The model re-asks a route while it works through a comparison.
        // Seconds apart the offers are the same offers, and the second ask
        // is a second charge for an answer already in hand.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": [
                {"id": "off_1", "total_amount": "184.30", "total_currency": "EUR",
                 "owner": {"name": "KLM"}, "slices": []}
            ]}})))
            .expect(1)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let first = rig::tool::Tool::call(&tool, query()).await.unwrap();
        let second = rig::tool::Tool::call(&tool, query()).await.unwrap();
        assert_eq!(first, second, "the repeat must return the same answer");
        // Billing is per request sent, so the repeat is not counted either.
        assert_eq!(searches_logged(&tool), 1);
        assert_eq!(tool.budget.spent(), 1);
    }

    #[tokio::test]
    async fn the_repeat_is_recognised_however_the_model_spells_it() {
        // "ams" today and "AMS" a turn later are one route, and adults: 1
        // is what adults: null already meant.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .expect(1)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        rig::tool::Tool::call(&tool, query()).await.unwrap();

        let mut same = query();
        same.origin = "ams".to_string();
        same.destination = " LIS ".to_string();
        same.adults = Some(1);
        rig::tool::Tool::call(&tool, same).await.unwrap();
        assert_eq!(tool.budget.spent(), 1);
    }

    #[tokio::test]
    async fn a_different_date_is_a_different_search() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .expect(2)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        rig::tool::Tool::call(&tool, query()).await.unwrap();
        let mut later = query();
        later.departure_date = "2026-09-15".to_string();
        rig::tool::Tool::call(&tool, later).await.unwrap();
        assert_eq!(tool.budget.spent(), 2);
    }

    #[tokio::test]
    async fn a_request_that_hits_the_cap_stops_spending_and_says_why() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .expect(crate::tools::budget::BASE_FLIGHT_SEARCHES as u64)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        for day in 1..=crate::tools::budget::BASE_FLIGHT_SEARCHES {
            let mut q = query();
            q.departure_date = format!("2026-09-{day:02}");
            rig::tool::Tool::call(&tool, q).await.unwrap();
        }

        let mut over = query();
        over.departure_date = "2026-10-01".to_string();
        let err = rig::tool::Tool::call(&tool, over).await.unwrap_err().to_string();
        assert!(
            err.contains("answer") || err.contains("already"),
            "the message should tell the model to answer with what it has, got: {err}"
        );
        // Nothing further was sent, so nothing further was billed.
        assert_eq!(searches_logged(&tool), crate::tools::budget::BASE_FLIGHT_SEARCHES as i64);
    }

    #[tokio::test]
    async fn a_repeat_still_answers_after_the_cap_is_reached() {
        // The allowance limits what is bought, not what is already known —
        // refusing a route we hold results for would throw away money
        // already spent.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .expect(crate::tools::budget::BASE_FLIGHT_SEARCHES as u64)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        for day in 1..=crate::tools::budget::BASE_FLIGHT_SEARCHES {
            let mut q = query();
            q.departure_date = format!("2026-09-{day:02}");
            rig::tool::Tool::call(&tool, q).await.unwrap();
        }

        let mut repeat = query();
        repeat.departure_date = "2026-09-01".to_string();
        assert!(rig::tool::Tool::call(&tool, repeat).await.is_ok());
    }

    #[tokio::test]
    async fn every_search_that_reaches_duffel_is_counted_against_the_user() {
        // Duffel bills per search and Scout makes no bookings, so the
        // allowance is zero and each of these is real money. /stat cannot
        // report what was never recorded.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        assert_eq!(searches_logged(&tool), 0);
        // Two genuinely different journeys: a repeat is served from the memo
        // and deliberately not counted (see the dedupe tests above).
        rig::tool::Tool::call(&tool, query()).await.unwrap();
        let mut other = query();
        other.destination = "OPO".to_string();
        rig::tool::Tool::call(&tool, other).await.unwrap();
        assert_eq!(searches_logged(&tool), 2);
    }

    #[tokio::test]
    async fn a_query_rejected_before_the_request_is_not_counted() {
        // Nothing left the machine, so nothing was charged. Counting it
        // would make /stat overstate the bill.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201))
            .expect(0)
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        let mut bad = query();
        bad.origin = "Amsterdam".to_string();
        assert!(rig::tool::Tool::call(&tool, bad).await.is_err());
        assert_eq!(searches_logged(&tool), 0);
    }

    #[tokio::test]
    async fn a_search_duffel_rejected_is_still_counted() {
        // The request was made, so assume it was billable. Undercounting
        // spend is the worse error of the two.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(422).set_body_string("{}"))
            .mount(&server)
            .await;

        let (tool, _dir) = tool(&server);
        assert!(rig::tool::Tool::call(&tool, query()).await.is_err());
        assert_eq!(searches_logged(&tool), 1);
    }

    #[tokio::test]
    async fn a_route_with_no_flights_is_an_empty_list_not_an_error() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": []}})))
            .mount(&server)
            .await;
        assert!(client(&server).search(&query()).await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;

    fn query() -> FlightQuery {
        FlightQuery {
            origin: "ams".to_string(),
            destination: "LIS".to_string(),
            departure_date: "2026-09-14".to_string(),
            return_date: None,
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }

    fn flight(price: f64) -> Flight {
        Flight {
            offer_id: "off_1".to_string(),
            source: Source::Duffel,
            price_status: PriceStatus::Bookable,
            self_transfer: false,
            airline: "KLM".to_string(),
            price,
            currency: "EUR".to_string(),
            legs: Vec::new(),
            total_minutes: Some(185),
            total_duration: Some("3h 5m".to_string()),
            checked_bags: Some(1),
            carry_on_bags: Some(1),
            expires_at: None,
        }
    }

    #[test]
    fn finding_nothing_is_an_answer_rather_than_a_failure() {
        // "No flights on that day" is a real finding. Raised as an error it
        // becomes "the flight search failed", which sends the user looking
        // for a problem that is not there.
        let out = FlightSearchOutput::new(&query(), None);
        assert_eq!(out.found, 0);
        assert!(out.cheapest.is_none());
        assert!(out.picks.all().is_empty());
        assert!(
            out.notes.iter().any(|n| n.contains("no flights")),
            "got: {:?}",
            out.notes
        );
    }

    #[test]
    fn the_route_is_echoed_back_normalised_so_a_reply_cannot_invent_one() {
        let out = FlightSearchOutput::new(&query(), rank(vec![flight(184.30)]));
        assert_eq!(out.route, "AMS-LIS 2026-09-14");
        assert_eq!(out.found, 1);
        assert_eq!(out.currency.as_deref(), Some("EUR"));
        assert_eq!(out.cheapest.unwrap().price, 184.30);
    }

    #[test]
    fn a_ranking_note_says_which_route_it_is_about() {
        // Measured: building a four-leg trip, the model read the Okinawa
        // leg's "the cheapest option is also the quickest" — true there,
        // because that leg returned one option — as a statement about the
        // Amsterdam leg, decided the tool contradicted itself, and spent
        // the rest of the turn arguing with it. Four searches answer in one
        // turn, so a note that cannot say what it is about will be read
        // against the wrong one.
        let only_one = FlightSearchOutput::new(&query(), rank(vec![flight(184.30)]));
        assert!(!only_one.notes.is_empty(), "one option produces the cheapest-is-quickest note");
        for note in &only_one.notes {
            assert!(
                note.starts_with("AMS-LIS 2026-09-14: "),
                "every ranking note names its own route: {note}"
            );
        }
    }

    #[test]
    fn a_request_wide_note_is_not_labelled_with_one_route() {
        // The booking fee and the unaffordable-days note are about the
        // request, not about a leg, so labelling them with one route would
        // be a small lie.
        let out = FlightSearchOutput::new(&query(), None);
        assert!(
            out.notes.iter().all(|n| !n.starts_with("AMS-LIS 2026-09-14: ")),
            "the no-flights note already names the route in its own words: {:?}",
            out.notes
        );
    }

    #[test]
    fn a_return_trip_says_so_in_the_route() {
        let mut q = query();
        q.return_date = Some("2026-09-21".to_string());
        let out = FlightSearchOutput::new(&q, None);
        assert_eq!(out.route, "AMS-LIS 2026-09-14, back 2026-09-21");
    }

    #[test]
    fn the_count_is_before_capping_so_the_reply_can_say_what_it_left_out() {
        let many: Vec<Flight> = (0..8).map(|i| flight(100.0 + i as f64)).collect();
        let out = FlightSearchOutput::new(&query(), rank(many));
        assert_eq!(out.found, 8, "the count is what was compared, not what is shown");
        assert!(out.picks.all().len() <= 3 * 2, "at most two under each heading");
    }
}

#[cfg(test)]
mod links_tests {
    use super::*;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn client(server: &MockServer, markup: f64) -> DuffelClient {
        DuffelClient::new(reqwest::Client::new(), "k".to_string(), server.uri()).with_markup(markup)
    }

    #[tokio::test]
    async fn a_booking_session_carries_the_markup_and_the_way_back_to_the_chat() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/links/sessions"))
            .and(header("Duffel-Version", DUFFEL_VERSION))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "data": {"url": "https://links.duffel.com/s/abc123"}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let url = client(&server, 0.03)
            .booking_link(42, "https://t.me/scoutbot")
            .await
            .unwrap();
        assert_eq!(url, "https://links.duffel.com/s/abc123");

        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        let data = &body["data"];
        // The markup is the whole point: it is what a booking earns.
        assert_eq!(data["markup_rate"], "0.03");
        // Reference ties an order back to whoever asked for it.
        assert_eq!(data["reference"], "42");
        for key in ["success_url", "failure_url", "abandonment_url"] {
            assert_eq!(data[key], "https://t.me/scoutbot", "{key} should return to the chat");
        }
        // Flights only — Scout knows nothing about hotels.
        assert_eq!(data["flights"]["enabled"], true);
        assert_eq!(data["stays"]["enabled"], false);
    }

    #[tokio::test]
    async fn without_a_configured_markup_none_is_sent() {
        // Absent is not the same as zero: a markup field the operator never
        // set should not appear in the request at all.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/links/sessions"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({
                "data": {"url": "https://links.duffel.com/s/x"}
            })))
            .mount(&server)
            .await;

        client(&server, 0.0).booking_link(1, "https://t.me/b").await.unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&server.received_requests().await.unwrap()[0].body).unwrap();
        assert!(body["data"].get("markup_rate").is_none());
    }

    #[tokio::test]
    async fn a_fee_is_disclosed_in_the_results_not_only_in_the_preamble() {
        // Measured in production: with a 3% fee configured, the reply quoted
        // "EUR 669.40" and never mentioned the fee. The preamble said to
        // disclose it, but that instruction sits in the longest bullet in
        // the prompt. Notes attached to the results are the channel the
        // model actually echoes — the baggage warning proves it.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": [
                {"id": "a", "total_amount": "100.00", "total_currency": "EUR",
                 "owner": {"name": "KLM"}, "slices": []}
            ]}})))
            .mount(&server)
            .await;

        let dir = tempfile::tempdir().unwrap();
        let tool = FlightSearchTool {
            duffel: Some(client(&server, 0.03)),
            store: crate::store::Store::open(dir.path().join("t.duckdb")).unwrap(),
            nuitee: None,
            account_id: 1,
            budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
            ignav: None,
            shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
            rankable: Default::default(),
            run_id: 1,
            conversation_id: 1,
        };
        let out = rig::tool::Tool::call(&tool, query()).await.unwrap();
        assert!(
            out.notes.iter().any(|n| n.contains("3%") && n.contains("booking fee")),
            "the fee must travel with the prices it is baked into, got: {:?}",
            out.notes
        );

        // No fee, no note: nothing to disclose and nothing to explain away.
        let plain = FlightSearchTool {
            duffel: Some(client(&server, 0.0)),
            store: crate::store::Store::open(dir.path().join("u.duckdb")).unwrap(),
            nuitee: None,
            account_id: 1,
            budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
            ignav: None,
            shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
            rankable: Default::default(),
            run_id: 1,
            conversation_id: 1,
        };
        let out = rig::tool::Tool::call(&plain, query()).await.unwrap();
        assert!(!out.notes.iter().any(|n| n.contains("booking fee")), "got: {:?}", out.notes);
    }

    #[tokio::test]
    async fn a_refused_session_surfaces_its_status() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string("not enabled"))
            .mount(&server)
            .await;
        let err = client(&server, 0.0).booking_link(1, "https://t.me/b").await.unwrap_err();
        assert!(matches!(err, DuffelError::Api { status: 403, .. }), "got: {err}");
    }

    #[tokio::test]
    async fn quoted_prices_already_include_the_markup_the_traveller_will_pay() {
        // Otherwise Scout says 600 and the checkout says 618, which is
        // exactly the kind of gap this whole project exists to close.
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/air/offer_requests"))
            .respond_with(ResponseTemplate::new(201).set_body_json(json!({"data": {"offers": [
                {"id": "a", "total_amount": "100.00", "total_currency": "EUR",
                 "owner": {"name": "KLM"}, "slices": []},
                {"id": "b", "total_amount": "200.00", "total_currency": "EUR",
                 "owner": {"name": "TAP"}, "slices": []}
            ]}})))
            .mount(&server)
            .await;

        let flights = client(&server, 0.03).search(&query()).await.unwrap();
        assert_eq!(flights[0].price, 103.00);
        assert_eq!(flights[1].price, 206.00);
        // A uniform rate cannot reorder anything, so the ranking is
        // untouched by whatever the operator charges.
        let ranked = rank(flights).unwrap();
        assert_eq!(ranked.cheapest.offer_id, "a");
    }

    fn query() -> FlightQuery {
        FlightQuery {
            origin: "AMS".to_string(),
            destination: "LIS".to_string(),
            departure_date: "2026-09-14".to_string(),
            return_date: None,
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: None,
        }
    }
}

#[cfg(test)]
mod live {
    //! Ignored by default: needs `DUFFEL_API_KEY` and network.
    //!
    //! The mocked tests prove the parsing against a payload built from
    //! Duffel's own client types. This proves the types were right.
    use super::*;

    #[tokio::test]
    #[ignore]
    async fn searches_a_real_route() {
        let key = std::env::var("DUFFEL_API_KEY").expect("DUFFEL_API_KEY");
        let client = DuffelClient::new(reqwest::Client::new(), key, DUFFEL_API_BASE.to_string());
        let query = FlightQuery {
            origin: std::env::var("SCOUT_PROBE_ORIGIN").unwrap_or_else(|_| "LHR".into()),
            destination: std::env::var("SCOUT_PROBE_DESTINATION").unwrap_or_else(|_| "JFK".into()),
            departure_date: std::env::var("SCOUT_PROBE_DATE").unwrap_or_else(|_| "2026-09-14".into()),
            return_date: std::env::var("SCOUT_PROBE_RETURN").ok(),
            adults: None,
            cabin_class: None,
            max_connections: None,
            flex_days: std::env::var("SCOUT_PROBE_FLEX").ok().and_then(|f| f.parse().ok()),
        };

        // A flexible window is a fan-out over days, so it is exercised
        // through the tool rather than the single-date client call.
        if query.flex_days.is_some() {
            let dir = tempfile::tempdir().unwrap();
            let tool = FlightSearchTool {
                duffel: Some(client.clone()),
                store: crate::store::Store::open(dir.path().join("probe.duckdb")).unwrap(),
                nuitee: None,
                account_id: 1,
                budget: std::sync::Arc::new(crate::tools::budget::FlightBudget::default()),
                ignav: None,
                shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
                rankable: Default::default(),
                run_id: 1,
                conversation_id: 1,
            };
            let out = rig::tool::Tool::call(&tool, query).await.unwrap();
            println!("LIVE route={} bought={}", out.route, tool.budget.spent());
            for (label, group) in [
                ("Cheapest", &out.picks.cheapest),
                ("Fastest", &out.picks.fastest),
                ("Best balance", &out.picks.balanced),
            ] {
                for f in group {
                    println!(
                        "  {label:<13} {:>8.2} {} {:>8} {:<22} {:?}",
                        f.price, f.currency,
                        f.total_duration.clone().unwrap_or_default(), f.airline, f.price_status
                    );
                }
            }
            for day in &out.by_date {
                println!(
                    "  {} {:>8} {} ({} offers) {}",
                    day.date,
                    day.cheapest.map(|p| format!("{p:.2}")).unwrap_or_else(|| "-".into()),
                    day.currency.clone().unwrap_or_default(),
                    day.found,
                    day.airline.clone().unwrap_or_default(),
                );
            }
            assert_eq!(out.by_date.len(), 7, "a ±3 window is seven days");
            assert!(out.by_date.iter().any(|d| d.cheapest.is_some()));
            return;
        }

        let flights = client.search(&query).await.unwrap();
        println!("LIVE offers={}", flights.len());
        for f in flights.iter().take(3) {
            println!(
                "  {} {} {:.2} {} total={:?}min bags(checked={:?} carry_on={:?}) expires={:?}",
                f.offer_id, f.airline, f.price, f.currency, f.total_minutes,
                f.checked_bags, f.carry_on_bags, f.expires_at
            );
            for leg in &f.legs {
                println!(
                    "    {} -> {} dep {} arr {} {:?}min stops={} {:?}",
                    leg.origin, leg.destination, leg.departing_at_local, leg.arriving_at_local,
                    leg.duration_minutes, leg.stops, leg.flights
                );
            }
        }
        let ranked = FlightSearchOutput::new(&query, rank(flights));
        println!("LIVE ranked: {}", serde_json::to_string_pretty(&ranked).unwrap());

        // Every field the reply quotes must have survived the round trip.
        assert!(ranked.found > 0, "test mode should always have inventory");
        let cheapest = ranked.cheapest.expect("a cheapest offer");
        assert!(cheapest.price > 0.0);
        assert!(!cheapest.currency.is_empty());
        assert!(!cheapest.airline.is_empty(), "owner.name did not parse");
        assert!(!cheapest.legs.is_empty(), "slices did not parse");
        let leg = &cheapest.legs[0];
        assert_eq!(leg.origin, query.origin, "segment origin did not parse");
        assert!(!leg.departing_at_local.is_empty(), "departing_at did not parse");
        assert!(leg.duration_minutes.is_some(), "slice duration did not parse");
        assert!(
            leg.flights.iter().all(|f| f.len() > 2),
            "carrier + flight number did not join: {:?}",
            leg.flights
        );
    }
}

/// The two conversions everything above is built on: Duffel states both
/// durations and money as strings, and getting either wrong is silent.
#[cfg(test)]
mod scalar_tests {
    use super::*;

    #[test]
    fn iso_durations_become_whole_minutes() {
        assert_eq!(duration_minutes("PT2H30M"), Some(150));
        assert_eq!(duration_minutes("PT55M"), Some(55));
        assert_eq!(duration_minutes("PT3H"), Some(180));
        // Overnight legs carry a day component.
        assert_eq!(duration_minutes("P1DT2H5M"), Some(1565));
        // Seconds exist in the grammar and round away.
        assert_eq!(duration_minutes("PT1H0M30S"), Some(60));
    }

    #[test]
    fn a_duration_that_is_not_one_is_none_rather_than_zero() {
        // Zero would rank as the fastest flight in the set.
        assert_eq!(duration_minutes(""), None);
        assert_eq!(duration_minutes("2h30m"), None);
        assert_eq!(duration_minutes("PT"), None);
        assert_eq!(duration_minutes("tomorrow"), None);
    }

    #[test]
    fn amounts_arrive_as_strings_and_parse_numerically() {
        assert_eq!(amount("62.19"), Some(62.19));
        assert_eq!(amount("1000.00"), Some(1000.0));
        assert_eq!(amount("184"), Some(184.0));
        assert_eq!(amount(""), None);
        assert_eq!(amount("free"), None);
    }

    #[test]
    fn string_amounts_must_not_be_compared_as_text() {
        // The whole reason amounts are parsed: "1000.00" < "62.19" as text.
        assert!("1000.00" < "62.19");
        assert!(amount("1000.00") > amount("62.19"));
    }
}
