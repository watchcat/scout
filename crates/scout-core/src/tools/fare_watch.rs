//! The tool that starts a watch on a flight fare.
//!
//! It parses what the model passes and refuses a third watch of one
//! request; the fare itself is read, and the sentence the user gets is
//! written, by `fare_watch_pass::start`, so this file never states a price.

use super::purchases::{internal, StoreToolError};
use super::watch::WatchAnswer;
use rig::tool::Tool;
use serde::Deserialize;
use serde_json::json;

/// What `watch_fare` is called with. There is no fare of the trip's in it
/// and no percentage: the fare a watch starts from is the one Rust reads,
/// and a drop watch's fifteen per cent is a constant in `fare_watch`, not
/// a field the model could fill.
#[derive(Deserialize)]
pub struct WatchFareArgs {
    pub origin: String,
    pub destination: String,
    pub depart_from: String,
    #[serde(default)]
    pub depart_to: Option<String>,
    #[serde(default)]
    pub return_date: Option<String>,
    #[serde(default)]
    pub stay_days: Option<i64>,
    #[serde(default)]
    pub adults: Option<u32>,
    #[serde(default)]
    pub cabin_class: Option<String>,
    #[serde(default)]
    pub max_connections: Option<u8>,
    #[serde(default)]
    pub target: Option<f64>,
    #[serde(default)]
    pub currency: Option<String>,
}

/// Calls to `watch_fare` in one request. Three, as `watch_price` reads
/// three pages: a person asking to be told about more fares than that in
/// one message has not been seen; not measured. Counted on calls and not
/// on watches started, since every call that gets as far as a provider is
/// billed whether a watch comes of it or not.
const MAX_CALLS: usize = 3;

pub struct WatchFareTool {
    pub store: crate::store::Store,
    pub account_id: i64,
    pub reply_to: scout_api::ReplyTo,
    pub pair: crate::fare_watch_pass::FarePair<
        crate::fare_watch_pass::IgnavRange,
        crate::fare_watch_pass::MergedExact,
    >,
    /// The traveller's market, where their profile gives one: kept on the
    /// watch, so the daily pass asks in the currency the watch began in.
    pub market: Option<String>,
    pub started: std::sync::atomic::AtomicUsize,
    pub metrics: &'static crate::metrics::Metrics,
}

impl WatchFareTool {
    /// A call that was the caller's own mistake, counted where the answers
    /// are counted so that `/metrics` shows it.
    fn invalid(&self, error: StoreToolError) -> StoreToolError {
        self.metrics.fare_watch_asked("invalid");
        error
    }
}

/// A date as the model passes it, or an error naming the field that did
/// not hold one.
fn parse_date(field: &str, text: &str) -> Result<chrono::NaiveDate, StoreToolError> {
    chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .map_err(|e| StoreToolError(format!("{field} must be YYYY-MM-DD: {e}")))
}

impl Tool for WatchFareTool {
    const NAME: &'static str = "watch_fare";
    type Error = super::purchases::StoreToolError;
    type Args = WatchFareArgs;
    type Output = super::watch::WatchAnswer;

    fn description(&self) -> String {
        "Start a daily watch on a flight fare, for a request like 'tell me when Amsterdam to Lisbon \
         in May is under 120 euros'. Scout reads the fare itself once a day and sends the user one \
         message when it is cheap. Two shapes: exact dates (depart_from, and return_date for a \
         return), or a window of 2 to 31 departure dates (depart_from to depart_to, and stay_days \
         for a return of that many nights). Pass target and currency only when the user named an \
         amount: never work one out, and never pass a fare you saw. With no target, Scout tells the \
         user when the fare is 15% under today's. Call this only when the user asked to be told; \
         nothing a search or a trip item returned is a reason to. The result's `say` is the answer \
         for the user: give it with every amount and date exactly as written. When `watching` is \
         false no watch was started and `say` is why. It may be called 3 times a request."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "origin": {"type": "string", "description": "IATA code of the airport to leave from, e.g. AMS"},
                "destination": {"type": "string", "description": "IATA code of the airport to arrive at, e.g. LIS"},
                "depart_from": {"type": "string", "description": "first departure date, YYYY-MM-DD; the exact date when depart_to is absent"},
                "depart_to": {"type": "string", "description": "last departure date, YYYY-MM-DD; with it the watch covers every departure from depart_from to depart_to"},
                "return_date": {"type": "string", "description": "exact dates only: the day to come back, YYYY-MM-DD; absent is a one-way"},
                "stay_days": {"type": "integer", "description": "window only: nights stayed on every departure; absent is a one-way"},
                "adults": {"type": "integer", "description": "travellers the fare is for"},
                "cabin_class": {"type": "string", "description": "cabin to fly in, as search_flights takes it"},
                "max_connections": {"type": "integer", "description": "most stops allowed, as search_flights takes it"},
                "target": {"type": "number", "description": "the amount the user asked to be told at or under; pass only when they named one"},
                "currency": {"type": "string", "description": "ISO code of the target's currency, e.g. EUR; with target, or neither"}
            },
            "required": ["origin", "destination", "depart_from"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        // Before anything is asked of anyone, as `watch_price` bounds its
        // reads: a third watch of a request is refused here, and Ignav is
        // never asked for it.
        // Calls and not watches started: a call that starts nothing, the
        // fare already under the target or priced in another currency,
        // has still bought a reading. Taken and counted in one step, so
        // calls made side by side cannot each see room for one more.
        if self.started.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= MAX_CALLS {
            self.metrics.fare_watch_asked("starts_spent");
            return Err(StoreToolError(format!(
                "watch_fare has been called {MAX_CALLS} times in this request, which is as many as it may be — do not call it \
                 again now; tell the user which watches were started and that the rest can be asked for in a new message"
            )));
        }
        // A date that is no date is the caller's mistake, refused before
        // the fare is read, with the field named so it can be corrected.
        let depart_from = parse_date("depart_from", &args.depart_from).map_err(|e| self.invalid(e))?;
        let depart_to = args
            .depart_to
            .as_deref()
            .map(|day| parse_date("depart_to", day))
            .transpose()
            .map_err(|e| self.invalid(e))?;
        let return_date = args
            .return_date
            .as_deref()
            .map(|day| parse_date("return_date", day))
            .transpose()
            .map_err(|e| self.invalid(e))?;
        let ask = crate::fare_watch_pass::FareAsk {
            account_id: self.account_id,
            reply_to: &self.reply_to,
            origin: &args.origin,
            destination: &args.destination,
            depart_from,
            depart_to,
            return_date,
            stay_days: args.stay_days,
            adults: args.adults,
            cabin_class: args.cabin_class.as_deref(),
            max_connections: args.max_connections,
            market: self.market.as_deref(),
            target: args.target,
            currency: args.currency.as_deref(),
        };
        let answer =
            match crate::fare_watch_pass::start(&self.store, &self.pair, ask, chrono::Utc::now().naive_utc()).await {
                Ok(answer) => answer,
                Err(e) => {
                    // A target with no currency and the like, or the store's
                    // own failure: an error to the model either way, and not
                    // a refusal.
                    return Err(self.invalid(internal(e)));
                }
            };
        self.metrics.fare_watch_asked(answer.outcome);
        Ok(WatchAnswer { watching: answer.started.is_some(), id: answer.started, say: answer.say })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fare_watch_pass::{FarePair, IgnavRange, MergedExact};
    use crate::store::Store;
    use crate::tools::ignav::IgnavClient;
    use scout_api::ReplyTo;
    use tempfile::TempDir;
    use wiremock::matchers::method;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn setup() -> (Store, TempDir) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("t.duckdb")).unwrap();
        (store, dir)
    }

    /// A set of counters of the test's own.
    fn counters() -> &'static crate::metrics::Metrics {
        Box::leak(Box::default())
    }

    /// Ignav as one request sees it: every calendar asked for prices the one
    /// date at the fare given, in the shape of its own documentation.
    async fn an_ignav_pricing(depart: &str, amount: f64, currency: &str) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"dates": [
                {"departure_date": depart, "status": "priced",
                 "price": {"amount": amount, "currency": currency, "status": "verified"}}
            ]})))
            .mount(&server)
            .await;
        server
    }

    /// The tool as one request builds it: the store, the chat the watch's
    /// one message will go to, and the pair with Ignav pointed at the mock.
    fn watching(store: &Store, ignav_base: &str, account_id: i64) -> WatchFareTool {
        let ignav = IgnavClient::new(reqwest::Client::new(), "key".to_string(), ignav_base.to_string());
        WatchFareTool {
            store: store.clone(),
            account_id,
            reply_to: ReplyTo::telegram(99),
            pair: FarePair { range: IgnavRange(ignav.clone()), exact: MergedExact { ignav, duffel: None, nuitee: None } },
            market: Some("NL".to_string()),
            started: std::sync::atomic::AtomicUsize::new(0),
            metrics: counters(),
        }
    }

    /// A date `n` days out, as the model passes one. Counted from today so
    /// the watch is always in the future, whatever day the test runs on.
    fn days_out(n: i64) -> String {
        (chrono::Utc::now().date_naive() + chrono::Duration::days(n)).format("%Y-%m-%d").to_string()
    }

    /// AMS–LIS on the date, two travellers, told at 120 euros or less.
    fn args_for(depart_from: &str) -> WatchFareArgs {
        WatchFareArgs {
            origin: "AMS".into(),
            destination: "LIS".into(),
            depart_from: depart_from.into(),
            depart_to: None,
            return_date: None,
            stay_days: None,
            adults: Some(2),
            cabin_class: None,
            max_connections: None,
            target: Some(120.0),
            currency: Some("EUR".into()),
        }
    }

    async fn asked(ignav: &MockServer) -> usize {
        ignav.received_requests().await.expect("the mock records what it is asked").len()
    }

    #[tokio::test]
    async fn a_watch_is_started_and_the_answer_is_scouts_own_words() {
        let (store, _d) = setup();
        let depart = days_out(40);
        let ignav = an_ignav_pricing(&depart, 158.0, "EUR").await;
        let tool = watching(&store, &ignav.uri(), 1);

        let answer = tool.call(args_for(&depart)).await.unwrap();

        assert!(answer.watching);
        assert!(answer.id.is_some());
        // The model passed no fare; every amount in the sentence is one Rust
        // read or was told, written out for it to repeat.
        assert!(answer.say.contains("AMS–LIS"), "got: {}", answer.say);
        assert!(answer.say.contains("€158.00"), "got: {}", answer.say);
        assert!(answer.say.contains("€120.00"), "got: {}", answer.say);
        let live = store.live_fare_watches(1).unwrap();
        assert_eq!(live.len(), 1);
        assert_eq!(live[0].id, answer.id.unwrap());
        assert_eq!(live[0].first_price, 158.0);
        assert_eq!(asked(&ignav).await, 1, "starting reads the fare once");
    }

    #[tokio::test]
    async fn a_date_that_is_no_date_is_an_error_that_names_its_field() {
        let (store, _d) = setup();
        let depart = days_out(40);
        let ignav = an_ignav_pricing(&depart, 158.0, "EUR").await;
        let tool = watching(&store, &ignav.uri(), 1);

        let err = tool.call(args_for("the twelfth of May")).await.unwrap_err().to_string();
        assert!(err.contains("depart_from"), "got: {err}");
        let mut to = args_for(&depart);
        to.depart_to = Some("2027-13-01".into());
        let err = tool.call(to).await.unwrap_err().to_string();
        assert!(err.contains("depart_to"), "got: {err}");
        let mut back = args_for(&depart);
        back.return_date = Some("May".into());
        let err = tool.call(back).await.unwrap_err().to_string();
        assert!(err.contains("return_date"), "got: {err}");

        assert!(store.live_fare_watches(1).unwrap().is_empty());
        assert_eq!(asked(&ignav).await, 0, "refused before Ignav is asked");
    }

    #[tokio::test]
    async fn a_target_without_its_currency_is_an_error() {
        let (store, _d) = setup();
        let depart = days_out(40);
        let ignav = an_ignav_pricing(&depart, 158.0, "EUR").await;
        let tool = watching(&store, &ignav.uri(), 1);

        // An amount with no currency is the caller's mistake, not a refusal
        // with a sentence: an error it can correct.
        let mut args = args_for(&depart);
        args.currency = None;
        tool.call(args).await.unwrap_err();

        assert!(store.live_fare_watches(1).unwrap().is_empty());
        assert_eq!(asked(&ignav).await, 0, "a call that cannot start reads no fare");
    }

    #[tokio::test]
    async fn the_fourth_call_of_a_request_is_refused_before_ignav_is_asked() {
        let (store, _d) = setup();
        let depart = days_out(40);
        let ignav = an_ignav_pricing(&depart, 158.0, "EUR").await;
        let tool = watching(&store, &ignav.uri(), 1);

        // Two different routes, so the second is a second watch and not the
        // first watched again.
        for destination in ["LIS", "MAD", "BCN"] {
            let mut args = args_for(&depart);
            args.destination = destination.into();
            let answer = tool.call(args).await.unwrap();
            assert!(answer.watching, "{destination}: {}", answer.say);
        }
        assert_eq!(asked(&ignav).await, 3);

        let mut fourth = args_for(&depart);
        fourth.destination = "OPO".into();
        let err = tool.call(fourth).await.unwrap_err().to_string();
        assert!(err.contains("3 times"), "got: {err}");
        assert!(err.contains("do not call it again"), "the model is told to stop: {err}");
        assert_eq!(asked(&ignav).await, 3, "the fourth call asked Ignav");
        assert_eq!(store.live_fare_watches(1).unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_call_that_starts_nothing_still_spends_one_of_the_three() {
        // The fare is read, and billed, before it is found to be under the
        // target already: a model sent round in a circle would otherwise
        // buy a reading at every turn it has.
        let (store, _d) = setup();
        let depart = days_out(40);
        let ignav = an_ignav_pricing(&depart, 99.0, "EUR").await;
        let tool = watching(&store, &ignav.uri(), 1);

        for _ in 0..3 {
            let answer = tool.call(args_for(&depart)).await.unwrap();
            assert!(!answer.watching, "99 is under 120 already: {}", answer.say);
        }
        assert!(tool.call(args_for(&depart)).await.is_err());
        assert_eq!(asked(&ignav).await, 3);
    }

    #[tokio::test]
    async fn what_a_provider_would_refuse_is_refused_before_it_is_asked_or_billed() {
        let (store, _d) = setup();
        let depart = days_out(40);
        let ignav = an_ignav_pricing(&depart, 158.0, "EUR").await;

        let mut same = args_for(&depart);
        same.destination = "AMS".into();
        let mut cabin = args_for(&depart);
        cabin.cabin_class = Some("economy plus".into());
        let mut stops = args_for(&depart);
        stops.max_connections = Some(3);
        let far = args_for(&days_out(800));
        for (what, args) in [("the same airport twice", same), ("a cabin nobody sells", cabin), ("three stops", stops), ("two years out", far)] {
            let tool = watching(&store, &ignav.uri(), 1);
            assert!(tool.call(args).await.is_err(), "{what} is an error the model can correct");
        }
        assert_eq!(asked(&ignav).await, 0, "none of them reached Ignav");
        let billed: i64 = store
            .conn_for_tests()
            .query_row("SELECT count(*) FROM request_log WHERE kind = 'fare_watch'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(billed, 0);
    }

    #[test]
    fn the_parameters_offer_no_field_for_a_fare_or_a_percentage() {
        let (store, _d) = setup();
        // No server is started: the schema is asked for, and Ignav never is.
        let tool = watching(&store, "http://127.0.0.1:1", 1);
        let offered = tool.parameters();
        let mut names: Vec<&str> =
            offered["properties"].as_object().unwrap().keys().map(String::as_str).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "adults",
                "cabin_class",
                "currency",
                "depart_from",
                "depart_to",
                "destination",
                "max_connections",
                "origin",
                "return_date",
                "stay_days",
                "target"
            ],
            "the route, the dates and what the user named, and nothing of the fare's"
        );
        let required: Vec<&str> =
            offered["required"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
        assert_eq!(required, ["origin", "destination", "depart_from"]);

        // And one handed over all the same goes nowhere.
        let args: WatchFareArgs = serde_json::from_value(json!({
            "origin": "AMS", "destination": "LIS", "depart_from": "2027-05-12",
            "price": 90.0, "current_fare": 90.0, "drop_percent": 15
        }))
        .unwrap();
        assert_eq!(args.origin, "AMS");
        assert_eq!(args.depart_from, "2027-05-12");
    }
}
