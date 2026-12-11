use super::ebay::EbayClient;
use super::kagi::{KagiClient, SearchArgs, SearchResult};
use super::marktplaats::MarktplaatsClient;
use crate::links::is_dead_link;
use rig::tool::Tool;
use serde::Serialize;
use serde_json::json;
use std::convert::Infallible;

#[derive(Debug, Serialize)]
pub struct PlatformResults {
    pub platform: String,
    pub results: Vec<SearchResult>,
    /// Search results whose links answered 404/410 (listing deleted) and
    /// were removed before reaching the model.
    pub dead_links_removed: usize,
    /// Set when this platform's search failed; other platforms still return.
    pub error: Option<String>,
}

/// Profile fact key holding a user's personal marketplace list.
pub const SITES_FACT_KEY: &str = "secondhand_sites";
/// Each site costs one Kagi query per search; keep the fan-out bounded.
const MAX_SITES: usize = 8;

/// The marketplace list to search for this user: their `secondhand_sites`
/// profile fact when present (comma-separated domains), else the configured
/// default.
pub fn effective_sites(facts: &[(String, String)], default: &[String]) -> Vec<String> {
    facts
        .iter()
        .find(|(k, _)| k == SITES_FACT_KEY)
        .map(|(_, v)| parse_sites(v))
        .filter(|sites| !sites.is_empty())
        .unwrap_or_else(|| default.to_vec())
}

/// Normalize a comma/whitespace-separated domain list: strip scheme, `www.`
/// and paths, lowercase, dedupe, cap at MAX_SITES.
pub fn parse_sites(value: &str) -> Vec<String> {
    let mut sites = Vec::new();
    for raw in value.split([',', ' ', '\n']) {
        let site = raw
            .trim()
            .to_lowercase()
            .trim_start_matches("https://")
            .trim_start_matches("http://")
            .trim_start_matches("www.")
            .split('/')
            .next()
            .unwrap_or_default()
            .to_string();
        if !site.is_empty() && site.contains('.') && !sites.contains(&site) {
            sites.push(site);
            if sites.len() >= MAX_SITES {
                break;
            }
        }
    }
    sites
}

pub struct SecondhandSearchTool {
    pub client: KagiClient,
    /// Probes the hits; public internet only, as every hit is a URL a
    /// search engine handed back rather than one we chose.
    pub web: crate::net_guard::OpenWeb,
    /// When configured, eBay sites are queried through the official Browse
    /// API (live price/condition/availability) instead of Kagi + probing.
    pub ebay: Option<EbayClient>,
    /// Marktplaats sites use the site's own public search JSON (no auth);
    /// on failure the platform reports an error like any other.
    pub marktplaats: MarktplaatsClient,
    pub sites: Vec<String>,
    /// Shared with kagi_search. Sites served by the eBay/Marktplaats APIs
    /// cost nothing here; the rest are one billed query each.
    pub budget: std::sync::Arc<crate::tools::budget::SearchBudget>,
    /// The request's memory of pages read, where it has one. A listing
    /// from eBay's or Marktplaats' own search is noted in it; a hit of
    /// the web search for another marketplace is not, being a snippet.
    pub pages: Option<std::sync::Arc<super::delivery::ShopPages>>,
}

impl Tool for SecondhandSearchTool {
    const NAME: &'static str = "search_secondhand";
    type Error = Infallible;
    type Args = SearchArgs;
    type Output = Vec<PlatformResults>;

    fn description(&self) -> String {
        format!(
            "Search second-hand marketplaces ({}) for a product, all platforms \
             in parallel. Returns results grouped by platform. Use when the user \
             wants used items or second-hand is a sensible option.",
            self.sites.join(", ")
        )
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "description": "product search query"}
            },
            "required": ["query"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let searches = self.sites.iter().map(|site| {
            let client = self.client.clone();
            let web = self.web.clone();
            let ebay = self.ebay.clone();
            let marktplaats = self.marktplaats.clone();
            let budget = self.budget.clone();
            let pages = self.pages.clone();
            let site = site.clone();
            let raw_query = args.query.clone();
            let query = format!("site:{site} {}", args.query);
            async move {
                // Marktplaats via the site's own search JSON: live listings
                // with prices; results link straight to link.marktplaats.nl.
                if site.split('.').next() == Some("marktplaats") {
                    return match marktplaats.search(&raw_query, 5).await {
                        Ok(items) => {
                            if let Some(pages) = &pages {
                                for item in &items {
                                    pages.note_listing(&item.url, item.price.as_deref());
                                }
                            }
                            PlatformResults {
                            platform: site,
                            results: items
                                .into_iter()
                                .map(|i| SearchResult {
                                    title: i.title,
                                    url: i.url,
                                    snippet: {
                                        let mut parts: Vec<String> = Vec::new();
                                        if let Some(p) = i.price {
                                            parts.push(p);
                                        }
                                        if let Some(c) = i.city {
                                            parts.push(c);
                                        }
                                        parts.push("live Marktplaats listing".to_string());
                                        parts.join(" · ")
                                    },
                                })
                                .collect(),
                            dead_links_removed: 0,
                            error: None,
                            }
                        },
                        Err(e) => PlatformResults {
                            platform: site,
                            results: Vec::new(),
                            dead_links_removed: 0,
                            error: Some(e.to_string()),
                        },
                    };
                }
                // eBay via the official API when configured: live data, no
                // probing needed (their site 403s plain HTTP clients anyway).
                if let Some(ebay) = ebay.filter(|_| site == "ebay" || site.split('.').next() == Some("ebay")) {
                    return match ebay.search(&raw_query, 5).await {
                        Ok(items) => {
                            if let Some(pages) = &pages {
                                for item in &items {
                                    pages.note_listing(&item.url, item.price.as_deref());
                                }
                            }
                            PlatformResults {
                            platform: site,
                            results: items
                                .into_iter()
                                .map(|i| SearchResult {
                                    title: i.title,
                                    url: i.url,
                                    snippet: {
                                        let mut parts: Vec<String> = Vec::new();
                                        match (i.price, i.shipping) {
                                            (Some(p), Some(s)) => {
                                                parts.push(format!("{p} + {s} shipping"))
                                            }
                                            (Some(p), None) => parts.push(p),
                                            (None, Some(s)) => parts.push(format!("{s} shipping")),
                                            (None, None) => {}
                                        }
                                        if let Some(c) = i.condition {
                                            parts.push(c);
                                        }
                                        parts.push("live eBay listing".to_string());
                                        parts.join(" · ")
                                    },
                                })
                                .collect(),
                            dead_links_removed: 0,
                            error: None,
                            }
                        },
                        Err(e) => PlatformResults {
                            platform: site,
                            results: Vec::new(),
                            dead_links_removed: 0,
                            error: Some(e.to_string()),
                        },
                    };
                }
                // Everything below this point is a billed Kagi query; the
                // API-backed platforms above are free and always run.
                if budget.claim(1) == 0 {
                    return PlatformResults {
                        platform: site,
                        results: Vec::new(),
                        dead_links_removed: 0,
                        error: Some(
                            "search budget spent for this request — not searched".to_string(),
                        ),
                    };
                }
                match client.search(&query, 5).await {
                    Ok(results) => {
                        // Verify every hit concurrently; drop deleted listings.
                        let alive = futures::future::join_all(results.iter().map(|r| {
                            let web = web.clone();
                            let url = r.url.clone();
                            async move { !is_dead_link(&web, &url).await }
                        }))
                        .await;
                        let total = results.len();
                        let results: Vec<SearchResult> = results
                            .into_iter()
                            .zip(alive)
                            .filter_map(|(r, keep)| keep.then_some(r))
                            .collect();
                        PlatformResults {
                            platform: site,
                            dead_links_removed: total - results.len(),
                            results,
                            error: None,
                        }
                    }
                    Err(e) => PlatformResults {
                        platform: site,
                        results: Vec::new(),
                        dead_links_removed: 0,
                        error: Some(e.to_string()),
                    },
                }
            }
        });
        Ok(futures::future::join_all(searches).await)
    }
}

#[cfg(test)]
mod tests {
    use super::{effective_sites, parse_sites, SITES_FACT_KEY};

    #[test]
    fn parse_sites_normalizes_and_dedupes() {
        assert_eq!(
            parse_sites("https://www.eBay.com/sch/x, vinted.nl , ebay.com\nmarktplaats.nl"),
            vec!["ebay.com", "vinted.nl", "marktplaats.nl"]
        );
        assert!(parse_sites("not-a-domain, ,").is_empty());
    }

    #[test]
    fn parse_sites_caps_the_list() {
        let many = (0..20).map(|i| format!("site{i}.com")).collect::<Vec<_>>().join(",");
        assert_eq!(parse_sites(&many).len(), 8);
    }

    #[test]
    fn effective_sites_prefers_valid_fact_over_default() {
        let default = vec!["ebay.com".to_string()];
        let facts = vec![(SITES_FACT_KEY.to_string(), "vinted.pl, allegro.pl".to_string())];
        assert_eq!(effective_sites(&facts, &default), vec!["vinted.pl", "allegro.pl"]);
        // no fact, or a fact that parses to nothing → default
        assert_eq!(effective_sites(&[], &default), default);
        let junk = vec![(SITES_FACT_KEY.to_string(), "garbage".to_string())];
        assert_eq!(effective_sites(&junk, &default), default);
    }

    use super::*;
    use serde_json::json;
    use wiremock::matchers::{body_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn sites_beyond_the_search_budget_are_reported_not_searched() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"search": [
                {"title": "T", "url": "https://u", "snippet": ""}
            ]}})))
            .mount(&server)
            .await;

        let mut t = tool(&server, &["vinted.com", "rebuy.nl", "catawiki.com"]);
        t.budget = std::sync::Arc::new(crate::tools::budget::SearchBudget::new(2));
        let out = t
            .call(SearchArgs { query: "hub".into(), also_queries: Vec::new() })
            .await
            .unwrap();

        // every platform still reports back; the third says why it is empty
        assert_eq!(out.len(), 3);
        let searched = out.iter().filter(|p| p.error.is_none()).count();
        assert_eq!(searched, 2);
        let skipped = out.iter().find(|p| p.error.is_some()).unwrap();
        assert!(skipped.results.is_empty());
        assert!(
            skipped.error.as_deref().unwrap().contains("search budget spent"),
            "got: {:?}",
            skipped.error
        );
    }

    fn tool(server: &MockServer, sites: &[&str]) -> SecondhandSearchTool {
        SecondhandSearchTool {
            client: KagiClient::new(
                reqwest::Client::new(),
                "k".to_string(),
                server.uri(),
            ),
            web: crate::net_guard::OpenWeb::exempting(*server.address()),
            ebay: None,
            marktplaats: MarktplaatsClient::new(reqwest::Client::new(), server.uri()),
            budget: Default::default(),
            pages: None,
            sites: sites.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[tokio::test]
    async fn queries_are_site_scoped_and_grouped() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .and(body_json(json!({"query": "site:ebay.com bike", "limit": 5})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"search": [{"title": "eBay bike", "url": "https://e", "snippet": ""}]}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .and(body_json(json!({"query": "site:vinted.com bike", "limit": 5})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"search": [{"title": "Vinted bike", "url": "https://v", "snippet": ""}]}
            })))
            .mount(&server)
            .await;

        let out = tool(&server, &["ebay.com", "vinted.com"])
            .call(SearchArgs { query: "bike".into(), also_queries: Vec::new() })
            .await
            .unwrap();

        assert_eq!(out.len(), 2);
        assert_eq!(out[0].platform, "ebay.com");
        assert_eq!(out[0].results[0].title, "eBay bike");
        assert!(out[0].error.is_none());
        assert_eq!(out[1].platform, "vinted.com");
        assert_eq!(out[1].results[0].title, "Vinted bike");
    }

    #[tokio::test]
    async fn one_platform_failing_does_not_sink_the_others() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .and(body_json(json!({"query": "site:good.com widget", "limit": 5})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"search": [{"title": "ok", "url": "https://g", "snippet": ""}]}
            })))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .and(body_json(json!({"query": "site:bad.com widget", "limit": 5})))
            .respond_with(ResponseTemplate::new(500).set_body_string("boom"))
            .mount(&server)
            .await;

        let out = tool(&server, &["good.com", "bad.com"])
            .call(SearchArgs { query: "widget".into(), also_queries: Vec::new() })
            .await
            .unwrap();

        assert_eq!(out[0].results.len(), 1);
        assert!(out[0].error.is_none());
        assert!(out[1].results.is_empty());
        assert!(out[1].error.as_deref().unwrap().contains("500"));
    }

    #[tokio::test]
    async fn deleted_listings_are_dropped_and_counted() {
        let server = MockServer::start().await;
        let alive_url = format!("{}/listing/alive", server.uri());
        let dead_url = format!("{}/listing/dead", server.uri());
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"search": [
                    {"title": "still there", "url": alive_url, "snippet": ""},
                    {"title": "already sold", "url": dead_url, "snippet": ""}
                ]}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/listing/alive"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>ok</html>"))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/listing/dead"))
            .respond_with(ResponseTemplate::new(410))
            .mount(&server)
            .await;

        let out = tool(&server, &["vinted.com"])
            .call(SearchArgs { query: "s25 ultra".into(), also_queries: Vec::new() })
            .await
            .unwrap();

        assert_eq!(out[0].results.len(), 1);
        assert_eq!(out[0].results[0].title, "still there");
        assert_eq!(out[0].dead_links_removed, 1);
        assert!(out[0].error.is_none());
    }

    #[tokio::test]
    async fn bot_walls_and_unreachable_links_are_kept() {
        let server = MockServer::start().await;
        let blocked_url = format!("{}/listing/blocked", server.uri());
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"search": [
                    {"title": "bot-walled shop", "url": blocked_url, "snippet": ""},
                    {"title": "unreachable host", "url": "https://nx.invalid/x", "snippet": ""}
                ]}
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/listing/blocked"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;

        let out = tool(&server, &["ebay.com"])
            .call(SearchArgs { query: "widget".into(), also_queries: Vec::new() })
            .await
            .unwrap();

        // 503 (anti-bot) and network failures are "can't verify", not "gone".
        assert_eq!(out[0].results.len(), 2);
        assert_eq!(out[0].dead_links_removed, 0);
    }

    #[tokio::test]
    async fn ebay_sites_use_the_browse_api_when_configured() {
        let server = MockServer::start().await;
        // eBay API mocks (token + browse) — Kagi must NOT be called for ebay.nl
        Mock::given(method("POST"))
            .and(path("/identity/v1/oauth2/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token": "t", "expires_in": 7200
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/buy/browse/v1/item_summary/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "itemSummaries": [{"title": "Live hub", "itemWebUrl": "https://ebay.nl/itm/9",
                                   "price": {"value": "9.99", "currency": "EUR"}, "condition": "New",
                                   "shippingOptions": [
                                       {"shippingCost": {"value": "4.95", "currency": "EUR"}}
                                   ]}]
            })))
            .mount(&server)
            .await;
        // Kagi mock for the non-ebay site
        Mock::given(method("POST"))
            .and(path("/v1/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": {"search": []}
            })))
            .mount(&server)
            .await;

        let mut t = tool(&server, &["ebay.nl", "vinted.com"]);
        t.ebay = Some(super::EbayClient::new(
            reqwest::Client::new(),
            "id".into(),
            "sec".into(),
            "EBAY_NL".into(),
            server.uri(),
        ));
        let out = t.call(SearchArgs { query: "hub".into(), also_queries: Vec::new() }).await.unwrap();

        assert_eq!(out[0].platform, "ebay.nl");
        assert_eq!(out[0].results.len(), 1);
        assert_eq!(out[0].results[0].url, "https://ebay.nl/itm/9");
        assert_eq!(
            out[0].results[0].snippet,
            "9.99 EUR + 4.95 EUR shipping · New · live eBay listing"
        );
        assert_eq!(out[1].platform, "vinted.com");
        assert!(out[1].error.is_none());
    }

    #[tokio::test]
    async fn marktplaats_sites_use_the_public_search_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/lrp/api/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "listings": [{"itemId": "m111", "title": "Hub",
                              "priceInfo": {"priceCents": 1500, "priceType": "FIXED"},
                              "location": {"cityName": "Delft"}}]
            })))
            .mount(&server)
            .await;
        // Kagi must not be called: no /v1/search mock mounted; a call there
        // would 404 and produce an error field.

        let out = tool(&server, &["marktplaats.nl"])
            .call(SearchArgs { query: "hub".into(), also_queries: Vec::new() })
            .await
            .unwrap();

        assert!(out[0].error.is_none());
        assert_eq!(out[0].results.len(), 1);
        assert_eq!(out[0].results[0].url, "https://link.marktplaats.nl/m111");
        assert_eq!(out[0].results[0].snippet, "15.00 EUR · Delft · live Marktplaats listing");
    }

    #[tokio::test]
    async fn a_listing_from_a_marketplaces_own_search_is_noted_as_read_for_the_request() {
        use crate::tools::delivery::{page_key, ShopPages};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/lrp/api/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "listings": [{"itemId": "m111", "title": "Hub",
                              "priceInfo": {"priceCents": 1500, "priceType": "FIXED"},
                              "location": {"cityName": "Delft"}}]
            })))
            .mount(&server)
            .await;
        let pages = std::sync::Arc::new(ShopPages::default());
        let mut tool = tool(&server, &["marktplaats.nl"]);
        tool.pages = Some(pages.clone());

        tool.call(SearchArgs { query: "hub".into(), also_queries: Vec::new() }).await.unwrap();

        let key = page_key(&reqwest::Url::parse("https://link.marktplaats.nl/m111").unwrap());
        assert_eq!(pages.page_read(&key), Some(Some("15.00 EUR".to_string())));
    }
}
