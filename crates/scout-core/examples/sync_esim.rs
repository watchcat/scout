//! Manual CLI runner to sync all configured eSIM catalog sources into DuckDB
//! and print per-provider counts and freshness stats.
//!
//! Usage:
//!   ESIM_CONFIG=deploy/esim.example.toml cargo run -p scout-core --example sync_esim

use anyhow::{bail, Result};
use scout_core::esim::sync::sync_esim_from_paths;
use std::path::Path;

#[tokio::main]
async fn main() -> Result<()> {
    let cfg_path = match std::env::var("ESIM_CONFIG") {
        Ok(p) if !p.trim().is_empty() => p,
        _ => bail!("ESIM_CONFIG must be set (e.g. ESIM_CONFIG=deploy/esim.example.toml)"),
    };
    let db_path = std::env::var("SCOUT_DB_PATH")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "scout.duckdb".to_string());

    println!("Syncing eSIM catalog from {cfg_path} into {db_path}...");
    let (outcomes, stats) = sync_esim_from_paths(Path::new(&cfg_path), &db_path).await?;
    let mut failed = 0usize;
    for o in outcomes {
        match o.result {
            Ok(sum) => println!(
                "  [OK]   {:<16} ({}) upserted={} deactivated={}",
                o.provider_id, o.source_kind, sum.plans_upserted, sum.plans_deactivated
            ),
            Err(err) => {
                failed += 1;
                eprintln!("  [ERR]  {:<16} ({}) {}", o.provider_id, o.source_kind, err);
            }
        }
    }

    println!(
        "\nCatalog totals: {} enabled providers, {} active plans (verified {:?} .. {:?})",
        stats.provider_count,
        stats.active_plan_count,
        stats.oldest_verified_at.map(|d| d.format("%Y-%m-%d").to_string()),
        stats.newest_verified_at.map(|d| d.format("%Y-%m-%d").to_string()),
    );

    if failed > 0 {
        bail!("{failed} eSIM sync source(s) failed");
    }
    Ok(())
}
