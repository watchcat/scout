//! Deterministic affiliate / referral URL decoration.
//!
//! Partner IDs are loaded from environment variables at config time. If a
//! configured `*_env` secret is unset, decoration degrades cleanly to the
//! canonical provider URL (`affiliate = false`) without ever emitting raw
//! `{partner_id}` placeholders.

use std::collections::{BTreeMap, BTreeSet};
use url::{form_urlencoded, Url};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AffiliateRule {
    None,
    Query {
        params: BTreeMap<String, String>,
        partner_id: Option<String>,
        partner_id_env: Option<String>,
    },
    Template {
        template: String,
        partner_id: Option<String>,
        partner_id_env: Option<String>,
    },
}

/// Applies per-provider affiliate decoration rules to canonical plan URLs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AffiliateDecorator {
    rules: BTreeMap<String, AffiliateRule>,
}

impl AffiliateDecorator {
    pub fn new(rules: BTreeMap<String, AffiliateRule>) -> Self {
        Self { rules }
    }

    /// Decorate `canonical_url` for `provider_id`.
    /// Returns `(final_url, is_affiliate)`.
    pub fn decorate(&self, provider_id: &str, canonical_url: &str) -> (String, bool) {
        let key = provider_id.trim().to_ascii_lowercase();
        let Some(rule) = self.rules.get(&key) else {
            return (canonical_url.to_string(), false);
        };

        match rule {
            AffiliateRule::None => (canonical_url.to_string(), false),
            AffiliateRule::Query {
                params,
                partner_id,
                partner_id_env,
            } => {
                let needs_partner = params.values().any(|v| v.contains("{partner_id}"));
                if needs_partner && partner_id.is_none() {
                    tracing::warn!(
                        provider = %key,
                        env_var = partner_id_env.as_deref().unwrap_or("<unset>"),
                        "affiliate partner_id env var not set; falling back to canonical URL"
                    );
                    return (canonical_url.to_string(), false);
                }

                let Ok(mut parsed) = Url::parse(canonical_url) else {
                    return (canonical_url.to_string(), false);
                };

                {
                    let mut pairs = parsed.query_pairs_mut();
                    for (k, raw_v) in params {
                        let v = match partner_id {
                            Some(pid) => raw_v.replace("{partner_id}", pid),
                            None => raw_v.clone(),
                        };
                        pairs.append_pair(k, &v);
                    }
                }
                (parsed.to_string(), true)
            }
            AffiliateRule::Template {
                template,
                partner_id,
                partner_id_env,
            } => {
                let needs_partner = template.contains("{partner_id}");
                if needs_partner && partner_id.is_none() {
                    tracing::warn!(
                        provider = %key,
                        env_var = partner_id_env.as_deref().unwrap_or("<unset>"),
                        "affiliate partner_id env var not set; falling back to canonical URL"
                    );
                    return (canonical_url.to_string(), false);
                }

                let encoded: String = form_urlencoded::byte_serialize(canonical_url.as_bytes()).collect();
                let mut out = template
                    .replace("{encoded_url}", &encoded)
                    .replace("{url}", canonical_url);
                if let Some(pid) = partner_id {
                    let encoded_pid: String = form_urlencoded::byte_serialize(pid.as_bytes()).collect();
                    out = out.replace("{partner_id}", &encoded_pid);
                }
                (out, true)
            }
        }
    }

    /// Hostnames of configured `template` affiliate redirect endpoints so
    /// outgoing dead-link verification skips probing them.
    pub fn skip_probe_hosts(&self) -> Vec<String> {
        let mut hosts = BTreeSet::new();
        for rule in self.rules.values() {
            if let AffiliateRule::Template { template, .. } = rule {
                let probe = template
                    .replace("{partner_id}", "placeholder")
                    .replace("{encoded_url}", "https%3A%2F%2Fexample.com")
                    .replace("{url}", "https://example.com");
                if let Ok(parsed) = Url::parse(&probe) {
                    if let Some(host) = parsed.host_str() {
                        hosts.insert(host.to_ascii_lowercase());
                    }
                }
            }
        }
        hosts.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_mode_preserves_existing_query_and_fragment() {
        let mut params = BTreeMap::new();
        params.insert("aff_id".into(), "{partner_id}".into());
        params.insert("utm_source".into(), "scout".into());

        let mut rules = BTreeMap::new();
        rules.insert(
            "saily".into(),
            AffiliateRule::Query {
                params,
                partner_id: Some("saily42".into()),
                partner_id_env: Some("SAILY_AFF".into()),
            },
        );
        let dec = AffiliateDecorator::new(rules);

        let (url, is_aff) = dec.decorate("saily", "https://saily.com/esim-japan/?plan=10gb#pricing");
        assert!(is_aff);
        assert_eq!(
            url,
            "https://saily.com/esim-japan/?plan=10gb&aff_id=saily42&utm_source=scout#pricing"
        );
    }

    #[test]
    fn template_mode_percent_encodes_canonical_url_and_reports_skip_host() {
        let mut rules = BTreeMap::new();
        rules.insert(
            "airalo".into(),
            AffiliateRule::Template {
                template: "https://tp.media/r?marker={partner_id}&p=8310&u={encoded_url}".into(),
                partner_id: Some("825464".into()),
                partner_id_env: Some("TRAVELPAYOUTS_MARKER".into()),
            },
        );
        let dec = AffiliateDecorator::new(rules);

        let (url, is_aff) = dec.decorate("airalo", "https://www.airalo.com/japan-esim?currency=USD");
        assert!(is_aff);
        assert_eq!(
            url,
            "https://tp.media/r?marker=825464&p=8310&u=https%3A%2F%2Fwww.airalo.com%2Fjapan-esim%3Fcurrency%3DUSD"
        );
        assert_eq!(dec.skip_probe_hosts(), vec!["tp.media"]);
    }

    #[test]
    fn missing_partner_id_env_degrades_gracefully_to_canonical_url() {
        let mut rules = BTreeMap::new();
        rules.insert(
            "airalo".into(),
            AffiliateRule::Template {
                template: "https://tp.media/r?marker={partner_id}&u={encoded_url}".into(),
                partner_id: None,
                partner_id_env: Some("TRAVELPAYOUTS_MARKER".into()),
            },
        );
        let dec = AffiliateDecorator::new(rules);

        let canonical = "https://www.airalo.com/japan-esim";
        let (url, is_aff) = dec.decorate("airalo", canonical);
        assert!(!is_aff);
        assert_eq!(url, canonical);
        assert!(!url.contains("{partner_id}"));
    }

    #[test]
    fn none_and_unconfigured_providers_return_canonical() {
        let mut rules = BTreeMap::new();
        rules.insert("nomad".into(), AffiliateRule::None);
        let dec = AffiliateDecorator::new(rules);

        assert_eq!(
            dec.decorate("nomad", "https://www.getnomad.app/japan-esim"),
            ("https://www.getnomad.app/japan-esim".into(), false)
        );
        assert_eq!(
            dec.decorate("unknown", "https://example.com/plan"),
            ("https://example.com/plan".into(), false)
        );
    }
}
