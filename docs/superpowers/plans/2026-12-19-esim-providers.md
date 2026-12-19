# eSIM Providers Support — Implementation Plan

**Goal:** Give Scout a deterministic, Rust-backed eSIM catalog, hybrid sync pipeline, affiliate URL decorator, and multi-country comparison tool (`search_esims`) usable across Telegram and Web chat, with optional awareness of saved trips.

**Architecture:** Plans are normalized into DuckDB (`esim_providers`, `esim_plans`, `esim_plan_countries`, `esim_sync_runs`, schema Step 35) and queried locally in <10 ms. A TOML config file (`ESIM_CONFIG`, mirroring `LLM_CONFIG`) declares providers, sync adapters (`file`, `json_feed`, `airalo`), FX rates, ranking thresholds (`$1.00` or `5%` minimum bundle saving), and per-provider affiliate link rules (with partner IDs/secrets kept in `*_env` variables). Pure Rust code in `crates/scout-core/src/esim/rank.rs` handles country resolution, voice/SMS/data/validity filtering, FX normalization into integer cents, Pareto pruning, downward-closed submask projection, and exact 2D bitmask DP (`dp[count][mask]`) comparing a single regional/global eSIM against multi-plan bundles.

**Tech Stack:** Rust (Edition 2021, Tokio, `rig` 0.40, `duckdb` 1, `reqwest` 0.13, `toml` 1.2.3, `serde`/`serde_json`, `url`, `chrono`, `thiserror`, `wiremock` for adapter tests). No new Cargo dependencies.

**Spec:** `docs/superpowers/specs/2026-12-19-esim-providers-design.md`.

---

## What Is There Today

Read on 2026-12-19 at `a78485e` (`fare-watch`):

- `crates/scout-core/src/lib.rs`: `store`, `tools`, `agent`, `llm` are private; `core`, `config`, `describe`, `links`, `run` are `pub`.
- `crates/scout-core/src/store.rs`: `MIGRATIONS` plus `STEP_1`..`STEP_34` (`STEP_34_SHARED_THREADS` is the latest at line 2032); modular sub-stores live in `crates/scout-core/src/store/*.rs` (`shared_threads.rs`, `model_answers.rs` are the template to follow).
- `crates/scout-core/src/tools/mod.rs`: `no_tool_answers_with_a_bare_string` enforces that every `rig::tool::Tool` returns a JSON-serialized struct (`type Output != String`).
- `crates/scout-core/src/agent.rs`: `ALL_TOOLS`, `available_tools`, `rules_for_available_tools`, `PREAMBLE`, `AgentDeps`, `build_agent`, plus `every_conditional_rule_is_wired_up`.
- `crates/scout-core/src/links.rs`: `is_dead_link` skips `links.duffel.com` via `is_single_use`; `run.rs:439,445` calls `dead_links_in` and `run.rs:822` asserts `"dead_links_in"` exists in `run.rs`.
- `crates/scout-core/src/describe.rs`: single place for user-facing tool progress lines across Telegram and Web.
- `crates/scout-telegram/src/bot.rs`: `PRICE_REQUEST_NOTE` (line 1147) appends a `MUST call compare_prices` instruction to cheapest-price prompts, with unit tests at lines 2206–2236.
- `crates/scout-telegram/src/main.rs` & `scheduler.rs`: background Tokio loops spawned at startup (`tokio::spawn(scheduler::run(...))`).

Run commands from the repository root:
- Single module tests: `cargo test -p scout-core --lib esim`
- Full workspace tests: `cargo test --workspace`
- Lint: `cargo clippy --workspace --all-targets -- -D warnings`
- Format check: `cargo fmt --all -- --check`

---

## Dependency Graph & Build Order

```text
Task 1 (types + countries) ──┬──► Task 2 (config + affiliate) ──► Task 5 (sync adapters + starter catalog)
                             │                                              │
                             ├──► Task 3 (2D bitmask DP ranker) ────────────┼──► Task 6 (search_esims tool)
                             │                                              │            │
                             └──► Task 4 (DuckDB Step 35 + store/esim.rs) ──┘            ▼
                                                                             Task 7 (Core, agent, links,
                                                                                     describe, Telegram, CLI)
```

- **Parallelizable after Task 1:** Tasks 2, 3, and 4 touch disjoint files and can be implemented independently in parallel or sequentially.
- **Sequential convergence:** Task 5 depends on Tasks 1, 2, 4; Task 6 depends on Tasks 1, 2, 3, 4; Task 7 wires everything into `Core`, `agent.rs`, `links.rs`, `describe.rs`, `scout-telegram`, and adds the `sync_esim` CLI example.

---

## File Structure

| File | Responsibility |
|---|---|
| `crates/scout-core/src/esim/mod.rs` (new) | Domain types (`Provider`, `Plan`, `PlanScope`, `ProviderBatch`, `EsimQuery`, `RankedPlan`, `BundlePick`, `Recommendation`, `FxTable`) |
| `crates/scout-core/src/esim/countries.rs` (new) | ISO 3166-1 alpha-2 table, country name/alias resolution (`"UK"`→`"GB"`, `"South Korea"`→`"KR"`, etc.), named region expansions (`EUROPE`, `ASIA`, etc.) |
| `crates/scout-core/src/esim/config.rs` (new) | `EsimConfig` TOML parser for `ESIM_CONFIG` (`[settings]`, `[fx]`, `[[source]]`, `[affiliate.*]`) with `*_env` lookup |
| `crates/scout-core/src/esim/affiliate.rs` (new) | Pure Rust affiliate URL decoration (`none`, `query`, `template`) + skip-host extraction for `links.rs` |
| `crates/scout-core/src/esim/rank.rs` (new) | Filtering, FX→integer-cent normalization, Pareto pruning, downward-closed submask projection, exact 2D bitmask DP (`dp[count][mask]`), `$1.00 / 5%` bundle threshold, notes & guidance |
| `crates/scout-core/src/esim/sync.rs` (new) | `SyncAdapter` trait + `FileAdapter`, `GenericFeedAdapter`, `AiraloAdapter`, and `sync_all` orchestrator |
| `crates/scout-core/src/store.rs` | `MIGRATIONS` + `STEP_35_ESIM_CATALOG` + `mod esim; pub use esim::*;` |
| `crates/scout-core/src/store/esim.rs` (new) | Atomic `replace_provider_plans`, `active_plans_for_countries`, `record_sync_failure`, `esim_catalog_stats` |
| `crates/scout-core/src/tools/esim.rs` (new) | `SearchEsimsTool` (`rig::tool::Tool`) + `EsimToolError` |
| `crates/scout-core/src/tools/mod.rs` | Export `pub mod esim;` |
| `crates/scout-core/src/lib.rs` | Declare `pub mod esim;` (or private `mod esim;` + `Core` facade — keep `mod esim;` crate-internal, exposing only `Core` methods and `EsimConfig` types needed by CLI/channels) |
| `crates/scout-core/src/config.rs` & `core.rs` | Read `ESIM_CONFIG`, startup `FileAdapter` sync, `Core::sync_esim_remote`, wire `AgentDeps::esim` |
| `crates/scout-core/src/agent.rs` | Add `"search_esims"` to `ALL_TOOLS`, `available_tools`, `build_agent`, `PREAMBLE` rule + `compare_prices` exemption |
| `crates/scout-core/src/describe.rs` | Progress line for `search_esims` |
| `crates/scout-core/src/links.rs` & `run.rs` | `dead_links_in_skipping` skipping configured affiliate redirect hosts while preserving `dead_links_in` |
| `crates/scout-telegram/src/bot.rs` & `main.rs` | Exempt eSIM queries in `PRICE_REQUEST_NOTE`; spawn periodic eSIM sync task when remote sources exist |
| `crates/scout-core/examples/sync_esim.rs` (new) | Manual sync CLI & catalog freshness report |
| `deploy/esim.example.toml` & `deploy/esim-catalog.example.toml` (new) | Example config and curated starter catalog (data-only + voice/SMS providers) |
| `.env.example` | Document `ESIM_CONFIG` and optional provider/affiliate env vars |

---

## Tasks

### Task 1: Core eSIM Types & ISO-3166 Country Resolver

- [ ] **Task 1: Create `esim/mod.rs` and `esim/countries.rs` with domain types and country/region resolution**
  - **Scope:**
    - Define `PlanScope` (`Local`, `Regional`, `Global`), `Provider`, `Plan`, `ProviderBatch`, `FxTable`, `BundleThreshold` (`min_saving_cents: u64`, `min_saving_pct: u32`), `EsimQuery`, `RankedPlan`, `BundlePick`, `Recommendation`, and `CatalogStats`.
    - Implement `resolve_country(input: &str) -> Result<String, CountryError>` covering all ISO 3166-1 alpha-2 codes, standard English country names, and common travel aliases (`"UK"`, `"Britain"`, `"USA"`, `"United States"`, `"South Korea"`, `"UAE"`, `"Czech Republic"`/`"Czechia"`, `"Taiwan"`, `"Hong Kong"`, `"Turkey"`/`"Türkiye"`, `"Vietnam"`, `"Holland"`, etc.).
    - Implement `resolve_countries(inputs: &[String]) -> Result<Vec<String>, CountryError>` deduplicating while preserving order and enforcing `1..=10` countries.
    - Implement named region helper (`expand_region("europe")`, `"asia"`, `"north_america"`, `"latin_america"`, `"middle_east"`, `"oceania"`, `"africa"`, `"global_major"`) for concise TOML catalog authoring so curated regional/global plans don't have to repeat 40+ ISO codes by hand.
  - **Acceptance:**
    - Every ISO-2 code round-trips cleanly; common names and aliases resolve case-insensitively; unknown names return a clear error naming the offending input.
    - Duplicate inputs (e.g. `["Japan", "JP"]`) deduplicate to `["JP"]`; `0` or `>10` unique countries return a validation error.
    - `FxTable::convert_to_cents(amount, from, to)` returns `Some(u64)` for known currencies and `None` for unconfigured currencies with no panic or silent fallback.
  - **Verify:** `cargo test -p scout-core --lib esim::countries && cargo test -p scout-core --lib esim::tests`
  - **Files:**
    - Create: `crates/scout-core/src/esim/mod.rs`
    - Create: `crates/scout-core/src/esim/countries.rs`
    - Modify: `crates/scout-core/src/lib.rs` (declare `pub mod esim;` or `mod esim;`)

---

### Task 2: `ESIM_CONFIG` TOML Parser & Affiliate URL Decorator

- [ ] **Task 2: Create `esim/config.rs` and `esim/affiliate.rs`**
  - **Scope:**
    - Parse `ESIM_CONFIG` TOML (`[settings]`, `[fx]`, `[[source]]`, `[affiliate.<provider_id>]`) using a lookup closure `from_str_with_env(text, lookup)` (matching `Config::from_lookup` and `llm::config` so tests never touch process env).
    - Default settings: `default_currency = "USD"`, `stale_after_days = 14`, `sync_interval_hours = 24`, `max_bundle_plans = 4`, `bundle_min_saving_amount = 1.0` (`100` cents), `bundle_min_saving_pct = 5`.
    - Validate config invariants: `max_bundle_plans` in `1..=6`, positive FX rates, non-empty source paths/URLs, valid affiliate templates (`{url}` or `{encoded_url}` present when `mode = "template"`).
    - Implement `AffiliateDecorator::decorate(provider_id, canonical_url) -> (String, bool)`:
      - `mode = "none"`: returns `(canonical_url, false)`.
      - `mode = "query"`: parses URL via `url::Url`, appends configured query params (substituting `{partner_id}` from resolved env var), preserves existing query params & fragment, returns `(decorated, true)`.
      - `mode = "template"`: substitutes `{partner_id}`, `{url}`, `{encoded_url}` (percent-encoded via `url::form_urlencoded`), returns `(decorated, true)`.
      - Missing `*_env` secret: logs a single warning and degrades gracefully to `(canonical_url, false)` — never emits raw `{partner_id}` placeholders.
    - Implement `AffiliateDecorator::skip_probe_hosts() -> Vec<String>` extracting hostnames of configured `template` affiliate redirect endpoints so `links.rs` skips probing them.
  - **Acceptance:**
    - Valid TOML with all 3 source kinds and all 3 affiliate modes parses cleanly.
    - Invalid settings (e.g. `max_bundle_plans = 0`, negative FX rate, missing `url` in `json_feed`) return descriptive errors.
    - Affiliate query decoration preserves existing query parameters and fragments; template decoration properly percent-encodes URLs; missing env var falls back cleanly to canonical URL with `affiliate = false`.
  - **Verify:** `cargo test -p scout-core --lib esim::config && cargo test -p scout-core --lib esim::affiliate`
  - **Files:**
    - Create: `crates/scout-core/src/esim/config.rs`
    - Create: `crates/scout-core/src/esim/affiliate.rs`
    - Modify: `crates/scout-core/src/esim/mod.rs`

---

### Task 3: Pure Rust Ranker & Exact 2D Bitmask Bundle Optimizer

- [ ] **Task 3: Implement `esim/rank.rs` with Pareto pruning, submask projection, and `dp[count][mask]`**
  - **Scope:**
    - Pure function `recommend(plans: &[Plan], query: &EsimQuery, fx: &FxTable, affiliates: &AffiliateDecorator, settings: &RankSettings, now_utc: DateTime<Utc>) -> Recommendation`.
    - Pipeline:
      1. Filter by feature flags (`needs_voice`, `needs_sms`, `needs_phone_number`); if 0 feature matches and voice/SMS/number was requested, run the same ranker on the data-only pool into `data_only_fallback` while keeping primary picks `None`.
      2. Convert prices via `FxTable` to integer `cost_cents: u64` (preserving `original_price` and `original_currency` verbatim); collect plans in unmapped currencies into `other_currency_notes` instead of dropping silently.
      3. Compute `covered_mask = OR(plan.countries ∩ C)` and `uncovered_countries`; set `covers_all_requested = (covered_mask == full_mask)`.
      4. Group eligible plans by intersection mask `M` and Pareto-prune strictly dominated plans per `M`.
      5. Downward-closed submask projection to build `best_for_submask[S]` for each non-empty `S ⊆ covered_mask`:
         - `req_days(S)`: `sum(country_days[c] for c in S)` when `country_days` covers `S`, else `total_days`.
         - `req_data_mb(S)`: proportional `ceil(G * req_days(S) / sum(country_days))` when `country_days` is provided, else equal-split `ceil(G * |S| / k)`.
         - Two-pass selection: Pass 1 (`qty == 1`); Pass 2 (`qty = max(ceil(req_days / validity_days), ceil(req_data / data_mb))`, `qty <= 4`, `renewal_required = true`) only when Pass 1 returns no candidate for `S`.
      6. Exact 2D bitmask DP `dp[c][mask]` (`c = 1..=min(covered_count, max_bundle_plans)`) with lowest-set-bit canonicalization (`sub = other | lsb`) and deterministic tie-breaker `(cost_cents ASC, plan_count ASC, effective_data DESC, min_validity DESC, plan_ids ASC)`.
      7. Extract `best_single_plan = dp[1][covered_mask]`, `best_unlimited` (cheapest unlimited single plan covering `covered_mask`), and `best_bundle = min_{2..=B_max} dp[c][covered_mask]`. Emit `best_bundle` only if `best_single_plan.is_none()` OR `saving_cents >= bundle_min_saving_cents || saving_pct >= bundle_min_saving_pct`.
      8. Compute `runners_up` (up to 5 next-best distinct-provider single plans covering `covered_mask`).
      9. Decorate URLs via `AffiliateDecorator` and assemble truthful `notes` and `guidance` (staleness beyond `stale_after_days`, FX rate & date, throttling notes on unlimited plans, contiguous-stay / equal-split bundle assumptions, affiliate disclosure when any returned plan has `affiliate == true`).
  - **Acceptance:**
    - Unit tests pass for all 10 optimizer scenarios from the spec (Cases A–J): regional wins, local bundle wins, hybrid regional+local wins, downward-closed submask projection (`{ES, TR}` plan picked for `{TR}` leg), 2D DP `max_bundle_plans = 2` optimality on `{A, B, C}`, `$1.00 / 5%` convenience threshold + float-drift immunity (`$9.99 + $4.99` vs `$14.98`), bundle-only coverage, `country_days` proportional non-fungible data vs conservative fallback, two-pass 45-day renewal fallback, partial coverage (`uncovered_countries`), plus FX notes, voice fallback separation, staleness note, and affiliate disclosure.
  - **Verify:** `cargo test -p scout-core --lib esim::rank`
  - **Files:**
    - Create: `crates/scout-core/src/esim/rank.rs`
    - Modify: `crates/scout-core/src/esim/mod.rs`

**Checkpoint 1:** Pure eSIM domain logic (types, countries, config, affiliate, 2D bitmask DP ranker) compiles cleanly and passes all unit tests with zero DB or network dependencies.

---

### Task 4: DuckDB Schema Step 35 & Modular Store (`store/esim.rs`)

- [ ] **Task 4: Add `STEP_35_ESIM_CATALOG` to `store.rs` and CRUD/upsert methods in `store/esim.rs`**
  - **Scope:**
    - Add `esim_providers`, `esim_plans`, `esim_plan_countries`, `esim_sync_runs_id_seq`, and `esim_sync_runs` to `MIGRATIONS` and to `STEP_35_ESIM_CATALOG` (registered as `(35, Step::Sql(STEP_35_ESIM_CATALOG))` in `steps()`).
    - Implement `Store` methods in `crates/scout-core/src/store/esim.rs`:
      - `replace_provider_plans(&self, batch: &ProviderBatch, synced_at: DateTime<Utc>) -> Result<SyncSummary>` — single transaction: upserts provider, upserts plans + replaces each upserted plan's `esim_plan_countries`, sets `active = false` on previously active plans for that `provider_id` absent from `batch`, records `status = "ok"` row in `esim_sync_runs`.
      - `record_esim_sync_failure(&self, provider_id: &str, source_kind: &str, started_at: DateTime<Utc>, error: &str) -> Result<()>` — leaves existing plans untouched and records `status = "failed"`.
      - `active_esim_plans_for_countries(&self, country_codes: &[String]) -> Result<Vec<Plan>>` — fetches active plans of enabled providers covering at least one requested country, hydrated with each plan's full country list (or relevant countries + scope).
      - `esim_catalog_stats(&self) -> Result<CatalogStats>` — provider count, active plan count, oldest/newest `verified_at`, recent sync runs.
  - **Acceptance:**
    - `Store::open` applies Step 35 cleanly on both fresh DBs and pre-Step-35 DBs (tested alongside existing migration tests in `store.rs`).
    - Re-syncing one provider updates prices, adds new plans, deactivates removed plans, and leaves other providers untouched.
    - Failed sync logs an `esim_sync_runs` row with `status = "failed"` and does not deactivate cached plans.
  - **Verify:** `cargo test -p scout-core --lib store::esim && cargo test -p scout-core --lib store::tests`
  - **Files:**
    - Create: `crates/scout-core/src/store/esim.rs`
    - Modify: `crates/scout-core/src/store.rs`

---

### Task 5: Hybrid Sync Adapters & Starter Curated Catalog

- [ ] **Task 5: Implement `esim/sync.rs` (`FileAdapter`, `GenericFeedAdapter`, `AiraloAdapter`) and starter TOML files**
  - **Scope:**
    - Define `SyncAdapter` trait and `sync_sources(store, sources, http)` runner (with `file_only: bool` option so startup only runs fast local `FileAdapter`s while periodic/manual sync runs all adapters).
    - **`FileAdapter`**: Reads TOML (or JSON by extension) catalog files, expands named regions (`regions = ["europe"]` + explicit `countries = [...]`), validates positive prices/validity and URLs, produces `Vec<ProviderBatch>`.
    - **`GenericFeedAdapter`**: HTTP GET with 30s timeout, optional bearer token from `bearer_token_env`, response body size cap (e.g. 10 MB), deserializes normalized JSON catalog into `Vec<ProviderBatch>`.
    - **`AiraloAdapter`**: OAuth2 client credentials (`POST {base_url}/v2/token`) + paginated `GET {base_url}/v2/packages`, skipping `type == "topup"`, mapping local/regional/global coverage, voice/SMS, unlimited flag, validity, and price. Skipped gracefully with a log line if env vars are unset.
    - Create `deploy/esim.example.toml` and `deploy/esim-catalog.example.toml` seeded with realistic curated starter plans across major data-only providers (Airalo, Saily, Nomad, Holafly, Ubigi, MobiMatter, Yesim, BNESIM, Jetpac, AloSIM, Maya Mobile) and voice+SMS providers (Airalo Discover+, Orange Travel, Airhub, RedteaGO) covering major travel markets (Europe, Asia, North America, Global, JP, KR, US, GB, FR, ES, IT, DE, TR, TH, AU, SG, AE, etc.) with explicit `verified_at` dates.
  - **Acceptance:**
    - `FileAdapter` loads `deploy/esim-catalog.example.toml` into a temporary DuckDB and `active_esim_plans_for_countries` returns expected local, regional, global, and voice plans.
    - `GenericFeedAdapter` and `AiraloAdapter` pass `wiremock` tests covering happy path, pagination, top-up filtering, HTTP 500 error (existing DB plans preserved), and missing credentials (clean skip).
  - **Verify:** `cargo test -p scout-core --lib esim::sync`
  - **Files:**
    - Create: `crates/scout-core/src/esim/sync.rs`
    - Create: `deploy/esim.example.toml`
    - Create: `deploy/esim-catalog.example.toml`
    - Modify: `crates/scout-core/src/esim/mod.rs`

**Checkpoint 2:** Catalog ingestion, DuckDB persistence, and sync adapters work end-to-end against both the starter TOML catalog and mocked HTTP APIs.

---

### Task 6: `search_esims` Agent Tool (`tools/esim.rs`)

- [ ] **Task 6: Implement `SearchEsimsTool` (`rig::tool::Tool`)**
  - **Scope:**
    - Tool name: `"search_esims"`.
    - Args struct (`SearchEsimsArgs`):
      - `countries: Vec<String>` (required, 1–10 country names or ISO-2 codes)
      - `data_gb: Option<f64>` (required unless `prefer_unlimited == true`)
      - `days: u32` (required, `1..=365`)
      - `needs_voice: bool` (default `false`)
      - `needs_sms: bool` (default `false`)
      - `needs_phone_number: bool` (default `false`)
      - `prefer_unlimited: bool` (default `false`)
      - `country_days: Option<BTreeMap<String, u32>>` (optional per-country day breakdown)
      - `currency: Option<String>` (optional target currency; defaults to `settings.default_currency`)
    - Output struct: `Recommendation` (JSON object — satisfies `no_tool_answers_with_a_bare_string`).
    - Error struct: `EsimToolError` (`thiserror::Error`) returning clear, self-correcting messages to the model (e.g. unknown country name, missing both `data_gb` and `prefer_unlimited`, `days == 0`).
    - Runs DB lookup on `tokio::task::spawn_blocking` (consistent with `Core` / DuckDB mutex discipline), calls `esim::rank::recommend`, returns structured JSON.
  - **Acceptance:**
    - `SearchEsimsTool::call` returns valid serialized `Recommendation` JSON for single-country, multi-country (single vs bundle), unlimited, and voice+SMS queries against a seeded `Store`.
    - Invalid arguments return `EsimToolError` with actionable guidance.
    - Existing test `tools::tests::no_tool_answers_with_a_bare_string` passes.
  - **Verify:** `cargo test -p scout-core --lib tools::esim && cargo test -p scout-core --lib tools::tests`
  - **Files:**
    - Create: `crates/scout-core/src/tools/esim.rs`
    - Modify: `crates/scout-core/src/tools/mod.rs`

---

### Task 7: Core, Agent, Link-Probing, Progress, Telegram & CLI Wiring

- [ ] **Task 7: Wire `search_esims` into `Core`, `agent.rs`, `describe.rs`, `links.rs`, `scout-telegram`, and `examples/sync_esim.rs`**
  - **Scope:**
    - `crates/scout-core/src/config.rs`: Read optional `ESIM_CONFIG` path and load `EsimConfig` during `Config::from_lookup` (mirroring `LLM_CONFIG`).
    - `crates/scout-core/src/core.rs`: When `cfg.esim` is `Some`, run `FileAdapter` startup sync into `Store`, construct `EsimRuntime` (config + `AffiliateDecorator`), store in `AgentDeps::esim: Option<Arc<EsimRuntime>>`, and expose `Core::sync_esim_catalog(&self)` + `Core::esim_sync_interval(&self) -> Option<Duration>`.
    - `crates/scout-core/src/agent.rs`:
      - Add `"search_esims"` to `ALL_TOOLS`, `available_tools` (`d.esim.is_some()`), and `build_agent`.
      - Add conditional `PREAMBLE` rule starting `"When search_esims is available,"`: route eSIM questions to `search_esims` (never `compare_prices`), read an existing trip's countries/dates via `ask_flights` first when the user refers to a saved trip, quote prices/savings/URLs verbatim, relay freshness, throttling, voice-fallback, and affiliate disclosure notes.
      - Update the first `compare_prices` rule to note the eSIM exception (consistent with flights).
    - `crates/scout-core/src/describe.rs`: Add `"search_esims"` arm (e.g. `📱 comparing eSIM plans for JP, KR`).
    - `crates/scout-core/src/links.rs` & `run.rs`: Add `dead_links_in_skipping(web, text, skip_hosts)` (preserving `dead_links_in` and its signature + `run.rs:822` check) and pass `core.deps.esim`'s configured affiliate redirect hosts so generated affiliate links are not probed.
    - `crates/scout-telegram/src/bot.rs` & `main.rs`:
      - Update `PRICE_REQUEST_NOTE` exception so cheapest-eSIM requests go to `search_esims` rather than `compare_prices` (and update its unit test).
      - Spawn periodic eSIM sync loop in `main.rs` when `core.esim_sync_interval()` is `Some` and remote sources are configured.
    - `crates/scout-core/examples/sync_esim.rs`: Small CLI runner that opens `Config::from_env()`, runs `sync_all`, and prints per-provider counts and freshness.
    - `.env.example`: Document `ESIM_CONFIG` and optional Airalo/feed/affiliate env vars.
  - **Acceptance:**
    - `every_conditional_rule_is_wired_up` in `agent.rs` passes both with and without `ESIM_CONFIG`.
    - `describe("search_esims", ...)` formats countries cleanly.
    - Affiliate redirect URLs on configured template hosts are skipped by `dead_links_in_skipping`, while dead canonical/invented URLs are still caught.
    - All Telegram `PRICE_REQUEST_NOTE` tests pass.
    - Full workspace passes `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.
  - **Verify:** `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings && cargo fmt --all -- --check`
  - **Files:**
    - Modify: `crates/scout-core/src/config.rs`
    - Modify: `crates/scout-core/src/core.rs`
    - Modify: `crates/scout-core/src/agent.rs`
    - Modify: `crates/scout-core/src/describe.rs`
    - Modify: `crates/scout-core/src/links.rs`
    - Modify: `crates/scout-core/src/run.rs`
    - Modify: `crates/scout-telegram/src/bot.rs`
    - Modify: `crates/scout-telegram/src/main.rs`
    - Create: `crates/scout-core/examples/sync_esim.rs`
    - Modify: `.env.example`

*(Note: Task 7 touches 10 small wiring points across two crates; during execution we will split it cleanly into 7a: `scout-core` wiring (`config.rs`, `core.rs`, `agent.rs`, `describe.rs`, `links.rs`, `run.rs`) and 7b: `scout-telegram` + CLI + `.env.example` (`bot.rs`, `main.rs`, `examples/sync_esim.rs`, `.env.example`) so each commit stays ≤5–6 files and independently verifiable.)*

---

## Risks & Mitigations

| Risk | Mitigation |
|---|---|
| DuckDB `Store` mutex contention during catalog sync | Keep HTTP calls completely outside the DuckDB lock; acquire the lock only for the fast local `replace_provider_plans` transaction inside `spawn_blocking`. |
| `store.rs` incremental rebuild cost (13k lines) | Put all eSIM SQL and tests in `crates/scout-core/src/store/esim.rs`; touch only `MIGRATIONS`, `STEP_35_ESIM_CATALOG`, and `mod esim;` in `store.rs`. |
| Airalo Partner API v2 schema drift before live credentials are available | Isolate Airalo deserialization in `AiraloAdapter` with defensive `Option` fields and `wiremock` tests; a sync failure never overwrites or deactivates existing catalog rows. |
| Model calling `compare_prices` on eSIM queries in Telegram | Exempt eSIM queries explicitly in both `agent.rs` (`PREAMBLE`) and `scout-telegram/src/bot.rs` (`PRICE_REQUEST_NOTE`), pinned by unit tests. |
| `run.rs` source-reading test checking for `"dead_links_in"` | Name the new helper `dead_links_in_skipping` (which preserves the `"dead_links_in"` substring and leaves the public `dead_links_in` function intact). |
