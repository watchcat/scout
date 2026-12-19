//! DuckDB persistence for the eSIM provider catalog (`esim_providers`,
//! `esim_plans`, `esim_plan_countries`, and `esim_sync_runs`).

use super::Store;
use crate::esim::{CatalogStats, Plan, PlanScope, ProviderBatch, SyncRunRecord, SyncSummary};
use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use duckdb::params;
use std::collections::{BTreeMap, BTreeSet};

fn fmt_ts(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%d %H:%M:%S").to_string()
}

fn parse_ts(raw: &str) -> Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|e| anyhow!("invalid stored UTC timestamp '{raw}': {e}"))
}

impl Store {
    /// Atomically replace a provider's active plans in a single transaction.
    ///
    /// Safety guard: refuses to replace an existing non-empty active catalog
    /// for the provider with an empty batch (prevents an upstream API outage
    /// from wiping out previously verified plans).
    pub fn replace_esim_provider_plans(&self, batch: &ProviderBatch) -> Result<SyncSummary> {
        let conn = self.conn();
        conn.execute_batch("BEGIN TRANSACTION")?;

        let result = (|| -> Result<SyncSummary> {
            let existing_active: Vec<String> = {
                let mut stmt = conn.prepare(
                    "SELECT id FROM esim_plans WHERE provider_id = ? AND active = true",
                )?;
                let rows = stmt.query_map(params![&batch.provider.id], |r| r.get::<_, String>(0))?;
                rows.collect::<duckdb::Result<Vec<_>>>()?
            };

            if batch.plans.is_empty() && !existing_active.is_empty() {
                return Err(anyhow!(
                    "refusing to replace {} active eSIM plans for provider '{}' with an empty batch",
                    existing_active.len(),
                    batch.provider.id
                ));
            }

            conn.execute(
                "INSERT INTO esim_providers (id, name, homepage, source_kind, enabled, updated_at)
                 VALUES (?, ?, ?, ?, ?, current_timestamp)
                 ON CONFLICT (id) DO UPDATE SET
                     name = excluded.name,
                     homepage = excluded.homepage,
                     source_kind = excluded.source_kind,
                     enabled = excluded.enabled,
                     updated_at = excluded.updated_at",
                params![
                    &batch.provider.id,
                    &batch.provider.name,
                    &batch.provider.homepage,
                    &batch.provider.source_kind,
                    batch.provider.enabled,
                ],
            )?;

            let incoming_ids: BTreeSet<&str> = batch.plans.iter().map(|p| p.id.as_str()).collect();
            let mut plans_deactivated = 0usize;
            for old_id in &existing_active {
                if !incoming_ids.contains(old_id.as_str()) {
                    conn.execute(
                        "UPDATE esim_plans SET active = false, updated_at = current_timestamp WHERE id = ?",
                        params![old_id],
                    )?;
                    plans_deactivated += 1;
                }
            }

            let mut plans_upserted = 0usize;
            for plan in &batch.plans {
                conn.execute(
                    "INSERT INTO esim_plans (
                         id, provider_id, external_id, name, scope, region_name,
                         data_mb, unlimited, throttle_note, validity_days,
                         has_voice, voice_minutes, voice_note,
                         has_sms, sms_count, has_phone_number,
                         hotspot_allowed, network_tech, price, currency, url,
                         verified_at, active, updated_at
                     ) VALUES (
                         ?, ?, ?, ?, ?, ?,
                         ?, ?, ?, ?,
                         ?, ?, ?,
                         ?, ?, ?,
                         ?, ?, ?, ?, ?,
                         CAST(? AS TIMESTAMP), true, current_timestamp
                     )
                     ON CONFLICT (id) DO UPDATE SET
                         provider_id = excluded.provider_id,
                         external_id = excluded.external_id,
                         name = excluded.name,
                         scope = excluded.scope,
                         region_name = excluded.region_name,
                         data_mb = excluded.data_mb,
                         unlimited = excluded.unlimited,
                         throttle_note = excluded.throttle_note,
                         validity_days = excluded.validity_days,
                         has_voice = excluded.has_voice,
                         voice_minutes = excluded.voice_minutes,
                         voice_note = excluded.voice_note,
                         has_sms = excluded.has_sms,
                         sms_count = excluded.sms_count,
                         has_phone_number = excluded.has_phone_number,
                         hotspot_allowed = excluded.hotspot_allowed,
                         network_tech = excluded.network_tech,
                         price = excluded.price,
                         currency = excluded.currency,
                         url = excluded.url,
                         verified_at = excluded.verified_at,
                         active = true,
                         updated_at = excluded.updated_at",
                    params![
                        &plan.id,
                        &batch.provider.id,
                        &plan.external_id,
                        &plan.name,
                        plan.scope.as_str(),
                        &plan.region_name,
                        plan.data_mb,
                        plan.unlimited,
                        &plan.throttle_note,
                        plan.validity_days as i64,
                        plan.has_voice,
                        plan.voice_minutes.map(|v| v as i64),
                        &plan.voice_note,
                        plan.has_sms,
                        plan.sms_count.map(|v| v as i64),
                        plan.has_phone_number,
                        plan.hotspot_allowed,
                        &plan.network_tech,
                        plan.price,
                        &plan.currency,
                        &plan.url,
                        fmt_ts(plan.verified_at),
                    ],
                )?;

                conn.execute(
                    "DELETE FROM esim_plan_countries WHERE plan_id = ?",
                    params![&plan.id],
                )?;

                let unique_countries: BTreeSet<String> = plan
                    .countries
                    .iter()
                    .map(|c| c.trim().to_ascii_uppercase())
                    .filter(|c| !c.is_empty())
                    .collect();
                for cc in unique_countries {
                    conn.execute(
                        "INSERT INTO esim_plan_countries (plan_id, country_code) VALUES (?, ?)",
                        params![&plan.id, &cc],
                    )?;
                }
                plans_upserted += 1;
            }

            Ok(SyncSummary {
                provider_id: batch.provider.id.clone(),
                source_kind: batch.provider.source_kind.clone(),
                plans_upserted,
                plans_deactivated,
            })
        })();

        match result {
            Ok(summary) => {
                conn.execute_batch("COMMIT")?;
                Ok(summary)
            }
            Err(err) => {
                let _ = conn.execute_batch("ROLLBACK");
                Err(err)
            }
        }
    }

    /// Fetch all active plans from enabled providers covering at least one of
    /// `countries`, complete with each plan's full sorted country list.
    pub fn esim_plans_for_countries(&self, countries: &[String]) -> Result<Vec<Plan>> {
        if countries.is_empty() {
            return Ok(Vec::new());
        }
        let normalized: Vec<String> = countries
            .iter()
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty())
            .collect();
        if normalized.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.conn();
        let placeholders = vec!["?"; normalized.len()].join(", ");
        let sql = format!(
            "SELECT
                 p.id, p.provider_id, pr.name, p.external_id, p.name,
                 p.scope, p.region_name, p.data_mb, p.unlimited, p.throttle_note,
                 p.validity_days, p.has_voice, p.voice_minutes, p.voice_note,
                 p.has_sms, p.sms_count, p.has_phone_number,
                 p.hotspot_allowed, p.network_tech, p.price, p.currency, p.url,
                 strftime(p.verified_at, '%Y-%m-%dT%H:%M:%SZ')
             FROM esim_plans p
             JOIN esim_providers pr ON pr.id = p.provider_id
             WHERE p.active = true
               AND pr.enabled = true
               AND EXISTS (
                   SELECT 1 FROM esim_plan_countries pc
                   WHERE pc.plan_id = p.id AND pc.country_code IN ({placeholders})
               )
             ORDER BY p.id"
        );

        let mut stmt = conn.prepare(&sql)?;
        let param_refs: Vec<&dyn duckdb::ToSql> = normalized
            .iter()
            .map(|s| s as &dyn duckdb::ToSql)
            .collect();
        let raw_rows = stmt.query_map(param_refs.as_slice(), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<i64>>(7)?,
                r.get::<_, bool>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, bool>(11)?,
                r.get::<_, Option<i64>>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, bool>(14)?,
                r.get::<_, Option<i64>>(15)?,
                r.get::<_, bool>(16)?,
                r.get::<_, Option<bool>>(17)?,
                r.get::<_, Option<String>>(18)?,
                r.get::<_, f64>(19)?,
                r.get::<_, String>(20)?,
                r.get::<_, String>(21)?,
                r.get::<_, String>(22)?,
            ))
        })?;

        let mut plans = Vec::new();
        for row in raw_rows {
            let (
                id,
                provider_id,
                provider_name,
                external_id,
                name,
                scope_raw,
                region_name,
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
                hotspot_allowed,
                network_tech,
                price,
                currency,
                url,
                verified_at_raw,
            ) = row?;

            let scope = PlanScope::parse_str(&scope_raw)
                .ok_or_else(|| anyhow!("invalid stored plan scope '{scope_raw}' on plan '{id}'"))?;
            plans.push(Plan {
                id,
                provider_id,
                provider_name,
                external_id,
                name,
                scope,
                region_name,
                countries: Vec::new(),
                data_mb,
                unlimited,
                throttle_note,
                validity_days: validity_days.max(0) as u32,
                has_voice,
                voice_minutes: voice_minutes.map(|v| v.max(0) as u32),
                voice_note,
                has_sms,
                sms_count: sms_count.map(|v| v.max(0) as u32),
                has_phone_number,
                hotspot_allowed,
                network_tech,
                price,
                currency,
                url,
                verified_at: parse_ts(&verified_at_raw)?,
            });
        }

        if plans.is_empty() {
            return Ok(plans);
        }

        // Hydrate full country sets for all returned plans in one query.
        let id_placeholders = vec!["?"; plans.len()].join(", ");
        let country_sql = format!(
            "SELECT plan_id, country_code
             FROM esim_plan_countries
             WHERE plan_id IN ({id_placeholders})
             ORDER BY plan_id, country_code"
        );
        let mut cstmt = conn.prepare(&country_sql)?;
        let id_refs: Vec<&dyn duckdb::ToSql> = plans
            .iter()
            .map(|p| &p.id as &dyn duckdb::ToSql)
            .collect();
        let mut by_plan: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let crows = cstmt.query_map(id_refs.as_slice(), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for crow in crows {
            let (pid, cc) = crow?;
            by_plan.entry(pid).or_default().push(cc);
        }

        for plan in &mut plans {
            if let Some(cs) = by_plan.remove(&plan.id) {
                plan.countries = cs;
            }
        }
        Ok(plans)
    }

    /// Record one completed or failed sync execution in `esim_sync_runs`.
    pub fn record_esim_sync_run(&self, run: &SyncRunRecord) -> Result<()> {
        let conn = self.conn();
        conn.execute(
            "INSERT INTO esim_sync_runs (
                 provider_id, source_kind, started_at, finished_at,
                 status, plans_upserted, plans_deactivated, error
             ) VALUES (
                 ?, ?, CAST(? AS TIMESTAMP), CAST(? AS TIMESTAMP),
                 ?, ?, ?, ?
             )",
            params![
                &run.provider_id,
                &run.source_kind,
                fmt_ts(run.started_at),
                run.finished_at.map(fmt_ts),
                &run.status,
                run.plans_upserted,
                run.plans_deactivated,
                &run.error,
            ],
        )?;
        Ok(())
    }

    /// Return high-level eSIM catalog health and freshness metrics.
    pub fn esim_catalog_stats(&self) -> Result<CatalogStats> {
        let conn = self.conn();
        let provider_count: i64 = conn.query_row(
            "SELECT count(*) FROM esim_providers WHERE enabled = true",
            [],
            |r| r.get(0),
        )?;
        let (active_plan_count, oldest_raw, newest_raw): (i64, Option<String>, Option<String>) =
            conn.query_row(
                "SELECT
                     count(*),
                     strftime(min(p.verified_at), '%Y-%m-%dT%H:%M:%SZ'),
                     strftime(max(p.verified_at), '%Y-%m-%dT%H:%M:%SZ')
                 FROM esim_plans p
                 JOIN esim_providers pr ON pr.id = p.provider_id
                 WHERE p.active = true AND pr.enabled = true",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;

        let mut stmt = conn.prepare(
            "SELECT
                 provider_id, source_kind,
                 strftime(started_at, '%Y-%m-%dT%H:%M:%SZ'),
                 strftime(finished_at, '%Y-%m-%dT%H:%M:%SZ'),
                 status, plans_upserted, plans_deactivated, error
             FROM esim_sync_runs
             ORDER BY id DESC
             LIMIT 20",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut recent_syncs = Vec::new();
        for row in rows {
            let (
                provider_id,
                source_kind,
                started_raw,
                finished_raw,
                status,
                plans_upserted,
                plans_deactivated,
                error,
            ) = row?;
            recent_syncs.push(SyncRunRecord {
                provider_id,
                source_kind,
                started_at: parse_ts(&started_raw)?,
                finished_at: finished_raw.as_deref().map(parse_ts).transpose()?,
                status,
                plans_upserted,
                plans_deactivated,
                error,
            });
        }

        Ok(CatalogStats {
            provider_count,
            active_plan_count,
            oldest_verified_at: oldest_raw.as_deref().map(parse_ts).transpose()?,
            newest_verified_at: newest_raw.as_deref().map(parse_ts).transpose()?,
            recent_syncs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::test_store;
    use crate::esim::{Plan, PlanScope, Provider, ProviderBatch, SyncRunRecord};
    use chrono::{TimeZone, Utc};

    fn sample_provider(id: &str, name: &str) -> Provider {
        Provider {
            id: id.into(),
            name: name.into(),
            homepage: format!("https://{id}.example"),
            source_kind: "file".into(),
            enabled: true,
        }
    }

    fn sample_plan(provider_id: &str, ext: &str, countries: &[&str], price: f64) -> Plan {
        Plan {
            id: format!("{provider_id}:{ext}"),
            provider_id: provider_id.into(),
            provider_name: provider_id.into(),
            external_id: ext.into(),
            name: format!("{ext} plan"),
            scope: if countries.len() > 1 {
                PlanScope::Regional
            } else {
                PlanScope::Local
            },
            region_name: None,
            countries: countries.iter().map(|c| c.to_string()).collect(),
            data_mb: Some(10_000),
            unlimited: false,
            throttle_note: None,
            validity_days: 30,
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
            url: format!("https://{provider_id}.example/{ext}"),
            verified_at: Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap(),
        }
    }

    #[test]
    fn atomic_replace_deactivates_removed_plans_and_guards_empty_batch() {
        let (store, _dir) = test_store();

        let batch1 = ProviderBatch {
            provider: sample_provider("saily", "Saily"),
            plans: vec![
                sample_plan("saily", "jp-10g", &["JP"], 15.0),
                sample_plan("saily", "eu-10g", &["FR", "DE", "IT"], 19.0),
            ],
        };
        let sum1 = store.replace_esim_provider_plans(&batch1).unwrap();
        assert_eq!(sum1.plans_upserted, 2);
        assert_eq!(sum1.plans_deactivated, 0);

        // Querying FR returns eu-10g with ALL of its countries hydrated.
        let fr_plans = store.esim_plans_for_countries(&["FR".into()]).unwrap();
        assert_eq!(fr_plans.len(), 1);
        assert_eq!(fr_plans[0].id, "saily:eu-10g");
        assert_eq!(fr_plans[0].provider_name, "Saily");
        assert_eq!(fr_plans[0].countries, vec!["DE", "FR", "IT"]);

        // Empty batch against a non-empty provider MUST fail and preserve existing plans!
        let empty_batch = ProviderBatch {
            provider: sample_provider("saily", "Saily"),
            plans: vec![],
        };
        assert!(store.replace_esim_provider_plans(&empty_batch).is_err());
        assert_eq!(
            store.esim_plans_for_countries(&["JP".into(), "FR".into()]).unwrap().len(),
            2
        );

        // Second sync removes jp-10g and updates eu-10g price to $17.50.
        let batch2 = ProviderBatch {
            provider: sample_provider("saily", "Saily"),
            plans: vec![sample_plan("saily", "eu-10g", &["FR", "IT"], 17.5)],
        };
        let sum2 = store.replace_esim_provider_plans(&batch2).unwrap();
        assert_eq!(sum2.plans_upserted, 1);
        assert_eq!(sum2.plans_deactivated, 1);

        // jp-10g is deactivated and no longer returned; eu-10g reflects updated price & countries.
        assert!(store.esim_plans_for_countries(&["JP".into()]).unwrap().is_empty());
        let fr_after = store.esim_plans_for_countries(&["FR".into()]).unwrap();
        assert_eq!(fr_after.len(), 1);
        assert_eq!(fr_after[0].price, 17.5);
        assert_eq!(fr_after[0].countries, vec!["FR", "IT"]);
    }

    #[test]
    fn sync_runs_and_catalog_stats_round_trip() {
        let (store, _dir) = test_store();
        let batch = ProviderBatch {
            provider: sample_provider("airalo", "Airalo"),
            plans: vec![sample_plan("airalo", "jp-5g", &["JP"], 11.0)],
        };
        store.replace_esim_provider_plans(&batch).unwrap();

        let started = Utc.with_ymd_and_hms(2026, 12, 19, 11, 0, 0).unwrap();
        let finished = Utc.with_ymd_and_hms(2026, 12, 19, 11, 0, 2).unwrap();
        store
            .record_esim_sync_run(&SyncRunRecord {
                provider_id: "airalo".into(),
                source_kind: "file".into(),
                started_at: started,
                finished_at: Some(finished),
                status: "ok".into(),
                plans_upserted: 1,
                plans_deactivated: 0,
                error: None,
            })
            .unwrap();

        let stats = store.esim_catalog_stats().unwrap();
        assert_eq!(stats.provider_count, 1);
        assert_eq!(stats.active_plan_count, 1);
        assert_eq!(
            stats.oldest_verified_at,
            Some(Utc.with_ymd_and_hms(2026, 12, 19, 10, 0, 0).unwrap())
        );
        assert_eq!(stats.recent_syncs.len(), 1);
        assert_eq!(stats.recent_syncs[0].status, "ok");
        assert_eq!(stats.recent_syncs[0].plans_upserted, 1);
    }
}
