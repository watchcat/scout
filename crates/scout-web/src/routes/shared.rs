//! `/s/{token}`: a conversation someone shared. Public, read-only, and
//! the same answer for every token that names nothing.

use super::sorry;
use crate::{pages, AuthState};
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::Router;

pub fn routes(auth: AuthState) -> Router {
    Router::new().route("/s/{token}", get(page)).with_state(auth)
}

/// On every answer this route gives, found or not: the page's own `meta`
/// says the same, and a crawler that never parses the page still reads
/// the header.
fn unindexed(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(HeaderName::from_static("x-robots-tag"), HeaderValue::from_static("noindex, nofollow"));
    response
}

fn dead() -> Response {
    unindexed((StatusCode::NOT_FOUND, Html(pages::shared_dead())).into_response())
}

/// "17 December 2026", or nothing when the stored time does not read.
fn shared_on(created_at: &str) -> String {
    chrono::DateTime::parse_from_rfc3339(created_at)
        .map(|d| d.format("%-d %B %Y").to_string())
        .unwrap_or_default()
}

async fn page(State(auth): State<AuthState>, headers: HeaderMap, Path(token): Path<String>) -> Response {
    // For load, not for guessing: the token is 128 random bits.
    if !auth.shared_by_ip.allow(&super::auth::client_bucket(&headers)) {
        return unindexed(StatusCode::TOO_MANY_REQUESTS.into_response());
    }
    // Before the store is asked: a string that is not a token's shape
    // names nothing, and gets the answer a turned-off link gets.
    if !scout_core::shared_threads::is_token(&token) {
        return dead();
    }
    match scout_core::shared_threads::page(&auth.core, &token).await {
        Ok(Some(shared)) => {
            let turns: Vec<pages::SharedTurn> = shared
                .turns
                .iter()
                .map(|t| pages::SharedTurn { scout: t.role == scout_api::Role::Scout, text: &t.text })
                .collect();
            let html = pages::shared_thread(shared.title.as_deref(), &shared_on(&shared.created_at), &turns);
            unindexed(Html(html).into_response())
        }
        Ok(None) => dead(),
        Err(e) => {
            tracing::error!(error = %e, "could not read a shared conversation");
            unindexed(sorry())
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::tests::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    async fn shared_one() -> (axum::Router, std::sync::Arc<scout_core::core::Core>, tempfile::TempDir, i64, String) {
        let (app, core, dir) = test_app_with_a_round().await;
        let me = admitted(&core, "777").await;
        let id = scout_core::session::seed_exchange_for_tests(&core, me, "direct", "cheapest <b>beans</b>?", "EUR 3 at https://example.com/beans.")
            .await
            .unwrap();
        let token = scout_core::shared_threads::fresh_token();
        let made = scout_core::shared_threads::share(&core, me, id, token.clone()).await.unwrap();
        assert!(matches!(made, scout_core::shared_threads::Shared::Made(_)));
        (app, core, dir, me, token)
    }

    #[tokio::test]
    async fn a_shared_conversation_is_read_with_no_session() {
        let (app, _core, _dir, _me, token) = shared_one().await;
        let res = get(&app, &format!("/s/{token}")).await;
        assert_eq!(res.status(), StatusCode::OK);
        assert_eq!(res.headers()["x-robots-tag"], "noindex, nofollow");
        assert_eq!(res.headers()["cache-control"], "no-store");
        assert_eq!(res.headers()["referrer-policy"], "strict-origin");
        let body = body_of(res).await;
        assert!(body.contains("cheapest &lt;b&gt;beans&lt;/b&gt;?"), "got: {body}");
        assert!(body.contains("href=\"https://example.com/beans\""));
        assert!(body.contains("Shared on "));
        // What the copy holds is core's to prove (`shared_threads`' tests);
        // here, that the page has nowhere to sign in and nothing to send.
        // The one script is the site's own theme file, which reads no page.
        assert!(!body.contains("<form"), "the page is more than something to read");
        assert_eq!(body.matches("<script").count(), 1, "the page runs a script that is not the theme's");
        assert!(body.contains(r#"<script src="/theme.js"></script>"#));
    }

    #[tokio::test]
    async fn every_token_that_names_nothing_gets_the_same_answer() {
        let (app, core, _dir, me, token) = shared_one().await;
        assert!(scout_core::shared_threads::turn_off(&core, me, &token).await.unwrap());

        let mut answers = Vec::new();
        for path in [format!("/s/{token}"), "/s/AAAAAAAAAAAAAAAAAAAAAA".to_string(), "/s/not-a-token".to_string(), "/s/%3Cscript%3E".to_string()] {
            let res = get(&app, &path).await;
            assert_eq!(res.status(), StatusCode::NOT_FOUND, "{path}");
            assert_eq!(res.headers()["x-robots-tag"], "noindex, nofollow", "{path}");
            assert_eq!(res.headers()["cache-control"], "no-store", "{path}");
            assert_eq!(res.headers()["referrer-policy"], "strict-origin", "{path}");
            answers.push(body_of(res).await);
        }
        assert!(answers.windows(2).all(|w| w[0] == w[1]), "the answers tell the cases apart");
    }

    #[tokio::test]
    async fn one_address_is_served_sixty_a_minute_and_then_told_to_wait() {
        let (app, _core, _dir, _me, token) = shared_one().await;
        let ask = |ip: &'static str| {
            let app = app.clone();
            let uri = format!("/s/{token}");
            async move {
                app.oneshot(Request::builder().uri(uri).header("x-forwarded-for", ip).body(Body::empty()).unwrap())
                    .await
                    .unwrap()
                    .status()
            }
        };
        for n in 0..60 {
            assert_eq!(ask("198.51.100.7").await, StatusCode::OK, "request {n}");
        }
        assert_eq!(ask("198.51.100.7").await, StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(ask("198.51.100.8").await, StatusCode::OK, "another address shares the bucket");
    }
}
