//! TOML configuration loader for `ESIM_CONFIG` (mirroring `LLM_CONFIG`).
//!
//! Secrets and affiliate partner IDs are referenced via `*_env` fields and
//! resolved through a caller-supplied lookup function so tests never mutate
//! process-wide environment variables.

use super::affiliate::{AffiliateDecorator, AffiliateRule};
use super::{FxTable, RankSettings};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Parsed runtime eSIM configuration.
#[derive(Debug, Clone)]
pub struct EsimConfig {
    pub settings: RankSettings,
    pub sync_interval_hours: u64,
    pub fx: FxTable,
    pub sources: Vec<SourceConfig>,
    pub affiliates: AffiliateDecorator,
}

impl EsimConfig {
    /// Load and validate an `ESIM_CONFIG` file from disk, resolving `*_env`
    /// variables from `std::env::var`.
    pub fn from_file(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading ESIM_CONFIG at {}", path.display()))?;
        let base_dir = path.parent().filter(|p| !p.as_os_str().is_empty());
        Self::from_str_with_env(&text, base_dir, |k| std::env::var(k).ok())
    }

    /// Parse and validate `ESIM_CONFIG` TOML text using a custom env lookup.
    pub fn from_str_with_env(
        text: &str,
        base_dir: Option<&Path>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let raw: RawConfig = toml::from_str(text).context("parsing ESIM_CONFIG TOML")?;
        let get_env = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());

        let default_currency = raw
            .settings
            .default_currency
            .unwrap_or_else(|| "USD".to_string())
            .trim()
            .to_ascii_uppercase();
        if default_currency.len() != 3 || !default_currency.bytes().all(|b| b.is_ascii_alphabetic())
        {
            bail!("settings.default_currency must be a 3-letter ISO-4217 code (got '{default_currency}')");
        }

        let stale_after_days = raw.settings.stale_after_days.unwrap_or(14);
        let sync_interval_hours = raw.settings.sync_interval_hours.unwrap_or(24);
        if sync_interval_hours == 0 {
            bail!("settings.sync_interval_hours must be >= 1");
        }

        let max_bundle_plans = raw.settings.max_bundle_plans.unwrap_or(4);
        if !(1..=6).contains(&max_bundle_plans) {
            bail!("settings.max_bundle_plans must be in 1..=6 (got {max_bundle_plans})");
        }

        let saving_amount = raw.settings.bundle_min_saving_amount.unwrap_or(1.0);
        if !saving_amount.is_finite() || saving_amount < 0.0 {
            bail!("settings.bundle_min_saving_amount must be a finite number >= 0");
        }
        let bundle_min_saving_cents = (saving_amount * 100.0).round() as u64;

        let bundle_min_saving_pct = raw.settings.bundle_min_saving_pct.unwrap_or(5);
        if bundle_min_saving_pct > 100 {
            bail!("settings.bundle_min_saving_pct must be in 0..=100 (got {bundle_min_saving_pct})");
        }

        let settings = RankSettings {
            default_currency,
            stale_after_days,
            max_bundle_plans,
            bundle_min_saving_cents,
            bundle_min_saving_pct,
        };

        // FX table.
        let mut usd_per_unit = BTreeMap::new();
        usd_per_unit.insert("USD".to_string(), 1.0);
        for (code, rate) in raw.fx.rates {
            let upper = code.trim().to_ascii_uppercase();
            if upper.len() != 3 || !upper.bytes().all(|b| b.is_ascii_alphabetic()) {
                bail!("fx currency code '{code}' must be a 3-letter ISO-4217 code");
            }
            if !rate.is_finite() || rate <= 0.0 {
                bail!("fx rate for '{upper}' must be positive and finite (got {rate})");
            }
            usd_per_unit.insert(upper, rate);
        }
        let fx = FxTable {
            as_of: raw.fx.as_of.filter(|s| !s.trim().is_empty()),
            usd_per_unit,
        };

        // Sources.
        let mut sources = Vec::with_capacity(raw.source.len());
        for src in raw.source {
            sources.push(parse_source(src, base_dir, &get_env)?);
        }

        // Affiliate rules.
        let mut rules = BTreeMap::new();
        for (provider_id, raw_aff) in raw.affiliate {
            let id = provider_id.trim().to_ascii_lowercase();
            if id.is_empty() {
                bail!("affiliate provider key must not be empty");
            }
            let rule = parse_affiliate(&id, raw_aff, &get_env)?;
            rules.insert(id, rule);
        }

        Ok(Self {
            settings,
            sync_interval_hours,
            fx,
            sources,
            affiliates: AffiliateDecorator::new(rules),
        })
    }

    /// True if at least one remote (`json_feed` or `airalo`) source is configured.
    pub fn has_remote_sources(&self) -> bool {
        self.sources
            .iter()
            .any(|s| !matches!(s, SourceConfig::File { .. }))
    }
}

/// Configured catalog sync source.
#[derive(Debug, Clone, PartialEq)]
pub enum SourceConfig {
    File {
        path: PathBuf,
    },
    JsonFeed {
        name: String,
        url: String,
        bearer_token: Option<String>,
    },
    Airalo {
        base_url: String,
        client_id: Option<String>,
        client_secret: Option<String>,
    },
    AiraloXml {
        url: String,
    },
    YesimWeb {
        list_url: String,
        site_base_url: String,
        concurrency: usize,
    },
    EsimAdvice {
        provider: String,
        provider_name: Option<String>,
        homepage: String,
        api_base_url: String,
        url_template: String,
    },
    DrimsimWeb {
        rates_url: String,
        site_base_url: String,
        activation_fee_eur: f64,
    },
}

fn parse_source(
    raw: RawSource,
    base_dir: Option<&Path>,
    get_env: &impl Fn(&str) -> Option<String>,
) -> Result<SourceConfig> {
    match raw.kind.trim().to_ascii_lowercase().as_str() {
        "file" => {
            let raw_path = raw
                .path
                .filter(|p| !p.trim().is_empty())
                .context("source kind='file' requires a non-empty `path`")?;
            let p = PathBuf::from(&raw_path);
            let resolved = if p.is_absolute() || p.exists() {
                p
            } else if let Some(dir) = base_dir {
                let candidate = dir.join(&p);
                if candidate.exists() {
                    candidate
                } else {
                    p
                }
            } else {
                p
            };
            Ok(SourceConfig::File { path: resolved })
        }
        "json_feed" => {
            let url = raw
                .url
                .filter(|u| !u.trim().is_empty())
                .context("source kind='json_feed' requires a non-empty `url`")?;
            let parsed = url::Url::parse(&url)
                .with_context(|| format!("invalid json_feed url '{url}'"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                bail!("json_feed url must use http or https (got '{url}')");
            }
            let name = raw
                .name
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| "json_feed".to_string());
            let bearer_token = raw.bearer_token_env.as_deref().and_then(get_env);
            Ok(SourceConfig::JsonFeed {
                name,
                url,
                bearer_token,
            })
        }
        "airalo" => {
            let base_url = raw
                .base_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://partners-api.airalo.com".to_string())
                .trim_end_matches('/')
                .to_string();
            let parsed = url::Url::parse(&base_url)
                .with_context(|| format!("invalid airalo base_url '{base_url}'"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                bail!("airalo base_url must use http or https (got '{base_url}')");
            }
            let client_id = raw.client_id_env.as_deref().and_then(get_env);
            let client_secret = raw.client_secret_env.as_deref().and_then(get_env);
            Ok(SourceConfig::Airalo {
                base_url,
                client_id,
                client_secret,
            })
        }
        "airalo_xml" => {
            let url = raw
                .url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://www.airalo.com/products.xml".to_string());
            let parsed = url::Url::parse(&url)
                .with_context(|| format!("invalid airalo_xml url '{url}'"))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                bail!("airalo_xml url must use http or https (got '{url}')");
            }
            Ok(SourceConfig::AiraloXml { url })
        }
        "yesim_web" => {
            let list_url = raw
                .url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://api2.yesim.app/sale_list?lang=en".to_string());
            let parsed_list = url::Url::parse(&list_url)
                .with_context(|| format!("invalid yesim_web url '{list_url}'"))?;
            if !matches!(parsed_list.scheme(), "http" | "https") {
                bail!("yesim_web url must use http or https (got '{list_url}')");
            }
            let site_base_url = raw
                .base_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://yesim.app".to_string())
                .trim_end_matches('/')
                .to_string();
            let parsed_site = url::Url::parse(&site_base_url)
                .with_context(|| format!("invalid yesim_web base_url '{site_base_url}'"))?;
            if !matches!(parsed_site.scheme(), "http" | "https") {
                bail!("yesim_web base_url must use http or https (got '{site_base_url}')");
            }
            let concurrency = raw.concurrency.unwrap_or(10).clamp(1, 20);
            Ok(SourceConfig::YesimWeb {
                list_url,
                site_base_url,
                concurrency,
            })
        }
        "esimadvice" => {
            let provider = raw
                .provider
                .or(raw.name)
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .context("source kind='esimadvice' requires a non-empty `provider` slug (e.g. 'saily')")?;
            let api_base_url = raw
                .base_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://esimadvice.com".to_string())
                .trim_end_matches('/')
                .to_string();
            let parsed_api = url::Url::parse(&api_base_url)
                .with_context(|| format!("invalid esimadvice base_url '{api_base_url}'"))?;
            if !matches!(parsed_api.scheme(), "http" | "https") {
                bail!("esimadvice base_url must use http or https (got '{api_base_url}')");
            }
            let homepage = raw
                .homepage
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| format!("https://{provider}.com"));
            let parsed_home = url::Url::parse(&homepage)
                .with_context(|| format!("invalid esimadvice homepage '{homepage}'"))?;
            if !matches!(parsed_home.scheme(), "http" | "https") {
                bail!("esimadvice homepage must use http or https (got '{homepage}')");
            }
            let url_template = raw
                .url_template
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| {
                    format!("{}/esim-{{slug}}/", homepage.trim_end_matches('/'))
                });
            Ok(SourceConfig::EsimAdvice {
                provider,
                provider_name: raw.provider_name.filter(|s| !s.trim().is_empty()),
                homepage,
                api_base_url,
                url_template,
            })
        }
        "drimsim_web" => {
            let rates_url = raw
                .url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://drimsim.com/en/rates".to_string());
            let parsed_rates = url::Url::parse(&rates_url)
                .with_context(|| format!("invalid drimsim_web url '{rates_url}'"))?;
            if !matches!(parsed_rates.scheme(), "http" | "https") {
                bail!("drimsim_web url must use http or https (got '{rates_url}')");
            }
            let site_base_url = raw
                .base_url
                .filter(|u| !u.trim().is_empty())
                .unwrap_or_else(|| "https://drimsim.com".to_string())
                .trim_end_matches('/')
                .to_string();
            let parsed_site = url::Url::parse(&site_base_url)
                .with_context(|| format!("invalid drimsim_web base_url '{site_base_url}'"))?;
            if !matches!(parsed_site.scheme(), "http" | "https") {
                bail!("drimsim_web base_url must use http or https (got '{site_base_url}')");
            }
            let activation_fee_eur = raw.activation_fee_eur.unwrap_or(10.0);
            if !activation_fee_eur.is_finite() || activation_fee_eur < 0.0 {
                bail!("drimsim_web activation_fee_eur must be finite and >= 0");
            }
            Ok(SourceConfig::DrimsimWeb {
                rates_url,
                site_base_url,
                activation_fee_eur,
            })
        }
        other => bail!(
            "unknown source kind '{other}'; expected 'file', 'json_feed', 'airalo', 'airalo_xml', 'yesim_web', 'esimadvice', or 'drimsim_web'"
        ),
    }
}

fn parse_affiliate(
    provider_id: &str,
    raw: RawAffiliate,
    get_env: &impl Fn(&str) -> Option<String>,
) -> Result<AffiliateRule> {
    let partner_id = raw.partner_id_env.as_deref().and_then(get_env);
    let partner_id_env = raw.partner_id_env;
    match raw.mode.trim().to_ascii_lowercase().as_str() {
        "none" => Ok(AffiliateRule::None),
        "query" => {
            let params = raw.params.unwrap_or_default();
            if params.is_empty() {
                bail!("affiliate.{provider_id}: mode='query' requires non-empty `params`");
            }
            Ok(AffiliateRule::Query {
                params,
                partner_id,
                partner_id_env,
            })
        }
        "template" => {
            let template = raw
                .template
                .filter(|t| !t.trim().is_empty())
                .with_context(|| {
                    format!("affiliate.{provider_id}: mode='template' requires non-empty `template`")
                })?;
            if !template.contains("{url}") && !template.contains("{encoded_url}") {
                bail!(
                    "affiliate.{provider_id}: template must contain '{{url}}' or '{{encoded_url}}'"
                );
            }
            let probe_url = template
                .replace("{partner_id}", "placeholder")
                .replace("{encoded_url}", "https%3A%2F%2Fexample.com")
                .replace("{url}", "https://example.com");
            let parsed = url::Url::parse(&probe_url).with_context(|| {
                format!("affiliate.{provider_id}: template is not a valid URL ('{template}')")
            })?;
            if !matches!(parsed.scheme(), "http" | "https") {
                bail!("affiliate.{provider_id}: template must use http or https");
            }
            Ok(AffiliateRule::Template {
                template,
                partner_id,
                partner_id_env,
            })
        }
        other => bail!(
            "affiliate.{provider_id}: unknown mode '{other}'; expected 'none', 'query', or 'template'"
        ),
    }
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    #[serde(default)]
    settings: RawSettings,
    #[serde(default)]
    fx: RawFx,
    #[serde(default)]
    source: Vec<RawSource>,
    #[serde(default)]
    affiliate: BTreeMap<String, RawAffiliate>,
}

#[derive(Debug, Default, Deserialize)]
struct RawSettings {
    default_currency: Option<String>,
    stale_after_days: Option<u32>,
    sync_interval_hours: Option<u64>,
    max_bundle_plans: Option<usize>,
    bundle_min_saving_amount: Option<f64>,
    bundle_min_saving_pct: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
struct RawFx {
    as_of: Option<String>,
    #[serde(flatten)]
    rates: BTreeMap<String, f64>,
}

#[derive(Debug, Deserialize)]
struct RawSource {
    kind: String,
    path: Option<String>,
    name: Option<String>,
    url: Option<String>,
    bearer_token_env: Option<String>,
    base_url: Option<String>,
    client_id_env: Option<String>,
    client_secret_env: Option<String>,
    concurrency: Option<usize>,
    provider: Option<String>,
    provider_name: Option<String>,
    homepage: Option<String>,
    url_template: Option<String>,
    activation_fee_eur: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct RawAffiliate {
    mode: String,
    template: Option<String>,
    params: Option<BTreeMap<String, String>>,
    partner_id_env: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_source_kinds_and_affiliate_modes() {
        let toml = r#"
[settings]
default_currency = "eur"
stale_after_days = 10
sync_interval_hours = 12
max_bundle_plans = 3
bundle_min_saving_amount = 1.5
bundle_min_saving_pct = 5

[fx]
as_of = "2026-12-19"
USD = 1.0
EUR = 1.08
GBP = 1.27

[[source]]
kind = "file"
path = "deploy/esim-catalog.example.toml"

[[source]]
kind = "json_feed"
name = "partner_feed"
url = "https://feeds.example.com/esims.json"
bearer_token_env = "FEED_TOKEN"

[[source]]
kind = "airalo"
base_url = "https://partners-api.airalo.com/"
client_id_env = "AIRALO_ID"
client_secret_env = "AIRALO_SECRET"

[[source]]
kind = "airalo_xml"
url = "https://www.airalo.com/products.xml"

[[source]]
kind = "yesim_web"
concurrency = 8

[[source]]
kind = "esimadvice"
provider = "saily"
provider_name = "Saily"
homepage = "https://saily.com"

[[source]]
kind = "drimsim_web"

[affiliate.airalo]
mode = "template"
template = "https://tp.media/r?marker={partner_id}&p=8310&u={encoded_url}"
partner_id_env = "TP_MARKER"

[affiliate.saily]
mode = "query"
params = { aff_id = "{partner_id}", utm_source = "scout" }
partner_id_env = "SAILY_AFF"

[affiliate.nomad]
mode = "none"
"#;

        let cfg = EsimConfig::from_str_with_env(toml, None, |k| match k {
            "FEED_TOKEN" => Some("tok123".into()),
            "AIRALO_ID" => Some("cid".into()),
            "AIRALO_SECRET" => Some("csec".into()),
            "TP_MARKER" => Some("825464".into()),
            "SAILY_AFF" => Some("saily42".into()),
            _ => None,
        })
        .unwrap();

        assert_eq!(cfg.settings.default_currency, "EUR");
        assert_eq!(cfg.settings.stale_after_days, 10);
        assert_eq!(cfg.sync_interval_hours, 12);
        assert_eq!(cfg.settings.max_bundle_plans, 3);
        assert_eq!(cfg.settings.bundle_min_saving_cents, 150);
        assert_eq!(cfg.settings.bundle_min_saving_pct, 5);
        assert_eq!(cfg.fx.as_of.as_deref(), Some("2026-12-19"));
        assert_eq!(cfg.sources.len(), 7);
        assert!(cfg.has_remote_sources());
        assert_eq!(cfg.affiliates.skip_probe_hosts(), vec!["tp.media"]);
    }

    #[test]
    fn rejects_invalid_settings_and_templates() {
        let bad_bundle = "[settings]\nmax_bundle_plans = 0\n";
        assert!(EsimConfig::from_str_with_env(bad_bundle, None, |_| None).is_err());

        let bad_fx = "[fx]\nEUR = -1.0\n";
        assert!(EsimConfig::from_str_with_env(bad_fx, None, |_| None).is_err());

        let bad_feed = "[[source]]\nkind = \"json_feed\"\n";
        assert!(EsimConfig::from_str_with_env(bad_feed, None, |_| None).is_err());

        let bad_tpl = "[affiliate.airalo]\nmode = \"template\"\ntemplate = \"https://tp.media/r\"\n";
        assert!(EsimConfig::from_str_with_env(bad_tpl, None, |_| None).is_err());
    }
}
