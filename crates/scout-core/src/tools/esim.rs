//! `search_esims` tool: queries the local DuckDB eSIM catalog and runs the
//! deterministic Rust ranker / 2D bitmask DP bundle optimizer.

use crate::esim::config::EsimConfig;
use crate::esim::countries::{resolve_countries, resolve_country};
use crate::esim::rank::recommend;
use crate::esim::{EsimQuery, Recommendation};
use crate::store::Store;
use chrono::Utc;
use rig::tool::Tool;
use serde::Deserialize;
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;

#[derive(Debug, Error)]
#[error("{0}")]
pub struct EsimToolError(pub String);

#[derive(Debug, Deserialize)]
pub struct SearchEsimsArgs {
    /// 1 to 10 destination countries (ISO-2 codes like `"JP"` or full English names).
    pub countries: Vec<String>,
    /// Required data allowance in GB (decimal: 1 GB = 1000 MB).
    /// Required unless `prefer_unlimited` is true.
    #[serde(default)]
    pub data_gb: Option<f64>,
    /// Total trip duration in days (1..=365).
    pub days: u32,
    #[serde(default)]
    pub needs_voice: bool,
    #[serde(default)]
    pub needs_sms: bool,
    #[serde(default)]
    pub needs_phone_number: bool,
    #[serde(default)]
    pub prefer_unlimited: bool,
    /// Optional per-country day breakdown (`{"JP": 7, "KR": 7}`).
    #[serde(default)]
    pub country_days: Option<BTreeMap<String, u32>>,
    /// Optional 3-letter ISO-4217 target currency (defaults to configured `default_currency`).
    #[serde(default)]
    pub currency: Option<String>,
}

pub struct SearchEsimsTool {
    pub store: Store,
    pub config: Arc<EsimConfig>,
}

impl Tool for SearchEsimsTool {
    const NAME: &'static str = "search_esims";
    type Error = EsimToolError;
    type Args = SearchEsimsArgs;
    type Output = Recommendation;

    fn description(&self) -> String {
        "Find the cheapest travel eSIM plan or multi-country eSIM bundle from Scout's \
         deterministic provider catalog. Compares single local/regional/global plans \
         against multi-plan bundles for 1-10 destination countries based on trip duration, \
         data allowance (or unlimited), and optional voice/SMS/phone-number requirements."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "countries": {
                    "type": "array",
                    "items": { "type": "string" },
                    "minItems": 1,
                    "maxItems": 10,
                    "description": "Destination countries (ISO-2 codes like 'JP', 'FR' or English names like 'Japan', 'South Korea')."
                },
                "data_gb": {
                    "type": "number",
                    "description": "Total data allowance needed in GB (e.g. 5, 10, 20). Required unless prefer_unlimited is true."
                },
                "days": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 365,
                    "description": "Total trip duration in days."
                },
                "needs_voice": {
                    "type": "boolean",
                    "description": "True if the user needs regular carrier voice calls (not just WhatsApp/VoIP)."
                },
                "needs_sms": {
                    "type": "boolean",
                    "description": "True if the user needs SMS text messaging."
                },
                "needs_phone_number": {
                    "type": "boolean",
                    "description": "True if the user needs an assigned phone number."
                },
                "prefer_unlimited": {
                    "type": "boolean",
                    "description": "True if the user specifically asked for unlimited data."
                },
                "country_days": {
                    "type": "object",
                    "additionalProperties": { "type": "integer", "minimum": 1 },
                    "description": "Optional per-country days for multi-country trips (e.g. {\"JP\": 7, \"KR\": 7}) to unlock cheaper local plans."
                },
                "currency": {
                    "type": "string",
                    "description": "Optional 3-letter ISO-4217 display currency (e.g. 'USD', 'EUR', 'GBP')."
                }
            },
            "required": ["countries", "days"]
        })
    }

    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let countries = resolve_countries(&args.countries)
            .map_err(|e| EsimToolError(e.to_string()))?;

        if args.days == 0 || args.days > 365 {
            return Err(EsimToolError(format!(
                "days must be between 1 and 365 (got {})",
                args.days
            )));
        }

        if let Some(gb) = args.data_gb {
            if !gb.is_finite() || gb <= 0.0 {
                return Err(EsimToolError(format!(
                    "data_gb must be a positive finite number (got {gb})"
                )));
            }
        } else if !args.prefer_unlimited {
            return Err(EsimToolError(
                "specify either data_gb (e.g. 5 or 10) or set prefer_unlimited: true".to_string(),
            ));
        }

        let country_days = match args.country_days {
            Some(raw_map) if !raw_map.is_empty() => {
                let mut resolved = BTreeMap::new();
                for (raw_c, d) in raw_map {
                    if d == 0 {
                        return Err(EsimToolError(format!(
                            "country_days for '{raw_c}' must be >= 1"
                        )));
                    }
                    let code = resolve_country(&raw_c).map_err(|e| EsimToolError(e.to_string()))?;
                    *resolved.entry(code).or_insert(0) += d;
                }
                Some(resolved)
            }
            _ => None,
        };

        let currency = match args.currency {
            Some(c) if !c.trim().is_empty() => {
                let upper = c.trim().to_ascii_uppercase();
                if upper.len() != 3 || !upper.bytes().all(|b| b.is_ascii_alphabetic()) {
                    return Err(EsimToolError(format!(
                        "currency must be a 3-letter ISO-4217 code (got '{c}')"
                    )));
                }
                upper
            }
            _ => self.config.settings.default_currency.clone(),
        };

        let store = self.store.clone();
        let countries_for_db = countries.clone();
        let plans = tokio::task::spawn_blocking(move || {
            store.esim_plans_for_countries(&countries_for_db)
        })
        .await
        .map_err(|e| EsimToolError(format!("catalog query task failed: {e}")))?
        .map_err(|e| EsimToolError(format!("catalog query error: {e}")))?;

        let query = EsimQuery {
            countries,
            data_gb: args.data_gb,
            days: args.days,
            needs_voice: args.needs_voice,
            needs_sms: args.needs_sms,
            needs_phone_number: args.needs_phone_number,
            prefer_unlimited: args.prefer_unlimited,
            country_days,
            currency,
        };

        Ok(recommend(
            &plans,
            &query,
            &self.config.fx,
            &self.config.affiliates,
            &self.config.settings,
            Utc::now(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::esim::sync::sync_file_sources;
    use std::path::Path;
    use tempfile::TempDir;

    fn seeded_tool() -> (SearchEsimsTool, TempDir) {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("esim-tool.duckdb")).unwrap();
        let cfg_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../deploy/esim.example.toml");
        let cfg = Arc::new(EsimConfig::from_file(&cfg_path).unwrap());
        let outcomes = sync_file_sources(&cfg, &store);
        assert!(outcomes.iter().all(|o| o.result.is_ok()));
        (SearchEsimsTool { store, config: cfg }, dir)
    }

    #[tokio::test]
    async fn single_and_multi_country_queries_return_structured_recommendations() {
        let (tool, _dir) = seeded_tool();

        // Single country: Japan 10 GB / 14 days -> Saily $15.99 beats Ubigi $17 / Airalo $18.
        let jp = tool
            .call(SearchEsimsArgs {
                countries: vec!["Japan".into()],
                data_gb: Some(10.0),
                days: 14,
                needs_voice: false,
                needs_sms: false,
                needs_phone_number: false,
                prefer_unlimited: false,
                country_days: None,
                currency: None,
            })
            .await
            .unwrap();
        assert_eq!(jp.query_countries, vec!["JP"]);
        assert_eq!(jp.best_single_plan.as_ref().unwrap().provider, "Saily");
        assert!(!jp.runners_up.is_empty());

        // Multi-country: Japan + South Korea 10 GB / 14 days -> local bundle ($8.99 + $11.00 = $19.99)
        // beats Airalo Asialink ($37.00)!
        let jp_kr = tool
            .call(SearchEsimsArgs {
                countries: vec!["JP".into(), "South Korea".into()],
                data_gb: Some(10.0),
                days: 14,
                needs_voice: false,
                needs_sms: false,
                needs_phone_number: false,
                prefer_unlimited: false,
                country_days: None,
                currency: Some("USD".into()),
            })
            .await
            .unwrap();
        assert_eq!(jp_kr.best_single_plan.as_ref().unwrap().provider, "Airalo");
        let bundle = jp_kr.best_bundle.as_ref().unwrap();
        assert_eq!(bundle.total_price, 19.99);
        assert!(bundle.saving_amount.unwrap() > 15.0);

        // Voice + SMS in Europe: Orange Holiday Europe (EUR -> USD) wins over Airalo Discover+ Global.
        let eu_voice = tool
            .call(SearchEsimsArgs {
                countries: vec!["France".into(), "Italy".into()],
                data_gb: Some(10.0),
                days: 10,
                needs_voice: true,
                needs_sms: true,
                needs_phone_number: true,
                prefer_unlimited: false,
                country_days: None,
                currency: Some("USD".into()),
            })
            .await
            .unwrap();
        assert_eq!(
            eu_voice.best_single_plan.as_ref().unwrap().provider,
            "Orange Travel"
        );
    }

    #[tokio::test]
    async fn invalid_arguments_return_self_correcting_errors() {
        let (tool, _dir) = seeded_tool();

        // Unknown country
        let err = tool
            .call(SearchEsimsArgs {
                countries: vec!["Narnia".into()],
                data_gb: Some(5.0),
                days: 7,
                needs_voice: false,
                needs_sms: false,
                needs_phone_number: false,
                prefer_unlimited: false,
                country_days: None,
                currency: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("Narnia"));

        // Missing data_gb and !prefer_unlimited
        let err = tool
            .call(SearchEsimsArgs {
                countries: vec!["JP".into()],
                data_gb: None,
                days: 7,
                needs_voice: false,
                needs_sms: false,
                needs_phone_number: false,
                prefer_unlimited: false,
                country_days: None,
                currency: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("data_gb"));

        // Zero days
        let err = tool
            .call(SearchEsimsArgs {
                countries: vec!["JP".into()],
                data_gb: Some(5.0),
                days: 0,
                needs_voice: false,
                needs_sms: false,
                needs_phone_number: false,
                prefer_unlimited: false,
                country_days: None,
                currency: None,
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("days"));
    }
}
