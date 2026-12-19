//! Deterministic eSIM catalog, configuration, affiliate URL decoration,
//! hybrid sync adapters, and multi-country bitmask bundle optimizer.

pub mod affiliate;
pub mod config;
pub mod countries;
pub mod rank;
pub mod sync;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// RFC-3339 serde helpers for `chrono::DateTime<Utc>` (scout-core uses `chrono`
/// without the optional `serde` feature).
pub(crate) mod rfc3339 {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(dt: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&dt.to_rfc3339())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        let raw = String::deserialize(d)?;
        DateTime::parse_from_rfc3339(&raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(serde::de::Error::custom)
    }
}

pub(crate) mod rfc3339_opt {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(dt: &Option<DateTime<Utc>>, s: S) -> Result<S::Ok, S::Error> {
        match dt {
            Some(v) => s.serialize_str(&v.to_rfc3339()),
            None => s.serialize_none(),
        }
    }

    #[allow(dead_code)]
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<DateTime<Utc>>, D::Error> {
        let raw = Option::<String>::deserialize(d)?;
        raw.map(|s| {
            DateTime::parse_from_rfc3339(&s)
                .map(|dt| dt.with_timezone(&Utc))
                .map_err(serde::de::Error::custom)
        })
        .transpose()
    }
}

/// Geographic scope of an eSIM plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanScope {
    Local,
    Regional,
    Global,
}

impl PlanScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Regional => "regional",
            Self::Global => "global",
        }
    }

    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "regional" => Some(Self::Regional),
            "global" => Some(Self::Global),
            _ => None,
        }
    }
}

/// An eSIM provider stored in `esim_providers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub homepage: String,
    pub source_kind: String,
    pub enabled: bool,
}

/// A normalized eSIM plan stored in `esim_plans` + `esim_plan_countries`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub external_id: String,
    pub name: String,
    pub scope: PlanScope,
    pub region_name: Option<String>,
    /// Uppercase ISO 3166-1 alpha-2 country codes covered by this plan.
    pub countries: Vec<String>,
    /// Decimal megabytes (`1 GB = 1000 MB`). `None` when `unlimited == true`.
    pub data_mb: Option<i64>,
    pub unlimited: bool,
    pub throttle_note: Option<String>,
    pub validity_days: u32,
    pub has_voice: bool,
    pub voice_minutes: Option<u32>,
    pub voice_note: Option<String>,
    pub has_sms: bool,
    pub sms_count: Option<u32>,
    pub has_phone_number: bool,
    pub hotspot_allowed: Option<bool>,
    pub network_tech: Option<String>,
    pub price: f64,
    /// ISO 4217 uppercase currency code (e.g. `"USD"`, `"EUR"`).
    pub currency: String,
    /// Canonical provider plan/country page URL (before affiliate decoration).
    pub url: String,
    #[serde(with = "rfc3339")]
    pub verified_at: DateTime<Utc>,
}

/// A complete atomic snapshot for one provider produced by a sync adapter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderBatch {
    pub provider: Provider,
    pub plans: Vec<Plan>,
}

/// Explicit FX conversion table (1 unit of each currency expressed in USD).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FxTable {
    pub as_of: Option<String>,
    /// Map of uppercase ISO-4217 currency code -> USD per 1 unit of that currency.
    pub usd_per_unit: BTreeMap<String, f64>,
}

impl Default for FxTable {
    fn default() -> Self {
        let mut usd_per_unit = BTreeMap::new();
        usd_per_unit.insert("USD".to_string(), 1.0);
        Self {
            as_of: None,
            usd_per_unit,
        }
    }
}

impl FxTable {
    /// Conversion multiplier `1 from = rate * to`, or `None` if unconfigured.
    pub fn rate(&self, from: &str, to: &str) -> Option<f64> {
        let f = from.trim().to_ascii_uppercase();
        let t = to.trim().to_ascii_uppercase();
        if f == t {
            return Some(1.0);
        }
        let from_usd = *self.usd_per_unit.get(&f)?;
        let to_usd = *self.usd_per_unit.get(&t)?;
        if from_usd <= 0.0 || to_usd <= 0.0 || !from_usd.is_finite() || !to_usd.is_finite() {
            return None;
        }
        Some(from_usd / to_usd)
    }

    /// Convert `amount` in `from` currency into integer cents of `to` currency.
    /// Returns `None` if either currency is unconfigured or `amount` is invalid.
    pub fn convert_to_cents(&self, amount: f64, from: &str, to: &str) -> Option<u64> {
        if !amount.is_finite() || amount < 0.0 {
            return None;
        }
        let r = self.rate(from, to)?;
        let cents = (amount * r * 100.0).round();
        if !cents.is_finite() || cents < 0.0 || cents > (u64::MAX as f64) {
            return None;
        }
        Some(cents as u64)
    }
}

/// Ranking & bundle-threshold knobs derived from `ESIM_CONFIG [settings]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RankSettings {
    pub default_currency: String,
    pub stale_after_days: u32,
    pub max_bundle_plans: usize,
    pub bundle_min_saving_cents: u64,
    pub bundle_min_saving_pct: u32,
}

impl Default for RankSettings {
    fn default() -> Self {
        Self {
            default_currency: "USD".to_string(),
            stale_after_days: 14,
            max_bundle_plans: 4,
            bundle_min_saving_cents: 100, // $1.00
            bundle_min_saving_pct: 5,     // 5%
        }
    }
}

/// Resolved query handed to `esim::rank::recommend`.
#[derive(Debug, Clone, PartialEq)]
pub struct EsimQuery {
    /// Resolved, deduplicated uppercase ISO-2 codes (`1..=10`).
    pub countries: Vec<String>,
    /// Required data allowance in GB (decimal: `1 GB = 1000 MB`).
    /// `None` only when `prefer_unlimited == true`.
    pub data_gb: Option<f64>,
    /// Total trip duration in days (`>= 1`).
    pub days: u32,
    pub needs_voice: bool,
    pub needs_sms: bool,
    pub needs_phone_number: bool,
    pub prefer_unlimited: bool,
    /// Optional per-country day breakdown keyed by resolved ISO-2 code.
    pub country_days: Option<BTreeMap<String, u32>>,
    /// Uppercase target ISO-4217 currency code.
    pub currency: String,
}

/// A single evaluated plan ready to return to the model and user.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RankedPlan {
    pub plan_id: String,
    pub provider: String,
    pub name: String,
    pub scope: PlanScope,
    pub covers: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_gb: Option<f64>,
    pub unlimited: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throttle_note: Option<String>,
    pub validity_days: u32,
    pub quantity: u32,
    pub renewal_required: bool,
    pub has_voice: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_note: Option<String>,
    pub has_sms: bool,
    pub has_phone_number: bool,
    pub price: f64,
    pub currency: String,
    pub original_price: f64,
    pub original_currency: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_per_gb: Option<f64>,
    pub url: String,
    pub affiliate: bool,
    /// UTC date string (`YYYY-MM-DD`).
    pub verified_at: String,
}

/// A multi-plan bundle covering disjoint subsets of the itinerary.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct BundlePick {
    pub plans: Vec<RankedPlan>,
    pub total_price: f64,
    pub currency: String,
    pub plan_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saving_amount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saving_pct: Option<f64>,
    pub renewal_required: bool,
}

/// Fallback data-only picks when voice/SMS/phone-number was requested but no
/// matching plans exist in the catalog.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FallbackRecommendation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_single_plan: Option<RankedPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_bundle: Option<BundlePick>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_unlimited: Option<RankedPlan>,
}

/// Complete JSON output returned by `search_esims`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recommendation {
    pub query_countries: Vec<String>,
    pub covered_countries: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub uncovered_countries: Vec<String>,
    pub covers_all_requested: bool,
    pub days: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_gb: Option<f64>,
    pub currency: String,
    pub needs_voice: bool,
    pub needs_sms: bool,
    pub needs_phone_number: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_single_plan: Option<RankedPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_bundle: Option<BundlePick>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub best_unlimited: Option<RankedPlan>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub runners_up: Vec<RankedPlan>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_only_fallback: Option<FallbackRecommendation>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub other_currency_notes: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    pub guidance: String,
}

/// Summary returned after atomically syncing one provider batch into DuckDB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncSummary {
    pub provider_id: String,
    pub source_kind: String,
    pub plans_upserted: usize,
    pub plans_deactivated: usize,
}

/// One historical sync execution from `esim_sync_runs`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncRunRecord {
    pub provider_id: String,
    pub source_kind: String,
    #[serde(with = "rfc3339")]
    pub started_at: DateTime<Utc>,
    #[serde(with = "rfc3339_opt")]
    pub finished_at: Option<DateTime<Utc>>,
    pub status: String,
    pub plans_upserted: i64,
    pub plans_deactivated: i64,
    pub error: Option<String>,
}

/// High-level catalog health and freshness metrics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CatalogStats {
    pub provider_count: i64,
    pub active_plan_count: i64,
    #[serde(with = "rfc3339_opt")]
    pub oldest_verified_at: Option<DateTime<Utc>>,
    #[serde(with = "rfc3339_opt")]
    pub newest_verified_at: Option<DateTime<Utc>>,
    pub recent_syncs: Vec<SyncRunRecord>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fx_table_converts_to_integer_cents_and_rejects_unknown_currencies() {
        let mut usd = BTreeMap::new();
        usd.insert("USD".into(), 1.0);
        usd.insert("EUR".into(), 1.08);
        usd.insert("GBP".into(), 1.27);
        let fx = FxTable {
            as_of: Some("2026-12-19".into()),
            usd_per_unit: usd,
        };

        assert_eq!(fx.convert_to_cents(10.0, "EUR", "USD"), Some(1080));
        assert_eq!(fx.convert_to_cents(9.99, "USD", "USD"), Some(999));
        // Identity conversion works even for an unlisted currency.
        assert_eq!(fx.convert_to_cents(1500.0, "JPY", "JPY"), Some(150_000));
        // Unknown cross-currency returns None instead of silently mixing.
        assert_eq!(fx.convert_to_cents(1500.0, "JPY", "USD"), None);
        assert_eq!(fx.convert_to_cents(-1.0, "USD", "USD"), None);
        assert_eq!(fx.convert_to_cents(f64::NAN, "USD", "USD"), None);
    }

    #[test]
    fn plan_scope_round_trips() {
        for s in [PlanScope::Local, PlanScope::Regional, PlanScope::Global] {
            assert_eq!(PlanScope::parse_str(s.as_str()), Some(s));
        }
        assert_eq!(PlanScope::parse_str("invalid"), None);
    }
}
