//! Scout's public face: one page, and a liveness check.
//!
//! Runs inside the Telegram binary today because DuckDB is single-writer and
//! a second process cannot open the file. In W4 the same crate is spawned by
//! the core binary instead; nothing here changes when it moves.

// Narrow this back from the `pub mod` Task 3 needed. That was to stop
// dead-code warnings while nothing called into it — `pub(crate)` does not
// silence those, since dead-code analysis is about reachability. Now that
// `serve` calls it, `mod` is enough, and leaving it public would give the
// same items two paths in from outside.
mod cache;
mod email;
mod inbound;
mod inbox_worker;
mod linkify;
#[cfg(test)]
mod markup_check;
/// For a PDF the Telegram bot is handed: read the way a mailed one is,
/// and kept within the same cap.
pub use inbox_worker::{pdf_text, ATTACHMENT_CAP};
mod page;
mod pages;
mod ratelimit;
mod resend;
mod routes;
mod session;
mod telegram_login;
mod trip_pdf;

pub use cache::{refresh_forever, AdmissionCache, REFRESH};

use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use scout_core::core::Core;
use std::sync::Arc;

/// Everything the signed-in half of the site needs. Absent when the
/// deployment has not been given the keys for it.
#[derive(Clone)]
pub struct AuthConfig {
    pub session_key: Vec<u8>,
    pub bot_token: String,
    pub resend_api_key: String,
    pub mail_from: String,
    pub base_url: String,
    /// The signing secret Resend shows for the `email.received` webhook.
    /// Optional, unlike the rest: the inbox is a feature a deployment may
    /// not have set up — no receiving domain, no secret — and sign-in must
    /// not go dark because of it. The route is mounted only when this is
    /// set.
    pub resend_webhook_secret: Option<String>,
    /// Where the Resend API lives, so a test can stand in for it.
    pub resend_base_url: String,
    /// The domain after the `@` in every account's address.
    pub inbox_domain: String,
}

/// The router's state for the signed-in half. The limiters live here, in
/// one place, because they are shared across requests by definition — a
/// per-request limiter counts to one and stops nothing.
#[derive(Clone)]
pub struct AuthState {
    pub cfg: Arc<AuthConfig>,
    pub core: Arc<Core>,
    pub by_address: Arc<ratelimit::Limiter>,
    pub by_ip: Arc<ratelimit::Limiter>,
    /// The throttle on things a signed-in account can spend money with.
    ///
    /// Keyed on a server-derived account id, so the module's warning about
    /// limits keyed on a string a stranger typed does not apply here: this
    /// key comes out of the session cookie, and retyping it means minting a
    /// signature. It bounds a stuck client or a happy clicker to about a
    /// hundred and twenty model calls an hour.
    pub by_account: Arc<ratelimit::Limiter>,
    /// PDF rendering starts Chromium and is CPU-heavy even though it makes no
    /// paid model call, so it has its own smaller per-account budget.
    pub pdf_by_account: Arc<ratelimit::Limiter>,
    /// The live handle check fires as a person types, so it gets a budget
    /// sized for keystrokes rather than for model calls: a minute of
    /// typing at one check a second, and a bound on a script that walks
    /// the namespace asking which names are somebody's.
    pub handle_by_account: Arc<ratelimit::Limiter>,
    /// Readers of shared conversations, by address. A page anyone may
    /// open, so the bound is on load: the token is not guessable.
    pub shared_by_ip: Arc<ratelimit::Limiter>,
    pub mailer: email::Mailer,
}

impl AuthState {
    pub fn new(cfg: AuthConfig, core: Arc<Core>) -> Self {
        use std::time::Duration;
        // One HTTP client for the process, not one per message. See
        // `email::client`.
        let mailer = email::Mailer::Resend {
            api_key: cfg.resend_api_key.clone(),
            from: cfg.mail_from.clone(),
            http: email::client(),
        };
        Self {
            cfg: Arc::new(cfg),
            core,
            mailer,
            by_address: Arc::new(ratelimit::Limiter::new(3, Duration::from_secs(900))),
            by_ip: Arc::new(ratelimit::Limiter::new(10, Duration::from_secs(3600))),
            by_account: Arc::new(ratelimit::Limiter::new(10, Duration::from_secs(300))),
            pdf_by_account: Arc::new(ratelimit::Limiter::new(6, Duration::from_secs(60))),
            handle_by_account: Arc::new(ratelimit::Limiter::new(60, Duration::from_secs(60))),
            shared_by_ip: Arc::new(ratelimit::Limiter::new(60, Duration::from_secs(60))),
        }
    }
}

impl AuthConfig {
    /// Reads the environment, returning `None` unless every key is present.
    ///
    /// All or nothing on purpose: a half-configured deployment that serves
    /// a sign-in form and then cannot mail anything is worse than one that
    /// does not offer sign-in at all.
    pub fn from_env() -> Option<Self> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// The half of `from_env` that does not read the process environment,
    /// so it can be tested without one. `Config::from_lookup` is split the
    /// same way, for the same reason.
    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Option<Self> {
        // An empty variable is not a configured one. `env::var` hands back
        // `Ok("")` for `X=`, which is what a compose file with a blank
        // value or a Kubernetes secret missing a key produces — so four of
        // these five keys used to pass while empty, which is exactly the
        // half-configured deployment the all-or-nothing rule exists to
        // prevent. `Config::from_lookup` has always filtered this way; the
        // two disagreeing was the bug.
        let set = |k: &str| get(k).filter(|v| !v.trim().is_empty());

        let key = set("SCOUT_SESSION_KEY")?;
        if key.len() < 32 {
            tracing::warn!("SCOUT_SESSION_KEY is shorter than 32 bytes; sign-in stays off");
            return None;
        }
        Some(Self {
            session_key: key.into_bytes(),
            bot_token: set("TELEGRAM_BOT_TOKEN")?,
            resend_api_key: set("RESEND_API_KEY")?,
            mail_from: set("SCOUT_MAIL_FROM")?,
            base_url: set("SCOUT_BASE_URL")?,
            resend_webhook_secret: set("RESEND_WEBHOOK_SECRET"),
            // Trimmed of a trailing slash because the client joins paths
            // onto it, and `https://api.resend.com//emails` is a different
            // request from the one Resend documents.
            resend_base_url: set("RESEND_BASE_URL")
                .map(|u| u.trim().trim_end_matches('/').to_string())
                .unwrap_or_else(|| "https://api.resend.com".to_string()),
            // Lowercased so the value printed on the account page and in
            // links is one spelling; the webhook's comparison is
            // case-insensitive regardless.
            inbox_domain: set("INBOX_DOMAIN")
                .map(|d| d.trim().to_lowercase())
                .unwrap_or_else(|| "goodscout.fyi".to_string()),
        })
    }
}

/// The public page always; the signed-in half only when there are keys for
/// it.
///
/// The two halves are separate routers merged together rather than one
/// router with one state, because they hold different things: the public
/// page needs a cached admission and nothing else, and giving it a `Core`
/// it does not use would be an invitation to query the database from the
/// one path that exists to avoid doing that.
/// Something the process knows about its own health that the server does
/// not: a reason it is not, or `None`. Asked on every probe.
pub type Unhealthy = std::sync::Arc<dyn Fn() -> Option<String> + Send + Sync>;

fn router(cache: AdmissionCache, auth: Option<AuthState>, inbound: Option<inbound::InboundState>, unhealthy: Option<Unhealthy>) -> Router {
    let session_key = auth.as_ref().map(|a| a.cfg.session_key.clone());
    // Only when we know an https address to send people to. A deployment
    // configured with an http base URL is a local one, and redirecting it
    // would make it unusable. Read by the same parser that checks
    // `Origin`, so a trailing slash or a path on `SCOUT_BASE_URL` is
    // dropped here and the value is exactly `https://host`.
    let https_origin = auth
        .as_ref()
        .and_then(|a| routes::origin_of(&a.cfg.base_url))
        .filter(|u| u.starts_with("https://"));
    let mut public = Router::new()
        .route("/", get(index))
        // Liveness only. Deliberately says nothing about the database: a
        // health check that fails when DuckDB is busy would take the site
        // down for a reason the site does not have.
        .route("/healthz", get(healthz))
        .route("/icon.svg", get(icon))
        .route("/theme.js", get(theme_js))
        .route("/airports.json", get(airports_json))
        .route("/robots.txt", get(robots))
        .route("/sitemap.xml", get(sitemap))
        .with_state(Public { cache, session_key, unhealthy });
    for &(path, mime, bytes) in LANDING_ASSETS {
        public = public.route(path, get(move || async move { asset(mime, bytes) }));
    }
    // On the public side, not the signed-in one: Resend posts here with no
    // cookie, no `Origin` and no form token, so the CSRF layer would turn
    // it away and the security headers would be sent to nobody. It has
    // its own proof of who is calling — the signature — and is mounted
    // only when there is a secret to check it against, which is what
    // `inbound` being `Some` means.
    let inbox_on = inbound.is_some();
    if let Some(state) = inbound {
        public = public.merge(inbound::routes(state));
    }

    match auth {
        // The headers go on here rather than on the whole site because
        // this is the half that renders forms, sets cookies and embeds
        // somebody else's script. The public page runs one script of its
        // own — the theme picker, from `/theme.js` — and has one input, the
        // picker's select; it posts nothing, sets no cookie and has nothing
        // to steal, and a policy it does not need is a policy that gets
        // loosened for a reason that was never about it.
        Some(auth) => {
            let mut signed_in = routes::auth::routes(auth.clone())
                .merge(routes::account::routes(auth.clone()))
                .merge(routes::chat::routes(auth.clone()))
                .merge(routes::trips::routes(auth.clone()))
                .merge(routes::join::routes(auth.clone()))
                // No session needed, like `/join`: here because only this
                // half can reach the store, and for its headers.
                .merge(routes::shared::routes(auth.clone()))
                .merge(routes::telegram_app::routes(auth.clone()));
            // The inbox's signed-in side goes with its webhook: without
            // one, nothing ever fills the inbox, and the page reads the
            // 404 as "no inbox here" and draws neither the address nor
            // the Other-mail section.
            if inbox_on {
                signed_in = signed_in.merge(routes::inbox::routes(auth));
            }
            public.merge(signed_in.layer(axum::middleware::from_fn(security_headers)))
        }
        None => public,
    }
    // HSTS goes on everything, unlike the headers above. It is a statement
    // about the host rather than about a page: a visitor who only ever
    // reads the landing page must still come away knowing never to try
    // this domain over HTTP, or the one request that matters — the first
    // one, before any redirect — stays interceptable. The Caddyfile set
    // this and the k3s ingress that replaced it does not, so the site has
    // been running without it; serving it from here means it does not
    // depend on which proxy is in front.
    .layer(axum::middleware::from_fn(hsts))
    // Outermost, so a request at the wrong address is turned around before
    // any other layer has an opinion about it — `only_from_our_own_pages`
    // compares schemes, so without this a form served over HTTP posts back
    // an `Origin` that cannot match and the visitor is told their form is
    // out of date. Measured on an iPhone: Opera in a private window has no
    // HSTS memory, went to HTTP, and got exactly that.
    .layer(axum::middleware::from_fn_with_state(https_origin, canonical_address))
}

/// Liveness. Deliberately says nothing about the database — a check that
/// failed while DuckDB was busy would restart a pod that was serving the
/// page correctly — and everything the channel says about itself: a bot
/// that has stopped taking Telegram's updates is a pod worth restarting,
/// and this is the only way to ask for that.
async fn healthz(State(public): State<Public>) -> Response {
    match public.unhealthy.as_ref().and_then(|check| check()) {
        None => "ok".into_response(),
        Some(reason) => (StatusCode::SERVICE_UNAVAILABLE, reason).into_response(),
    }
}

/// `/metrics` and nothing else, for the listener `serve_metrics` opens.
fn metrics_router() -> Router {
    Router::new().route("/metrics", get(metrics))
}

async fn metrics() -> Response {
    (
        [(header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        scout_core::metrics::global().render(),
    )
        .into_response()
}

/// Serves `/metrics` at `bind`, apart from the site.
///
/// A listener of its own rather than a route on the front door, because
/// the front door is the internet's: the ingress sends everything on it
/// here. This port is in neither the Service nor the Ingress, so the
/// internet cannot reach it; the node, the cluster and the pod itself can.
/// The pod includes `fetch_page`, which opens any address the model names,
/// loopback too — nothing here is secret, but this is not a wall.
pub async fn serve_metrics(bind: &str) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(bind).await?;
    axum::serve(listener, metrics_router()).await?;
    Ok(())
}

/// Sends a request that arrived at the wrong address to the right one:
/// plain HTTP to HTTPS, and `www.` to the apex.
///
/// HSTS alone cannot do the first. It is only honoured on a connection that
/// was already secure, so it protects the second visit and every one after
/// — never the first, which is the one that carries the password field.
///
/// The second is for the index rather than the visitor. Google treated
/// `www.goodscout.fyi` and the apex as two sites and the ingress served
/// neither on www, so the links that spelled it that way led nowhere. Both
/// conditions are checked before either redirect is written, so a visitor
/// arriving over http on www is sent to the final address once rather
/// than bounced twice.
///
/// Absent `x-forwarded-proto` means nothing is in front of us: the
/// kubelet's probe on `/healthz`, or a local run. Both must pass through,
/// so the check is "the proxy said http", not "the proxy did not say
/// https". The host is `public_host`'s reading, and only our own `www.` is
/// turned around: a stranger's host in the header is not ours to redirect.
///
/// 308 rather than 301: it preserves the method, so a form posted over
/// HTTP is re-posted over HTTPS instead of being silently downgraded to a
/// GET and losing its body.
async fn canonical_address(
    axum::extract::State(https_origin): axum::extract::State<Option<String>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let Some(origin) = https_origin.as_deref() else {
        return next.run(request).await;
    };
    let forwarded = request
        .headers()
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        // A chain of proxies appends, so the client's scheme is the first.
        .map(|v| v.split(',').next().unwrap_or_default().trim().to_string());
    let plain_http = forwarded.is_some_and(|p| !p.eq_ignore_ascii_case("https"));
    // The origin's own host, so `www.` + it is the one alias that is ours.
    // `router` built the origin with `origin_of`, so it is `https://host`
    // and nothing after it, lower-cased — as is `public_host`'s reading.
    let apex = origin.strip_prefix("https://").unwrap_or(origin);
    let on_www = public_host(request.headers())
        .is_some_and(|h| h.strip_prefix("www.") == Some(apex));
    if plain_http || on_www {
        let path = request.uri().path_and_query().map(|p| p.as_str()).unwrap_or("/");
        let to = format!("{origin}{path}");
        return (
            axum::http::StatusCode::PERMANENT_REDIRECT,
            [(header::LOCATION, to)],
        )
            .into_response();
    }
    next.run(request).await
}

/// Tells the browser never to speak to this host over plain HTTP.
///
/// A year, with subdomains, matching what the Caddyfile asserted before the
/// move to k3s. `includeSubDomains` is safe here because nothing under this
/// domain serves HTTP at all — `send.goodscout.fyi` exists only as MX and
/// TXT records for mail.
///
/// Worth knowing that this is close to irreversible: a browser that has
/// seen it refuses plain HTTP for a year regardless of what is served
/// later, so shortening it does not take effect until each visitor comes
/// back.
async fn hsts(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::STRICT_TRANSPORT_SECURITY,
        axum::http::HeaderValue::from_static("max-age=31536000; includeSubDomains"),
    );
    response
}

/// What the public page needs: the cached admission, and enough to tell
/// whether a cookie is ours.
#[derive(Clone)]
struct Public {
    cache: AdmissionCache,
    /// Enough to tell whether a cookie is ours, and nothing else. Verifying
    /// a session is an HMAC comparison — no store, no `Core` — which is why
    /// this page can know who is reading it without becoming the database
    /// query the admission cache exists to avoid.
    ///
    /// `None` is a deployment with no auth keys: no sessions can exist and
    /// no sign-in route does either, so the page must link to neither.
    session_key: Option<Vec<u8>>,
    unhealthy: Option<Unhealthy>,
}

async fn index(State(public): State<Public>, headers: HeaderMap) -> impl IntoResponse {
    let visitor = match &public.session_key {
        // No keys, so no sessions and no sign-in route to link to.
        None => page::Visitor::NoAuth,
        Some(key) => {
            let session = headers
                .get(header::COOKIE)
                .and_then(|jar| jar.to_str().ok())
                .and_then(|jar| session::read_cookie(jar, session::COOKIE))
                .and_then(|value| session::verify(key, &value));
            match session {
                Some(_) => page::Visitor::SignedIn,
                None => page::Visitor::SignedOut,
            }
        }
    };
    (
        [
            // This page now differs by cookie. Without both of these a
            // shared cache may store one visitor's version and serve it to
            // another — the headers are the cost of personalising it, not
            // an optimisation.
            (header::CACHE_CONTROL, "private, no-store"),
            (header::VARY, "Cookie"),
        ],
        Html(page::render(&public.cache.get(), visitor)),
    )
}

/// What the browser may load, and what it may tell others about us.
///
/// `script-src` names `telegram.org` because the login widget is served
/// from there, and `frame-src` names `oauth.telegram.org` because that is
/// where the button the script draws actually lives —
/// `telegram-widget.js` builds its iframe as `widgetsOrigin + '/embed/'`,
/// and `widgetsOrigin` is `https://oauth.telegram.org`. A CSP host source
/// matches one host exactly, so naming only `telegram.org` would allow the
/// script and then blank the button it draws. Two hosts, one external
/// party, and the test below asserts that set rather than counting them:
/// anyone else's origin has to be added on this line, with a reason.
///
/// `frame-ancestors` is not here because `X-Frame-Options` says the same
/// thing and is understood by more of what sits in front of us.
const CSP: &str = "default-src 'self'; \
script-src 'self' https://telegram.org; \
frame-src https://oauth.telegram.org; \
img-src 'self' data:; \
style-src 'self' 'unsafe-inline'";

/// Puts the five headers on every response the signed-in half makes —
/// four of them unconditionally, and the policy only where the handler did
/// not already set one.
///
/// A layer rather than five tuples repeated in nine handlers, because the
/// handler that forgot them would be the one that mattered.
async fn security_headers(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::HeaderValue;
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    // The site policy, unless the handler already chose one — the only
    // header here that defers.
    //
    // A layer runs after the handler it wraps, so inserting unconditionally
    // means the layer always wins, and for a policy that is the wrong way
    // round: the layer knows the half it is mounted on, the handler knows
    // what it is about to send. `/chat/attachments` serves a file that came
    // in from a stranger and answers `default-src 'none'; sandbox`, which
    // is stricter than this one can be — `CSP` allows `script-src 'self'`
    // because our own pages need it, and applying that to somebody else's
    // file would hand it the loosest policy on the site. Absent a policy,
    // this one still goes on: the layer exists so that a handler which said
    // nothing is still covered, and saying nothing stays the default.
    if !headers.contains_key(header::CONTENT_SECURITY_POLICY) {
        headers.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static(CSP));
    }
    // Sign-in URLs carry tokens, so the path must never leave this site.
    // `strict-origin` sends `https://goodscout.fyi/` and never the path or
    // query, which keeps the token out of other people's logs just as
    // `no-referrer` did.
    //
    // It is `strict-origin` rather than `no-referrer` because of a second
    // effect that is easy to miss: per Fetch, a page served with
    // `no-referrer` makes the browser send `Origin: null` on form
    // submissions — the rule covers requests that are neither GET nor HEAD
    // and not in `cors` mode, which is every form here. Our own posts
    // therefore arrived naming nobody, `from_our_own_pages` had to allow
    // that case, and an attacker who set `no-referrer` on their own page
    // looked identical to us. Under `strict-origin` our forms carry a real
    // `Origin` and theirs carries theirs, so the check can refuse the
    // nameless request instead of waving it through.
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("strict-origin"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Unless the policy names who may frame the page: a browser that reads
    // `frame-ancestors` ignores this header anyway, but one that does not
    // would obey `DENY` and show the Mini App inside Telegram Web as a
    // blank frame. Every page that sets no such policy still gets it.
    let names_its_framers = headers
        .get(header::CONTENT_SECURITY_POLICY)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|csp| csp.contains("frame-ancestors"));
    if !names_its_framers {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    // Nothing this half serves is worth keeping a copy of. `/account`
    // renders whether you hold a seat and a form token that is live for
    // fifteen minutes, and `/auth/email` renders a page whose own URL
    // carries a login token — so a cached copy is a credential sitting in
    // a shared browser's back button or in an intermediary that decided
    // the response looked static. `no-store` rather than `no-cache`:
    // `no-cache` permits storing it and only requires revalidation, which
    // is the wrong half of the promise.
    //
    // On the whole half rather than on the two pages that need it, for the
    // reason the layer exists at all — and nothing here is worth caching
    // anyway. `/icon.svg` is on the public router and keeps its day.
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The host this request was addressed to, as the public would spell it.
///
/// The proxy's word first: behind Traefik `Host` is whatever the client
/// sent to the proxy and `x-forwarded-host` is what the proxy matched, and
/// only the second is a statement about the public address. A chain of
/// proxies appends, so the client's host is the first in the list.
///
/// The value is about to be written into a URL and handed to a crawler, so
/// the rule is what a host may contain rather than what it may not: a name
/// of `[A-Za-z0-9.-]`, then at most a `:` and a port. A denylist of `/`,
/// `@` and whitespace let `evil.example?goodscout.fyi` through — a host
/// with a query on it — and that is the shape of every character it did
/// not think of. Anything else is refused outright rather than escaped. A
/// header is a string a stranger typed.
///
/// The port is kept because it is legitimate: a local run is
/// `localhost:8080`, and the kubelet's probe carries `:8080` in `Host`.
/// An IPv6 literal (`[::1]`) is refused on purpose; nothing public is
/// addressed that way and the brackets would need their own rule.
///
/// Lower-cased on the way out. DNS names are case-insensitive and Traefik
/// forwards the client's spelling, so `WWW.Goodscout.FYI` is the same host
/// as `www.goodscout.fyi` and a `<loc>` built from it should say so.
fn public_host(headers: &HeaderMap) -> Option<String> {
    let host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))?
        .to_str()
        .ok()?
        .split(',')
        .next()
        .unwrap_or_default()
        .trim();
    let (name, port) = match host.split_once(':') {
        Some((name, port)) => (name, Some(port)),
        None => (host, None),
    };
    let name_ok = !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    let port_ok = port.is_none_or(|p| {
        (1..=5).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_digit())
    });
    if !name_ok || !port_ok {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

/// What a crawler may index, and where the sitemap is.
///
/// Google's entry for the site was the registrar's parking page for months
/// after launch; a site that answers 404 to this is one a crawler has no
/// reason to revisit. The signed-in half is kept out because those pages
/// carry cookies, tokens and forms, none of which belongs in an index,
/// and `/healthz` because a GET that answers `ok` would be kept as a
/// thin page.
///
/// `Allow: /` comes last. A first-match crawler stops at the first rule
/// that fits, and `/` fits everything, so ahead of the Disallow lines it
/// would have cancelled them; the longest-match ones do not care.
///
/// The Sitemap line has to be an absolute URL, so it is built from the
/// request's host and left out when there is none — a wrong address would
/// send the crawler to somebody else's sitemap.
async fn robots(headers: HeaderMap) -> impl IntoResponse {
    let mut body = String::from(
        "User-agent: *\nDisallow: /chat\nDisallow: /account\nDisallow: /sign-in\nDisallow: /auth/\nDisallow: /healthz\nAllow: /\n",
    );
    if let Some(host) = public_host(&headers) {
        body.push_str(&format!("Sitemap: https://{host}/sitemap.xml\n"));
    }
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
}

/// The one public page, as a sitemap.
///
/// Its whole content is a URL, so with no host to build one from there is
/// nothing true to say: a 404 is retried later, an address that is not
/// ours would be indexed.
async fn sitemap(headers: HeaderMap) -> axum::response::Response {
    let Some(host) = public_host(&headers) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n\
         <url><loc>https://{host}/</loc></url>\n\
         </urlset>\n"
    );
    (
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=86400"),
        ],
        body,
    )
        .into_response()
}

/// The mark, as the browser tab's icon.
///
/// Served rather than inlined as a `data:` URI so it is fetched once and
/// cached, and so the header's copy of the glyph and the tab's icon can
/// differ: the tab needs the tile behind it to be legible against whatever
/// colour the browser paints, and the page does not.
async fn icon() -> impl IntoResponse {
    const ICON: &str = include_str!("icon.svg");
    ([(header::CONTENT_TYPE, "image/svg+xml"),
      (header::CACHE_CONTROL, "public, max-age=86400")], ICON)
}

/// Theme selection for the public landing page. A file rather than an
/// inline script: the landing page carries no content security policy
/// today, and one like the signed-in half's (`script-src 'self'`, nothing
/// inline) would leave this working unchanged.
async fn theme_js() -> impl IntoResponse {
    const SCRIPT: &str = include_str!("theme.js");
    ([(header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
      (header::CACHE_CONTROL, "public, max-age=86400")], SCRIPT)
}

/// Airport names by IATA code, which the trip page shows when the pointer
/// rests on a code: built by `scripts/build-airports.py` from OurAirports'
/// public-domain list, and public like the airports themselves.
async fn airports_json() -> impl IntoResponse {
    const TABLE: &str = include_str!("airports.json");
    ([(header::CONTENT_TYPE, "application/json"),
      (header::CACHE_CONTROL, "public, max-age=86400")], TABLE)
}

/// Landing page resources are embedded and routed explicitly. They need neither a
/// filesystem mount nor a third-party request when someone visits the page.
const LANDING_ASSETS: &[(&str, &str, &[u8])] = &[
    ("/llms.txt", "text/plain; charset=utf-8", include_bytes!("assets/llms.txt")),
    ("/assets/trips-desktop.webp", "image/webp", include_bytes!("assets/trips-desktop.webp")),
    ("/assets/trips-mobile.webp", "image/webp", include_bytes!("assets/trips-mobile.webp")),
    ("/assets/scout-hero.webp", "image/webp", include_bytes!("assets/scout-hero.webp")),
    ("/assets/scout-hero-small.webp", "image/webp", include_bytes!("assets/scout-hero-small.webp")),
    ("/assets/scout-shopping.webp", "image/webp", include_bytes!("assets/scout-shopping.webp")),
    ("/assets/scout-trips.webp", "image/webp", include_bytes!("assets/scout-trips.webp")),
    ("/assets/scout-social.jpg", "image/jpeg", include_bytes!("assets/scout-social.jpg")),
    ("/assets/fraunces-600.woff2", "font/woff2", include_bytes!("assets/fraunces-600.woff2")),
    ("/assets/fraunces-600-italic.woff2", "font/woff2", include_bytes!("assets/fraunces-600-italic.woff2")),
    ("/assets/fraunces-OFL.txt", "text/plain; charset=utf-8", include_bytes!("assets/fraunces-OFL.txt")),
];

fn asset(mime: &'static str, bytes: &'static [u8]) -> impl IntoResponse {
    ([(header::CONTENT_TYPE, mime),
      (header::CACHE_CONTROL, "public, max-age=86400")], bytes)
}

/// Serves until the process ends.
///
/// Takes the first reading before binding, so the page is never briefly
/// wrong on start-up. A failed first reading is not fatal, though: by this
/// point `Core::start` has already opened the database, so a failure here is
/// a transient query error rather than an unreachable store — and refusing
/// to open the front door over one would contradict the policy every later
/// refresh follows. It starts at `Full`, which is the safe thing to be wrong
/// about, and corrects itself within `REFRESH`.
/// `extra` is routes another channel brings, mounted beside ours and
/// outside every layer: Telegram's webhook arrives with no cookie, no
/// `Origin` and no form token, carries its own proof in a header, and has
/// no page for the security headers to protect. This crate does not look
/// inside it — which is what keeps Telegram out of `scout-web`.
///
/// `unhealthy` is the channel's own word on whether it is alive — the
/// webhook intake knows when the dispatcher has stopped taking updates,
/// and this server does not — asked on every `/healthz`. A 503 there is
/// what makes Kubernetes restart the pod.
pub async fn serve(core: Arc<Core>, bind: &str, extra: Router, unhealthy: Option<Unhealthy>) -> anyhow::Result<()> {
    let first = core.admission().await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "could not read admission at start-up; opening as full");
        scout_core::core::Admission::Full
    });
    let cache = AdmissionCache::new(first);

    // Said out loud at start-up rather than left to be discovered by
    // probing: "the sign-in page 404s" is a symptom with several causes,
    // and this line names the one it actually is.
    let auth = AuthConfig::from_env().map(|cfg| AuthState::new(cfg, core.clone()));
    match &auth {
        Some(_) => tracing::info!("sign-in is configured"),
        None => tracing::info!("sign-in is not configured; serving the public page only"),
    }

    // Bind before spawning the refresher. The other order leaves a task
    // querying a single-writer database every thirty seconds, forever, for
    // a cache no reader will ever consult, on the one path where nobody is
    // reading: a bind that failed.
    let listener = tokio::net::TcpListener::bind(bind).await?;
    tokio::spawn(refresh_forever(core.clone(), cache.clone()));

    // The inbox worker runs only where the webhook does: the same secret
    // gates both, and a worker with nothing feeding it would tick every
    // minute against an empty table for the life of the process.
    let inbound = auth.as_ref().and_then(inbound::state_from);
    if let Some(state) = auth.as_ref().filter(|_| inbound.is_some()) {
        let client = resend::ResendClient::new(
            inbox_worker::client(),
            state.cfg.resend_api_key.clone(),
            state.cfg.resend_base_url.clone(),
        );
        tokio::spawn(inbox_worker::run(core, client, state.cfg.mail_from.clone()));
        tracing::info!("the inbox worker is running");
    }

    tracing::info!(bind, "the front door is open");
    axum::serve(listener, router(cache, auth, inbound, unhealthy).merge(extra))
        .with_graceful_shutdown(closing_time())
        .await?;
    Ok(())
}

/// Resolves when the container is being replaced.
///
/// Without this the server accepts connections for the whole of the bot's
/// drain window — up to 330 seconds — answering `/healthz` with 200 while
/// the container is on its way out, and then cuts whatever is in flight the
/// moment the runtime drops. Stopping when the signal arrives means a
/// request either completes or was never accepted.
///
/// This listens for itself rather than sharing the bot's handler: two
/// listeners for one signal is what tokio's signal handling is for, and the
/// alternative is a channel threaded through two crates for the sake of one
/// bool.
///
/// Both signals, because `main` awaits the server before it returns: the
/// dispatcher stops on either one, so a door deaf to Ctrl-C would keep the
/// process alive for the whole drain budget after every local interrupt.
async fn closing_time() {
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(e) => {
                // Nothing to do but keep serving, which is the behaviour
                // this function replaced. Ctrl-C below still closes it.
                tracing::warn!(error = %e, "cannot listen for SIGTERM; only Ctrl-C will close the front door");
                std::future::pending::<()>().await;
            }
        }
    };
    tokio::select! {
        _ = term => {}
        // The dispatcher stops on Ctrl-C as well, and `main` now waits for
        // this future before it returns. A door that only listened for
        // SIGTERM would hold every local Ctrl-C hostage for the whole drain
        // budget — five minutes of a process that looked hung.
        _ = tokio::signal::ctrl_c() => {}
    }
    tracing::info!("the front door is closing");
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::response::Response;
    use tower::ServiceExt;

    pub(crate) const TEST_KEY: &[u8] = b"a test session key of at least 32 bytes";

    /// The Chrome the PDFs are printed with (`trip_pdf::chrome`, which
    /// falls back to the usual places when `SCOUT_CHROME` names nothing),
    /// for a test that lays a page out in it; `None`, said on stderr, when
    /// this machine has none. What it does without one is scout-browser's
    /// convention, word for word: `SCOUT_REQUIRE_CHROME` set to anything
    /// makes a missing Chrome a failure instead, where a green run of tests
    /// that did not run would be worse than a red one.
    pub(crate) fn chrome_or_skip() -> Option<std::path::PathBuf> {
        let required = std::env::var_os("SCOUT_REQUIRE_CHROME").is_some_and(|value| !value.is_empty());
        found_or_skipped(crate::trip_pdf::chrome(), required)
    }

    fn found_or_skipped(found: Option<std::path::PathBuf>, required: bool) -> Option<std::path::PathBuf> {
        if found.is_none() {
            let thread = std::thread::current();
            let test = thread.name().unwrap_or("a test");
            assert!(!required, "{test}: SCOUT_REQUIRE_CHROME is set and there is no Chrome on this machine (set SCOUT_CHROME to one)");
            use std::io::Write;
            let _ = writeln!(std::io::stderr(), "SKIPPED, NOT RUN: {test}: no Chrome on this machine (set SCOUT_CHROME to one)");
        }
        found
    }

    #[test]
    #[should_panic(expected = "SCOUT_REQUIRE_CHROME is set and there is no Chrome")]
    fn a_test_that_requires_chrome_fails_without_one() {
        found_or_skipped(None, true);
    }

    /// The four themes the landing page and the chat page both carry, by
    /// the value `theme.js` writes to `data-theme`.
    pub(crate) const THEMES: [&str; 4] = ["solarized-dark", "solarized-light", "light", "black"];

    /// One theme's root rule from a page's stylesheet, token by token, as
    /// written. Solarized dark is the bare `:root` rule, which the others
    /// override; a token a theme leaves out falls through to the dark one.
    pub(crate) fn theme_tokens(html: &str, theme: &str) -> std::collections::HashMap<String, String> {
        let css = &html[html.find("<style>").expect("styles")..html.find("</style>").expect("styles")];
        let selector = match theme {
            "solarized-dark" => ":root{".to_string(),
            other => format!(":root[data-theme=\"{other}\"]{{"),
        };
        let start = css.find(&selector).unwrap_or_else(|| panic!("no CSS rule for {theme}"));
        let block_start = start + selector.len();
        let block_end = block_start + css[block_start..].find('}').expect("theme rule closes");
        // Comments go first: the landing page explains its colours inside
        // the rule, and a declaration that follows a comment would otherwise
        // be read as part of it.
        let mut block = css[block_start..block_end].to_string();
        while let Some(open) = block.find("/*") {
            let close = block[open..].find("*/").map(|at| open + at + 2).expect("a comment closes");
            block.replace_range(open..close, "");
        }
        let mut out = std::collections::HashMap::new();
        for declaration in block.split(';') {
            let Some((name, value)) = declaration.trim().split_once(':') else { continue };
            if let Some(name) = name.trim().strip_prefix("--") {
                out.insert(name.to_string(), value.trim().to_string());
            }
        }
        out
    }

    /// Relative luminance, per WCAG 2.1, of a `#rrggbb`.
    fn luminance(hex: &str) -> f64 {
        let v = |i: usize| {
            let c = u8::from_str_radix(&hex[i..i + 2], 16).unwrap() as f64 / 255.0;
            if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * v(1) + 0.7152 * v(3) + 0.0722 * v(5)
    }

    pub(crate) fn contrast(a: &str, b: &str) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    /// A router over a real Core on a throwaway database.
    ///
    /// A real Core rather than a fake because what these tests are for is
    /// the join between HTTP and the store — a fake would agree with
    /// whatever the handler believes about it.
    ///
    /// The TempDir is returned and must be held: dropping it deletes the
    /// database out from under the still-open connection.
    pub(crate) async fn test_app()
        -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir)
    {
        // `None`, like a deployment whose `getMe` failed: no bot name, so
        // no login widget and no Telegram link. The tests that need one
        // ask for it, so that the harness everything else shares does not
        // quietly assert a fact about Telegram.
        build_app(None, crate::email::Mailer::Discard).await
    }

    /// `test_app`, with the bot's own address that `getMe` would have
    /// returned.
    pub(crate) async fn test_app_named(
        return_url: Option<&str>,
    ) -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir) {
        build_app(return_url, crate::email::Mailer::Discard).await
    }

    /// Every link the app would have mailed, in order.
    pub(crate) type Sent = std::sync::Arc<std::sync::Mutex<Vec<String>>>;

    /// `test_app`, keeping the mail instead of throwing it away.
    ///
    /// For the one thing that cannot be seen from outside: whether the
    /// token behind a link was filed against an account. The link is the
    /// only place that token ever appears, so a test that wants to spend
    /// one has to read the message.
    pub(crate) async fn test_app_keeping_mail()
        -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir, Sent)
    {
        let sent: Sent = Default::default();
        let (app, core, dir) = build_app(None, crate::email::Mailer::Kept(sent.clone())).await;
        (app, core, dir, sent)
    }

    /// The link that was mailed, once the task that mails it has run.
    ///
    /// `mail_a_link` spawns, so the response comes back before the message
    /// does. Yielding until it appears rather than sleeping: on a
    /// current-thread runtime the spawned task runs at the next yield, and
    /// a fixed sleep would be both slower and still a guess.
    pub(crate) async fn mailed_link(sent: &Sent) -> String {
        for _ in 0..1000 {
            let first = sent.lock().unwrap().first().cloned();
            if let Some(link) = first {
                return link;
            }
            tokio::task::yield_now().await;
        }
        panic!("nothing was mailed");
    }

    /// `test_app`, with the inbox switched on: `RESEND_WEBHOOK_SECRET` set
    /// to this, so `POST /inbound/resend` is mounted.
    pub(crate) async fn test_app_with_inbox(
        secret: &str,
    ) -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir) {
        build_app_full("https://example.com", None, crate::email::Mailer::Discard, Some(secret), None).await
    }

    /// `test_app`, with the model at `model_url` instead of the closed
    /// port, for the tests that need an answer from it — a wiremock that
    /// plays MiniMax, never the real thing.
    pub(crate) async fn test_app_with_model(
        model_url: &str,
    ) -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir) {
        build_app_full("https://example.com", None, crate::email::Mailer::Discard, None, Some(model_url)).await
    }

    /// Signs in a Telegram id against an open round and returns the
    /// account id, panicking if the round had no room — every test that
    /// calls this one wants a member, not a queued visitor.
    pub(crate) async fn admitted(core: &scout_core::core::Core, telegram_id: &str) -> i64 {
        let scout_core::identity::SignIn::In { account_id } =
            scout_core::identity::sign_in(core, "telegram", telegram_id).await.unwrap()
        else {
            panic!("the round has room, so this should have admitted");
        };
        account_id
    }

    async fn build_app(
        return_url: Option<&str>,
        mailer: crate::email::Mailer,
    ) -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir) {
        build_app_at("https://example.com", return_url, mailer).await
    }

    /// `build_app` with the `SCOUT_BASE_URL` spelled out, for the tests
    /// that are about how that value is read.
    async fn build_app_at(
        base_url: &str,
        return_url: Option<&str>,
        mailer: crate::email::Mailer,
    ) -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir) {
        build_app_full(base_url, return_url, mailer, None, None).await
    }

    /// The whole harness, every knob exposed. The named wrappers above are
    /// what tests call; this exists so there is one place that builds a
    /// `Core` and an `AuthConfig` for all of them.
    async fn build_app_full(
        base_url: &str,
        return_url: Option<&str>,
        mailer: crate::email::Mailer,
        webhook_secret: Option<&str>,
        model_url: Option<&str>,
    ) -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("test.duckdb");
        // Not `Config::for_test`: that is `#[cfg(test)]`, which means it
        // exists while scout-core tests itself and not from here.
        // `from_lookup` is the door it goes through anyway. The cost of
        // spelling it out is that a new required variable breaks this
        // line — loudly, in one place, which is the right way round.
        let cfg = scout_core::config::Config::from_lookup(|k| match k {
            "TELEGRAM_BOT_TOKEN" => Some("123456:test-bot-token".to_string()),
            "ALLOWED_TELEGRAM_USER_IDS" => Some("111".to_string()),
            "LLM_API_KEY" => Some("mk".to_string()),
            // A port nothing listens on, as `Config::for_test` does, unless
            // the test brought a stand-in. A route that reaches the model
            // under test fails at once with a connection error instead of
            // putting a request with a bogus key on the wire.
            "LLM_BASE_URL" => Some(model_url.unwrap_or("http://127.0.0.1:1").to_string()),
            "KAGI_API_KEY" => Some("kk".to_string()),
            "SCOUT_DB_PATH" => Some(db.to_str().unwrap().to_string()),
            _ => None,
        })
        .expect("the required variables are all set");
        let core = std::sync::Arc::new(
            scout_core::core::Core::start(cfg, return_url.map(str::to_string)).unwrap(),
        );

        let auth = crate::AuthConfig {
            session_key: TEST_KEY.to_vec(),
            bot_token: "123456:test-bot-token".to_string(),
            resend_api_key: "test-key".to_string(),
            mail_from: "Scout <hello@example.com>".to_string(),
            base_url: base_url.to_string(),
            resend_webhook_secret: webhook_secret.map(str::to_string),
            resend_base_url: "https://api.resend.com".to_string(),
            inbox_domain: "goodscout.fyi".to_string(),
        };
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        // Never Resend: with the real mailer the sign-in tests fire an
        // HTTPS request at api.resend.com, which makes the suite depend on
        // someone else's uptime and hands a test address to a third party.
        // Nothing else in this repository's tests binds a socket or
        // reaches the network — the model endpoint above is the other half
        // of that promise, and it points at a closed port.
        let mut state = crate::AuthState::new(auth, core.clone());
        state.mailer = mailer;
        let inbound = crate::inbound::state_from(&state);
        let app = crate::router(cache, Some(state), inbound, None);
        (app, core, dir)
    }

    pub(crate) fn hash(token: &str) -> String {
        use sha2::{Digest, Sha256};
        Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }

    pub(crate) async fn issue(core: &scout_core::core::Core, token: &str) {
        scout_core::identity::issue_token(core, &hash(token), "a@example.com", None, 900)
            .await.unwrap();
    }

    async fn over(app: &axum::Router, proto: Option<&str>, method: &str, uri: &str) -> Response {
        let mut req = Request::builder().method(method).uri(uri);
        if let Some(p) = proto {
            req = req.header("x-forwarded-proto", p);
        }
        app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn a_visitor_who_arrives_over_http_is_sent_to_https() {
        // Measured on an iPhone: Opera in a private window has no HSTS
        // memory, so it went to plain HTTP, was served the sign-in form,
        // and posting it failed the origin check — which compares schemes —
        // and told the visitor their form was out of date.
        //
        // HSTS could not have prevented it. It is only honoured on a
        // connection that was already secure, so it protects the second
        // visit and never the first: the one carrying the email address.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = over(&app, Some("http"), "GET", "/sign-in?next=%2Fchat").await;
        assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            res.headers().get("location").unwrap(),
            "https://example.com/sign-in?next=%2Fchat",
            "the path and query have to survive, or the redirect loses where they were going"
        );
    }

    #[tokio::test]
    async fn a_form_posted_over_http_is_redirected_rather_than_refused() {
        // The actual failure. Without this the POST reaches
        // `only_from_our_own_pages`, whose scheme comparison cannot match,
        // and the visitor is told their form expired. 308 and not 301,
        // so the body survives the hop.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = over(&app, Some("http"), "POST", "/sign-in/email").await;
        assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT);
    }

    #[tokio::test]
    async fn https_and_the_probe_pass_straight_through() {
        // Absent means nothing is in front of us: the kubelet dials
        // `/healthz` directly, and a local run has no proxy at all.
        // Redirecting either would break it.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        assert_eq!(over(&app, Some("https"), "GET", "/healthz").await.status(), StatusCode::OK);
        assert_eq!(over(&app, None, "GET", "/healthz").await.status(), StatusCode::OK);
        // And a proxy chain names the client first.
        assert_eq!(
            over(&app, Some("https, http"), "GET", "/healthz").await.status(),
            StatusCode::OK
        );
    }

    #[tokio::test]
    async fn www_is_sent_to_the_apex_in_one_hop() {
        // Google indexed `www.` and the apex as two sites, and the
        // ingress served neither on www, so half the links out there led
        // to nothing. One redirect straight to the final address, so a
        // visitor arriving over http on www is not bounced twice.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = get_with_headers(
            &app,
            "/sign-in?x=1",
            &[("x-forwarded-proto", "https"), ("x-forwarded-host", "www.example.com")],
        )
        .await;
        assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(res.headers()["location"], "https://example.com/sign-in?x=1");

        let both = get_with_headers(
            &app,
            "/sign-in?x=1",
            &[("x-forwarded-proto", "http"), ("x-forwarded-host", "www.example.com")],
        )
        .await;
        assert_eq!(both.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(both.headers()["location"], "https://example.com/sign-in?x=1");
    }

    #[tokio::test]
    async fn www_is_redirected_however_the_client_spelled_it() {
        // Traefik's Host matcher is case-insensitive and forwards the
        // client's spelling, so `WWW.` reached the handlers as a host
        // that was not `www.` and was served rather than turned around.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = get_with_headers(
            &app,
            "/",
            &[("x-forwarded-proto", "https"), ("x-forwarded-host", "WWW.Example.COM")],
        )
        .await;
        assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(res.headers()["location"], "https://example.com/");
    }

    #[tokio::test]
    async fn www_is_redirected_however_the_base_url_was_spelled() {
        // The apex is the base URL's authority, read by the same parser
        // that checks `Origin` — not the string with `https://` cut off
        // the front, which left a trailing slash or a path on it and
        // matched nothing.
        for base in ["https://goodscout.fyi/", "https://goodscout.fyi/some/path", "https://GoodScout.fyi"] {
            let (app, _core, _dir) = build_app_at(base, None, crate::email::Mailer::Discard).await;
            let res = get_with_headers(
                &app,
                "/sign-in?x=1",
                &[("x-forwarded-proto", "https"), ("x-forwarded-host", "www.goodscout.fyi")],
            )
            .await;
            assert_eq!(res.status(), StatusCode::PERMANENT_REDIRECT, "{base}");
            assert_eq!(res.headers()["location"], "https://goodscout.fyi/sign-in?x=1", "{base}");
        }
    }

    #[tokio::test]
    async fn the_apex_and_any_other_host_are_left_alone() {
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let apex = get_with_headers(
            &app,
            "/healthz",
            &[("x-forwarded-proto", "https"), ("x-forwarded-host", "example.com")],
        )
        .await;
        assert_eq!(apex.status(), StatusCode::OK);
        // Only our own www. A stranger's host in the header is not ours to
        // redirect, and a local run has no https origin at all.
        let other = get_with_headers(
            &app,
            "/healthz",
            &[("x-forwarded-proto", "https"), ("x-forwarded-host", "www.elsewhere.example")],
        )
        .await;
        assert_eq!(other.status(), StatusCode::OK);

        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        let local = router(cache, None, None, None);
        let res = get_with_headers(
            &local,
            "/healthz",
            &[("x-forwarded-proto", "http"), ("x-forwarded-host", "www.example.com")],
        )
        .await;
        assert_eq!(res.status(), StatusCode::OK, "nothing to redirect to, so nothing redirects");
    }

    pub(crate) async fn get(app: &axum::Router, uri: &str) -> Response {
        app.clone().oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
            .await.unwrap()
    }

    /// A `GET` carrying the headers a proxy would have set. Sent as real
    /// headers rather than handed to a function, so whatever reads them is
    /// on the path these tests exercise.
    pub(crate) async fn get_with_headers(
        app: &axum::Router,
        uri: &str,
        extra: &[(&str, &str)],
    ) -> Response {
        let mut req = Request::builder().uri(uri);
        for (name, value) in extra {
            req = req.header(*name, *value);
        }
        app.clone().oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
    }

    pub(crate) async fn post_form(app: &axum::Router, uri: &str, form: &str) -> Response {
        app.clone().oneshot(
            Request::builder().method("POST").uri(uri)
                .header("content-type", "application/x-www-form-urlencoded")
                // A browser sets this on every form submission, and under
                // `strict-origin` it is a real origin rather than `null`.
                // Omitting it here would test a request no browser sends.
                .header("origin", "https://example.com")
                .body(Body::from(form.to_string())).unwrap()
        ).await.unwrap()
    }

    /// A `POST` carrying headers a browser would have set — `Origin` on a
    /// form submission, `Referer` when the page's referrer policy allows
    /// one. Sent as real headers rather than handed to the handler, so
    /// whatever reads them is on the path these tests exercise.
    pub(crate) async fn post_with_headers(
        app: &axum::Router,
        uri: &str,
        form: &str,
        extra: &[(&str, &str)],
    ) -> Response {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/x-www-form-urlencoded");
        for (name, value) in extra {
            req = req.header(*name, *value);
        }
        app.clone().oneshot(req.body(Body::from(form.to_string())).unwrap()).await.unwrap()
    }

    /// The same `GET`, carrying a session cookie.
    ///
    /// Sent as a real `Cookie:` header rather than by handing the handler
    /// an account id, so `read_cookie` and `verify` are on the path these
    /// tests exercise — a handler that stopped reading the cookie would
    /// otherwise still pass them.
    pub(crate) async fn get_with_cookie(
        app: &axum::Router,
        uri: &str,
        session: &str,
    ) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .uri(uri)
                    .header("cookie", format!("{}={session}", crate::session::COOKIE))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    pub(crate) async fn post_with_cookie(
        app: &axum::Router,
        uri: &str,
        session: &str,
        form: &str,
    ) -> Response {
        app.clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(uri)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("origin", "https://example.com")
                    .header("cookie", format!("{}={session}", crate::session::COOKIE))
                    .body(Body::from(form.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }

    pub(crate) async fn open_round(core: &scout_core::core::Core, code: &str, capacity: i64) {
        assert!(
            scout_core::invites::open_round(core, code, capacity).await.unwrap(),
            "the round `{code}` was already open"
        );
    }

    pub(crate) async fn body_of(res: Response) -> String {
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
        String::from_utf8_lossy(&bytes).to_string()
    }

    pub(crate) const DAY: i64 = 86_400;

    /// `test_app`, with a round open so a sign-in can actually admit
    /// someone rather than queuing them.
    pub(crate) async fn test_app_with_a_round()
        -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir)
    {
        let (app, core, dir) = test_app().await;
        open_round(&core, "autumn", 5).await;
        (app, core, dir)
    }

    /// The session cookie and CSRF token a signed-in page would carry.
    pub(crate) fn signed_in(account_id: i64) -> (String, String) {
        (
            crate::session::mint(TEST_KEY, account_id, DAY),
            crate::session::csrf_for(TEST_KEY, account_id),
        )
    }

    /// A JSON `POST`, carrying a session cookie and — when given — the
    /// `X-Scout-Csrf` header a real page would attach from its `<meta>` tag.
    pub(crate) async fn post_json_with_cookie(
        app: &axum::Router,
        uri: &str,
        session: &str,
        csrf: Option<&str>,
        body: &str,
    ) -> Response {
        post_json_from_origin_opt(app, uri, session, csrf, "https://example.com", body).await
    }

    /// The same JSON `POST`, naming the `Origin` a caller wants sent — so a
    /// test can exercise `only_from_our_own_pages` from outside it.
    pub(crate) async fn post_json_from_origin_opt(
        app: &axum::Router,
        uri: &str,
        session: &str,
        csrf: Option<&str>,
        origin: &str,
        body: &str,
    ) -> Response {
        let mut req = Request::builder()
            .method("POST")
            .uri(uri)
            .header("content-type", "application/json")
            .header("origin", origin)
            .header("cookie", format!("{}={session}", crate::session::COOKIE));
        if let Some(csrf) = csrf {
            req = req.header("x-scout-csrf", csrf);
        }
        app.clone().oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap()
    }

    #[tokio::test]
    async fn healthz_says_what_the_channel_says_about_itself() {
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        let stuck: crate::Unhealthy = std::sync::Arc::new(|| Some("3 update(s) waiting and none taken for 130s".to_string()));
        let app = router(cache.clone(), None, None, Some(stuck));
        let res = app.oneshot(Request::builder().uri("/healthz").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body_of(res).await, "3 update(s) waiting and none taken for 130s");
        let fine: crate::Unhealthy = std::sync::Arc::new(|| None);
        let app = router(cache, None, None, Some(fine));
        let res = app.oneshot(Request::builder().uri("/healthz").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn metrics_are_served_on_their_own_listener_and_never_on_the_site() {
        let res = metrics_router()
            .oneshot(Request::builder().uri("/metrics").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "text/plain; version=0.0.4; charset=utf-8");
        let page = body_of(res).await;
        assert!(page.contains("# TYPE scout_store_lock_wait_seconds histogram"), "{page}");

        // The public port is the internet's. What Scout is doing, and how
        // often its providers fail, is not. The site without keys has the
        // fewest routes; with them it adds its own, and the handler is
        // private to this file, so only `metrics_router` can name it.
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        let site = router(cache, None, None, None);
        let res = site.oneshot(Request::builder().uri("/metrics").body(Body::empty()).unwrap()).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_root_serves_the_page_and_an_unknown_path_does_not() {
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        let app = router(cache, None, None, None);

        let res = app.clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "text/html; charset=utf-8");

        // Nothing consumes /healthz today — the proxy dials per request
        // rather than probing, deliberately. It stays because a container
        // wants a way to be asked whether it is alive that does not involve
        // rendering a page, and because W2 or an uptime check will want it.
        let health = app.clone()
            .oneshot(Request::builder().uri("/healthz").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        // The page's <link rel="icon"> points here. A 404 costs nothing
        // visible — the tab just falls back to a blank page glyph — which
        // is exactly why it would go unnoticed.
        let icon = app.clone()
            .oneshot(Request::builder().uri("/icon.svg").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(icon.status(), StatusCode::OK);
        assert_eq!(icon.headers()["content-type"], "image/svg+xml");

        let theme = app.clone()
            .oneshot(Request::builder().uri("/theme.js").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(theme.status(), StatusCode::OK);
        assert_eq!(theme.headers()["content-type"], "text/javascript; charset=utf-8");
        assert_eq!(theme.headers()["cache-control"], "public, max-age=86400");

        // The airport names the trip page shows on a code's hover: public,
        // like the airports themselves, and kept a day, since the page asks
        // for its 226 KB the first time Trips is shown on each load.
        let airports = app.clone()
            .oneshot(Request::builder().uri("/airports.json").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(airports.status(), StatusCode::OK);
        assert_eq!(airports.headers()["content-type"], "application/json");
        assert_eq!(airports.headers()["cache-control"], "public, max-age=86400");
        let table: serde_json::Value = serde_json::from_str(&body_of(airports).await).unwrap();
        assert_eq!(table["airports"]["VIE"][0], "Vienna International Airport");

        for (path, mime) in [
            ("/assets/trips-desktop.webp", "image/webp"),
            ("/assets/trips-mobile.webp", "image/webp"),
            ("/assets/scout-hero.webp", "image/webp"),
            ("/assets/scout-hero-small.webp", "image/webp"),
            ("/assets/scout-shopping.webp", "image/webp"),
            ("/assets/scout-trips.webp", "image/webp"),
            ("/assets/scout-social.jpg", "image/jpeg"),
            ("/assets/fraunces-600.woff2", "font/woff2"),
            ("/assets/fraunces-600-italic.woff2", "font/woff2"),
            ("/assets/fraunces-OFL.txt", "text/plain; charset=utf-8"),
        ] {
            let media = app.clone()
                .oneshot(Request::builder().uri(path).body(Body::empty()).unwrap())
                .await.unwrap();
            assert_eq!(media.status(), StatusCode::OK, "{path}");
            assert_eq!(media.headers()["content-type"], mime, "{path}");
            assert_eq!(media.headers()["cache-control"], "public, max-age=86400", "{path}");
            let bytes = axum::body::to_bytes(media.into_body(), 512_000).await.unwrap();
            assert!(!bytes.is_empty(), "{path} is empty");
        }

        let missing = app
            .oneshot(Request::builder().uri("/wp-login.php").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn the_homepage_describes_itself_with_a_public_llms_txt() {
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        let app = router(cache, None, None, None);

        let home = app.clone()
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(home.status(), StatusCode::OK);
        assert!(body_of(home).await.contains(r#"<link rel="describedby" href="/llms.txt">"#));

        let file = app
            .oneshot(Request::builder().uri("/llms.txt").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(file.status(), StatusCode::OK);
        assert_eq!(file.headers()["content-type"], "text/plain; charset=utf-8");
        assert_eq!(file.headers()["cache-control"], "public, max-age=86400");
        assert_eq!(body_of(file).await, include_str!("assets/llms.txt"));
    }

    #[test]
    fn an_empty_variable_does_not_count_as_a_configured_one() {
        // `X=` in a compose file is a variable somebody meant to fill in
        // and did not. Taken as set, it mounts a sign-in page that mails
        // through Resend with no API key and signs cookies with a key
        // nobody chose — the half-configured deployment `from_env` exists
        // to refuse.
        let full = |k: &str| {
            Some(match k {
                // Long enough to clear the 32-byte floor.
                "SCOUT_SESSION_KEY" => "a session key of at least 32 bytes".to_string(),
                _ => "value".to_string(),
            })
        };
        assert!(AuthConfig::from_lookup(full).is_some(), "a full environment was refused");

        for blank in ["", "   ", "\n"] {
            for name in [
                "SCOUT_SESSION_KEY",
                "TELEGRAM_BOT_TOKEN",
                "RESEND_API_KEY",
                "SCOUT_MAIL_FROM",
                "SCOUT_BASE_URL",
            ] {
                let cfg = AuthConfig::from_lookup(|k: &str| {
                    if k == name { Some(blank.to_string()) } else { full(k) }
                });
                assert!(cfg.is_none(), "{name}={blank:?} counted as configured");
            }
        }
    }

    #[test]
    fn the_inbox_keys_are_optional_and_defaulted() {
        // The three inbox keys must not join the all-or-nothing rule: a
        // deployment without a receiving domain still signs people in.
        let required = |k: &str| {
            Some(match k {
                "SCOUT_SESSION_KEY" => "a session key of at least 32 bytes".to_string(),
                "TELEGRAM_BOT_TOKEN" | "RESEND_API_KEY" | "SCOUT_MAIL_FROM" | "SCOUT_BASE_URL" => "value".to_string(),
                _ => return None,
            })
        };
        let cfg = AuthConfig::from_lookup(required).expect("the inbox keys are not required");
        assert_eq!(cfg.resend_webhook_secret, None);
        assert_eq!(cfg.resend_base_url, "https://api.resend.com");
        assert_eq!(cfg.inbox_domain, "goodscout.fyi");

        let cfg = AuthConfig::from_lookup(|k: &str| match k {
            "RESEND_WEBHOOK_SECRET" => Some("whsec_abc".to_string()),
            // A trailing slash would double up against the paths the
            // client joins on; a capital in the domain would never match
            // the lowercased address the webhook compares it with.
            "RESEND_BASE_URL" => Some("http://127.0.0.1:9/".to_string()),
            "INBOX_DOMAIN" => Some("GoodScout.FYI".to_string()),
            _ => required(k),
        })
        .unwrap();
        assert_eq!(cfg.resend_webhook_secret.as_deref(), Some("whsec_abc"));
        assert_eq!(cfg.resend_base_url, "http://127.0.0.1:9");
        assert_eq!(cfg.inbox_domain, "goodscout.fyi");

        // And blank means unset here as everywhere else.
        let cfg = AuthConfig::from_lookup(|k: &str| match k {
            "RESEND_WEBHOOK_SECRET" => Some("  ".to_string()),
            _ => required(k),
        })
        .unwrap();
        assert_eq!(cfg.resend_webhook_secret, None);
    }

    #[tokio::test]
    async fn every_response_tells_the_browser_to_stay_on_https() {
        // On the public page too, not only the signed-in half. Somebody who
        // reads the landing page and comes back tomorrow must already know
        // not to try http:// — otherwise the first request of the next
        // visit, the one before any redirect, is still interceptable.
        let (app, _core, _dir) = test_app().await;
        for path in ["/", "/healthz", "/sign-in"] {
            let res = get(&app, path).await;
            assert_eq!(
                res.headers()["strict-transport-security"],
                "max-age=31536000; includeSubDomains",
                "{path} did not assert HSTS"
            );
        }

        // And when sign-in is not configured at all, so the whole
        // signed-in half is absent along with its header layer.
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        let bare = crate::router(cache, None, None, None);
        let res = bare
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert!(
            res.headers().contains_key("strict-transport-security"),
            "an unconfigured deployment served no HSTS"
        );
    }

    #[tokio::test]
    async fn without_a_session_key_the_auth_routes_do_not_exist() {
        let cache = crate::cache::AdmissionCache::new(scout_core::core::Admission::Full);
        // Unconfigured: no key, so nothing that mints a session is served.
        // Booting with a generated default would sign sessions that a
        // restart could not verify, and nobody would notice until someone
        // forged one.
        let app = router(cache, None, None, None);
        let res = app
            .oneshot(Request::builder().uri("/sign-in").body(Body::empty()).unwrap())
            .await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn a_page_that_varies_by_cookie_is_never_stored_by_a_shared_cache() {
        // The whole cost of personalising this page. Without these headers
        // a proxy may hand one visitor's page to another, and nothing else
        // in this suite would notice.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = app
            .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
            .await
            .unwrap();

        let vary = res.headers()[axum::http::header::VARY].to_str().unwrap().to_lowercase();
        assert!(vary.contains("cookie"), "a cache would not know it varies: {vary}");
        let cache = res.headers()[axum::http::header::CACHE_CONTROL].to_str().unwrap();
        assert!(
            cache.contains("private") || cache.contains("no-store"),
            "a shared cache was not told to keep out: {cache}"
        );
    }

    #[tokio::test]
    async fn the_landing_page_offers_the_chat_to_a_session_and_a_door_to_everyone_else() {
        let (app, core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let (scout_core::identity::SignIn::In { account_id }
        | scout_core::identity::SignIn::Queued { account_id }) =
            scout_core::identity::sign_in(&core, "telegram", "777").await.unwrap();
        let cookie = crate::session::mint(TEST_KEY, account_id, 86_400);

        let signed_out = body_of(
            app.clone()
                .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
                .await
                .unwrap(),
        )
        .await;
        assert!(signed_out.contains(r#"href="/sign-in""#), "no door: {signed_out}");

        let signed_in = body_of(
            app.clone()
                .oneshot(
                    Request::builder()
                        .uri("/")
                        .header(
                            axum::http::header::COOKIE,
                            format!("{}={cookie}", crate::session::COOKIE),
                        )
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap(),
        )
        .await;
        assert!(signed_in.contains(r#"href="/chat""#), "no chat offered: {signed_in}");
    }

    #[tokio::test]
    async fn a_cookie_that_does_not_verify_is_simply_signed_out() {
        // Signed out and tampered with look alike everywhere else on this
        // site, and the landing page is not where that changes.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let page = body_of(
            app.oneshot(
                Request::builder()
                    .uri("/")
                    .header(
                        axum::http::header::COOKIE,
                        format!("{}=1.9999999999.notasignature", crate::session::COOKIE),
                    )
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap(),
        )
        .await;
        assert!(page.contains(r#"href="/sign-in""#));
        assert!(!page.contains(r#"href="/chat""#), "a forged cookie opened the chat");
    }

    #[tokio::test]
    async fn robots_allows_the_front_page_and_names_the_private_paths() {
        // Google's entry for the site was still the registrar's parking
        // page months after launch. A crawler that finds no robots.txt
        // proceeds anyway, but the sign-in and chat pages carry cookies
        // and tokens and are worth keeping out of an index, and the
        // Sitemap line is the one place a crawler is told where to look.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = get_with_headers(&app, "/robots.txt", &[("x-forwarded-host", "goodscout.fyi")]).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "text/plain; charset=utf-8");
        assert_eq!(res.headers()["cache-control"], "public, max-age=86400");
        let body = body_of(res).await;
        assert!(body.contains("User-agent: *\n"), "{body}");
        let disallowed: Vec<&str> = body
            .lines()
            .filter_map(|l| l.strip_prefix("Disallow: "))
            .collect();
        // `/healthz` too: a GET that answers `ok` is a thin page an index
        // would otherwise keep.
        assert_eq!(disallowed, ["/chat", "/account", "/sign-in", "/auth/", "/healthz"]);
        // `Allow: /` after every Disallow. A first-match crawler stops at
        // the first rule that fits, and `/` fits everything; the
        // longest-match ones do not care either way.
        let rules: Vec<&str> = body.lines().filter(|l| l.starts_with("Allow: ") || l.starts_with("Disallow: ")).collect();
        assert_eq!(rules.last(), Some(&"Allow: /"), "{body}");
        assert_eq!(rules.iter().filter(|l| l.starts_with("Allow: ")).count(), 1, "{body}");
        assert!(
            body.contains("Sitemap: https://goodscout.fyi/sitemap.xml"),
            "the sitemap line does not name the host the request came in on: {body}"
        );
    }

    #[tokio::test]
    async fn robots_without_a_known_host_names_no_sitemap() {
        // A Sitemap line has to be an absolute URL, and a wrong one is
        // worse than none: the crawler would fetch somebody else's sitemap
        // or give up on ours.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let body = body_of(get(&app, "/robots.txt").await).await;
        assert!(!body.contains("Sitemap:"), "{body}");
        assert!(body.contains("Disallow: /chat"), "{body}");
    }

    #[tokio::test]
    async fn the_sitemap_lists_the_front_page_on_the_host_asked_for() {
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        let res = get_with_headers(&app, "/sitemap.xml", &[("host", "goodscout.fyi")]).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["content-type"], "application/xml; charset=utf-8");
        assert_eq!(res.headers()["cache-control"], "public, max-age=86400");
        let body = body_of(res).await;
        assert!(body.starts_with("<?xml"), "{body}");
        assert!(body.contains("<urlset"), "{body}");
        assert!(body.contains("<loc>https://goodscout.fyi/</loc>"), "{body}");
        assert_eq!(body.matches("<url>").count(), 1, "one page, one entry: {body}");
    }

    #[tokio::test]
    async fn the_sitemap_is_absent_rather_than_wrong_when_the_host_is_unknown() {
        // The sitemap's whole content is a URL. With no host to build it
        // from there is nothing true to say, and a crawler told 404 tries
        // again later rather than indexing an address that is not ours.
        let (app, _core, _dir) = build_app(None, crate::email::Mailer::Discard).await;
        assert_eq!(get(&app, "/sitemap.xml").await.status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn the_public_host_is_the_first_forwarded_one_and_never_a_url() {
        let headers = |pairs: &[(&str, &str)]| {
            let mut h = HeaderMap::new();
            for (k, v) in pairs {
                h.insert(
                    axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                    axum::http::HeaderValue::from_str(v).unwrap(),
                );
            }
            h
        };
        // The proxy's word over the connection's: behind Traefik the Host
        // header is what the client sent and the forwarded one is what
        // the proxy matched, and both are the same in practice — but only
        // the forwarded one is a statement about the public address.
        assert_eq!(
            public_host(&headers(&[("host", "scout.svc"), ("x-forwarded-host", "goodscout.fyi")])).as_deref(),
            Some("goodscout.fyi")
        );
        assert_eq!(public_host(&headers(&[("host", "goodscout.fyi")])).as_deref(), Some("goodscout.fyi"));
        // A chain of proxies appends, so the client's host is the first.
        assert_eq!(
            public_host(&headers(&[("x-forwarded-host", "goodscout.fyi, scout.svc")])).as_deref(),
            Some("goodscout.fyi")
        );
        assert_eq!(public_host(&headers(&[])), None);
        assert_eq!(public_host(&headers(&[("host", "")])), None);
        // The host goes into a URL we then hand to a crawler. Anything
        // that could end the host part early, or smuggle a path, query,
        // fragment or userinfo in, is refused rather than escaped — the
        // rule is what a host may contain, not a list of what it may not,
        // because the list was missing `?` and `#` the first time.
        for hostile in [
            "evil.example/goodscout.fyi",
            "a b",
            "evil.example@goodscout.fyi",
            "evil.example?x",
            "evil.example#x",
            "a<b",
            "evil.example\\x",
            "goodscout.fyi:",
            "goodscout.fyi:8080x",
            "[::1]:8080",
        ] {
            assert_eq!(public_host(&headers(&[("host", hostile)])), None, "{hostile}");
        }
        // A port is legitimate: a local run is `localhost:8080`, and so is
        // the kubelet's probe.
        assert_eq!(public_host(&headers(&[("host", "localhost:8080")])).as_deref(), Some("localhost:8080"));
        // DNS names are case-insensitive, and a `<loc>` should be
        // canonical, so the spelling is ours rather than the client's.
        assert_eq!(
            public_host(&headers(&[("x-forwarded-host", "WWW.Goodscout.FYI")])).as_deref(),
            Some("www.goodscout.fyi")
        );
    }
}
