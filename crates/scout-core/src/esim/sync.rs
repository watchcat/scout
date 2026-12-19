//! Hybrid eSIM catalog sync adapters:
//! - [`FileAdapter`] — curated TOML catalog file (local, synchronous startup)
//! - [`GenericFeedAdapter`] — normalized JSON HTTP feed (partner / aggregator)
//! - [`AiraloAdapter`] — Airalo Partner API v2 (OAuth2 client_credentials + pagination)
//! - [`AiraloXmlAdapter`] — Airalo public Travelpayouts Google-Merchant XML feed (`products.xml`)
//!
//! All network I/O runs strictly outside the DuckDB `Store` lock; database writes
//! execute atomically per provider via [`Store::replace_esim_provider_plans`].

use super::affiliate::AffiliateDecorator;
use super::config::{EsimConfig, SourceConfig};
use super::countries::{expand_region, resolve_country};
use super::{CatalogStats, Plan, PlanScope, Provider, ProviderBatch, SyncRunRecord, SyncSummary};
use crate::store::Store;
use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::Arc;
use url::Url;

const MAX_AIRALO_PAGES: usize = 50;

/// Per-provider outcome returned by [`sync_file_sources`] and [`sync_all`].
#[derive(Debug, Clone)]
pub struct SyncOutcome {
    pub provider_id: String,
    pub source_kind: String,
    pub result: std::result::Result<SyncSummary, String>,
}

/// Curated TOML catalog loader.
pub struct FileAdapter;

#[derive(Debug, Deserialize)]
struct TomlCatalogFile {
    #[serde(default)]
    providers: Vec<TomlProvider>,
    #[serde(default)]
    plans: Vec<TomlPlan>,
}

#[derive(Debug, Deserialize)]
struct TomlProvider {
    id: String,
    name: String,
    homepage: String,
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Debug, Deserialize)]
struct TomlPlan {
    provider_id: String,
    external_id: String,
    name: String,
    scope: String,
    #[serde(default)]
    region_name: Option<String>,
    /// Explicit ISO-2 codes or country names.
    #[serde(default)]
    countries: Vec<String>,
    /// Optional named region expanded via `esim::countries::expand_region`.
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    data_mb: Option<i64>,
    #[serde(default)]
    data_gb: Option<f64>,
    #[serde(default)]
    unlimited: bool,
    #[serde(default)]
    throttle_note: Option<String>,
    validity_days: u32,
    #[serde(default)]
    has_voice: bool,
    #[serde(default)]
    voice_minutes: Option<u32>,
    #[serde(default)]
    voice_note: Option<String>,
    #[serde(default)]
    has_sms: bool,
    #[serde(default)]
    sms_count: Option<u32>,
    #[serde(default)]
    has_phone_number: bool,
    #[serde(default)]
    hotspot_allowed: Option<bool>,
    #[serde(default)]
    network_tech: Option<String>,
    price: f64,
    currency: String,
    url: String,
    verified_at: String,
}

fn default_true() -> bool {
    true
}

impl FileAdapter {
    pub fn load(path: &Path) -> Result<Vec<ProviderBatch>> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read eSIM catalog file {}", path.display()))?;
        Self::parse_str(&raw)
            .with_context(|| format!("invalid eSIM catalog TOML in {}", path.display()))
    }

    pub fn parse_str(raw: &str) -> Result<Vec<ProviderBatch>> {
        let doc: TomlCatalogFile = toml::from_str(raw)?;
        let mut providers: BTreeMap<String, Provider> = BTreeMap::new();
        for p in doc.providers {
            let id = p.id.trim().to_ascii_lowercase();
            if id.is_empty() {
                return Err(anyhow!("provider id must not be empty"));
            }
            validate_http_url(&p.homepage, "provider homepage")?;
            providers.insert(
                id.clone(),
                Provider {
                    id,
                    name: p.name.trim().to_string(),
                    homepage: p.homepage.trim().to_string(),
                    source_kind: "file".to_string(),
                    enabled: p.enabled,
                },
            );
        }

        let mut plans_by_provider: BTreeMap<String, Vec<Plan>> = BTreeMap::new();
        for id in providers.keys() {
            plans_by_provider.insert(id.clone(), Vec::new());
        }

        for tp in doc.plans {
            let pid = tp.provider_id.trim().to_ascii_lowercase();
            let provider = providers.get(&pid).ok_or_else(|| {
                anyhow!("plan '{}' references unknown provider_id '{pid}'", tp.external_id)
            })?;
            let plan = normalize_toml_plan(tp, provider)?;
            plans_by_provider.entry(pid).or_default().push(plan);
        }

        let mut batches = Vec::with_capacity(providers.len());
        for (id, provider) in providers {
            let plans = plans_by_provider.remove(&id).unwrap_or_default();
            batches.push(ProviderBatch { provider, plans });
        }
        Ok(batches)
    }
}

fn normalize_toml_plan(tp: TomlPlan, provider: &Provider) -> Result<Plan> {
    let ext = tp.external_id.trim();
    if ext.is_empty() {
        return Err(anyhow!("plan external_id must not be empty"));
    }
    let scope = PlanScope::parse_str(&tp.scope)
        .ok_or_else(|| anyhow!("plan '{ext}': invalid scope '{}'", tp.scope))?;
    if tp.validity_days == 0 {
        return Err(anyhow!("plan '{ext}': validity_days must be >= 1"));
    }
    if !tp.price.is_finite() || tp.price <= 0.0 {
        return Err(anyhow!("plan '{ext}': price must be positive"));
    }
    validate_http_url(&tp.url, &format!("plan '{ext}' url"))?;
    let verified_at = parse_verified_at(&tp.verified_at)
        .with_context(|| format!("plan '{ext}': invalid verified_at '{}'", tp.verified_at))?;

    let mut country_set: BTreeSet<String> = BTreeSet::new();
    if let Some(ref reg) = tp.region {
        let expanded = expand_region(reg)
            .ok_or_else(|| anyhow!("plan '{ext}': unknown named region '{reg}'"))?;
        for cc in expanded {
            country_set.insert(cc.to_string());
        }
    }
    for raw_c in &tp.countries {
        let cc = resolve_country(raw_c)
            .map_err(|_| anyhow!("plan '{ext}': unknown country '{raw_c}'"))?;
        country_set.insert(cc);
    }
    if country_set.is_empty() {
        return Err(anyhow!(
            "plan '{ext}': must specify at least one country or valid named region"
        ));
    }

    let data_mb = if tp.unlimited {
        None
    } else if let Some(mb) = tp.data_mb {
        if mb <= 0 {
            return Err(anyhow!("plan '{ext}': data_mb must be positive"));
        }
        Some(mb)
    } else if let Some(gb) = tp.data_gb {
        if !gb.is_finite() || gb <= 0.0 {
            return Err(anyhow!("plan '{ext}': data_gb must be positive"));
        }
        Some((gb * 1000.0).round() as i64)
    } else {
        return Err(anyhow!(
            "plan '{ext}': non-unlimited plan must provide data_mb or data_gb"
        ));
    };

    Ok(Plan {
        id: format!("{}:{ext}", provider.id),
        provider_id: provider.id.clone(),
        provider_name: provider.name.clone(),
        external_id: ext.to_string(),
        name: tp.name.trim().to_string(),
        scope,
        region_name: tp.region_name.or(tp.region),
        countries: country_set.into_iter().collect(),
        data_mb,
        unlimited: tp.unlimited,
        throttle_note: tp.throttle_note,
        validity_days: tp.validity_days,
        has_voice: tp.has_voice,
        voice_minutes: tp.voice_minutes,
        voice_note: tp.voice_note,
        has_sms: tp.has_sms,
        sms_count: tp.sms_count,
        has_phone_number: tp.has_phone_number,
        hotspot_allowed: tp.hotspot_allowed,
        network_tech: tp.network_tech,
        price: tp.price,
        currency: tp.currency.trim().to_ascii_uppercase(),
        url: tp.url.trim().to_string(),
        verified_at,
    })
}

/// Generic JSON HTTP feed adapter for partner or aggregator feeds.
pub struct GenericFeedAdapter;

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum FeedEnvelope {
    Array(Vec<FeedPlan>),
    Wrapped {
        #[serde(default)]
        provider: Option<FeedProviderMeta>,
        plans: Vec<FeedPlan>,
    },
}

#[derive(Debug, Deserialize)]
struct FeedProviderMeta {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FeedPlan {
    external_id: String,
    name: String,
    #[serde(default = "default_local_scope")]
    scope: String,
    #[serde(default)]
    region_name: Option<String>,
    #[serde(default)]
    countries: Vec<String>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    data_mb: Option<i64>,
    #[serde(default)]
    data_gb: Option<f64>,
    #[serde(default)]
    unlimited: bool,
    #[serde(default)]
    throttle_note: Option<String>,
    validity_days: u32,
    #[serde(default)]
    has_voice: bool,
    #[serde(default)]
    voice_minutes: Option<u32>,
    #[serde(default)]
    voice_note: Option<String>,
    #[serde(default)]
    has_sms: bool,
    #[serde(default)]
    sms_count: Option<u32>,
    #[serde(default)]
    has_phone_number: bool,
    #[serde(default)]
    hotspot_allowed: Option<bool>,
    #[serde(default)]
    network_tech: Option<String>,
    price: f64,
    #[serde(default = "default_usd")]
    currency: String,
    url: String,
    #[serde(default)]
    verified_at: Option<String>,
}

fn default_local_scope() -> String {
    "local".to_string()
}

fn default_usd() -> String {
    "USD".to_string()
}

impl GenericFeedAdapter {
    pub async fn fetch(
        client: &reqwest::Client,
        feed_name: &str,
        url: &str,
        bearer_token: Option<&str>,
    ) -> Result<ProviderBatch> {
        let mut req = client.get(url).header("Accept", "application/json");
        if let Some(tok) = bearer_token {
            req = req.bearer_auth(tok);
        }

        let resp = req
            .send()
            .await
            .with_context(|| format!("HTTP request failed for json_feed '{feed_name}'"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!("json_feed '{feed_name}' returned HTTP {status}"));
        }
        let body = resp.text().await?;
        let envelope: FeedEnvelope = serde_json::from_str(&body)
            .with_context(|| format!("invalid JSON payload from json_feed '{feed_name}'"))?;

        let (meta, items) = match envelope {
            FeedEnvelope::Array(v) => (None, v),
            FeedEnvelope::Wrapped { provider, plans } => (provider, plans),
        };

        let provider_id = meta
            .as_ref()
            .and_then(|m| m.id.as_deref())
            .unwrap_or(feed_name)
            .trim()
            .to_ascii_lowercase();
        let provider_name = meta
            .as_ref()
            .and_then(|m| m.name.as_deref())
            .unwrap_or(feed_name)
            .trim()
            .to_string();
        let default_homepage = Url::parse(url)
            .ok()
            .and_then(|u| u.origin().unicode_serialization().into())
            .unwrap_or_else(|| url.to_string());
        let homepage = meta
            .as_ref()
            .and_then(|m| m.homepage.as_deref())
            .unwrap_or(&default_homepage)
            .trim()
            .to_string();

        let provider = Provider {
            id: provider_id,
            name: provider_name,
            homepage,
            source_kind: "json_feed".to_string(),
            enabled: true,
        };

        let now = Utc::now();
        let mut plans = Vec::with_capacity(items.len());
        for item in items {
            let verified_str = item.verified_at.unwrap_or_else(|| now.to_rfc3339());
            let tp = TomlPlan {
                provider_id: provider.id.clone(),
                external_id: item.external_id,
                name: item.name,
                scope: item.scope,
                region_name: item.region_name,
                countries: item.countries,
                region: item.region,
                data_mb: item.data_mb,
                data_gb: item.data_gb,
                unlimited: item.unlimited,
                throttle_note: item.throttle_note,
                validity_days: item.validity_days,
                has_voice: item.has_voice,
                voice_minutes: item.voice_minutes,
                voice_note: item.voice_note,
                has_sms: item.has_sms,
                sms_count: item.sms_count,
                has_phone_number: item.has_phone_number,
                hotspot_allowed: item.hotspot_allowed,
                network_tech: item.network_tech,
                price: item.price,
                currency: item.currency,
                url: item.url,
                verified_at: verified_str,
            };
            if let Ok(plan) = normalize_toml_plan(tp, &provider) {
                plans.push(plan);
            }
        }

        Ok(ProviderBatch { provider, plans })
    }
}

/// Airalo Partner API v2 adapter (`POST /v2/token` + paginated `GET /v2/packages`).
pub struct AiraloAdapter;

#[derive(Debug, Deserialize)]
struct AiraloTokenResponse {
    data: AiraloTokenData,
}

#[derive(Debug, Deserialize)]
struct AiraloTokenData {
    access_token: String,
}

#[derive(Debug, Deserialize)]
struct AiraloPackagesResponse {
    #[serde(default)]
    data: Vec<AiraloCountryGroup>,
    #[serde(default)]
    links: Option<AiraloLinks>,
}

#[derive(Debug, Deserialize)]
struct AiraloLinks {
    #[serde(default)]
    next: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AiraloCountryGroup {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    country_code: Option<String>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    operators: Vec<AiraloOperator>,
}

#[derive(Debug, Deserialize)]
struct AiraloOperator {
    #[serde(default)]
    title: Option<String>,
    #[serde(default, rename = "type")]
    op_type: Option<String>,
    #[serde(default)]
    countries: Vec<AiraloCountryRef>,
    #[serde(default)]
    packages: Vec<AiraloPackage>,
}

#[derive(Debug, Deserialize)]
struct AiraloCountryRef {
    #[serde(default)]
    country_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AiraloPackage {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    amount: Option<i64>,
    #[serde(default)]
    is_unlimited: Option<bool>,
    #[serde(default)]
    day: Option<u32>,
    #[serde(default)]
    price: Option<f64>,
    #[serde(default)]
    voice: Option<u32>,
    #[serde(default)]
    text: Option<u32>,
    #[serde(default)]
    fair_usage_policy: Option<String>,
}

impl AiraloAdapter {
    pub async fn fetch(
        client: &reqwest::Client,
        base_url: &str,
        client_id: &str,
        client_secret: &str,
    ) -> Result<ProviderBatch> {
        let base = base_url.trim_end_matches('/');
        let token_url = format!("{base}/v2/token");

        let token_resp = client
            .post(&token_url)
            .header("Accept", "application/json")
            .form(&[
                ("client_id", client_id),
                ("client_secret", client_secret),
                ("grant_type", "client_credentials"),
            ])
            .send()
            .await
            .context("Airalo OAuth token request failed")?;
        if !token_resp.status().is_success() {
            return Err(anyhow!(
                "Airalo OAuth token endpoint returned HTTP {}",
                token_resp.status()
            ));
        }
        let token_body: AiraloTokenResponse = token_resp
            .json()
            .await
            .context("failed to parse Airalo OAuth token response")?;
        let access_token = token_body.data.access_token;

        let provider = Provider {
            id: "airalo".to_string(),
            name: "Airalo".to_string(),
            homepage: "https://www.airalo.com".to_string(),
            source_kind: "airalo".to_string(),
            enabled: true,
        };

        let now = Utc::now();
        let mut plans = Vec::new();
        let mut seen_ids: BTreeSet<String> = BTreeSet::new();
        let mut next_url: Option<String> =
            Some(format!("{base}/v2/packages?limit=100&page=1"));

        for _page in 0..MAX_AIRALO_PAGES {
            let Some(url) = next_url.take() else {
                break;
            };
            let resp = client
                .get(&url)
                .header("Accept", "application/json")
                .bearer_auth(&access_token)
                .send()
                .await
                .with_context(|| format!("Airalo packages fetch failed for {url}"))?;
            if !resp.status().is_success() {
                return Err(anyhow!(
                    "Airalo packages endpoint returned HTTP {} for {url}",
                    resp.status()
                ));
            }
            let page_data: AiraloPackagesResponse = resp
                .json()
                .await
                .context("failed to parse Airalo packages JSON")?;

            for group in page_data.data {
                let slug = group.slug.clone().unwrap_or_default();
                let group_cc = group
                    .country_code
                    .as_deref()
                    .and_then(|c| resolve_country(c).ok());

                for op in group.operators {
                    let mut country_set: BTreeSet<String> = BTreeSet::new();
                    for cref in &op.countries {
                        if let Some(code) = cref
                            .country_code
                            .as_deref()
                            .and_then(|c| resolve_country(c).ok())
                        {
                            country_set.insert(code);
                        }
                    }
                    if country_set.is_empty() {
                        if let Some(ref cc) = group_cc {
                            country_set.insert(cc.clone());
                        }
                    }
                    if country_set.is_empty() {
                        continue;
                    }

                    let scope = match op.op_type.as_deref().map(str::to_ascii_lowercase).as_deref() {
                        Some("global") => PlanScope::Global,
                        Some("regional") => PlanScope::Regional,
                        Some("local") => PlanScope::Local,
                        _ => {
                            if country_set.len() >= 50 {
                                PlanScope::Global
                            } else if country_set.len() > 1 {
                                PlanScope::Regional
                            } else {
                                PlanScope::Local
                            }
                        }
                    };
                    let countries: Vec<String> = country_set.into_iter().collect();

                    for pkg in op.packages {
                        let Some(price) = pkg.price.filter(|p| p.is_finite() && *p > 0.0) else {
                            continue;
                        };
                        let Some(validity_days) = pkg.day.filter(|&d| d > 0) else {
                            continue;
                        };
                        let unlimited = pkg.is_unlimited.unwrap_or(false);
                        let data_mb = if unlimited {
                            None
                        } else {
                            match pkg.amount.filter(|&a| a > 0) {
                                Some(mb) => Some(mb),
                                None => continue,
                            }
                        };

                        let full_id = format!("{}:{}", provider.id, pkg.id);
                        if !seen_ids.insert(full_id.clone()) {
                            continue;
                        }

                        let voice_minutes = pkg.voice.filter(|&m| m > 0);
                        let sms_count = pkg.text.filter(|&s| s > 0);
                        let has_voice = voice_minutes.is_some();
                        let has_sms = sms_count.is_some();
                        let page_url = if slug.is_empty() {
                            "https://www.airalo.com".to_string()
                        } else {
                            format!("https://www.airalo.com/{slug}-esim")
                        };
                        let name = match (&op.title, &pkg.title) {
                            (Some(o), Some(t)) => format!("{o} {t}"),
                            (None, Some(t)) => t.clone(),
                            (Some(o), None) => format!("{o} {}", pkg.id),
                            (None, None) => pkg.id.clone(),
                        };

                        plans.push(Plan {
                            id: full_id,
                            provider_id: provider.id.clone(),
                            provider_name: provider.name.clone(),
                            external_id: pkg.id,
                            name,
                            scope,
                            region_name: if scope != PlanScope::Local {
                                group.title.clone()
                            } else {
                                None
                            },
                            countries: countries.clone(),
                            data_mb,
                            unlimited,
                            throttle_note: pkg.fair_usage_policy,
                            validity_days,
                            has_voice,
                            voice_minutes,
                            voice_note: voice_minutes.map(|m| format!("{m} min calls")),
                            has_sms,
                            sms_count,
                            has_phone_number: has_voice,
                            hotspot_allowed: Some(true),
                            network_tech: None,
                            price,
                            currency: "USD".to_string(),
                            url: page_url,
                            verified_at: now,
                        });
                    }
                }
            }

            next_url = page_data
                .links
                .and_then(|l| l.next)
                .filter(|u| !u.trim().is_empty());
        }

        Ok(ProviderBatch { provider, plans })
    }
}

/// Airalo public product feed adapter (Travelpayouts-documented Google Merchant RSS XML,
/// e.g. `https://www.airalo.com/products.xml`).
pub struct AiraloXmlAdapter;

impl AiraloXmlAdapter {
    pub async fn fetch(client: &reqwest::Client, url: &str) -> Result<ProviderBatch> {
        let resp = client
            .get(url)
            .header("Accept", "application/xml, text/xml;q=0.9, */*;q=0.8")
            .header(
                "User-Agent",
                "Mozilla/5.0 (compatible; Goodscout/1.0; +https://goodscout.fyi)",
            )
            .send()
            .await
            .with_context(|| format!("Airalo XML feed request failed for {url}"))?;
        let status = resp.status();
        if !status.is_success() {
            return Err(anyhow!(
                "Airalo XML feed returned HTTP {status} for {url}"
            ));
        }
        let body = resp
            .text()
            .await
            .context("failed to read Airalo XML feed body")?;
        Self::parse_xml(&body, Utc::now())
    }

    /// Parse Airalo's Google Merchant RSS XML (`<item>` with `<g:*>` fields) into a
    /// normalized `ProviderBatch` for `provider_id = "airalo"`.
    pub fn parse_xml(raw: &str, verified_at: DateTime<Utc>) -> Result<ProviderBatch> {
        let provider = Provider {
            id: "airalo".to_string(),
            name: "Airalo".to_string(),
            homepage: "https://www.airalo.com".to_string(),
            source_kind: "airalo_xml".to_string(),
            enabled: true,
        };

        let mut plans = Vec::new();
        let mut seen_ids: BTreeSet<String> = BTreeSet::new();
        let mut cursor = raw;

        while let Some(start) = cursor.find("<item>") {
            let after_start = &cursor[start + "<item>".len()..];
            let Some(end) = after_start.find("</item>") else {
                break;
            };
            let block = &after_start[..end];
            cursor = &after_start[end + "</item>".len()..];

            if let Some(plan) = parse_airalo_xml_item(block, &provider, verified_at, &mut seen_ids)
            {
                plans.push(plan);
            }
        }

        if plans.is_empty() {
            return Err(anyhow!(
                "Airalo XML feed yielded zero valid plans (check feed format)"
            ));
        }

        Ok(ProviderBatch { provider, plans })
    }
}

fn parse_airalo_xml_item(
    block: &str,
    provider: &Provider,
    verified_at: DateTime<Utc>,
    seen_ids: &mut BTreeSet<String>,
) -> Option<Plan> {
    let availability = xml_tag(block, "g:availability");
    if let Some(ref av) = availability {
        if !av.eq_ignore_ascii_case("in_stock") {
            return None;
        }
    }
    let lang = xml_tag(block, "g:custom_label_0");
    if let Some(ref l) = lang {
        if !l.is_empty() && !l.eq_ignore_ascii_case("EN") {
            return None;
        }
    }

    let ext_id = xml_tag(block, "g:id")?;
    let title = xml_tag(block, "g:title")?;
    let product_type = xml_tag(block, "g:product_type")?;
    let price_raw = xml_tag(block, "g:price")?;
    let link = xml_tag(block, "g:link")?;
    if validate_http_url(&link, "airalo_xml link").is_err() {
        return None;
    }

    let (price, currency) = parse_price_and_currency(&price_raw)?;

    // Format: "esim > <region_bucket> > <destination> > <service_type> > <data> > <days>"
    let parts: Vec<&str> = product_type
        .split('>')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.len() < 4 {
        return None;
    }
    let dest_raw = parts[2];
    let service_raw = parts[3].to_ascii_lowercase();

    // Skip sub-national island SKUs whose destination does not correspond to a full ISO-2 country
    // (e.g. Azores, Madeira, Canary Islands, Northern Cyprus) so they do not falsely claim to
    // cover the entire mainland country.
    let (scope, region_name, countries): (PlanScope, Option<String>, Vec<String>) =
        if let Some(region_codes) = expand_region(dest_raw) {
            let scope = if dest_raw.eq_ignore_ascii_case("global") {
                PlanScope::Global
            } else {
                PlanScope::Regional
            };
            let label = title_case_words(dest_raw);
            (
                scope,
                Some(label),
                region_codes.iter().map(|c| (*c).to_string()).collect(),
            )
        } else if let Ok(cc) = resolve_country(dest_raw) {
            // Skip "Scotland" local SKU to avoid duplicating full UK plans under GB with a
            // sub-region title.
            if dest_raw.eq_ignore_ascii_case("scotland") {
                return None;
            }
            (PlanScope::Local, None, vec![cc])
        } else {
            return None;
        };

    let data_label = xml_tag(block, "g:custom_label_2")
        .or_else(|| parts.get(4).map(|s| (*s).to_string()))?;
    let (unlimited, data_mb) = parse_data_label(&data_label)?;

    let days_label = xml_tag(block, "g:custom_label_3")
        .or_else(|| parts.get(5).map(|s| (*s).to_string()))?;
    let validity_days = parse_days_label(&days_label)?;

    let full_id = format!("{}:{}", provider.id, ext_id);
    if !seen_ids.insert(full_id.clone()) {
        return None;
    }

    let is_voice_text = service_raw.contains("voice") || service_raw.contains("text");
    let (has_voice, voice_minutes, voice_note, has_sms, sms_count, has_phone_number) =
        if is_voice_text {
            parse_voice_sms_from_title(&title)
        } else {
            (false, None, None, false, None, false)
        };

    let throttle_note = if unlimited {
        Some("Fair-use speed throttling may apply after high daily usage.".to_string())
    } else {
        None
    };

    Some(Plan {
        id: full_id,
        provider_id: provider.id.clone(),
        provider_name: provider.name.clone(),
        external_id: ext_id,
        name: title,
        scope,
        region_name,
        countries,
        data_mb,
        unlimited,
        throttle_note,
        validity_days,
        has_voice,
        voice_minutes,
        voice_note,
        has_sms,
        sms_count,
        has_phone_number,
        hotspot_allowed: Some(true),
        network_tech: None,
        price,
        currency,
        url: link,
        verified_at,
    })
}

fn xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let rest = &block[start..];
    let end = rest.find(&close)?;
    let inner = rest[..end].trim();
    let text = if let Some(stripped) = inner
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        stripped.trim().to_string()
    } else {
        unescape_xml(inner)
    };
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn parse_price_and_currency(raw: &str) -> Option<(f64, String)> {
    let mut parts = raw.split_whitespace();
    let num_str = parts.next()?;
    let cur_str = parts.next()?;
    let price: f64 = num_str.parse().ok()?;
    if !price.is_finite() || price <= 0.0 {
        return None;
    }
    let cur = cur_str.trim().to_ascii_uppercase();
    if cur.len() != 3 || !cur.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    Some((price, cur))
}

fn parse_data_label(raw: &str) -> Option<(bool, Option<i64>)> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("unlimited") {
        return Some((true, None));
    }
    let mut parts = lower.split_whitespace();
    let num: f64 = parts.next()?.parse().ok()?;
    if !num.is_finite() || num <= 0.0 {
        return None;
    }
    let unit = parts.next()?;
    let mb = match unit {
        "gb" => (num * 1000.0).round() as i64,
        "mb" => num.round() as i64,
        _ => return None,
    };
    (mb > 0).then_some((false, Some(mb)))
}

fn parse_days_label(raw: &str) -> Option<u32> {
    let num_str = raw.split_whitespace().next()?;
    let days: u32 = num_str.parse().ok()?;
    (days > 0).then_some(days)
}

fn parse_voice_sms_from_title(
    title: &str,
) -> (bool, Option<u32>, Option<String>, bool, Option<u32>, bool) {
    let lower = title.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|s| !s.is_empty())
        .collect();

    let mut voice_minutes: Option<u32> = None;
    let mut voice_unlimited = false;
    let mut sms_count: Option<u32> = None;
    let mut sms_unlimited = false;

    for (i, &tok) in tokens.iter().enumerate() {
        if matches!(tok, "min" | "mins" | "minute" | "minutes") && i > 0 {
            if tokens[i - 1] == "unlimited" {
                voice_unlimited = true;
            } else if let Ok(n) = tokens[i - 1].parse::<u32>() {
                voice_minutes = Some(n);
            }
        }
        if tok == "sms" && i > 0 {
            if tokens[i - 1] == "unlimited" {
                sms_unlimited = true;
            } else if let Ok(n) = tokens[i - 1].parse::<u32>() {
                sms_count = Some(n);
            }
        }
    }

    let voice_note = if voice_unlimited {
        Some("Unlimited local calls".to_string())
    } else {
        voice_minutes.map(|m| format!("{m} min calls"))
    };
    let has_voice = voice_unlimited || voice_minutes.is_some() || lower.contains("call");
    let has_sms = sms_unlimited || sms_count.is_some() || lower.contains("sms");
    let has_phone_number = has_voice;
    (
        has_voice,
        voice_minutes,
        voice_note,
        has_sms,
        sms_count,
        has_phone_number,
    )
}

fn title_case_words(raw: &str) -> String {
    raw.split_whitespace()
        .map(|w| {
            let mut chars = w.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Synchronously load all configured `file` sources into DuckDB (used at startup).
pub fn sync_file_sources(config: &EsimConfig, store: &Store) -> Vec<SyncOutcome> {
    let mut outcomes = Vec::new();
    for source in &config.sources {
        let SourceConfig::File { path } = source else {
            continue;
        };
        let started = Utc::now();
        match FileAdapter::load(path) {
            Ok(batches) => {
                for batch in batches {
                    let pid = batch.provider.id.clone();
                    let res = store.replace_esim_provider_plans(&batch);
                    let finished = Utc::now();
                    match res {
                        Ok(summary) => {
                            let _ = store.record_esim_sync_run(&SyncRunRecord {
                                provider_id: pid.clone(),
                                source_kind: "file".to_string(),
                                started_at: started,
                                finished_at: Some(finished),
                                status: "ok".to_string(),
                                plans_upserted: summary.plans_upserted as i64,
                                plans_deactivated: summary.plans_deactivated as i64,
                                error: None,
                            });
                            outcomes.push(SyncOutcome {
                                provider_id: pid,
                                source_kind: "file".to_string(),
                                result: Ok(summary),
                            });
                        }
                        Err(err) => {
                            let msg = err.to_string();
                            let _ = store.record_esim_sync_run(&SyncRunRecord {
                                provider_id: pid.clone(),
                                source_kind: "file".to_string(),
                                started_at: started,
                                finished_at: Some(finished),
                                status: "error".to_string(),
                                plans_upserted: 0,
                                plans_deactivated: 0,
                                error: Some(msg.clone()),
                            });
                            outcomes.push(SyncOutcome {
                                provider_id: pid,
                                source_kind: "file".to_string(),
                                result: Err(msg),
                            });
                        }
                    }
                }
            }
            Err(err) => {
                let msg = err.to_string();
                let _ = store.record_esim_sync_run(&SyncRunRecord {
                    provider_id: path.display().to_string(),
                    source_kind: "file".to_string(),
                    started_at: started,
                    finished_at: Some(Utc::now()),
                    status: "error".to_string(),
                    plans_upserted: 0,
                    plans_deactivated: 0,
                    error: Some(msg.clone()),
                });
                outcomes.push(SyncOutcome {
                    provider_id: path.display().to_string(),
                    source_kind: "file".to_string(),
                    result: Err(msg),
                });
            }
        }
    }
    outcomes
}

/// Sync all configured sources (local files + remote HTTP/API adapters).
/// Network I/O stays completely outside the DuckDB `Store` lock.
pub async fn sync_all(
    config: &EsimConfig,
    store: Arc<Store>,
    client: &reqwest::Client,
) -> Vec<SyncOutcome> {
    let mut outcomes = Vec::new();

    for source in &config.sources {
        match source {
            SourceConfig::File { path } => {
                let path = path.clone();
                let store_bg = Arc::clone(&store);
                let file_cfg = EsimConfig {
                    settings: config.settings.clone(),
                    sync_interval_hours: config.sync_interval_hours,
                    fx: config.fx.clone(),
                    sources: vec![SourceConfig::File { path }],
                    affiliates: AffiliateDecorator::default(),
                };
                if let Ok(mut file_outcomes) =
                    tokio::task::spawn_blocking(move || sync_file_sources(&file_cfg, &store_bg))
                        .await
                {
                    outcomes.append(&mut file_outcomes);
                }
            }
            SourceConfig::JsonFeed {
                name,
                url,
                bearer_token,
            } => {
                let started = Utc::now();
                let fetch_res =
                    GenericFeedAdapter::fetch(client, name, url, bearer_token.as_deref()).await;
                let provider_id = fetch_res
                    .as_ref()
                    .map(|b| b.provider.id.clone())
                    .unwrap_or_else(|_| name.trim().to_ascii_lowercase());
                outcomes.push(
                    persist_remote_batch(
                        Arc::clone(&store),
                        provider_id,
                        "json_feed".to_string(),
                        started,
                        fetch_res,
                    )
                    .await,
                );
            }
            SourceConfig::Airalo {
                base_url,
                client_id,
                client_secret,
            } => {
                let started = Utc::now();
                let fetch_res = match (client_id.as_deref(), client_secret.as_deref()) {
                    (Some(cid), Some(csec)) => {
                        AiraloAdapter::fetch(client, base_url, cid, csec).await
                    }
                    _ => Err(anyhow!(
                        "Airalo source missing resolved client_id_env / client_secret_env"
                    )),
                };
                outcomes.push(
                    persist_remote_batch(
                        Arc::clone(&store),
                        "airalo".to_string(),
                        "airalo".to_string(),
                        started,
                        fetch_res,
                    )
                    .await,
                );
            }
            SourceConfig::AiraloXml { url } => {
                let started = Utc::now();
                let fetch_res = AiraloXmlAdapter::fetch(client, url).await;
                outcomes.push(
                    persist_remote_batch(
                        Arc::clone(&store),
                        "airalo".to_string(),
                        "airalo_xml".to_string(),
                        started,
                        fetch_res,
                    )
                    .await,
                );
            }
        }
    }

    outcomes
}

/// Open `config_path` and `db_path`, run all configured eSIM sync adapters,
/// and return both per-provider outcomes and resulting catalog freshness stats.
pub async fn sync_esim_from_paths(
    config_path: &Path,
    db_path: &str,
) -> Result<(Vec<SyncOutcome>, CatalogStats)> {
    let cfg = EsimConfig::from_file(config_path)?;
    let store = Arc::new(Store::open(db_path)?);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(60))
        .build()?;
    let outcomes = sync_all(&cfg, Arc::clone(&store), &client).await;
    let stats = tokio::task::spawn_blocking(move || store.esim_catalog_stats()).await??;
    Ok((outcomes, stats))
}

async fn persist_remote_batch(
    store: Arc<Store>,
    provider_id: String,
    source_kind: String,
    started: DateTime<Utc>,
    fetch_res: Result<ProviderBatch>,
) -> SyncOutcome {
    let pid_for_task = provider_id.clone();
    let kind_for_task = source_kind.clone();
    let write_res = tokio::task::spawn_blocking(move || match fetch_res {
        Ok(batch) => {
            let res = store.replace_esim_provider_plans(&batch);
            let finished = Utc::now();
            match res {
                Ok(summary) => {
                    let _ = store.record_esim_sync_run(&SyncRunRecord {
                        provider_id: pid_for_task,
                        source_kind: kind_for_task,
                        started_at: started,
                        finished_at: Some(finished),
                        status: "ok".to_string(),
                        plans_upserted: summary.plans_upserted as i64,
                        plans_deactivated: summary.plans_deactivated as i64,
                        error: None,
                    });
                    Ok(summary)
                }
                Err(err) => {
                    let msg = err.to_string();
                    let _ = store.record_esim_sync_run(&SyncRunRecord {
                        provider_id: pid_for_task,
                        source_kind: kind_for_task,
                        started_at: started,
                        finished_at: Some(finished),
                        status: "error".to_string(),
                        plans_upserted: 0,
                        plans_deactivated: 0,
                        error: Some(msg.clone()),
                    });
                    Err(msg)
                }
            }
        }
        Err(err) => {
            let msg = err.to_string();
            let _ = store.record_esim_sync_run(&SyncRunRecord {
                provider_id: pid_for_task,
                source_kind: kind_for_task,
                started_at: started,
                finished_at: Some(Utc::now()),
                status: "error".to_string(),
                plans_upserted: 0,
                plans_deactivated: 0,
                error: Some(msg.clone()),
            });
            Err(msg)
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("sync task panicked: {e}")));

    SyncOutcome {
        provider_id,
        source_kind,
        result: write_res,
    }
}

fn validate_http_url(raw: &str, label: &str) -> Result<()> {
    let parsed = Url::parse(raw.trim()).with_context(|| format!("invalid {label} URL '{raw}'"))?;
    match parsed.scheme() {
        "http" | "https" => Ok(()),
        other => Err(anyhow!("{label} must use http or https, got '{other}'")),
    }
}

fn parse_verified_at(raw: &str) -> Result<DateTime<Utc>> {
    let s = raw.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    if let Ok(date) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        let naive = date
            .and_hms_opt(0, 0, 0)
            .ok_or_else(|| anyhow!("invalid midnight timestamp for '{s}'"))?;
        return Ok(Utc.from_utc_datetime(&naive));
    }
    Err(anyhow!(
        "expected RFC-3339 timestamp or YYYY-MM-DD date, got '{s}'"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::esim::{FxTable, RankSettings};
    use tempfile::TempDir;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn file_adapter_parses_explicit_countries_and_named_regions() {
        let raw = r#"
[[providers]]
id = "saily"
name = "Saily"
homepage = "https://saily.com"

[[plans]]
provider_id = "saily"
external_id = "jp-5g-30d"
name = "Japan 5 GB"
scope = "local"
countries = ["Japan"]
data_gb = 5.0
validity_days = 30
price = 8.99
currency = "USD"
url = "https://saily.com/esim-japan/"
verified_at = "2026-12-19"

[[plans]]
provider_id = "saily"
external_id = "eu-10g-30d"
name = "Europe 10 GB"
scope = "regional"
region = "Europe"
data_mb = 10000
validity_days = 30
price = 19.99
currency = "USD"
url = "https://saily.com/esim-europe/"
verified_at = "2026-12-19T12:00:00Z"
"#;
        let batches = FileAdapter::parse_str(raw).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].plans.len(), 2);
        assert_eq!(batches[0].plans[0].countries, vec!["JP"]);
        assert_eq!(batches[0].plans[0].data_mb, Some(5000));
        assert!(batches[0].plans[1].countries.contains(&"FR".to_string()));
        assert!(batches[0].plans[1].countries.contains(&"DE".to_string()));
    }

    #[test]
    fn file_adapter_rejects_unknown_country() {
        let bad = r#"
[[providers]]
id = "saily"
name = "Saily"
homepage = "https://saily.com"

[[plans]]
provider_id = "saily"
external_id = "bad"
name = "Bad"
scope = "local"
countries = ["Atlantis"]
data_gb = 5.0
validity_days = 30
price = 8.99
currency = "USD"
url = "https://saily.com/bad"
verified_at = "2026-12-19"
"#;
        assert!(FileAdapter::parse_str(bad).is_err());
    }

    #[tokio::test]
    async fn generic_feed_and_airalo_adapters_sync_and_preserve_catalog_on_error() {
        let server = MockServer::start().await;

        // Generic JSON feed mock.
        Mock::given(method("GET"))
            .and(path("/feed.json"))
            .and(header("Authorization", "Bearer secret-feed-key"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "provider": {
                    "id": "nomad",
                    "name": "Nomad",
                    "homepage": "https://www.getnomad.app"
                },
                "plans": [{
                    "external_id": "kr-10g",
                    "name": "Korea 10 GB",
                    "scope": "local",
                    "countries": ["KR"],
                    "data_gb": 10.0,
                    "validity_days": 30,
                    "price": 14.50,
                    "currency": "USD",
                    "url": "https://nomad.example/kr-10g"
                }]
            })))
            .mount(&server)
            .await;

        // Airalo OAuth + 2-page packages mock.
        Mock::given(method("POST"))
            .and(path("/v2/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": { "access_token": "tok-123" }
            })))
            .mount(&server)
            .await;

        let page2_url = format!("{}/v2/packages?limit=100&page=2", server.uri());
        Mock::given(method("GET"))
            .and(path("/v2/packages"))
            .and(query_param("page", "1"))
            .and(header("Authorization", "Bearer tok-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "slug": "japan",
                    "country_code": "JP",
                    "title": "Japan",
                    "operators": [{
                        "title": "Moshi Moshi",
                        "type": "local",
                        "countries": [{ "country_code": "JP" }],
                        "packages": [{
                            "id": "moshi-5gb-30d",
                            "title": "5 GB - 30 Days",
                            "amount": 5000,
                            "is_unlimited": false,
                            "day": 30,
                            "price": 11.50
                        }]
                    }]
                }],
                "links": { "next": page2_url }
            })))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/v2/packages"))
            .and(query_param("page", "2"))
            .and(header("Authorization", "Bearer tok-123"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "data": [{
                    "slug": "discover-plus",
                    "title": "Discover+",
                    "operators": [{
                        "title": "Discover+",
                        "type": "global",
                        "countries": [{ "country_code": "JP" }, { "country_code": "KR" }],
                        "packages": [{
                            "id": "discover-plus-10gb-30d",
                            "title": "10 GB - 30 Days",
                            "amount": 10000,
                            "is_unlimited": false,
                            "day": 30,
                            "price": 39.00,
                            "voice": 100,
                            "text": 50
                        }]
                    }]
                }],
                "links": { "next": null }
            })))
            .mount(&server)
            .await;

        let dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open(dir.path().join("esim.duckdb")).unwrap());
        let client = reqwest::Client::new();

        let cfg = EsimConfig {
            settings: RankSettings::default(),
            sync_interval_hours: 12,
            fx: FxTable::default(),
            sources: vec![
                SourceConfig::JsonFeed {
                    name: "nomad".into(),
                    url: format!("{}/feed.json", server.uri()),
                    bearer_token: Some("secret-feed-key".into()),
                },
                SourceConfig::Airalo {
                    base_url: server.uri(),
                    client_id: Some("cid".into()),
                    client_secret: Some("csec".into()),
                },
            ],
            affiliates: AffiliateDecorator::default(),
        };

        let outcomes = sync_all(&cfg, Arc::clone(&store), &client).await;
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|o| o.result.is_ok()));

        let plans = store
            .esim_plans_for_countries(&["JP".into(), "KR".into()])
            .unwrap();
        assert_eq!(plans.len(), 3);
        let discover = plans
            .iter()
            .find(|p| p.external_id == "discover-plus-10gb-30d")
            .unwrap();
        assert!(discover.has_voice);
        assert_eq!(discover.voice_minutes, Some(100));
        assert!(discover.has_sms);
        assert_eq!(discover.sms_count, Some(50));

        // Simulate a 404/500 failure on json_feed and verify existing Nomad plans survive!
        let fail_cfg = EsimConfig {
            settings: RankSettings::default(),
            sync_interval_hours: 12,
            fx: FxTable::default(),
            sources: vec![SourceConfig::JsonFeed {
                name: "nomad".into(),
                url: format!("{}/broken-endpoint", server.uri()),
                bearer_token: None,
            }],
            affiliates: AffiliateDecorator::default(),
        };
        let fail_outcomes = sync_all(&fail_cfg, Arc::clone(&store), &client).await;
        assert!(fail_outcomes[0].result.is_err());
        let kr_plans = store.esim_plans_for_countries(&["KR".into()]).unwrap();
        assert!(kr_plans.iter().any(|p| p.provider_id == "nomad"));
    }

    #[test]
    fn example_config_and_catalog_files_parse_cleanly() {
        let deploy = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
        let cfg_path = deploy.join("esim.example.toml");
        let cat_path = deploy.join("esim-catalog.example.toml");

        let cfg = EsimConfig::from_file(&cfg_path).unwrap();
        assert!(!cfg.sources.is_empty());

        let batches = FileAdapter::load(&cat_path).unwrap();
        assert!(batches.len() >= 5);
        assert!(batches.iter().map(|b| b.plans.len()).sum::<usize>() >= 14);
    }

    #[tokio::test]
    async fn airalo_xml_adapter_parses_local_unlimited_voice_and_global_plans() {
        let server = MockServer::start().await;
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<rss xmlns:g="http://base.google.com/ns/1.0">
 <channel>
  <item>
   <g:id>23532</g:id>
   <g:title><![CDATA[Unlimited GB Armenia travel eSIM valid for 7 days]]></g:title>
   <g:product_type>esim &gt; europe &amp; cis &gt; armenia &gt; data &gt; unlimited &gt; 7 days</g:product_type>
   <g:price>39.00 USD</g:price>
   <g:availability>in_stock</g:availability>
   <g:custom_label_0>EN</g:custom_label_0>
   <g:custom_label_2>Unlimited GB</g:custom_label_2>
   <g:custom_label_3>7 Days</g:custom_label_3>
   <g:link>https://www.airalo.com/armenia-esim/arpi-telecom-7days-unlimited?currency=USD</g:link>
  </item>
  <item>
   <g:id>21350</g:id>
   <g:title><![CDATA[Global (international) travel eSIM | 10 GB, 100 mins of local calls, 100 SMS valid for 180 days in 168 countries]]></g:title>
   <g:product_type>esim &gt; global &gt; global &gt; data-voice-text &gt; 10 gb &gt; 180 days</g:product_type>
   <g:price>79.00 USD</g:price>
   <g:availability>in_stock</g:availability>
   <g:custom_label_0>EN</g:custom_label_0>
   <g:custom_label_2>10 GB</g:custom_label_2>
   <g:custom_label_3>180 Days</g:custom_label_3>
   <g:link>https://www.airalo.com/global-esim/discover+-in-180days-10gb?currency=USD</g:link>
  </item>
  <item>
   <g:id>99999</g:id>
   <g:title><![CDATA[5 GB Canary Islands travel eSIM valid for 30 days]]></g:title>
   <g:product_type>esim &gt; other &gt; canary islands &gt; data &gt; 5 gb &gt; 30 days</g:product_type>
   <g:price>15.00 USD</g:price>
   <g:availability>in_stock</g:availability>
   <g:custom_label_0>EN</g:custom_label_0>
   <g:custom_label_2>5 GB</g:custom_label_2>
   <g:custom_label_3>30 Days</g:custom_label_3>
   <g:link>https://www.airalo.com/canary-islands-esim/test</g:link>
  </item>
 </channel>
</rss>"#;

        Mock::given(method("GET"))
            .and(path("/products.xml"))
            .respond_with(ResponseTemplate::new(200).set_body_string(xml))
            .mount(&server)
            .await;

        let dir = TempDir::new().unwrap();
        let db = dir.path().join("esim_xml.duckdb");
        let store = Arc::new(Store::open(db.to_str().unwrap()).unwrap());
        let client = reqwest::Client::new();

        let cfg = EsimConfig {
            settings: RankSettings::default(),
            sync_interval_hours: 12,
            fx: FxTable::default(),
            sources: vec![SourceConfig::AiraloXml {
                url: format!("{}/products.xml", server.uri()),
            }],
            affiliates: AffiliateDecorator::default(),
        };

        let outcomes = sync_all(&cfg, Arc::clone(&store), &client).await;
        assert_eq!(outcomes.len(), 1);
        let summary = outcomes[0].result.as_ref().unwrap();
        assert_eq!(summary.plans_upserted, 2); // Canary Islands sub-territory skipped

        let am_plans = store.esim_plans_for_countries(&["AM".into()]).unwrap();
        assert_eq!(am_plans.len(), 2); // local Armenia Unlimited + Global Discover+
        let unlim = am_plans.iter().find(|p| p.external_id == "23532").unwrap();
        assert!(unlim.unlimited);
        assert_eq!(unlim.validity_days, 7);
        assert_eq!(unlim.price, 39.0);
        assert_eq!(unlim.countries, vec!["AM"]);

        let global = am_plans.iter().find(|p| p.external_id == "21350").unwrap();
        assert_eq!(global.scope, PlanScope::Global);
        assert!(global.has_voice);
        assert_eq!(global.voice_minutes, Some(100));
        assert!(global.has_sms);
        assert_eq!(global.sms_count, Some(100));
        assert!(global.has_phone_number);
    }
}
