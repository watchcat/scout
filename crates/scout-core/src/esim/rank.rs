//! Pure Rust eSIM filtering, FX normalization into integer cents, per-mask
//! Pareto pruning, downward-closed submask projection, and exact 2D bitmask DP
//! (`dp[count][mask]`) comparing single regional/global eSIMs against
//! multi-plan bundles.

use super::affiliate::AffiliateDecorator;
use super::{
    BundlePick, EsimQuery, FallbackRecommendation, FxTable, Plan, RankSettings, RankedPlan,
    Recommendation,
};
use chrono::{DateTime, Utc};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Upper bound on sequential copies in Pass-2 renewal fallback.
const MAX_RENEWAL_COPIES: u32 = 4;
/// Maximum number of distinct-provider runner-up single plans to include.
const MAX_RUNNERS_UP: usize = 5;

#[derive(Clone)]
struct Candidate<'a> {
    plan: &'a Plan,
    mask: usize,
    cost_cents: u64,
    effective_data_mb: i64,
}

#[derive(Clone)]
struct LegPick<'a> {
    plan: &'a Plan,
    assigned_mask: usize,
    quantity: u32,
    renewal_required: bool,
    total_cost_cents: u64,
    effective_data_mb: i128,
    effective_validity_days: u32,
}

#[derive(Clone)]
struct DpEntry<'a> {
    legs: Vec<LegPick<'a>>,
    total_cost_cents: u64,
    effective_data_mb: i128,
    min_validity_days: u32,
    sorted_plan_ids: Vec<&'a str>,
}

/// Rank plans and compute optimal single-plan vs multi-plan bundle recommendations.
pub fn recommend(
    plans: &[Plan],
    query: &EsimQuery,
    fx: &FxTable,
    affiliates: &AffiliateDecorator,
    settings: &RankSettings,
    now_utc: DateTime<Utc>,
) -> Recommendation {
    let needs_telecom = query.needs_voice || query.needs_sms || query.needs_phone_number;

    let feature_filtered: Vec<&Plan> = plans
        .iter()
        .filter(|p| {
            (!query.needs_voice || p.has_voice)
                && (!query.needs_sms || p.has_sms)
                && (!query.needs_phone_number || p.has_phone_number)
        })
        .collect();

    let mut primary = solve_pool(&feature_filtered, query, fx, affiliates, settings, now_utc);

    let mut data_only_fallback = None;
    if needs_telecom
        && primary.best_single_plan.is_none()
        && primary.best_bundle.is_none()
    {
        let all_refs: Vec<&Plan> = plans.iter().collect();
        let fb = solve_pool(&all_refs, query, fx, affiliates, settings, now_utc);
        if fb.best_single_plan.is_some()
            || fb.best_bundle.is_some()
            || fb.best_unlimited.is_some()
        {
            // Merge any staleness / FX notes from the fallback plans too.
            for note in fb.notes {
                if !primary.notes.contains(&note) {
                    primary.notes.push(note);
                }
            }
            for note in fb.other_currency_notes {
                if !primary.other_currency_notes.contains(&note) {
                    primary.other_currency_notes.push(note);
                }
            }
            primary.any_affiliate |= fb.any_affiliate;
            primary.notes.insert(
                0,
                "No plans in the catalog matched the requested voice/SMS/phone-number requirements for this route. Data-only alternatives are listed separately in data_only_fallback (works with WhatsApp/VoIP calls, not regular carrier voice/SMS)."
                    .to_string(),
            );
            data_only_fallback = Some(FallbackRecommendation {
                best_single_plan: fb.best_single_plan,
                best_bundle: fb.best_bundle,
                best_unlimited: fb.best_unlimited,
            });
        } else {
            primary.notes.insert(
                0,
                "No plans in the catalog matched the requested voice/SMS/phone-number requirements or data-only fallback for this route."
                    .to_string(),
            );
        }
    }

    let guidance = build_guidance(primary.any_affiliate, data_only_fallback.is_some());

    Recommendation {
        query_countries: query.countries.clone(),
        covered_countries: primary.covered_countries,
        uncovered_countries: primary.uncovered_countries,
        covers_all_requested: primary.covers_all_requested,
        days: query.days,
        data_gb: query.data_gb,
        currency: query.currency.clone(),
        needs_voice: query.needs_voice,
        needs_sms: query.needs_sms,
        needs_phone_number: query.needs_phone_number,
        best_single_plan: primary.best_single_plan,
        best_bundle: primary.best_bundle,
        best_unlimited: primary.best_unlimited,
        runners_up: primary.runners_up,
        data_only_fallback,
        other_currency_notes: primary.other_currency_notes,
        notes: primary.notes,
        guidance,
    }
}

struct PoolResult {
    covered_countries: Vec<String>,
    uncovered_countries: Vec<String>,
    covers_all_requested: bool,
    best_single_plan: Option<RankedPlan>,
    best_bundle: Option<BundlePick>,
    best_unlimited: Option<RankedPlan>,
    runners_up: Vec<RankedPlan>,
    other_currency_notes: Vec<String>,
    notes: Vec<String>,
    any_affiliate: bool,
}

fn solve_pool(
    pool: &[&Plan],
    query: &EsimQuery,
    fx: &FxTable,
    affiliates: &AffiliateDecorator,
    settings: &RankSettings,
    now_utc: DateTime<Utc>,
) -> PoolResult {
    let k = query.countries.len();
    if k == 0 {
        return PoolResult {
            covered_countries: vec![],
            uncovered_countries: vec![],
            covers_all_requested: false,
            best_single_plan: None,
            best_bundle: None,
            best_unlimited: None,
            runners_up: vec![],
            other_currency_notes: vec![],
            notes: vec![],
            any_affiliate: false,
        };
    }

    let full_mask: usize = (1usize << k) - 1;
    let country_bit: BTreeMap<&str, usize> = query
        .countries
        .iter()
        .enumerate()
        .map(|(i, code)| (code.as_str(), 1usize << i))
        .collect();

    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    let mut other_currency_notes: Vec<String> = Vec::new();
    let mut covered_mask: usize = 0;

    for &plan in pool {
        let mut mask = 0usize;
        for c in &plan.countries {
            if let Some(&bit) = country_bit.get(c.as_str()) {
                mask |= bit;
            }
        }
        if mask == 0 {
            continue;
        }
        match fx.convert_to_cents(plan.price, &plan.currency, &query.currency) {
            Some(cost_cents) => {
                covered_mask |= mask;
                let effective_data_mb = if plan.unlimited {
                    i64::MAX
                } else {
                    plan.data_mb.unwrap_or(0)
                };
                candidates.push(Candidate {
                    plan,
                    mask,
                    cost_cents,
                    effective_data_mb,
                });
            }
            None => {
                let note = format!(
                    "{} '{}' ({:.2} {}) excluded from {} ranking: no FX rate configured for {} -> {}",
                    plan.provider_name,
                    plan.name,
                    plan.price,
                    plan.currency,
                    query.currency,
                    plan.currency,
                    query.currency
                );
                if !other_currency_notes.contains(&note) && other_currency_notes.len() < 10 {
                    other_currency_notes.push(note);
                }
            }
        }
    }

    let mut covered_countries = Vec::new();
    let mut uncovered_countries = Vec::new();
    for (i, code) in query.countries.iter().enumerate() {
        if (covered_mask & (1usize << i)) != 0 {
            covered_countries.push(code.clone());
        } else {
            uncovered_countries.push(code.clone());
        }
    }
    let covers_all_requested = covered_mask == full_mask;

    if covered_mask == 0 {
        return PoolResult {
            covered_countries,
            uncovered_countries,
            covers_all_requested,
            best_single_plan: None,
            best_bundle: None,
            best_unlimited: None,
            runners_up: vec![],
            other_currency_notes,
            notes: vec![],
            any_affiliate: false,
        };
    }

    let total_data_mb: Option<i64> = query.data_gb.map(|gb| (gb * 1000.0).ceil() as i64);

    // Check whether country_days covers every country in covered_mask with > 0 days.
    let has_full_country_days = query.country_days.as_ref().is_some_and(|cd| {
        (0..k)
            .filter(|&i| (covered_mask & (1usize << i)) != 0)
            .all(|i| cd.get(&query.countries[i]).copied().unwrap_or(0) > 0)
    });
    let total_country_days: u64 = if has_full_country_days {
        let cd = query.country_days.as_ref().expect("checked above");
        (0..k)
            .filter(|&i| (covered_mask & (1usize << i)) != 0)
            .map(|i| cd[&query.countries[i]] as u64)
            .sum()
    } else {
        0
    };

    let k_covered = covered_mask.count_ones() as u64;
    let unlimited_only = query.prefer_unlimited && total_data_mb.is_none();

    let req_for_submask = |sub: usize| -> (u32, Option<i64>) {
        if sub == covered_mask {
            return (query.days, total_data_mb);
        }
        if has_full_country_days {
            let cd = query.country_days.as_ref().expect("checked above");
            let days_s: u64 = (0..k)
                .filter(|&i| (sub & (1usize << i)) != 0)
                .map(|i| cd[&query.countries[i]] as u64)
                .sum();
            let req_mb = total_data_mb.map(|g| ceil_div_i64(g * (days_s as i64), total_country_days as i64));
            (days_s as u32, req_mb)
        } else {
            let count_s = sub.count_ones() as i64;
            let req_mb = total_data_mb.map(|g| ceil_div_i64(g * count_s, k_covered as i64));
            (query.days, req_mb)
        }
    };

    // Group candidates by intersection mask and Pareto-prune for the DP.
    let mut by_mask: BTreeMap<usize, Vec<&Candidate<'_>>> = BTreeMap::new();
    for c in &candidates {
        by_mask.entry(c.mask).or_default().push(c);
    }

    let pareto_by_mask: Vec<(usize, Vec<&Candidate<'_>>)> = by_mask
        .iter()
        .map(|(&mask, list)| (mask, pareto_prune(list)))
        .collect();

    // Downward-closed submask projection: best_for_submask[S] for every non-empty S ⊆ covered_mask.
    let table_len = 1usize << k;
    let mut best_for_submask: Vec<Option<LegPick<'_>>> = vec![None; table_len];

    let mut sub = covered_mask;
    while sub > 0 {
        let (req_days, req_mb) = req_for_submask(sub);
        let mut best_pass1: Option<LegPick<'_>> = None;

        for (mask, frontier) in &pareto_by_mask {
            if (mask & sub) != sub {
                continue;
            }
            for cand in frontier {
                if let Some(leg) = eval_pass1(cand, sub, req_days, req_mb, unlimited_only) {
                    if best_pass1
                        .as_ref()
                        .is_none_or(|cur| cmp_leg(&leg, cur) == Ordering::Less)
                    {
                        best_pass1 = Some(leg);
                    }
                }
            }
        }

        if let Some(leg) = best_pass1 {
            best_for_submask[sub] = Some(leg);
        } else {
            // Pass 2 renewal fallback (only when Pass 1 has no match for submask S).
            let mut best_pass2: Option<LegPick<'_>> = None;
            for (mask, frontier) in &pareto_by_mask {
                if (mask & sub) != sub {
                    continue;
                }
                for cand in frontier {
                    if let Some(leg) = eval_pass2(cand, sub, req_days, req_mb, unlimited_only) {
                        if best_pass2
                            .as_ref()
                            .is_none_or(|cur| cmp_leg(&leg, cur) == Ordering::Less)
                        {
                            best_pass2 = Some(leg);
                        }
                    }
                }
            }
            best_for_submask[sub] = best_pass2;
        }

        sub = (sub - 1) & covered_mask;
    }

    // Exact 2D bitmask DP: dp[c][mask] for c = 1..=b_max.
    let b_max = settings
        .max_bundle_plans
        .min(covered_mask.count_ones() as usize)
        .max(1);
    let mut dp: Vec<Vec<Option<DpEntry<'_>>>> = vec![vec![None; table_len]; b_max + 1];

    // Base case c = 1.
    let mut s = covered_mask;
    while s > 0 {
        if let Some(leg) = &best_for_submask[s] {
            dp[1][s] = Some(DpEntry {
                total_cost_cents: leg.total_cost_cents,
                effective_data_mb: leg.effective_data_mb,
                min_validity_days: leg.effective_validity_days,
                sorted_plan_ids: vec![leg.plan.id.as_str()],
                legs: vec![leg.clone()],
            });
        }
        s = (s - 1) & covered_mask;
    }

    // Transitions c = 2..=b_max with lowest-set-bit canonicalization.
    for c in 2..=b_max {
        let mut mask = covered_mask;
        while mask > 0 {
            if (mask.count_ones() as usize) >= c {
                let lsb = mask & mask.wrapping_neg();
                let rem = mask ^ lsb;
                let mut best: Option<DpEntry<'_>> = None;

                let mut other = rem;
                loop {
                    if other != rem {
                        let leg_mask = other | lsb;
                        let rest = mask ^ leg_mask;
                        if (rest.count_ones() as usize) >= (c - 1) {
                            if let (Some(leg), Some(prev)) =
                                (&best_for_submask[leg_mask], &dp[c - 1][rest])
                            {
                                let combined = combine_dp(leg, prev);
                                if best
                                    .as_ref()
                                    .is_none_or(|cur| cmp_dp(&combined, cur) == Ordering::Less)
                                {
                                    best = Some(combined);
                                }
                            }
                        }
                    }
                    if other == 0 {
                        break;
                    }
                    other = (other - 1) & rem;
                }
                dp[c][mask] = best;
            }
            mask = (mask - 1) & covered_mask;
        }
    }

    let best_single_dp = dp[1][covered_mask].as_ref();
    let best_bundle_dp = (2..=b_max)
        .filter_map(|c| dp[c][covered_mask].as_ref())
        .min_by(|a, b| cmp_dp(a, b));

    let best_single_plan = best_single_dp.map(|entry| {
        to_ranked_plan(&entry.legs[0], &query.countries, &query.currency, affiliates)
    });

    // Apply convenience threshold ($1.00 / 5% by default) when a single plan exists.
    let best_bundle = best_bundle_dp.and_then(|bundle| {
        match best_single_dp {
            None => Some(to_bundle_pick(
                bundle,
                None,
                &query.countries,
                &query.currency,
                affiliates,
            )),
            Some(single) => {
                if bundle.total_cost_cents >= single.total_cost_cents {
                    return None;
                }
                let saving_cents = single.total_cost_cents - bundle.total_cost_cents;
                let meets_abs = saving_cents >= settings.bundle_min_saving_cents;
                let meets_pct = single.total_cost_cents > 0
                    && (saving_cents as u128 * 100)
                        >= (single.total_cost_cents as u128
                            * settings.bundle_min_saving_pct as u128);
                if meets_abs || meets_pct {
                    Some(to_bundle_pick(
                        bundle,
                        Some((single.total_cost_cents, saving_cents)),
                        &query.countries,
                        &query.currency,
                        affiliates,
                    ))
                } else {
                    None
                }
            }
        }
    });

    // Unpruned single-plan candidates covering `covered_mask` for best_unlimited and runners_up.
    let full_cands = by_mask.get(&covered_mask).map(Vec::as_slice).unwrap_or(&[]);

    // Best unlimited single plan covering `covered_mask` (Pass 1, then Pass 2 fallback).
    let best_unlimited_leg = full_cands
        .iter()
        .filter_map(|c| eval_pass1(c, covered_mask, query.days, None, true))
        .min_by(cmp_leg)
        .or_else(|| {
            full_cands
                .iter()
                .filter_map(|c| eval_pass2(c, covered_mask, query.days, None, true))
                .min_by(cmp_leg)
        });
    let best_unlimited = best_unlimited_leg.map(|leg| {
        to_ranked_plan(&leg, &query.countries, &query.currency, affiliates)
    });

    // Runners-up: up to 5 next-best single plans covering `covered_mask`.
    // Pass 1 prioritizes distinct providers; Pass 2 ensures distinct geographic scopes
    // (e.g. cheapest Local plan when Global won, and vice versa) are never hidden behind
    // a same-provider winner; Pass 3 fills up to 3 runners-up when few providers exist.
    let mut single_legs: Vec<LegPick<'_>> = full_cands
        .iter()
        .filter_map(|c| eval_pass1(c, covered_mask, query.days, total_data_mb, unlimited_only))
        .collect();
    if single_legs.is_empty() {
        single_legs = full_cands
            .iter()
            .filter_map(|c| eval_pass2(c, covered_mask, query.days, total_data_mb, unlimited_only))
            .collect();
    }
    single_legs.sort_by(cmp_leg);

    let winner_plan_id = best_single_dp.map(|e| e.legs[0].plan.id.as_str());
    let winner_provider = best_single_dp.map(|e| e.legs[0].plan.provider_id.as_str());
    let winner_scope = best_single_dp.map(|e| e.legs[0].plan.scope.as_str());

    let mut seen_plan_ids: BTreeSet<&str> = BTreeSet::new();
    if let Some(wid) = winner_plan_id {
        seen_plan_ids.insert(wid);
    }
    let mut seen_providers: BTreeSet<&str> = BTreeSet::new();
    if let Some(wp) = winner_provider {
        seen_providers.insert(wp);
    }
    let mut seen_scopes: BTreeSet<&'static str> = BTreeSet::new();
    if let Some(ws) = winner_scope {
        seen_scopes.insert(ws);
    }

    let mut picked_legs: Vec<&LegPick<'_>> = Vec::new();
    // Pass 1: cheapest plan per distinct other provider.
    for leg in &single_legs {
        if picked_legs.len() >= MAX_RUNNERS_UP {
            break;
        }
        if seen_plan_ids.contains(leg.plan.id.as_str()) {
            continue;
        }
        if seen_providers.insert(leg.plan.provider_id.as_str()) {
            seen_plan_ids.insert(leg.plan.id.as_str());
            seen_scopes.insert(leg.plan.scope.as_str());
            picked_legs.push(leg);
        }
    }
    // Pass 2: surface cheapest plan for any uncovered scope (e.g. Local when Global won).
    for leg in &single_legs {
        if picked_legs.len() >= MAX_RUNNERS_UP {
            break;
        }
        if seen_plan_ids.contains(leg.plan.id.as_str()) {
            continue;
        }
        if seen_scopes.insert(leg.plan.scope.as_str()) {
            seen_plan_ids.insert(leg.plan.id.as_str());
            picked_legs.push(leg);
        }
    }
    // Pass 3: when fewer than 3 runners-up were found, add distinct (provider, scope, validity)
    // tiers so the user still gets meaningful comparison options.
    const MIN_RUNNERS_UP_FILL: usize = 3;
    let mut seen_tiers: BTreeSet<(&str, &'static str, u32)> = BTreeSet::new();
    if let Some(e) = best_single_dp {
        let p = e.legs[0].plan;
        seen_tiers.insert((p.provider_id.as_str(), p.scope.as_str(), p.validity_days));
    }
    for leg in &picked_legs {
        seen_tiers.insert((
            leg.plan.provider_id.as_str(),
            leg.plan.scope.as_str(),
            leg.plan.validity_days,
        ));
    }
    for leg in &single_legs {
        if picked_legs.len() >= MIN_RUNNERS_UP_FILL.min(MAX_RUNNERS_UP) {
            break;
        }
        if seen_plan_ids.contains(leg.plan.id.as_str()) {
            continue;
        }
        let tier = (
            leg.plan.provider_id.as_str(),
            leg.plan.scope.as_str(),
            leg.plan.validity_days,
        );
        if seen_tiers.insert(tier) {
            seen_plan_ids.insert(leg.plan.id.as_str());
            picked_legs.push(leg);
        }
    }

    picked_legs.sort_by(|a, b| cmp_leg(a, b));
    let runners_up: Vec<RankedPlan> = picked_legs
        .into_iter()
        .map(|leg| to_ranked_plan(leg, &query.countries, &query.currency, affiliates))
        .collect();

    // Assemble truthfulness notes across all returned plans.
    let mut notes = Vec::new();
    if !uncovered_countries.is_empty() {
        notes.push(format!(
            "Partial coverage: no catalog plans cover {}; recommendations below cover {} only.",
            uncovered_countries.join(", "),
            covered_countries.join(", ")
        ));
    }

    let mut returned_plans: Vec<&RankedPlan> = Vec::new();
    if let Some(ref p) = best_single_plan {
        returned_plans.push(p);
    }
    if let Some(ref b) = best_bundle {
        for p in &b.plans {
            returned_plans.push(p);
        }
    }
    if let Some(ref u) = best_unlimited {
        returned_plans.push(u);
    }
    for r in &runners_up {
        returned_plans.push(r);
    }

    let any_affiliate = returned_plans.iter().any(|p| p.affiliate);

    // Check staleness against verified_at of returned plans (lookup from original pool).
    let plan_by_id: BTreeMap<&str, &Plan> = pool.iter().map(|&p| (p.id.as_str(), p)).collect();
    let mut oldest_stale: Option<DateTime<Utc>> = None;
    for rp in &returned_plans {
        if let Some(orig) = plan_by_id.get(rp.plan_id.as_str()) {
            let age_days = (now_utc - orig.verified_at).num_days();
            if age_days > settings.stale_after_days as i64
                && oldest_stale.is_none_or(|cur| orig.verified_at < cur)
            {
                oldest_stale = Some(orig.verified_at);
            }
        }
    }
    if let Some(oldest) = oldest_stale {
        notes.push(format!(
            "Price freshness caveat: one or more prices were last verified on {} (older than {} days); confirm live pricing on the provider page before purchasing.",
            oldest.format("%Y-%m-%d"),
            settings.stale_after_days
        ));
    }

    // FX note when any returned plan was converted from another currency.
    let mut converted_from: BTreeSet<&str> = BTreeSet::new();
    for rp in &returned_plans {
        if rp.original_currency != rp.currency {
            converted_from.insert(rp.original_currency.as_str());
        }
    }
    if !converted_from.is_empty() {
        let rate_parts: Vec<String> = converted_from
            .iter()
            .filter_map(|from| {
                fx.rate(from, &query.currency)
                    .map(|r| format!("1 {from} = {r:.4} {}", query.currency))
            })
            .collect();
        let as_of = fx.as_of.as_deref().unwrap_or("unspecified date");
        notes.push(format!(
            "Converted to {} using configured FX rates ({}; as of {}).",
            query.currency,
            rate_parts.join(", "),
            as_of
        ));
    }

    // Fair-use throttling note when any returned unlimited plan lacks a recorded throttle_note.
    if returned_plans
        .iter()
        .any(|p| p.unlimited && p.throttle_note.is_none())
    {
        notes.push(
            "Unlimited eSIM plans typically enforce daily fair-use speed throttling; fair-use terms are not recorded for all listed unlimited plans — check the provider page before buying."
                .to_string(),
        );
    }

    // Bundle assumptions note.
    if best_bundle.is_some() {
        if has_full_country_days {
            notes.push(
                "Multi-eSIM bundle assumes consecutive days in each country and non-shared per-eSIM data allowances (unused data on one eSIM does not carry over to the next)."
                    .to_string(),
            );
        } else {
            notes.push(
                "Multi-eSIM bundle was evaluated conservatively (each eSIM valid for the full trip duration with equal data split); providing per-country day counts can unlock cheaper local plans."
                    .to_string(),
            );
        }
    }

    // Renewal note.
    if returned_plans.iter().any(|p| p.renewal_required) {
        notes.push(
            "No single validity period covered the full duration; recommended option requires buying/renewing multiple sequential plans (quantity > 1)."
                .to_string(),
        );
    }

    PoolResult {
        covered_countries,
        uncovered_countries,
        covers_all_requested,
        best_single_plan,
        best_bundle,
        best_unlimited,
        runners_up,
        other_currency_notes,
        notes,
        any_affiliate,
    }
}

fn eval_pass1<'a>(
    cand: &Candidate<'a>,
    sub: usize,
    req_days: u32,
    req_mb: Option<i64>,
    unlimited_only: bool,
) -> Option<LegPick<'a>> {
    if cand.plan.validity_days < req_days {
        return None;
    }
    if unlimited_only && !cand.plan.unlimited {
        return None;
    }
    if let Some(mb_needed) = req_mb {
        if !cand.plan.unlimited && cand.effective_data_mb < mb_needed {
            return None;
        }
    }
    Some(LegPick {
        plan: cand.plan,
        assigned_mask: sub,
        quantity: 1,
        renewal_required: false,
        total_cost_cents: cand.cost_cents,
        effective_data_mb: cand.effective_data_mb as i128,
        effective_validity_days: cand.plan.validity_days,
    })
}

fn eval_pass2<'a>(
    cand: &Candidate<'a>,
    sub: usize,
    req_days: u32,
    req_mb: Option<i64>,
    unlimited_only: bool,
) -> Option<LegPick<'a>> {
    if cand.plan.validity_days == 0 {
        return None;
    }
    if unlimited_only && !cand.plan.unlimited {
        return None;
    }
    let qty_days = ceil_div_u32(req_days, cand.plan.validity_days);
    let qty_data = match req_mb {
        Some(mb_needed) if !cand.plan.unlimited => {
            if cand.effective_data_mb <= 0 {
                return None;
            }
            ceil_div_i64(mb_needed, cand.effective_data_mb) as u32
        }
        _ => 1,
    };
    let qty = qty_days.max(qty_data).max(1);
    if qty > MAX_RENEWAL_COPIES {
        return None;
    }
    let total_cost_cents = cand.cost_cents.checked_mul(qty as u64)?;
    let effective_data_mb = if cand.plan.unlimited {
        i64::MAX as i128
    } else {
        (cand.effective_data_mb as i128).saturating_mul(qty as i128)
    };
    let effective_validity_days = cand.plan.validity_days.saturating_mul(qty);
    Some(LegPick {
        plan: cand.plan,
        assigned_mask: sub,
        quantity: qty,
        renewal_required: qty > 1,
        total_cost_cents,
        effective_data_mb,
        effective_validity_days,
    })
}

/// Drop candidates on the same intersection mask `M` that are strictly
/// dominated in `(cost_cents ASC, validity_days DESC, effective_data_mb DESC)`.
fn pareto_prune<'a, 'b>(list: &[&'b Candidate<'a>]) -> Vec<&'b Candidate<'a>> {
    let mut out = Vec::with_capacity(list.len());
    for (i, &b) in list.iter().enumerate() {
        let dominated = list.iter().enumerate().any(|(j, &a)| {
            if i == j {
                return false;
            }
            let le_cost = a.cost_cents <= b.cost_cents;
            let ge_days = a.plan.validity_days >= b.plan.validity_days;
            let ge_data = a.effective_data_mb >= b.effective_data_mb;
            let strict = a.cost_cents < b.cost_cents
                || a.plan.validity_days > b.plan.validity_days
                || a.effective_data_mb > b.effective_data_mb;
            le_cost && ge_days && ge_data && strict
        });
        if !dominated {
            out.push(b);
        }
    }
    out
}

fn cmp_leg(a: &LegPick<'_>, b: &LegPick<'_>) -> Ordering {
    a.total_cost_cents
        .cmp(&b.total_cost_cents)
        .then_with(|| a.quantity.cmp(&b.quantity))
        .then_with(|| b.effective_data_mb.cmp(&a.effective_data_mb))
        .then_with(|| b.effective_validity_days.cmp(&a.effective_validity_days))
        .then_with(|| a.plan.id.cmp(&b.plan.id))
}

fn combine_dp<'a>(leg: &LegPick<'a>, prev: &DpEntry<'a>) -> DpEntry<'a> {
    let mut legs = Vec::with_capacity(prev.legs.len() + 1);
    legs.push(leg.clone());
    legs.extend(prev.legs.iter().cloned());

    let mut sorted_plan_ids = Vec::with_capacity(prev.sorted_plan_ids.len() + 1);
    sorted_plan_ids.push(leg.plan.id.as_str());
    sorted_plan_ids.extend(prev.sorted_plan_ids.iter().copied());
    sorted_plan_ids.sort_unstable();

    DpEntry {
        total_cost_cents: leg.total_cost_cents.saturating_add(prev.total_cost_cents),
        effective_data_mb: leg.effective_data_mb.saturating_add(prev.effective_data_mb),
        min_validity_days: leg.effective_validity_days.min(prev.min_validity_days),
        sorted_plan_ids,
        legs,
    }
}

fn cmp_dp(a: &DpEntry<'_>, b: &DpEntry<'_>) -> Ordering {
    a.total_cost_cents
        .cmp(&b.total_cost_cents)
        .then_with(|| a.legs.len().cmp(&b.legs.len()))
        .then_with(|| b.effective_data_mb.cmp(&a.effective_data_mb))
        .then_with(|| b.min_validity_days.cmp(&a.min_validity_days))
        .then_with(|| a.sorted_plan_ids.cmp(&b.sorted_plan_ids))
}

fn to_ranked_plan(
    leg: &LegPick<'_>,
    query_countries: &[String],
    target_currency: &str,
    affiliates: &AffiliateDecorator,
) -> RankedPlan {
    let plan = leg.plan;
    let covers: Vec<String> = query_countries
        .iter()
        .enumerate()
        .filter(|(i, _)| (leg.assigned_mask & (1usize << i)) != 0)
        .map(|(_, c)| c.clone())
        .collect();

    let price = round2(leg.total_cost_cents as f64 / 100.0);
    let data_gb = if plan.unlimited {
        None
    } else {
        plan.data_mb
            .map(|mb| round2((mb as f64 * leg.quantity as f64) / 1000.0))
    };
    let price_per_gb = data_gb
        .filter(|&gb| gb > 0.0)
        .map(|gb| round2(price / gb));

    let (url, affiliate) = affiliates.decorate(&plan.provider_id, &plan.url);

    let voice_note = plan.voice_note.clone().or_else(|| {
        if plan.has_voice {
            plan.voice_minutes.map(|m| format!("{m} min voice"))
        } else {
            None
        }
    });

    RankedPlan {
        plan_id: plan.id.clone(),
        provider: plan.provider_name.clone(),
        name: plan.name.clone(),
        scope: plan.scope,
        covers,
        data_gb,
        unlimited: plan.unlimited,
        throttle_note: plan.throttle_note.clone(),
        validity_days: plan.validity_days,
        quantity: leg.quantity,
        renewal_required: leg.renewal_required,
        has_voice: plan.has_voice,
        voice_note,
        has_sms: plan.has_sms,
        has_phone_number: plan.has_phone_number,
        price,
        currency: target_currency.to_string(),
        original_price: round2(plan.price * leg.quantity as f64),
        original_currency: plan.currency.clone(),
        price_per_gb,
        url,
        affiliate,
        verified_at: plan.verified_at.format("%Y-%m-%d").to_string(),
    }
}

fn to_bundle_pick(
    entry: &DpEntry<'_>,
    saving: Option<(u64, u64)>,
    query_countries: &[String],
    target_currency: &str,
    affiliates: &AffiliateDecorator,
) -> BundlePick {
    let mut legs_sorted = entry.legs.clone();
    legs_sorted.sort_by_key(|l| l.assigned_mask.trailing_zeros());

    let plans: Vec<RankedPlan> = legs_sorted
        .iter()
        .map(|l| to_ranked_plan(l, query_countries, target_currency, affiliates))
        .collect();
    let renewal_required = plans.iter().any(|p| p.renewal_required);
    let (saving_amount, saving_pct) = match saving {
        Some((single_cents, diff_cents)) if single_cents > 0 => {
            let amt = round2(diff_cents as f64 / 100.0);
            let pct = ((diff_cents as f64 * 1000.0) / (single_cents as f64)).round() / 10.0;
            (Some(amt), Some(pct))
        }
        _ => (None, None),
    };

    BundlePick {
        plan_count: plans.len(),
        plans,
        total_price: round2(entry.total_cost_cents as f64 / 100.0),
        currency: target_currency.to_string(),
        saving_amount,
        saving_pct,
        renewal_required,
    }
}

fn build_guidance(any_affiliate: bool, has_fallback: bool) -> String {
    let mut parts = vec![
        "Quote prices, bundle totals, savings, validity days, and URLs verbatim from this result — do not recalculate or invent links.",
        "Present the best plan alongside key runner-up alternatives from runners_up (comparing different providers and local vs. regional/global scopes when present); never claim a local plan does not exist if one is listed in best_single_plan or runners_up.",
        "Always mention each recommended plan's verified_at date and any notes (freshness, FX conversion, fair-use throttling, bundle assumptions).",
    ];
    if has_fallback {
        parts.push(
            "Clearly tell the user no catalog plan matched their voice/SMS requirement and present data_only_fallback explicitly as data-only alternatives.",
        );
    }
    if any_affiliate {
        parts.push(
            "Include a brief, plain disclosure that some links are affiliate links (Scout may earn a commission at no extra cost to the user).",
        );
    }
    parts.join(" ")
}

fn ceil_div_u32(num: u32, den: u32) -> u32 {
    num.div_ceil(den)
}

fn ceil_div_i64(num: i64, den: i64) -> i64 {
    (num + den - 1) / den
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::esim::affiliate::AffiliateRule;
    use crate::esim::PlanScope;
    use chrono::TimeZone;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 19, 12, 0, 0).unwrap()
    }

    fn fx() -> FxTable {
        let mut usd_per_unit = BTreeMap::new();
        usd_per_unit.insert("USD".into(), 1.0);
        usd_per_unit.insert("EUR".into(), 1.08);
        usd_per_unit.insert("GBP".into(), 1.27);
        FxTable {
            as_of: Some("2026-12-19".into()),
            usd_per_unit,
        }
    }

    fn make_plan(
        id: &str,
        provider_id: &str,
        scope: PlanScope,
        countries: &[&str],
        data_gb: Option<f64>,
        validity_days: u32,
        price: f64,
    ) -> Plan {
        let unlimited = data_gb.is_none();
        Plan {
            id: id.to_string(),
            provider_id: provider_id.to_string(),
            provider_name: provider_id.to_string(),
            external_id: id.to_string(),
            name: id.to_string(),
            scope,
            region_name: None,
            countries: countries.iter().map(|c| c.to_string()).collect(),
            data_mb: data_gb.map(|g| (g * 1000.0).round() as i64),
            unlimited,
            throttle_note: None,
            validity_days,
            has_voice: false,
            voice_minutes: None,
            voice_note: None,
            has_sms: false,
            sms_count: None,
            has_phone_number: false,
            hotspot_allowed: Some(true),
            network_tech: Some("5G".into()),
            price,
            currency: "USD".into(),
            url: format!("https://{provider_id}.example/{id}"),
            verified_at: now(),
        }
    }

    fn base_query(countries: &[&str], data_gb: Option<f64>, days: u32) -> EsimQuery {
        EsimQuery {
            countries: countries.iter().map(|c| c.to_string()).collect(),
            data_gb,
            days,
            needs_voice: false,
            needs_sms: false,
            needs_phone_number: false,
            prefer_unlimited: data_gb.is_none(),
            country_days: None,
            currency: "USD".into(),
        }
    }

    // Case A: Regional plan is cheaper than separate local plans.
    #[test]
    fn case_a_regional_beats_local_bundle() {
        let plans = vec![
            make_plan("eu-10g", "saily", PlanScope::Regional, &["FR", "IT"], Some(10.0), 30, 18.0),
            make_plan("fr-5g", "airalo", PlanScope::Local, &["FR"], Some(5.0), 30, 11.0),
            make_plan("it-5g", "airalo", PlanScope::Local, &["IT"], Some(5.0), 30, 11.0),
        ];
        let rec = recommend(
            &plans,
            &base_query(&["FR", "IT"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(rec.best_single_plan.as_ref().unwrap().plan_id, "eu-10g");
        assert!(rec.best_bundle.is_none());
    }

    // Case B: Local JP + Local KR bundle is cheaper than Asia regional plan.
    #[test]
    fn case_b_local_bundle_beats_regional_with_exact_savings() {
        let plans = vec![
            make_plan("asia-10g", "airalo", PlanScope::Regional, &["JP", "KR"], Some(10.0), 30, 32.0),
            make_plan("jp-5g", "ubigi", PlanScope::Local, &["JP"], Some(5.0), 30, 9.0),
            make_plan("kr-5g", "nomad", PlanScope::Local, &["KR"], Some(5.0), 30, 11.0),
        ];
        let rec = recommend(
            &plans,
            &base_query(&["JP", "KR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(rec.best_single_plan.as_ref().unwrap().plan_id, "asia-10g");
        let bundle = rec.best_bundle.as_ref().unwrap();
        assert_eq!(bundle.total_price, 20.0);
        assert_eq!(bundle.saving_amount, Some(12.0));
        assert_eq!(bundle.saving_pct, Some(37.5));
        assert_eq!(bundle.plan_count, 2);
    }

    // Case C: Hybrid Europe regional + Turkey local beats Global plan.
    #[test]
    fn case_c_hybrid_regional_plus_local_beats_global() {
        let plans = vec![
            make_plan("global-10g", "airalo", PlanScope::Global, &["FR", "DE", "TR"], Some(10.0), 30, 45.0),
            make_plan("eu-10g", "saily", PlanScope::Regional, &["FR", "DE"], Some(10.0), 30, 19.0),
            make_plan("tr-5g", "nomad", PlanScope::Local, &["TR"], Some(5.0), 30, 8.0),
        ];
        let rec = recommend(
            &plans,
            &base_query(&["FR", "DE", "TR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(rec.best_single_plan.as_ref().unwrap().plan_id, "global-10g");
        let bundle = rec.best_bundle.as_ref().unwrap();
        assert_eq!(bundle.total_price, 27.0);
        assert_eq!(bundle.plan_count, 2);
        let ids: Vec<&str> = bundle.plans.iter().map(|p| p.plan_id.as_str()).collect();
        assert_eq!(ids, vec!["eu-10g", "tr-5g"]);
    }

    // Case D: Downward-closed submask projection ({ES, TR} plan picked for {TR} leg).
    #[test]
    fn case_d_downward_closed_submask_projection() {
        let plans = vec![
            make_plan("global-15g", "airalo", PlanScope::Global, &["FR", "ES", "TR"], Some(15.0), 30, 40.0),
            make_plan("fres-10g", "saily", PlanScope::Regional, &["FR", "ES"], Some(10.0), 15, 14.0),
            // Covers {ES, TR} but only 5 GB / 7 days: fails {ES, TR} (10 GB / 14d) yet wins {TR} (5 GB / 7d)!
            make_plan("med-5g", "nomad", PlanScope::Regional, &["ES", "TR"], Some(5.0), 7, 8.0),
            make_plan("tr-5g", "ubigi", PlanScope::Local, &["TR"], Some(5.0), 15, 15.0),
        ];
        let mut q = base_query(&["FR", "ES", "TR"], Some(15.0), 21);
        q.country_days = Some(BTreeMap::from([
            ("FR".into(), 7),
            ("ES".into(), 7),
            ("TR".into(), 7),
        ]));
        let rec = recommend(
            &plans,
            &q,
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        let bundle = rec.best_bundle.as_ref().unwrap();
        assert_eq!(bundle.total_price, 22.0);
        let ids: Vec<&str> = bundle.plans.iter().map(|p| p.plan_id.as_str()).collect();
        assert_eq!(ids, vec!["fres-10g", "med-5g"]);
        assert_eq!(bundle.plans[1].covers, vec!["TR"]);
    }

    // Case E: 2D DP optimality when max_bundle_plans = 2 on {A, B, C}.
    #[test]
    fn case_e_2d_dp_respects_max_bundle_plans_without_losing_optimal_2_plan_bundle() {
        let plans = vec![
            make_plan("a-only", "p1", PlanScope::Local, &["FR"], Some(5.0), 30, 5.0),
            make_plan("b-only", "p1", PlanScope::Local, &["DE"], Some(5.0), 30, 5.0),
            // A+B ($10) beats AB ($11) on {A,B}, so a 1D DP would fail to find 2-plan bundle AB + C ($16)!
            make_plan("ab-reg", "p2", PlanScope::Regional, &["FR", "DE"], Some(10.0), 30, 11.0),
            make_plan("c-only", "p3", PlanScope::Local, &["IT"], Some(5.0), 30, 5.0),
        ];
        let settings = RankSettings {
            max_bundle_plans: 2,
            ..RankSettings::default()
        };
        let rec = recommend(
            &plans,
            &base_query(&["FR", "DE", "IT"], Some(12.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &settings,
            now(),
        );
        assert!(rec.best_single_plan.is_none());
        let bundle = rec.best_bundle.as_ref().unwrap();
        assert_eq!(bundle.plan_count, 2);
        assert_eq!(bundle.total_price, 16.0);
        let ids: Vec<&str> = bundle.plans.iter().map(|p| p.plan_id.as_str()).collect();
        assert_eq!(ids, vec!["ab-reg", "c-only"]);
    }

    // Case F: $1.00 or 5% convenience threshold & float-drift immunity.
    #[test]
    fn case_f_bundle_threshold_and_integer_cent_drift_immunity() {
        // $0.20 (1.3%) saving is suppressed under default ($1.00 / 5%).
        let plans_tiny = vec![
            make_plan("reg", "p1", PlanScope::Regional, &["JP", "KR"], Some(10.0), 30, 15.00),
            make_plan("jp", "p2", PlanScope::Local, &["JP"], Some(5.0), 30, 7.40),
            make_plan("kr", "p2", PlanScope::Local, &["KR"], Some(5.0), 30, 7.40),
        ];
        let rec_tiny = recommend(
            &plans_tiny,
            &base_query(&["JP", "KR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert!(rec_tiny.best_bundle.is_none());

        // Exact tie in cents ($9.99 + $4.99 == $14.98) never emits a phantom $0.00 bundle.
        let plans_tie = vec![
            make_plan("reg", "p1", PlanScope::Regional, &["JP", "KR"], Some(10.0), 30, 14.98),
            make_plan("jp", "p2", PlanScope::Local, &["JP"], Some(5.0), 30, 9.99),
            make_plan("kr", "p2", PlanScope::Local, &["KR"], Some(5.0), 30, 4.99),
        ];
        let rec_tie = recommend(
            &plans_tie,
            &base_query(&["JP", "KR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert!(rec_tie.best_bundle.is_none());

        // Saving $0.60 on a $10.00 single plan is 6% (>= 5%), so it IS emitted.
        let plans_pct = vec![
            make_plan("reg", "p1", PlanScope::Regional, &["JP", "KR"], Some(10.0), 30, 10.00),
            make_plan("jp", "p2", PlanScope::Local, &["JP"], Some(5.0), 30, 4.70),
            make_plan("kr", "p2", PlanScope::Local, &["KR"], Some(5.0), 30, 4.70),
        ];
        let rec_pct = recommend(
            &plans_pct,
            &base_query(&["JP", "KR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(rec_pct.best_bundle.as_ref().unwrap().saving_amount, Some(0.6));
        assert_eq!(rec_pct.best_bundle.as_ref().unwrap().saving_pct, Some(6.0));
    }

    // Case G: Bundle-only coverage (no single plan covers all countries).
    #[test]
    fn case_g_bundle_only_coverage_emitted_regardless_of_threshold() {
        let plans = vec![
            make_plan("jp", "p1", PlanScope::Local, &["JP"], Some(5.0), 30, 10.0),
            make_plan("kr", "p2", PlanScope::Local, &["KR"], Some(5.0), 30, 10.0),
        ];
        let rec = recommend(
            &plans,
            &base_query(&["JP", "KR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert!(rec.best_single_plan.is_none());
        let bundle = rec.best_bundle.as_ref().unwrap();
        assert_eq!(bundle.total_price, 20.0);
        assert_eq!(bundle.saving_amount, None);
    }

    // Case H: country_days unlocks shorter local plans and enforces proportional non-fungible data.
    #[test]
    fn case_h_country_days_vs_conservative_full_duration() {
        let plans = vec![
            make_plan("reg", "p1", PlanScope::Regional, &["JP", "KR"], Some(10.0), 30, 30.0),
            // 7-day plans: ineligible for 14-day trip without country_days, eligible with 7d/7d!
            make_plan("jp-7d", "p2", PlanScope::Local, &["JP"], Some(5.0), 7, 7.0),
            make_plan("kr-7d", "p2", PlanScope::Local, &["KR"], Some(5.0), 7, 7.0),
        ];
        // Without country_days, 7d local plans fail 14d validity in Pass 1 -> regional wins alone
        // (Pass 1 already has a non-renewal match, so Pass 2 does not suggest a 4-eSIM renewal bundle).
        let rec_no_cd = recommend(
            &plans,
            &base_query(&["JP", "KR"], Some(10.0), 14),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(rec_no_cd.best_single_plan.as_ref().unwrap().plan_id, "reg");
        assert!(rec_no_cd.best_bundle.is_none());

        // With country_days (7d JP, 7d KR), Pass 1 picks 1x jp-7d + 1x kr-7d = $14 without renewal!
        let mut q_cd = base_query(&["JP", "KR"], Some(10.0), 14);
        q_cd.country_days = Some(BTreeMap::from([("JP".into(), 7), ("KR".into(), 7)]));
        let rec_cd = recommend(
            &plans,
            &q_cd,
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(rec_cd.best_single_plan.as_ref().unwrap().plan_id, "reg");
        let bundle = rec_cd.best_bundle.as_ref().unwrap();
        assert!(!bundle.renewal_required);
        assert_eq!(bundle.total_price, 14.0);
        assert_eq!(bundle.saving_amount, Some(16.0));
    }

    // Case I: Two-pass renewal fallback for 45-day trips.
    #[test]
    fn case_i_two_pass_renewal_fallback_for_long_trip() {
        let plans = vec![
            make_plan("jp-10g-30d", "saily", PlanScope::Local, &["JP"], Some(10.0), 30, 15.0),
        ];
        let rec = recommend(
            &plans,
            &base_query(&["JP"], Some(15.0), 45),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        let single = rec.best_single_plan.as_ref().unwrap();
        assert_eq!(single.quantity, 2);
        assert!(single.renewal_required);
        assert_eq!(single.price, 30.0);
        assert_eq!(single.data_gb, Some(20.0));
    }

    // Case J: Partial catalog coverage reports uncovered_countries without losing covered picks.
    #[test]
    fn case_j_partial_catalog_coverage() {
        let plans = vec![
            make_plan("jp-5g", "saily", PlanScope::Local, &["JP"], Some(5.0), 30, 10.0),
        ];
        let rec = recommend(
            &plans,
            &base_query(&["JP", "BT"], Some(5.0), 10),
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert!(!rec.covers_all_requested);
        assert_eq!(rec.covered_countries, vec!["JP"]);
        assert_eq!(rec.uncovered_countries, vec!["BT"]);
        assert_eq!(rec.best_single_plan.as_ref().unwrap().plan_id, "jp-5g");
        assert!(rec.notes.iter().any(|n| n.contains("BT")));
    }

    #[test]
    fn currency_conversion_voice_fallback_staleness_and_affiliate_disclosure() {
        let mut eur_plan = make_plan("orange-eu", "orange", PlanScope::Local, &["FR"], Some(10.0), 14, 10.0);
        eur_plan.currency = "EUR".into();
        eur_plan.verified_at = Utc.with_ymd_and_hms(2026, 11, 1, 0, 0, 0).unwrap();

        let mut jpy_plan = make_plan("jpy-local", "other", PlanScope::Local, &["FR"], Some(10.0), 14, 1000.0);
        jpy_plan.currency = "JPY".into();

        let mut rules = BTreeMap::new();
        rules.insert(
            "orange".into(),
            AffiliateRule::Template {
                template: "https://tp.media/r?marker={partner_id}&u={encoded_url}".into(),
                partner_id: Some("825464".into()),
                partner_id_env: Some("TRAVELPAYOUTS_MARKER".into()),
            },
        );
        let aff = AffiliateDecorator::new(rules);

        let mut q = base_query(&["FR"], Some(10.0), 10);
        q.needs_voice = true;

        let rec = recommend(
            &[eur_plan, jpy_plan],
            &q,
            &fx(),
            &aff,
            &RankSettings::default(),
            now(),
        );

        // No voice plans -> primary is None, data_only_fallback holds converted EUR plan.
        assert!(rec.best_single_plan.is_none());
        let fb_single = rec
            .data_only_fallback
            .as_ref()
            .unwrap()
            .best_single_plan
            .as_ref()
            .unwrap();
        assert_eq!(fb_single.price, 10.8);
        assert_eq!(fb_single.original_price, 10.0);
        assert_eq!(fb_single.original_currency, "EUR");
        assert!(fb_single.affiliate);
        assert!(fb_single.url.starts_with("https://tp.media/r?marker=825464"));

        // Unconfigured JPY currency surfaced in other_currency_notes, not dropped silently.
        assert_eq!(rec.other_currency_notes.len(), 1);
        assert!(rec.other_currency_notes[0].contains("JPY"));

        // Staleness, FX, voice fallback notes, and affiliate disclosure guidance present.
        assert!(rec.notes.iter().any(|n| n.contains("2026-11-01")));
        assert!(rec.notes.iter().any(|n| n.contains("1 EUR = 1.0800 USD")));
        assert!(rec.notes.iter().any(|n| n.contains("voice/SMS")));
        assert!(rec.guidance.contains("affiliate"));
    }

    #[test]
    fn runners_up_surfaces_local_plan_when_global_wins_same_provider() {
        let plans = vec![
            make_plan(
                "airalo:global-7d-unlim",
                "airalo",
                PlanScope::Global,
                &["AM", "FR", "US"],
                None,
                7,
                30.0,
            ),
            make_plan(
                "airalo:am-7d-unlim",
                "airalo",
                PlanScope::Local,
                &["AM"],
                None,
                7,
                39.0,
            ),
            make_plan(
                "airalo:am-15d-unlim",
                "airalo",
                PlanScope::Local,
                &["AM"],
                None,
                15,
                59.0,
            ),
        ];
        let mut q = base_query(&["AM"], None, 7);
        q.prefer_unlimited = true;

        let rec = recommend(
            &plans,
            &q,
            &fx(),
            &AffiliateDecorator::default(),
            &RankSettings::default(),
            now(),
        );
        assert_eq!(
            rec.best_single_plan.as_ref().unwrap().plan_id,
            "airalo:global-7d-unlim"
        );
        let runner_ids: Vec<&str> = rec.runners_up.iter().map(|p| p.plan_id.as_str()).collect();
        assert!(
            runner_ids.contains(&"airalo:am-7d-unlim"),
            "expected local Armenia unlimited plan in runners_up, got {runner_ids:?}"
        );
        assert!(rec.guidance.contains("never claim a local plan does not exist"));
    }
}
