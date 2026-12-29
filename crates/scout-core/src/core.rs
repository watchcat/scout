use crate::agent::AgentDeps;
use crate::config::Config;
use crate::store::Store;
use crate::tools::kagi::{KagiClient, KAGI_API_BASE};
use std::collections::HashSet;
use std::time::Duration;

// The payload of `GET /v1/deliveries` once there is one, so it lives with
// the rest of what both sides speak rather than here.
use scout_api::DueDelivery;

/// Everything answering a question needs, and nothing about how the question
/// arrived.
///
/// In phase 2b-2 this is what the HTTP service owns. Nothing here may learn
/// what a `ChatId` is.
pub struct Core {
    pub(crate) cfg: Config,
    pub(crate) deps: AgentDeps,
    /// Woken when something is queued for a channel to deliver.
    ///
    /// The reminder tick runs every fifteen minutes, which is right for a
    /// date-scheduled reminder and far too slow for a thread someone is
    /// about to read on their phone. The tick stays as a floor, so a missed
    /// signal is a delay rather than a lost mirror.
    pub(crate) mirror_wake: std::sync::Arc<tokio::sync::Notify>,
    /// Woken when who may talk to the bot has changed somewhere the bot
    /// did not see — a web sign-in, a Telegram id linked on the account
    /// page. The Telegram gate reads an in-memory set that was loaded at
    /// start-up, and the web crate cannot reach it, so without this a
    /// person admitted in the browser stayed a stranger at the gate until
    /// the next deploy.
    pub(crate) membership_wake: std::sync::Arc<tokio::sync::Notify>,
    /// Woken when a mail has been stored for the extractor. The inbox
    /// worker polls as a floor, like the mirror drain; this is what makes a
    /// forwarded booking show up while the person is still looking.
    pub(crate) inbox_wake: std::sync::Arc<tokio::sync::Notify>,
    /// One geocoder for the process, because its pacing is per process.
    pub(crate) geocoder: crate::geo::Geocoder,
}

/// What a reorder reminder says, wherever it is delivered.
///
/// Named rather than written inline at the one call site, because "every
/// channel says the same sentence" is the claim the whole payload design
/// rests on, and an anonymous literal is one careless edit from breaking it
/// quietly.
pub fn reminder_text(item: &str) -> String {
    format!("⏰ Time to reorder {item} — want me to search for deals?")
}

/// Who may talk to this bot, for the start-up log.
pub struct Population {
    pub founders: usize,
    pub admins: usize,
    pub daily_cap: i64,
}

/// Whether someone arriving right now can get in.
///
/// Deliberately not a count. How many seats are left is nobody's business
/// outside this process; whether it is worth turning up is everybody's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    /// A round is open and has room. `join_url` is `None` only when the bot
    /// could not read its own address at start-up, which disables the link
    /// rather than sending anyone somewhere that is not ours.
    Open { join_url: Option<String> },
    /// Full, closed, or no round at all. One answer on purpose: which it is
    /// tells a stranger about rounds they were not invited to.
    Full,
}

/// Founders are the people paying for the bot, named in the environment by
/// Telegram id because that is the only name they had when the list was
/// written. Exempt from the daily cap.
pub fn is_founder(founders: &HashSet<i64>, telegram_id: i64) -> bool {
    founders.contains(&telegram_id)
}

/// Admin rights are likewise granted by Telegram id in the environment.
pub fn is_admin_id(admins: &HashSet<i64>, telegram_id: i64) -> bool {
    admins.contains(&telegram_id)
}

impl Core {
    /// Opens the database and builds every client the agent can use.
    ///
    /// `return_url` is the bot's own address, from `getMe`. Two things read
    /// it: Duffel Links, as where to send a traveller after checkout, and
    /// `admission`, as the base of the join link a stranger is offered. They
    /// agree today only because the bot's own chat is the one address Scout
    /// owns — that is a coincidence the type does not enforce, and it is why
    /// this wants to become a named concept rather than a borrowed field. Taking it here is a deliberate
    /// simplification while there is one channel: it is really a property of
    /// the channel, not of the process, and a core serving two channels has
    /// two return addresses where a constructor argument holds one. The path
    /// out is already there — `build_agent` is built per incoming message
    /// and reads the field at that point — so this moves to the request when
    /// a second channel arrives.
    pub fn start(cfg: Config, return_url: Option<String>) -> anyhow::Result<Self> {
        let store = Store::open(&cfg.db_path)?;

        // A founder is admitted by `ALLOWED_TELEGRAM_USER_IDS` and holds no
        // seat; one holding a seat anyway is a seat the round has lost for
        // nobody, and `rounds` counts it against capacity all the same.
        // `identity::link` stops new ones arriving — this is here because a
        // seat handed out before that rule existed is reachable no other
        // way, and one was: a merge moved a seat onto a founder in
        // production before the rule was written.
        //
        // The trade is deliberate. Someone taken off the founder list no
        // longer has a seat to fall back on, because their access came from
        // the list; re-admitting them is an invite, not a leftover row.
        //
        // `account_for_telegram` would mint an account for an id it has not
        // seen, so it is only ever asked about ids `active_members` just
        // returned — every one of which already has an identity row.
        for telegram_id in store.active_members()? {
            if cfg.allowed_user_ids.contains(&telegram_id) {
                let account_id = store.account_for_telegram(telegram_id)?;
                if store.release_seat(account_id)? {
                    tracing::info!(telegram_id, "handed back a seat held by a founder");
                }
            }
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()?;
        let kagi = KagiClient::new(http.clone(), cfg.kagi_api_key.clone(), KAGI_API_BASE.to_string());
        // Said out loud, since nothing else would show which model a
        // title came from.
        if let Some(s) = &cfg.side_llm {
            tracing::info!(model = %s.model, base_url = %s.base_url, "the side calls go to a second model");
        }
        let gateway = match &cfg.llm {
            Some(layout) => {
                tracing::info!(targets = layout.targets.len(), tiers = layout.tiers.len(), "model routes come from LLM_CONFIG");
                if let Some(chooser) = &layout.chooser {
                    tracing::info!(live = chooser.live, model = %chooser.model, "a chooser is asked which tier a run goes to; when not live, its answers are only recorded");
                }
                crate::llm::Gateway::from_layout(layout, Some(store.clone()))?
            }
            None => crate::llm::Gateway::new(crate::llm::Routes::legacy(&cfg)?, crate::llm::Limits::legacy(), Some(store.clone())),
        };
        let ebay = cfg.ebay_credentials.clone().map(|(id, secret)| {
            crate::tools::ebay::EbayClient::new(
                http.clone(),
                id,
                secret,
                cfg.ebay_marketplace.clone(),
                crate::tools::ebay::EBAY_API_BASE.to_string(),
            )
        });
        tracing::info!(ebay_api = ebay.is_some(), "eBay Browse API verification");
        let marktplaats = crate::tools::marktplaats::MarktplaatsClient::new(
            http.clone(),
            crate::tools::marktplaats::MARKTPLAATS_BASE.to_string(),
        );

        // The pod's when there is one, and then never a Chrome of this
        // process's own, even when the pod is down. A render that fails is
        // then told as any failed render is; unlike a machine with no
        // Chrome, a walled host is not closed for the request, so each of
        // its pages asks the pod again.
        let renderer = crate::tools::browser::renderer_for(cfg.browser_url.as_ref(), crate::tools::browser::find_chrome)?;
        tracing::info!(
            headless_browser = renderer.is_some(),
            renders_with = renderer.as_ref().map(crate::tools::browser::Renderer::describe).unwrap_or_default(),
            "fallback renderer"
        );

        let bol = cfg.bol_credentials.clone().map(|(id, secret)| {
            crate::tools::bol::BolClient::new(
                http.clone(),
                id,
                secret,
                cfg.bol_country.clone(),
                crate::tools::bol::BOL_API_BASE.to_string(),
                crate::tools::bol::BOL_LOGIN_BASE.to_string(),
            )
        });
        tracing::info!(bol_api = bol.is_some(), "bol.com Catalog API");

        let perplexity = cfg.perplexity_api_key.clone().map(|key| {
            crate::tools::perplexity::PerplexityClient::new(
                http.clone(),
                key,
                crate::tools::perplexity::PERPLEXITY_API_BASE.to_string(),
            )
        });
        tracing::info!(
            perplexity = perplexity.is_some(),
            "second search engine (Kagi always on)"
        );

        let duffel = cfg.duffel_api_key.clone().map(|key| {
            crate::tools::duffel::DuffelClient::new(
                http.clone(),
                key,
                crate::tools::duffel::DUFFEL_API_BASE.to_string(),
            )
            .with_markup(cfg.duffel_markup_rate)
        });
        tracing::info!(
            duffel_api = duffel.is_some(),
            markup_rate = cfg.duffel_markup_rate,
            links = cfg.duffel_links_enabled,
            ignav = cfg.ignav_api_key.is_some(),
            nuitee = cfg.nuitee_api_key.is_some(),
            "flight search"
        );
        let nuitee = cfg.nuitee_api_key.clone().map(|key| {
            crate::tools::nuitee::NuiteeClient::new(http.clone(), key, cfg.nuitee_base_url.clone())
                .with_currency(&cfg.nuitee_currency)
        });
        // A sandbox key answers like a real one, with flights nobody flies.
        if nuitee.as_ref().is_some_and(|client| client.is_sandbox()) {
            tracing::warn!("NUITEE_API_KEY is a sandbox key: the flights Nuitee returns are invented");
        }

        // The pod's sessions, for the shop desk, where the desk is on for
        // anyone. `Config` has already refused a desk with no pod.
        let sessions = match (&cfg.browser_url, cfg.shop_desk) {
            (Some(pod), desk) if desk != crate::config::ShopDesk::Off => {
                Some(crate::tools::sessions::Sessions::at(pod).map_err(|e| anyhow::anyhow!("the browser pod's sessions: {e}"))?)
            }
            _ => None,
        };
        tracing::info!(shop_desk = ?cfg.shop_desk, "shop desk");

        let web = crate::net_guard::OpenWeb::new(Duration::from_secs(30))?;
        let http_for_ignav = http.clone();
        let esim = cfg.esim.clone().map(std::sync::Arc::new);
        if let Some(ref esim_cfg) = esim {
            let outcomes = crate::esim::sync::sync_file_sources(esim_cfg, &store);
            for o in &outcomes {
                match &o.result {
                    Ok(sum) => tracing::info!(
                        provider = %o.provider_id,
                        upserted = sum.plans_upserted,
                        deactivated = sum.plans_deactivated,
                        "eSIM file catalog synced"
                    ),
                    Err(err) => tracing::warn!(
                        provider = %o.provider_id,
                        error = %err,
                        "eSIM file catalog sync failed"
                    ),
                }
            }
        }
        tracing::info!(
            esim_enabled = esim.is_some(),
            remote_sources = esim.as_ref().is_some_and(|e| e.has_remote_sources()),
            "eSIM catalog"
        );
        let deps = AgentDeps {
            gateway,
            sessions,
            kagi,
            renderer,
            bol,
            perplexity,
            web,
            ebay,
            duffel,
            marktplaats,
            store,
            secondhand_sites: cfg.secondhand_sites.clone(),
            metrics: crate::metrics::global(),
            return_url,
            links_enabled: cfg.duffel_links_enabled,
            shown: std::sync::Arc::new(crate::tools::shown::ShownFlights::default()),
            rankable: std::sync::Arc::new(crate::tools::rankable::RankableRuns::default()),
            running: std::sync::Arc::new(dashmap::DashSet::new()),
            runs: std::sync::Arc::new(tokio::sync::Semaphore::new(crate::run::MAX_CONCURRENT_RUNS)),
            nuitee,
            ignav: cfg.ignav_api_key.clone().map(|key| {
                crate::tools::ignav::IgnavClient::new(
                    http_for_ignav,
                    key,
                    crate::tools::ignav::IGNAV_API_BASE.to_string(),
                )
            }),
            esim,
        };

        let geocoder = crate::geo::Geocoder::new(reqwest::Client::new(), &cfg.nominatim_base_url, cfg.nominatim_email.as_deref());
        Ok(Self {
            cfg,
            deps,
            geocoder,
            mirror_wake: std::sync::Arc::new(tokio::sync::Notify::new()),
            membership_wake: std::sync::Arc::new(tokio::sync::Notify::new()),
            inbox_wake: std::sync::Arc::new(tokio::sync::Notify::new()),
        })
    }

    /// Everyone currently admitted, as Telegram ids, for the adapter's gate.
    ///
    /// A read at start-up and nothing more: the gate runs on every update,
    /// including from strangers, so it must not touch the database.
    pub fn members(&self) -> anyhow::Result<Vec<i64>> {
        self.deps.store.active_members()
    }

    /// The bot's own address, or `None` when `getMe` could not be read at
    /// start-up.
    ///
    /// Handed out because the web pages need Scout's Telegram name twice:
    /// the login widget has to say which bot it signs people into, and a
    /// member's account page offers the chat as the way to actually use
    /// Scout until there is a web one. Read from here rather than
    /// configured a second time, so it cannot drift from the token — the
    /// same reason `start` asks Telegram for it instead of taking it from
    /// the environment. `None` means no widget and no link, not a guess:
    /// see `admission`, which makes the same choice about the join link.
    pub fn return_url(&self) -> Option<&str> {
        self.deps.return_url.as_deref()
    }

    /// For the start-up log line.
    pub fn schema_version(&self) -> anyhow::Result<i64> {
        self.deps.store.schema_version()
    }

    /// Periodic sync cadence for remote eSIM catalog sources, or `None` when
    /// `ESIM_CONFIG` is unset or defines only local file sources.
    pub fn esim_sync_interval(&self) -> Option<Duration> {
        let esim = self.deps.esim.as_deref()?;
        if !esim.has_remote_sources() {
            return None;
        }
        Some(Duration::from_secs(esim.sync_interval_hours.saturating_mul(3600)))
    }

    /// Run all configured eSIM catalog adapters (local files and remote APIs/feeds).
    pub async fn sync_esim_catalog(&self) -> Vec<crate::esim::sync::SyncOutcome> {
        let Some(ref esim) = self.deps.esim else {
            return Vec::new();
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let store = std::sync::Arc::new(self.deps.store.clone());
        crate::esim::sync::sync_all(esim, store, &client).await
    }

    /// Founders, admins and the cap, for the same log line.
    pub fn population(&self) -> Population {
        Population {
            founders: self.cfg.allowed_user_ids.len(),
            admins: self.cfg.admin_user_ids.len(),
            daily_cap: self.cfg.invite_daily_requests,
        }
    }

    pub fn is_founder(&self, id: crate::ids::TelegramId) -> bool {
        is_founder(&self.cfg.allowed_user_ids, id.0)
    }

    /// Whether this account belongs to a founder.
    ///
    /// A founder is a Telegram id by configuration — `ALLOWED_TELEGRAM_USER_IDS`
    /// — so the question can only be asked of an account by looking up which
    /// Telegram ids it can prove. That is one query, and it buys the right
    /// answer for a founder who signs in from a browser instead.
    pub async fn founder_account(&self, account_id: i64) -> anyhow::Result<bool> {
        let store = self.store();
        let ids = blocking(move || store.telegram_ids(account_id)).await?;
        Ok(ids.iter().any(|id| self.cfg.allowed_user_ids.contains(id)))
    }

    /// The program that draws a PDF's pages; see `Config::pdftoppm`.
    pub fn pdftoppm(&self) -> &str {
        &self.cfg.pdftoppm
    }

    pub fn is_admin(&self, id: crate::ids::TelegramId) -> bool {
        is_admin_id(&self.cfg.admin_user_ids, id.0)
    }

    /// The pod's sessions when the shop desk is offered to this account,
    /// and nothing when it is not: off, or on for admins and this is none.
    /// An account whose identities cannot be read is not an admin.
    pub(crate) async fn shop_desk_for(&self, account_id: i64) -> Option<crate::tools::sessions::Sessions> {
        let sessions = self.deps.sessions.clone()?;
        let offered = match self.cfg.shop_desk {
            crate::config::ShopDesk::Off => false,
            crate::config::ShopDesk::All => true,
            crate::config::ShopDesk::Admins => self.is_admin_account(account_id).await.unwrap_or(false),
        };
        offered.then_some(sessions)
    }

    /// Whether any Telegram identity on this account is an admin. The web
    /// has accounts, not Telegram ids, and this is the one place the two
    /// are joined for the purpose.
    pub async fn is_admin_account(&self, account_id: i64) -> anyhow::Result<bool> {
        let store = self.store();
        let ids = blocking(move || store.telegram_ids(account_id)).await?;
        Ok(ids.into_iter().any(|id| self.is_admin(crate::ids::TelegramId(id))))
    }

    /// A handle on the database, for this crate only. `store` is private, so
    /// a return type of `Store` is itself what keeps this in here.
    pub(crate) fn store(&self) -> crate::store::Store {
        self.deps.store.clone()
    }

    /// Whether Nuitee is answering from its sandbox, where the flights are
    /// invented: `/stat` says so beside what was asked of it.
    pub(crate) fn nuitee_is_sandbox(&self) -> bool {
        self.deps.nuitee.as_ref().is_some_and(|client| client.is_sandbox())
    }

    /// Something is waiting. Wakes a drain that is asleep; harmless if none
    /// is listening.
    pub fn wake_mirror(&self) {
        self.mirror_wake.notify_one();
    }

    /// Resolves when something has been queued.
    pub async fn mirror_waiting(&self) {
        self.mirror_wake.notified().await;
    }

    /// A mail is waiting for the extractor. Wakes a worker that is asleep;
    /// a permit is kept if none is listening yet, so a mail stored before
    /// the worker started is read on its first pass.
    pub fn wake_inbox(&self) {
        self.inbox_wake.notify_one();
    }

    /// Resolves when a mail has been stored since the last time this
    /// resolved.
    pub async fn inbox_waiting(&self) {
        self.inbox_wake.notified().await;
    }

    /// Membership changed where the bot could not see it. Wakes a watcher
    /// that is asleep; a permit is kept if none is listening yet, so a
    /// change made before the watcher started is not lost.
    pub fn note_membership_changed(&self) {
        self.membership_wake.notify_one();
    }

    /// Resolves once membership has changed since the last time this
    /// resolved. Read `members` after it does.
    pub async fn membership_changed(&self) {
        self.membership_wake.notified().await;
    }

    /// Everything due to be delivered on one channel today.
    ///
    /// Which day it is is decided here rather than passed in, because a
    /// channel that chose the date could quietly shift everyone's cadence.
    /// Rows core would refuse to act on are logged and left where they are:
    /// skipping one is not an error worth abandoning the tick for.
    pub async fn due_deliveries(&self, channel: &str) -> anyhow::Result<Vec<DueDelivery>> {
        let store = self.store();
        let channel = channel.to_string();
        let today = chrono::Local::now().date_naive();
        blocking(move || {
            let due = store.due_reminders(&today.to_string())?;
            Ok(due
                .into_iter()
                .filter(|r| r.channel == channel)
                .filter(|r| crate::schedule::next_date(r, today).is_some())
                .map(|r| DueDelivery {
                    id: r.id,
                    channel: r.channel,
                    address: r.address,
                    text: reminder_text(&r.item),
                })
                .collect())
        })
        .await
    }

    /// The delivery arrived: move the reminder on to its next date.
    ///
    /// A channel that does not call this leaves the row untouched, which is
    /// how a failed send retries on the next tick. Advancing from the date
    /// the row already held rather than from today keeps the cadence
    /// anchored to the original date, and makes a second acknowledgement
    /// harmless: once the row is no longer due there is nothing to find.
    ///
    /// Takes the channel as well as the id because ids are sequential and
    /// mean nothing on their own: without it, one channel could acknowledge
    /// another's reminder, the row would advance, and the person who was
    /// actually waiting would simply not be reminded — with no error
    /// anywhere, because a successful advance looks the same either way.
    /// Over HTTP that is an id no one has to guess.
    ///
    /// Two costs come from an acknowledgement that carries nothing else, and
    /// both are deliberate, because a channel that has sent a message knows
    /// its own name and the id it was given and nothing more. It re-reads
    /// the due rows to find the one being acknowledged, so a tick delivering
    /// n reminders runs 2n+1 queries where one process ran n+1; that is
    /// cheap at this table's size and would not be over a network.
    /// And it works out today for itself, so a tick that spans local midnight
    /// and lands exactly on an interval boundary can push a reminder one
    /// interval further than intended — a single skipped reorder prompt, at
    /// most once a night, in exchange for an acknowledgement that needs no
    /// clock agreement between the two sides.
    pub async fn delivery_done(&self, channel: &str, id: i64) -> anyhow::Result<()> {
        let store = self.store();
        let channel = channel.to_string();
        let today = chrono::Local::now().date_naive();
        blocking(move || {
            let Some(reminder) = store
                .due_reminders(&today.to_string())?
                .into_iter()
                .find(|r| r.id == id && r.channel == channel)
            else {
                return Ok(());
            };
            let Some(next_due) = crate::schedule::next_date(&reminder, today) else {
                return Ok(());
            };
            store.set_next_due(id, &next_due.to_string())
        })
        .await
    }

    /// Records a request against an account.
    /// How many text and photo requests this account has made since
    /// midnight UTC — the number the daily cap is measured against.
    pub async fn requests_today(&self, account_id: i64) -> anyhow::Result<i64> {
        let store = self.store();
        blocking(move || store.requests_today(account_id)).await
    }

    pub async fn log_request(&self, account_id: i64, kind: &'static str) -> anyhow::Result<()> {
        let store = self.store();
        blocking(move || store.log_request(account_id, kind)).await
    }

    /// Remembers what to call someone, under their account.
    pub async fn note_display_name(&self, telegram_id: i64, name: String) -> anyhow::Result<()> {
        let store = self.store();
        blocking(move || {
            let account_id = store.account_for_telegram(telegram_id)?;
            store.remember_user(account_id, &name)
        })
        .await
    }

    /// Records where someone last spoke, so an announcement can reach them.
    pub async fn note_address(
        &self,
        telegram_id: i64,
        channel: &'static str,
        address: String,
    ) -> anyhow::Result<()> {
        let store = self.store();
        blocking(move || {
            let account_id = store.account_for_telegram(telegram_id)?;
            store.note_delivery(account_id, channel, &address)
        })
        .await
    }

    /// Accounts with no recorded name, as (account, telegram id), for a
    /// channel that can go and ask.
    pub async fn accounts_missing_names(&self, limit: usize) -> anyhow::Result<Vec<(i64, i64)>> {
        let store = self.store();
        blocking(move || store.accounts_missing_display_names(limit)).await
    }

    /// Files a name a channel looked up, under the account it belongs to.
    pub async fn record_name(&self, account_id: i64, name: String) -> anyhow::Result<()> {
        let store = self.store();
        blocking(move || store.remember_user(account_id, &name)).await
    }

    /// Takes a backup now and prunes old ones. Returns where it went.
    ///
    /// Runs off the async runtime: the copy holds the store's mutex for its
    /// duration, and that mutex is shared with the agent.
    pub async fn backup(&self, reason: crate::backup::Reason) -> anyhow::Result<std::path::PathBuf> {
        let store = self.store();
        let db = std::path::PathBuf::from(&self.cfg.db_path);
        blocking(move || {
            let dir = crate::backup::dir_for(&db);
            std::fs::create_dir_all(&dir)?;
            let to = dir.join(crate::backup::file_name_now(reason));
            store.backup_to(&to)?;
            crate::backup::prune(&dir, crate::backup::KEEP)?;
            Ok(to)
        })
        .await
    }

    /// How long a login token is kept past its own expiry.
    ///
    /// Consumed rows outlive their expiry so that "already used" and
    /// "expired" stay distinguishable, which is advice worth giving to
    /// somebody who pressed the button twice this morning and not to
    /// somebody opening a week-old email. A day covers the first and ends
    /// the table's growth, which was one row per sign-in attempt, kept
    /// forever, written by anyone who can reach the form.
    const LOGIN_TOKEN_KEEP_SECS: i64 = 86_400;

    /// Housekeeping that has to happen whether or not a channel is running.
    ///
    /// Spawned by whoever owns the process — `main` today, the core binary
    /// once core has one of its own. Deliberately not part of the Telegram
    /// scheduler: a backup should not depend on a chat client existing.
    pub async fn run_maintenance(self: std::sync::Arc<Self>) {
        // Hourly checks against a daily threshold, so a restart cannot skip a
        // day and the check itself costs a stat call.
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(3600));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let dir = crate::backup::dir_for(std::path::Path::new(&self.cfg.db_path));
        loop {
            ticker.tick().await;

            // Every hour rather than with the nightly backup: this is the
            // one table whose size a stranger decides, so it should not
            // wait behind a check about something else. One DELETE over a
            // small table, and a failure is not a reason to skip the
            // backup below.
            match self.prune_login_tokens().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "expired login tokens dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune login tokens"),
            }

            // The other thing that grows on its own. Two days idle and not
            // pinned, any scope — see the threads design doc.
            match self.expire_threads().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(expired = n, "idle threads dropped"),
                Err(e) => tracing::warn!(error = %e, "could not expire idle threads"),
            }

            // And the one the sweep above cannot reach: a pinned thread
            // never ages out, so its log — a full one now, tool traffic
            // included — grows for as long as the person keeps using it.
            match self.trim_message_logs().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(trimmed = n, "message log rows beyond the cap dropped"),
                Err(e) => tracing::warn!(error = %e, "could not trim the message logs"),
            }

            // Traces grow with every run, whichever thread it was in, and
            // nothing else deletes them: a trace is read for a while after
            // its answer and never again.
            match self.trim_traces().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(trimmed = n, "runs beyond the cap dropped with their traces"),
                Err(e) => tracing::warn!(error = %e, "could not trim the traces"),
            }

            // Mail is somebody else's words kept on our disk, with their
            // attachments; a month is long enough to decide on a booking
            // and nothing else about an old mail is wanted.
            match self.sweep_inbox().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(swept = n, "old mail dropped with its files"),
                Err(e) => tracing::warn!(error = %e, "could not sweep the inbox"),
            }

            // The files the sweep above cannot reach. An attachment is
            // owned through the mail it came with or through the trip
            // behind its item; when both are gone nobody can download it,
            // no listing draws it, and the inbox sweep's deletes are keyed
            // on a mail id that no longer exists. Deleting a row nothing
            // can reach loses nothing, and this is the only thing that
            // clears the ones an older build stranded.
            match self.sweep_orphaned_attachments().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(swept = n, "files no mail and no trip could reach dropped"),
                Err(e) => tracing::warn!(error = %e, "could not sweep the orphaned files"),
            }

            // The two tables that only ever grew: a row per request, and a
            // row per turn mirrored to Telegram. Neither is read far back —
            // the daily cap reads today, `/stat` a window of days, a
            // backfill a thread's last turns — so the rest goes, above the
            // backup's continue like everything else here.
            match self.prune_request_log().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "request log rows past the year dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune the request log"),
            }
            match self.prune_outbox().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "outbox rows long sent or given up on dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune the outbox"),
            }
            match self.prune_model_calls().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "model call rows past ninety days dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune the model calls"),
            }

            // A draft made to hold a booking that then went somewhere else
            // belongs to no conversation, so the thread expiry above can
            // never reach it. `inbox::add_arrival` collects the one it just
            // abandoned; this is for the ones already sitting in a list.
            // Only the failure is logged: the sweep names every trip it
            // collects, which a count could never do.
            if let Err(e) = self.sweep_empty_drafts().await {
                tracing::warn!(error = %e, "could not collect the empty drafts");
            }

            // Price watches: each one due is read again, and one that
            // ends has its message queued for the channel. Last of the
            // jobs above the backup's `continue`, since it is the one
            // that waits on the network and the rest are a statement
            // each; it ends by its own clock, see `watch::check_due`.
            match self.check_watches().await {
                Ok(pass) if pass.due == 0 => {}
                Ok(pass) => tracing::info!(
                    due = pass.due,
                    checked = pass.checked,
                    ended = pass.ended,
                    left = pass.left,
                    took_ms = pass.took.as_millis() as u64,
                    "price watches checked"
                ),
                Err(e) => tracing::warn!(error = %e, "could not check the price watches"),
            }
            match self.prune_watches().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "price watches long ended dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune the price watches"),
            }

            // Fare watches, after the price ones and in the same place
            // for the same reason. Not run where no provider can price
            // a span of dates: there is then nobody to ask.
            match self.check_fare_watches().await {
                Ok(pass) if pass.due == 0 => {}
                Ok(pass) => tracing::info!(
                    due = pass.due,
                    checked = pass.checked,
                    ended = pass.ended,
                    left = pass.left,
                    took_ms = pass.took.as_millis() as u64,
                    "fare watches checked"
                ),
                Err(e) => tracing::warn!(error = %e, "could not check the fare watches"),
            }
            match self.prune_fare_watches().await {
                Ok(0) => {}
                Ok(n) => tracing::info!(pruned = n, "fare watches long ended dropped"),
                Err(e) => tracing::warn!(error = %e, "could not prune the fare watches"),
            }

            match crate::backup::is_due(&dir) {
                Ok(true) => {}
                Ok(false) => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "could not tell whether a backup is due");
                    continue;
                }
            }
            // A failed backup must never stop the bot answering. The weakness
            // of that choice is that nobody reads logs, which is how backups
            // usually fail — hence the shouting.
            match self.backup(crate::backup::Reason::Nightly).await {
                Ok(to) => tracing::info!(path = %to.display(), "nightly backup"),
                Err(e) => tracing::error!(error = %e, "NIGHTLY BACKUP FAILED"),
            }
        }
    }

    /// Drops login tokens a day past their expiry. Returns how many went.
    ///
    /// Private, and not on `identity`: the only caller is the maintenance
    /// loop above, which is inside core. Nothing outside needs a way to
    /// delete sign-in tokens, and a door that exists gets opened.
    async fn prune_login_tokens(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.prune_login_tokens(Self::LOGIN_TOKEN_KEEP_SECS)).await
    }

    /// How long a thread may sit untouched before it goes, unless pinned.
    const THREAD_IDLE_SECS: i64 = 48 * 3600;

    /// Drops idle, unpinned threads. Returns how many went. Private for
    /// the same reason `prune_login_tokens` is.
    ///
    /// Threads with a run in flight are spared however idle they look. A
    /// run moves `updated_at` when it writes its answer, not when the
    /// question arrives, so a thread at 47h can cross the threshold while
    /// the model is still thinking — and this sweep would delete the
    /// conversation the reader is watching, mid-answer. The snapshot is
    /// taken here rather than held: `running` is claimed and released by
    /// `run::begin_run`, and a run that starts a moment after this reads it
    /// is a run whose thread was young enough to survive this pass anyway.
    ///
    /// The ordering is airtight on the web path — `open_conversation`
    /// checks ownership and bumps `updated_at` in the same `UPDATE`, so
    /// there is no gap for this sweep to land in. Telegram's continuation
    /// check is not that: it reads the thread, waits on a model call, and
    /// only then bumps it, and this sweep can run in between and take the
    /// row. `resolve_conversation` falls back to starting a fresh thread
    /// when that bump finds nothing there.
    async fn expire_threads(&self) -> anyhow::Result<usize> {
        let store = self.store();
        let running: Vec<i64> = self.deps.running.iter().map(|r| *r).collect();
        blocking(move || store.expire_conversations(Self::THREAD_IDLE_SECS, &running)).await
    }

    /// The most rows one conversation's log may keep.
    ///
    /// About seventy exchanges at the ~28 rows a tool-heavy run stores, and
    /// far above `session::TRANSCRIPT_CAP`, so nothing a page or the model
    /// would have read is ever cut by this. It is a bound on a pinned
    /// thread, which the idle sweep is forbidden to touch — not a window.
    const MESSAGE_LOG_KEEP: usize = 2000;

    /// Caps every conversation's log at `MESSAGE_LOG_KEEP` rows. Returns
    /// how many rows went. Private for the same reason `expire_threads` is.
    async fn trim_message_logs(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.trim_message_logs(Self::MESSAGE_LOG_KEEP)).await
    }

    /// How many runs keep their trace. Enough to open the trace behind any
    /// answer of the last few days; a bound, not a window, like
    /// `MESSAGE_LOG_KEEP`.
    const TRACE_RUNS_KEEP: usize = 300;

    /// Drops every run but the newest `TRACE_RUNS_KEEP`, rows included.
    /// Returns how many runs went. Private for the same reason
    /// `expire_threads` is.
    async fn trim_traces(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.trim_traces(Self::TRACE_RUNS_KEEP)).await
    }

    /// How long a mail stays after it came, unless a booking in it is
    /// still undecided. A window rather than a bound: the inbox view
    /// shows the same month, so what the page cannot show is not kept.
    const INBOX_KEEP_DAYS: i64 = 30;

    /// Drops mail older than `INBOX_KEEP_DAYS` with its readings and loose
    /// files. Returns how many mails went.
    async fn sweep_inbox(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.sweep_inbox(Self::INBOX_KEEP_DAYS)).await
    }

    /// Drops every account's drafts that hold nothing and that no booking
    /// is waiting on. Returns how many went.
    ///
    /// One statement over all of them rather than a loop: there is no
    /// per-account pass in this loop to hang it off, and the condition is
    /// the same for everyone.
    async fn sweep_empty_drafts(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.sweep_all_empty_drafts()).await
    }

    /// How long a request_log row is kept: a year and a bit, the longest
    /// window `/stat` is asked for with room to set a month against the
    /// same month last year. The daily cap reads today alone.
    const REQUEST_LOG_KEEP_DAYS: i64 = 400;

    async fn prune_request_log(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.prune_request_log(Self::REQUEST_LOG_KEEP_DAYS)).await
    }

    /// How long a model call's row is kept: the longest window `/stat`
    /// is asked for. A chooser's rows are kept as long. A kept answer
    /// goes when it expires, which its own row says.
    const MODEL_CALLS_KEEP_DAYS: i64 = 90;

    async fn prune_model_calls(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || {
            let now = chrono::Utc::now().naive_utc().to_string();
            let (mut gone, mut failed) = (0, None);
            // Each on its own: one table that cannot be pruned today must
            // not leave the other two unpruned.
            for pruned in [
                store.prune_model_calls(Self::MODEL_CALLS_KEEP_DAYS),
                store.prune_model_choices(Self::MODEL_CALLS_KEEP_DAYS),
                store.prune_model_answers(&now),
            ] {
                match pruned {
                    Ok(n) => gone += n,
                    Err(e) => {
                        failed.get_or_insert(e);
                    }
                }
            }
            match failed {
                Some(e) => Err(e),
                None => Ok(gone),
            }
        })
        .await
    }

    /// How long a sent outbox row is kept. Months rather than days, because
    /// a row a channel wrote as already shown is what keeps a backfill from
    /// echoing that turn; see `Store::prune_outbox` for what that leaves.
    const OUTBOX_KEEP_DAYS: i64 = 90;

    async fn prune_outbox(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.prune_outbox(Self::OUTBOX_KEEP_DAYS)).await
    }

    /// Reads again every price watch that is due and ends the ones that
    /// are done; see `watch::check_due` for what a pass does. No model is
    /// asked anything: a check is a page read and a comparison. The reader
    /// is made for the pass, so what it learns of a host that refuses
    /// lasts the pass and no longer.
    async fn check_watches(&self) -> anyhow::Result<crate::watch::Pass> {
        let reader = crate::watch::PageReader::for_a_pass(self.deps.web.clone(), self.deps.renderer.clone());
        self.check_watches_with(reader).await
    }

    /// The pass, with the reader handed in so a test can hand in its own.
    ///
    /// In a task of its own, awaited here. The pass reads pages nobody
    /// here wrote, and a panic in it must come back as an error to log,
    /// as a panic in the PDF parser does to the inbox worker: inline it
    /// unwound through `run_maintenance` and ended backups and pruning
    /// for the life of the process, with nothing said.
    ///
    /// A message queued is not a message sent: the channel's drain sleeps
    /// until it is told something waits, so it is woken here, as a nudge
    /// about a booking wakes it.
    async fn check_watches_with<R>(&self, reader: R) -> anyhow::Result<crate::watch::Pass>
    where
        R: crate::watch::Reader + Send + Sync + 'static,
    {
        let (store, metrics) = (self.store(), self.deps.metrics);
        let now = chrono::Utc::now().naive_utc();
        let pass = tokio::spawn(async move { crate::watch::check_due(&store, metrics, &reader, now, &crate::watch::Pace::DAILY).await })
            .await
            .map_err(|e| anyhow::anyhow!("the price-watch pass did not finish: {e}"))??;
        if pass.ended > 0 {
            self.wake_mirror();
        }
        Ok(pass)
    }

    /// How long a pass over the fare watches may go on taking them up.
    /// Half the price pass's, which runs ahead of it in the same hourly
    /// tick: a check is one request to a provider and two at most to
    /// confirm, with no shop to be patient with.
    const FARE_PASS_BUDGET: std::time::Duration = std::time::Duration::from_secs(15 * 60);

    /// Reads again every fare watch that is due; see
    /// `fare_watch_pass::check_due`. No model is asked anything.
    async fn check_fare_watches(&self) -> anyhow::Result<crate::watch::Pass> {
        use crate::fare_watch_pass::{check_due, fare_pair, FarePair, NoProvider};
        let pair = fare_pair(self.deps.ignav.as_ref(), self.deps.duffel.as_ref(), self.deps.nuitee.as_ref());
        let (store, metrics) = (self.store(), self.deps.metrics);
        let now = chrono::Utc::now().naive_utc();
        // In a task of its own, as the price pass is: a panic in it comes
        // back as an error to log and not through the maintenance loop.
        // With no provider the pass still runs, and asks nobody: see
        // `NoProvider` for why a watch must not be left unvisited.
        let pass = tokio::spawn(async move {
            match pair {
                Some(pair) => check_due(&store, metrics, &pair, now, Self::FARE_PASS_BUDGET).await,
                None => {
                    let nobody = FarePair { range: NoProvider, exact: NoProvider };
                    check_due(&store, metrics, &nobody, now, Self::FARE_PASS_BUDGET).await
                }
            }
        })
        .await
        .map_err(|e| anyhow::anyhow!("the fare-watch pass did not finish: {e}"))??;
        if pass.ended > 0 {
            self.wake_mirror();
        }
        Ok(pass)
    }

    /// Drops the fare watches that ended `watch::KEEP_ENDED_DAYS` ago or
    /// longer, as the price ones are dropped.
    async fn prune_fare_watches(&self) -> anyhow::Result<usize> {
        let store = self.store();
        let before = chrono::Utc::now().naive_utc() - chrono::Duration::days(crate::watch::KEEP_ENDED_DAYS);
        blocking(move || store.prune_fare_watches(before)).await
    }

    /// Drops the price watches that ended `watch::KEEP_ENDED_DAYS` ago or
    /// longer. Returns how many went. A live one is never dropped here.
    async fn prune_watches(&self) -> anyhow::Result<usize> {
        let store = self.store();
        let before = chrono::Utc::now().naive_utc() - chrono::Duration::days(crate::watch::KEEP_ENDED_DAYS);
        blocking(move || store.prune_watches(before)).await
    }

    /// Drops the attachments no mail and no trip can reach any more.
    /// Returns how many went. Private for the same reason
    /// `prune_login_tokens` is.
    async fn sweep_orphaned_attachments(&self) -> anyhow::Result<usize> {
        let store = self.store();
        blocking(move || store.sweep_orphaned_attachments()).await
    }

    /// Turns a photo into a search description.
    ///
    /// Wrapped so the adapter never reaches for the model itself: which
    /// model, and how it is asked, is core's business. The adapter's job
    /// stops at getting the bytes.
    pub async fn describe_photo(
        &self,
        bytes: &[u8],
        caption: Option<&str>,
    ) -> anyhow::Result<String> {
        crate::vision::describe_photo(&self.deps, bytes, caption).await
    }

    /// Who may walk in, as the public page reports it.
    ///
    /// Reads the database. Callers on a request path must cache it — see
    /// `scout-web`, where a public endpoint that took the store's mutex
    /// would be a way for a stranger to slow the agent down.
    ///
    /// "Room" here is the same count `claim_seat` uses, revoked members
    /// included. That is what stops the page from lying: it can never say
    /// open where a real attempt to join would be turned away.
    pub async fn admission(&self) -> anyhow::Result<Admission> {
        let store = self.store();
        let return_url = self.deps.return_url.clone();
        blocking(move || {
            // `rounds()` comes back oldest first, so searching from the back
            // finds the newest round that will still take someone.
            let newest_with_room = store
                .rounds()?
                .into_iter()
                .rfind(|r| r.open && r.used < r.capacity);
            Ok(match newest_with_room {
                Some(r) => Admission::Open {
                    join_url: return_url.map(|u| format!("{u}?start={}", r.code)),
                },
                None => Admission::Full,
            })
        })
        .await
    }
}

/// Runs a blocking store call off the async runtime.
///
/// Shared by every module that touches DuckDB: the connection sits behind a
/// mutex, so holding it across an await would block the runtime rather than
/// just the caller.
pub(crate) async fn blocking<T, F>(f: F) -> anyhow::Result<T>
where
    F: FnOnce() -> anyhow::Result<T> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Claim;

    #[test]
    fn starting_up_hands_back_a_seat_a_founder_should_never_have_held() {
        // The seat a merge moved onto a founder in production predates the
        // rule that stops it, so a restart is the only thing that can reach
        // it. `Config::for_test` makes telegram 111 the founder.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("founder.duckdb");
        let p = path.to_str().unwrap().to_string();

        {
            let core = Core::start(crate::config::Config::for_test(&p), None).unwrap();
            core.store().create_round("autumn", 5).unwrap();
            let founder = core.store().account_for_identity("telegram", "111").unwrap();
            core.store().claim_seat(founder, "autumn").unwrap();
            assert_eq!(core.store().rounds().unwrap()[0].used, 1);
        }

        let core = Core::start(crate::config::Config::for_test(&p), None).unwrap();
        assert_eq!(
            core.store().rounds().unwrap()[0].used,
            0,
            "the founder's seat was still counted against the round"
        );
    }

    #[test]
    fn starting_up_leaves_an_ordinary_member_seated() {
        // The other half: this must reconcile founders and nobody else, or
        // a restart quietly empties the round.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("member.duckdb");
        let p = path.to_str().unwrap().to_string();

        {
            let core = Core::start(crate::config::Config::for_test(&p), None).unwrap();
            core.store().create_round("autumn", 5).unwrap();
            let member = core.store().account_for_identity("telegram", "222").unwrap();
            core.store().claim_seat(member, "autumn").unwrap();
        }

        let core = Core::start(crate::config::Config::for_test(&p), None).unwrap();
        assert_eq!(core.store().rounds().unwrap()[0].used, 1, "a restart unseated a member");
    }

    #[test]
    fn a_founder_is_exempt_from_the_daily_cap_and_a_member_is_not() {
        // Authorization is core's business: the adapter's gate is a cache in
        // front of this, never the decision itself.
        let founders: HashSet<i64> = [11_i64].into_iter().collect();
        assert!(is_founder(&founders, 11));
        assert!(!is_founder(&founders, 22));
    }

    #[test]
    fn an_admin_is_named_by_telegram_id_because_that_is_what_env_holds() {
        let admins: HashSet<i64> = [99_i64].into_iter().collect();
        assert!(is_admin_id(&admins, 99));
        assert!(!is_admin_id(&admins, 11));
    }

    #[tokio::test]
    async fn the_hourly_prune_takes_kept_answers_that_expired() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(crate::config::Config::for_test(dir.path().join("prune.duckdb").to_str().unwrap()), None).unwrap();
        let answer = |key: &str, expires_at: &str| crate::store::StoredAnswer {
            key: key.into(),
            role: "page".into(),
            tier: "legacy".into(),
            provider: "p".into(),
            model: "m".into(),
            answer: "text".into(),
            tokens: 1,
            written_at: "2026-01-01 00:00:00.000".into(),
            expires_at: expires_at.into(),
        };
        core.store().keep_answer(&answer("old", "2026-01-02 00:00:00.000")).unwrap();
        core.store().keep_answer(&answer("new", "2999-01-01 00:00:00.000")).unwrap();

        assert_eq!(core.prune_model_calls().await.unwrap(), 1);

        let now = chrono::Utc::now().naive_utc().to_string();
        assert!(core.store().stored_answer("new", &now).unwrap().is_some());
        assert!(core.store().drop_answer("new").unwrap());
        assert!(!core.store().drop_answer("old").unwrap(), "already pruned");
    }

    #[test]
    fn a_core_opens_its_own_database_from_config_alone() {
        // This pins the constructor's contract: it opens the file itself,
        // from config, with no handle passed in.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("start.duckdb");
        let cfg = Config::for_test(path.to_str().unwrap());

        let core = Core::start(cfg, None).unwrap();

        assert_eq!(core.members().unwrap(), Vec::<i64>::new());
        assert!(core.schema_version().unwrap() >= 5);

        // The rest of what `start` does is wire clients from config, and the
        // way that breaks is a field read from the wrong key. With none of
        // the optional keys set, every optional integration must come out as
        // nothing rather than as a client holding an empty credential — a
        // state production runs in too. Reaching into `deps` is a privilege
        // only a test inside this crate has.
        assert!(core.deps.duffel.is_none());
        assert!(core.deps.perplexity.is_none());
        assert!(!core.deps.links_enabled);
        // Not from config at all: whatever the caller passed, unchanged.
        assert!(core.deps.return_url.is_none());
    }

    #[tokio::test]
    async fn a_due_reminder_arrives_addressed_and_worded_ready_to_send() {
        // The channel is told where to send and what to say. It is not told
        // the interval, the next date, or anything else it would have to do
        // arithmetic on — that stays here, so a second channel cannot get
        // the cadence subtly wrong.
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(
            Config::for_test(dir.path().join("due.duckdb").to_str().unwrap()),
            None,
        )
        .unwrap();

        // The test is inside scout-core, so it may use the store directly —
        // that is precisely the privilege the adapter no longer has.
        let store = core.store();
        let account = store.account_for_telegram(4242).unwrap();
        store
            .create_reminder(account, "telegram", "4242", "detergent", 30, "2020-01-01")
            .unwrap();

        let due = core.due_deliveries("telegram").await.unwrap();
        assert_eq!(due.len(), 1);
        assert_eq!(due[0].address, "4242");
        assert!(due[0].text.contains("detergent"), "got: {}", due[0].text);

        core.delivery_done("telegram", due[0].id).await.unwrap();
        assert!(core.due_deliveries("telegram").await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn one_channel_cannot_acknowledge_another_channels_reminder() {
        // Ids are sequential, so an acknowledgement carrying only an id is a
        // number anyone can guess. Acking the wrong one would advance a row
        // nobody delivered, and the person waiting would just never hear —
        // silently, since an advance looks identical whoever asked for it.
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(
            Config::for_test(dir.path().join("cross.duckdb").to_str().unwrap()),
            None,
        )
        .unwrap();

        let store = core.store();
        let account = store.account_for_telegram(4242).unwrap();
        store
            .create_reminder(account, "telegram", "4242", "detergent", 30, "2020-01-01")
            .unwrap();

        let due = core.due_deliveries("telegram").await.unwrap();
        assert_eq!(due.len(), 1);

        core.delivery_done("web", due[0].id).await.unwrap();

        assert_eq!(
            core.due_deliveries("telegram").await.unwrap(),
            due,
            "a web acknowledgement moved a telegram reminder"
        );
    }

    #[tokio::test]
    async fn the_newest_round_with_room_is_the_one_a_stranger_can_join() {
        // Several rounds can be open at once — nothing closes the old one
        // when a new one opens. The page has room for one answer, so core
        // picks: the newest round that is open and not yet full.
        let dir = tempfile::tempdir().unwrap();
        let core = Core::start(
            Config::for_test(dir.path().join("doors.duckdb").to_str().unwrap()),
            Some("https://t.me/scoutbot".to_string()),
        )
        .unwrap();
        let store = core.store();

        assert_eq!(core.admission().await.unwrap(), Admission::Full,
            "no rounds at all is not an invitation");

        // Created back to back. `rounds()` orders by created_at then code,
        // so if these ever landed in the same microsecond the tiebreak would
        // put `autumn` first and "newest" would resolve to `spring` — which
        // is the wrong answer and fails this test rather than passing it
        // quietly. The safe direction, but worth knowing it rests on that.
        store.create_round("spring", 1).unwrap();
        store.create_round("autumn", 1).unwrap();
        assert_eq!(
            core.admission().await.unwrap(),
            Admission::Open { join_url: Some("https://t.me/scoutbot?start=autumn".to_string()) },
            "the newer round supersedes the older one without anyone closing it"
        );

        // Fill autumn. Spring is still open with room, so the door is not shut.
        let joiner = store.account_for_telegram(7).unwrap();
        assert_eq!(store.claim_seat(joiner, "autumn").unwrap(), Claim::Admitted);
        assert_eq!(
            core.admission().await.unwrap(),
            Admission::Open { join_url: Some("https://t.me/scoutbot?start=spring".to_string()) }
        );

        store.set_round_open("spring", false).unwrap();
        assert_eq!(core.admission().await.unwrap(), Admission::Full,
            "a closed round and a full round look the same from outside");
    }

    #[test]
    fn every_channel_is_handed_the_same_sentence() {
        assert_eq!(
            reminder_text("detergent"),
            "⏰ Time to reorder detergent — want me to search for deals?"
        );
    }
    #[tokio::test]
    async fn an_on_demand_backup_lands_beside_the_database_and_prunes() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("maint.duckdb");
        let core = Core::start(Config::for_test(db.to_str().unwrap()), None).unwrap();

        let first = core.backup(crate::backup::Reason::Manual).await.unwrap();
        assert!(first.exists(), "the backup file should be where it says");
        assert!(first.starts_with(crate::backup::dir_for(&db)));
        assert!(first.to_str().unwrap().contains("manual"));

        // It is a database, not just bytes.
        let restored = Core::start(Config::for_test(first.to_str().unwrap()), None).unwrap();
        assert!(restored.schema_version().unwrap() >= 5);

        // No `.partial` survives a successful run.
        let leftovers = std::fs::read_dir(crate::backup::dir_for(&db))
            .unwrap()
            .filter(|e| e.as_ref().unwrap().path().extension().is_some_and(|x| x == "partial"))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[tokio::test]
    async fn an_account_is_an_admin_when_one_of_its_telegram_ids_is() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.duckdb").to_str().unwrap().to_string();
        // `Config::for_test`: 111 is allowed and, being first, the admin.
        let core = Core::start(crate::config::Config::for_test(&p), None).unwrap();
        let store = core.store();
        let admin = store.account_for_telegram(111).unwrap();
        let member = store.account_for_telegram(222).unwrap();
        assert!(core.is_admin_account(admin).await.unwrap());
        assert!(!core.is_admin_account(member).await.unwrap());
    }

    #[tokio::test]
    async fn the_shop_desk_is_offered_to_nobody_to_admins_or_to_all_as_it_is_set() {
        use crate::config::ShopDesk;
        let dir = tempfile::tempdir().unwrap();
        let core_with = |name: &str, desk: ShopDesk, pod: bool| {
            let mut cfg = crate::config::Config::for_test(dir.path().join(name).to_str().unwrap());
            cfg.shop_desk = desk;
            cfg.browser_url = pod.then(|| url::Url::parse("http://scout-browser:8091").unwrap());
            Core::start(cfg, None).unwrap()
        };
        let accounts = |core: &Core| {
            let store = core.store();
            // 111 is allowed and, being first, the admin.
            (store.account_for_telegram(111).unwrap(), store.account_for_telegram(222).unwrap())
        };

        let off = core_with("off.duckdb", ShopDesk::Off, true);
        let (admin, member) = accounts(&off);
        assert!(off.shop_desk_for(admin).await.is_none() && off.shop_desk_for(member).await.is_none());

        let admins = core_with("admins.duckdb", ShopDesk::Admins, true);
        let (admin, member) = accounts(&admins);
        assert!(admins.shop_desk_for(admin).await.is_some());
        assert!(admins.shop_desk_for(member).await.is_none(), "a member is not offered what is the admins'");
        assert!(admins.shop_desk_for(987_654).await.is_none(), "nor is an account nobody has");

        let all = core_with("all.duckdb", ShopDesk::All, true);
        let (admin, member) = accounts(&all);
        assert!(all.shop_desk_for(admin).await.is_some() && all.shop_desk_for(member).await.is_some());

        // `Config` refuses a desk with no pod; a core handed one all the
        // same has no sessions to offer, and offers none.
        let no_pod = core_with("nopod.duckdb", ShopDesk::All, false);
        let (admin, _) = accounts(&no_pod);
        assert!(no_pod.shop_desk_for(admin).await.is_none());
    }

    #[test]
    fn maintenance_trims_traces_beside_the_message_logs() {
        let src = include_str!("core.rs");
        assert!(src.contains("trim_traces(Self::TRACE_RUNS_KEEP)"), "traces must be trimmed in maintenance");
        assert!(src.contains("sweep_inbox(Self::INBOX_KEEP_DAYS)"), "old mail must be swept in maintenance");
        // And from the loop itself, above the backup's `continue`, or the
        // sweep would run on the one tick a day a backup is due.
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let start = src.find("pub async fn run_maintenance").expect("the loop must exist");
        let body = &src[start..];
        let sweep = body.find("self.sweep_inbox()").expect("the sweep is never called from the loop");
        let backup = body.find("backup::is_due").expect("the backup check must exist");
        assert!(sweep < backup, "the sweep sits below the backup's continue and would run once a day");
    }

    #[test]
    fn maintenance_prunes_the_request_log_and_the_outbox() {
        // Both tables only ever grew; the loop is the one place anything
        // deletes from them, so this is what keeps a refactor from quietly
        // dropping the calls. Scoped above the test module, which contains
        // the names being searched for.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        assert!(src.contains("prune_request_log(Self::REQUEST_LOG_KEEP_DAYS)"), "the request log must be pruned in maintenance");
        assert!(src.contains("prune_outbox(Self::OUTBOX_KEEP_DAYS)"), "the outbox must be pruned in maintenance");
        let start = src.find("pub async fn run_maintenance").expect("the loop must exist");
        let body = &src[start..];
        let backup = body.find("backup::is_due").expect("the backup check must exist");
        for call in ["self.prune_request_log()", "self.prune_outbox()"] {
            let at = body.find(call).unwrap_or_else(|| panic!("{call} is never called from the loop"));
            assert!(at < backup, "{call} sits below the backup's continue and would run once a day");
        }
    }

    #[test]
    fn maintenance_checks_the_price_watches_and_drops_the_long_ended_ones() {
        // The daily check has no other caller: without it a watch is a
        // row nothing ever reads again, and its owner waits for a message
        // that cannot come. From the loop itself and above the backup's
        // `continue`, or it would run on the one tick a day a backup is
        // due.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let start = src.find("pub async fn run_maintenance").expect("the loop must exist");
        let body = &src[start..];
        let backup = body.find("backup::is_due").expect("the backup check must exist");
        for call in ["self.check_watches()", "self.prune_watches()", "self.check_fare_watches()", "self.prune_fare_watches()"] {
            let at = body.find(call).unwrap_or_else(|| panic!("{call} is never called from the loop"));
            assert!(at < backup, "{call} sits below the backup's continue and would run once a day");
        }
        assert!(src.contains("prune_watches(before)"), "ended watches must be pruned by the date worked out here");
        // The line the first week is read by says how long a pass took.
        assert!(body.contains("took_ms = pass.took.as_millis() as u64,"), "the pass's log line must carry its duration");
    }

    /// A core that reads pages from `shop` and nowhere else, with one
    /// account whose watch on `shop`'s widget was last checked `hours`
    /// ago: read at 329.00 then, wanted at 300.00.
    async fn a_core_watching(dir: &tempfile::TempDir, shop: &wiremock::MockServer, hours: i64) -> (Core, i64) {
        let mut core = Core::start(Config::for_test(dir.path().join("watch.duckdb").to_str().unwrap()), None).unwrap();
        core.deps.web = crate::net_guard::OpenWeb::exempting(*shop.address());
        core.deps.renderer = None;
        let store = core.store();
        let account_id = store.account_for_telegram(4242).unwrap();
        let then = chrono::Utc::now().naive_utc() - chrono::Duration::hours(hours);
        let url = format!("{}/p/widget", shop.uri());
        let new = crate::store::NewWatch {
            account_id,
            channel: "telegram",
            address: "4242",
            url: &url,
            title: "Widget",
            currency: "EUR",
            target: 300.0,
            price: 329.0,
            now: then,
            expires_at: then + chrono::Duration::days(crate::watch::DAYS),
        };
        let crate::store::WatchStarted::Started(watch) = store.start_watch(&new, crate::watch::MAX_LIVE).unwrap() else {
            panic!("the watch did not start")
        };
        (core, watch.id)
    }

    async fn a_shop_pricing_its_widget_at(price: &str) -> wiremock::MockServer {
        let page = format!(
            r#"<html><head><title>Widget</title><script type="application/ld+json">
               {{"@type":"Product","name":"Widget","offers":{{"@type":"Offer","price":"{price}","priceCurrency":"EUR"}}}}
               </script></head><body><h1>Widget</h1><p>{}</p></body></html>"#,
            "A widget for every purpose. ".repeat(100)
        );
        let shop = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_string(page))
            .mount(&shop)
            .await;
        shop
    }

    #[tokio::test]
    async fn a_fare_watch_due_is_read_by_the_tick_in_its_own_market_and_billed_to_its_account() {
        // The pass has no run and no profile: the provider client it holds
        // is nobody's, in Ignav's own market. What it asks in is the
        // watch's, or a watch begun in euros would be read in dollars and
        // end three days on, saying its fare could not be read.
        let depart = (chrono::Utc::now().date_naive() + chrono::Duration::days(40)).format("%Y-%m-%d").to_string();
        let ignav = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path("/fares/cheapest-dates"))
            .and(wiremock::matchers::body_partial_json(serde_json::json!({"market": "NL", "origin": "AMS"})))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({"dates": [
                {"departure_date": depart, "status": "priced",
                 "price": {"amount": 149.0, "currency": "EUR", "status": "verified"}}
            ]})))
            .expect(1)
            .mount(&ignav)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let mut core = Core::start(Config::for_test(dir.path().join("fares.duckdb").to_str().unwrap()), None).unwrap();
        let store = core.store();
        let account_id = store.account_for_telegram(4242).unwrap();
        let then = chrono::Utc::now().naive_utc() - chrono::Duration::hours(21);
        let day = chrono::NaiveDate::parse_from_str(&depart, "%Y-%m-%d").unwrap();
        let new = crate::store::NewFareWatch {
            account_id,
            channel: "telegram",
            address: "4242",
            origin: "AMS",
            destination: "LIS",
            depart_from: day,
            depart_to: day,
            return_date: None,
            stay_days: None,
            adults: 1,
            cabin_class: None,
            max_connections: None,
            currency: "EUR",
            target: Some(120.0),
            price: 158.0,
            lowest_on: None,
            range_provider: "ignav",
            market: Some("NL"),
            now: then,
            expires_at: then + chrono::Duration::days(30),
        };
        let crate::store::FareWatchStarted::Started(watch) = store.start_fare_watch(&new, 10, 5).unwrap() else {
            panic!("the fare watch did not start")
        };

        core.deps.ignav =
            Some(crate::tools::ignav::IgnavClient::new(reqwest::Client::new(), "key".to_string(), ignav.uri()));
        let pass = core.check_fare_watches().await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 0));
        let after = store.fare_watch_for_tests(watch.id).unwrap().unwrap();
        assert_eq!((after.last_price, after.lowest_price, after.first_price), (149.0, 149.0, 158.0));
        assert!(after.ended.is_none(), "149 is not 120 or less");
        assert!(store.pending_mirror("telegram", 10).unwrap().is_empty(), "nothing to say yet");
        let billed: i64 = store
            .conn_for_tests()
            .query_row(
                "SELECT count(*) FROM request_log WHERE account_id = ? AND kind = ?",
                duckdb::params![account_id, crate::store::Store::FARE_WATCH],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(billed, 1, "the one calendar request, and no confirming search");

        // With the provider gone the pass still visits the watch, asks
        // nobody and bills nothing: it is counted as a check that read
        // nothing, which a week of ends with a message. Left unvisited it
        // would sit live for good.
        store
            .conn_for_tests()
            .execute("UPDATE fare_watches SET last_checked_at = last_checked_at - INTERVAL 21 HOUR", [])
            .unwrap();
        core.deps.ignav = None;
        let orphaned = core.check_fare_watches().await.unwrap();
        assert_eq!((orphaned.due, orphaned.checked, orphaned.ended), (1, 1, 0));
        let left = store.fare_watch_for_tests(watch.id).unwrap().unwrap();
        assert_eq!(left.last_price, 149.0, "no price is moved by a check that read none");
        assert!(left.unreached_since.is_some(), "and the week's clock is running");
        let billed_after: i64 = store
            .conn_for_tests()
            .query_row("SELECT count(*) FROM request_log WHERE kind = 'fare_watch'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(billed_after, 1, "nobody was asked, so nothing more was billed");
    }

    #[tokio::test]
    async fn a_watch_that_is_hit_is_ended_by_the_tick_and_the_channel_is_woken_to_send_it() {
        let shop = a_shop_pricing_its_widget_at("289.00").await;
        let dir = tempfile::tempdir().unwrap();
        let (mut core, id) = a_core_watching(&dir, &shop, 21).await;
        let metrics: &'static crate::metrics::Metrics = Box::leak(Box::default());
        core.deps.metrics = metrics;

        let pass = core.check_watches().await.unwrap();

        assert_eq!((pass.due, pass.checked, pass.ended), (1, 1, 1));
        // Counted where `/metrics` reads, on the set the core was given.
        let page = metrics.render();
        assert!(page.contains("scout_price_watch_checks_total{outcome=\"read\"} 1\n"), "{page}");
        assert!(page.contains("scout_price_watches_ended_total{why=\"hit\"} 1\n"), "{page}");
        let waiting = core.store().pending_mirror(crate::mirror::TELEGRAM, 10).unwrap();
        assert_eq!(waiting.len(), 1);
        assert_eq!(waiting[0].turn_key, format!("watch:{id}:hit"));
        assert_eq!(waiting[0].address, "4242");
        assert!(waiting[0].body.starts_with("Widget is €289.00 at 127.0.0.1 — under the €300.00 you asked for."), "got: {}", waiting[0].body);
        // Queued is not sent: the drain sleeps for a minute at a time
        // unless it is told something is waiting.
        tokio::time::timeout(Duration::from_millis(200), core.mirror_waiting())
            .await
            .expect("the channel was not woken for the message");

        // The next tick finds nothing to do and wakes nobody.
        let next = core.check_watches().await.unwrap();
        assert_eq!(next.due, 0);
        assert!(tokio::time::timeout(Duration::from_millis(50), core.mirror_waiting()).await.is_err());
        assert_eq!(shop.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_pass_that_panics_is_an_error_to_log_and_not_the_end_of_maintenance() {
        // The pass runs in a task of its own. Inline, a panic anywhere in
        // it unwound through `run_maintenance` and ended that loop for
        // good: no more backups, no more pruning, and no line in the log
        // to say so. A reader that panics in a read is caught nearer; this
        // one panics where nothing catches it, as its task is cleared up.
        struct Booby;
        impl crate::watch::Reader for Booby {
            async fn read(&self, _url: &str) -> crate::watch::Reading {
                crate::watch::Reading::Refused
            }
        }
        impl Drop for Booby {
            fn drop(&mut self) {
                panic!("a panic in the pass, outside any read");
            }
        }
        let shop = a_shop_pricing_its_widget_at("289.00").await;
        let dir = tempfile::tempdir().unwrap();
        let (core, id) = a_core_watching(&dir, &shop, 21).await;

        let err = core.check_watches_with(Booby).await.expect_err("the pass panicked");

        assert!(err.to_string().contains("the price-watch pass did not finish"), "got: {err}");
        // And this is still running, with a store that works: the watch
        // had its check written before the panic.
        let after = core.store().watch_for_tests(id).unwrap().unwrap();
        assert!(after.unreached_since.is_some() && after.ended.is_none());
        // The loop takes it for what it is: one job that failed.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        assert!(src.contains(r#"Err(e) => tracing::warn!(error = %e, "could not check the price watches"),"#));
        assert!(src.contains("tokio::spawn(async move { crate::watch::check_due("), "the pass must run in a task of its own");
    }

    #[tokio::test]
    async fn a_watch_checked_this_morning_is_left_alone_by_the_ticks_of_the_day() {
        let shop = a_shop_pricing_its_widget_at("289.00").await;
        let dir = tempfile::tempdir().unwrap();
        let (core, _id) = a_core_watching(&dir, &shop, 3).await;

        let pass = core.check_watches().await.unwrap();

        assert_eq!(pass.due, 0);
        assert!(shop.received_requests().await.unwrap().is_empty(), "the shop was asked before its day was up");
        assert!(core.store().pending_mirror(crate::mirror::TELEGRAM, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_watch_is_dropped_ninety_days_after_it_ended() {
        let shop = a_shop_pricing_its_widget_at("329.00").await;
        let dir = tempfile::tempdir().unwrap();
        let (core, id) = a_core_watching(&dir, &shop, 24 * 100).await;
        let store = core.store();
        let account_id = store.account_for_telegram(4242).unwrap();
        let ago = |days: i64| chrono::Utc::now().naive_utc() - chrono::Duration::days(days);

        store.stop_watch(account_id, id, ago(89)).unwrap().expect("live until stopped");
        assert_eq!(core.prune_watches().await.unwrap(), 0, "a day short");
        assert!(store.watch_for_tests(id).unwrap().is_some());

        store.conn_for_tests().execute("UPDATE price_watches SET ended_at = ended_at - INTERVAL 2 DAY", []).unwrap();
        assert_eq!(core.prune_watches().await.unwrap(), 1);
        assert_eq!(store.watch_for_tests(id).unwrap(), None);
    }

    #[test]
    fn maintenance_collects_the_drafts_nothing_landed_on() {
        // `inbox::add_arrival` collects the draft it just abandoned, which
        // does nothing for the ones already in a list — and a placement
        // draft belongs to no conversation, so the thread expiry above can
        // never reach it either. Without this call they are permanent.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let start = src.find("pub async fn run_maintenance").expect("the loop must exist");
        let body = &src[start..];
        let sweep = body.find("self.sweep_empty_drafts()").expect("empty drafts are never collected");
        let backup = body.find("backup::is_due").expect("the backup check must exist");
        assert!(sweep < backup, "the sweep sits below the backup's continue and would run once a day");
    }

    #[test]
    fn maintenance_sweeps_the_attachments_nothing_owns() {
        // The only thing that can ever delete them: an attachment whose
        // mail and whose item are both gone is reached by neither of
        // `can_open_attachment`'s routes, so no reader can reach it and neither mail sweep
        // can find it — its deletes are keyed on a mail id that no longer
        // exists. Without this call those bytes sit in the database
        // forever.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let start = src.find("pub async fn run_maintenance").expect("the loop must exist");
        let body = &src[start..];
        let sweep =
            body.find("self.sweep_orphaned_attachments()").expect("orphaned attachments are never swept");
        let backup = body.find("backup::is_due").expect("the backup check must exist");
        assert!(sweep < backup, "the sweep sits below the backup's continue and would run once a day");
    }

    #[test]
    fn maintenance_actually_expires_threads() {
        // The store method is tested on its own; nothing else says it is
        // ever called. A forgotten call leaves every thread forever and
        // the sidebar growing without bound.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let start = src.find("pub async fn run_maintenance").expect("the loop must exist");
        let end = src[start..].find("\n    }").expect("the loop must end") + start;
        let body = &src[start..end];
        assert!(body.contains("expire_threads("), "idle threads are never expired");
        // And above the backup's `continue`: a `Ok(false) => continue` sits
        // between them, so an expiry placed after it would only run on the
        // one tick a day that a backup is due.
        let expiry = body.find("expire_threads(").unwrap();
        let backup = body.find("backup::is_due").expect("the backup check must exist");
        assert!(expiry < backup, "expiry sits below the backup's continue and would run once a day");

        // The half of the same job the expiry cannot do: a pinned thread is
        // spared by age forever, so its log is bounded by row count here or
        // by nothing at all.
        let trim = body
            .find("trim_message_logs(")
            .expect("a pinned thread's log is never trimmed, so it grows without bound");
        assert!(trim < backup, "the trim sits below the backup's continue and would run once a day");
    }

    #[test]
    fn expiry_tells_the_store_which_threads_have_a_run_in_flight() {
        // The store's guard is tested against the database; this is the wire
        // that reaches it. Ageing a conversation by 49h needs `Store::conn`,
        // which is private to `store.rs`, so a real run of `expire_threads`
        // from here could not tell a skipped thread from an untouched one —
        // and an `expire_threads` that passed `&[]` would look identical.
        let src = include_str!("core.rs");
        let src = &src[..src.find("#[cfg(test)]").expect("the tests must come last")];
        let start = src.find("async fn expire_threads").expect("the method must exist");
        let end = src[start..].find("\n    }").expect("the method must end") + start;
        let body = &src[start..end];
        assert!(
            body.contains("self.deps.running"),
            "expiry does not consult the runs in flight, so a thread can be deleted under one"
        );
        assert!(
            body.contains("expire_conversations(Self::THREAD_IDLE_SECS, &running)"),
            "the running ids are read but not handed to the store"
        );
    }
}
