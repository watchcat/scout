# eSIM Providers Support — Design

## Objective & Purpose

Travellers using Scout (in Telegram chat, Web chat, or while planning a trip) frequently need mobile connectivity abroad and ask for the cheapest or best eSIM for their destination countries, expected data usage, trip length, and whether they need voice calls/SMS or data only.

Today, Scout handles eSIM questions via generic web search (`search_web` + `fetch_page`). Most eSIM storefronts (Airalo, Saily, Nomad, Holafly, Ubigi, MobiMatter, Orange Travel) render prices dynamically behind country selectors or bot walls, which leaves Scout either missing providers, quoting stale snippets, or failing to compare a single regional/global eSIM against buying separate single-country plans for a multi-country itinerary.

This feature adds a deterministic, Rust-backed eSIM catalog, sync pipeline, and multi-country comparison tool (`search_esims`) to `scout-core`, matching Scout's core rule: **the model decides what to look for, Rust decides what's true.**

### Success Criteria

- A user can ask in Telegram or Web chat for an eSIM by destination country or countries, data allowance (GB or unlimited), trip duration (days), and voice/SMS/phone-number requirement, and receive ranked cheapest options computed in Rust.
- For multi-country itineraries (2–10 countries), Rust automatically compares the cheapest **single regional/global plan** covering all countries against the cheapest **combination (bundle) of local/regional plans** covering the same set, reporting exact total price and savings.
- The catalog runs on a **hybrid architecture**: plans live locally in DuckDB for fast, reliable queries, populated from a curated TOML catalog out of the box and kept fresh by pluggable remote sync adapters (Partner APIs and normalized JSON feeds) on a schedule.
- Every provider supports optional **affiliate / referral URL decoration** configured in TOML (with credentials kept in environment variables), applied deterministically in Rust without exposing raw secrets or letting the LLM construct URLs.
- Truthfulness guarantees hold: stale catalog prices carry a freshness caveat, unlimited plans carry their fair-use/throttling note, voice/SMS queries never silently return data-only plans as voice matches, and currency conversions are explicit and dated.
- Existing `compare_prices` rules (including Telegram's `PRICE_REQUEST_NOTE`) do not force eSIM queries through `compare_prices`.

---

## What Is There Today

| What | Where |
|---|---|
| Agent tool registry, system prompt (`PREAMBLE`), conditional tool gating (`ALL_TOOLS`, `available_tools`, `rules_for_available_tools`) | `crates/scout-core/src/agent.rs` |
| Tool module index + `Said` rule (no tool returns a bare `String`) | `crates/scout-core/src/tools/mod.rs` |
| Progress line wording shared by Telegram and Web | `crates/scout-core/src/describe.rs` |
| DuckDB store, versioned migrations (`STEP_1`..`STEP_34`), modular sub-stores (`store/shared_threads.rs`, `store/model_calls.rs`, etc.) | `crates/scout-core/src/store.rs`, `crates/scout-core/src/store/*.rs` |
| TOML configuration with `*_env` secret indirection (`LLM_CONFIG` → `deploy/llm.example.toml`) | `crates/scout-core/src/llm/config.rs`, `deploy/llm.example.toml` |
| Outgoing link verification + single-use / generated host skip list (`links.duffel.com`) | `crates/scout-core/src/links.rs` |
| Background periodic jobs | `crates/scout-telegram/src/scheduler.rs`, `crates/scout-core/src/watch.rs` |
| Telegram cheapest-price prompt note (`PRICE_REQUEST_NOTE`) | `crates/scout-telegram/src/bot.rs` |
| Trip planning & saved trip inspection (countries, dates) | `crates/scout-core/src/flights.rs`, `crates/scout-core/src/tools/trips.rs` |

---

## Tech Stack & Commands

- **Language & runtime:** Rust (Edition 2021), Tokio, `rig` 0.40, `reqwest` 0.13 (rustls), `duckdb` 1 (bundled), `serde` / `serde_json` / `toml` 1.2.3, `chrono`, `thiserror`, `url`.
- **No new crates required** for v1 (all needed dependencies — `toml`, `reqwest`, `duckdb`, `url`, `chrono`, `serde`, `wiremock` for tests — are already in `crates/scout-core/Cargo.toml`).

```bash
# Build workspace
cargo build --workspace

# Run all unit & integration tests
cargo test --workspace

# Run eSIM-focused tests during development
cargo test -p scout-core esim

# Lint
cargo clippy --workspace --all-targets -- -D warnings

# Format check
cargo fmt --all -- --check

# Manual catalog sync (planned example / CLI helper)
cargo run -p scout-core --example sync_esim
```

---

## Key Decisions

| Question | Decision |
|---|---|
| **Data architecture** | **Hybrid:** DuckDB holds the normalized catalog (`esim_providers`, `esim_plans`, `esim_plan_countries`, `esim_sync_runs`). Queries run locally in <10 ms with zero per-query API latency. Pluggable sync adapters keep DuckDB updated from local TOML files, live partner APIs, or remote JSON feeds. |
| **Provider coverage strategy** | Provider-agnostic schema + starter TOML catalog covering major global/regional/local data-only providers (Airalo, Saily, Nomad, Holafly, Ubigi, MobiMatter, Yesim, BNESIM, Jetpac, AloSIM, Maya Mobile) and voice+SMS providers (Airalo Discover+, Orange Travel, Airhub, RedteaGO). Adding a provider requires only config/data, not code changes, unless it uses a bespoke API. |
| **Affiliate links** | Configured per provider in `ESIM_CONFIG` (`deploy/esim.toml`), supporting `none`, `query` parameter injection, and `template` redirect wrappers (e.g. Travelpayouts, Impact, CJ). Secrets/partner IDs come from env vars (`*_env`), never committed in TOML. Applied purely in Rust. |
| **Affiliate link probing** | Affiliate redirect hosts configured in `ESIM_CONFIG` are skipped by `links::is_dead_link` (just like `links.duffel.com`), because they are deterministically generated by Rust (never invented by the model) and probing them can trigger bot-403s or inflate click counts. Canonical plan URLs remain stored for catalog health checks. |
| **Multi-country optimization** | Exact **2D disjoint-partition bitmask DP** (`dp[count][mask]`, `count ∈ 1..=max_bundle_plans`, `k <= 10`) with downward-closed submask projection, per-mask Pareto pruning, lowest-set-bit canonicalization (`O((B_max - 1) * 3^k / 2)`), and integer-cent arithmetic (`u64`) for drift-free comparisons. Always computes `best_single_plan` (1 eSIM covering all covered countries) and emits `best_bundle` (`2..=B_max` disjoint plans) only when no single plan covers the route OR the bundle saves at least **`$1.00` (100 cents in target currency) or `5%`** vs. `best_single_plan` (configurable in `[settings]`). |
| **Trip duration & validity** | `days` is a first-class input. Single plans require `validity_days >= days`. For multi-country bundles: if per-country `country_days` are supplied, each disjoint leg `S` requires `validity_days >= sum(d_i for i in S)` and proportional non-fungible data `ceil(G * days(S) / sum(d_i))` (with a note assuming consecutive days per country); if `country_days` is omitted, each leg conservatively requires `validity_days >= days` and equal-split data `ceil(G * |S| / k)` with a note inviting per-country days. Two-pass renewal fallback: `quantity == 1` only in Pass 1; `quantity = max(ceil(req_days / validity_days), ceil(req_data / data_mb))` (capped at `<= 4`, marked `renewal_required: true`) only for submasks with zero Pass-1 matches. |
| **Partial catalog coverage** | Before running the DP, compute `covered_mask = OR(plan.countries ∩ C)`. Unset bits are reported in `uncovered_countries`; the DP still optimizes `target_mask = covered_mask` with `covers_all_requested = false` so one uncatalogued country never wipes out recommendations for the rest of the trip. |
| **Data units** | Stored as integer decimal megabytes (`data_mb: i64`, where `1 GB = 1000 MB`, matching telecom marketing) to avoid float equality bugs; `data_mb = NULL` when `unlimited = true`. |
| **Currency handling** | Every plan keeps its native `(price, currency)`. Comparison normalizes to one target currency (default `USD`, or `EUR` when requested/profiled) using explicit FX rates from `ESIM_CONFIG` (with `fx_as_of` date echoed in `notes`). Plans whose currency has no configured FX rate are never silently dropped or mixed — they are listed separately in `other_currency_notes`. |
| **Voice / SMS / Phone Number** | Separate booleans (`needs_voice`, `needs_sms`, `needs_phone_number`). If any is true, only matching plans qualify for primary picks; if none exist in the catalog for the route, `best_single_plan` is `None` and data-only alternatives are placed in a separate `data_only_fallback` section with an explicit note. |
| **Chat vs. Web UI scope (v1)** | Chat agent tool (`search_esims`) in `scout-core`, automatically available in Telegram and Web chat. Prompt instructs Scout to read an existing trip's countries and dates via `ask_flights` when the user asks for an eSIM for a saved trip. Core API is clean so a Trip page / Mini App eSIM card can reuse it in v2 without rework. |
| **Interaction with `compare_prices`** | Exempt eSIM searches from `compare_prices` in both `agent.rs` (`PREAMBLE`) and `scout-telegram/src/bot.rs` (`PRICE_REQUEST_NOTE`). |

---

## Project Structure

```text
crates/scout-core/src/
├── esim/
│   ├── mod.rs            # Public types (Provider, Plan, PlanScope, Query, Recommendation)
│   ├── countries.rs      # ISO 3166-1 alpha-2 <-> country name & alias resolver + region definitions
│   ├── config.rs         # ESIM_CONFIG TOML parser (providers, affiliate rules, sync sources, FX rates)
│   ├── affiliate.rs      # Deterministic affiliate URL decorator + configured redirect-host list
│   ├── rank.rs           # Pure Rust filter, currency normalizer, exact bitmask bundle optimizer
│   └── sync.rs           # Pluggable SyncAdapter trait: FileAdapter, GenericFeedAdapter, AiraloAdapter
├── store/
│   └── esim.rs           # DuckDB CRUD + atomic per-provider upsert for esim_* tables (Step 35)
├── tools/
│   └── esim.rs           # rig Tool `search_esims` wrapping Store + rank + affiliate decorator
└── examples/
    └── sync_esim.rs      # Manual CLI runner to sync & inspect catalog freshness

deploy/
├── esim.example.toml         # Provider registry, affiliate templates, sync adapters, FX rates
└── esim-catalog.example.toml # Starter curated multi-provider plan catalog (data + voice/SMS)

docs/superpowers/
├── specs/2026-12-19-esim-providers-design.md   # This spec
└── plans/2026-12-19-esim-providers.md          # Implementation plan (Phase 2)
```

---

## Data Model & DuckDB Schema (Migration Step 35)

Added in `crates/scout-core/src/store.rs` as `STEP_35_ESIM_CATALOG`, with query/write methods in `crates/scout-core/src/store/esim.rs`:

```sql
CREATE TABLE IF NOT EXISTS esim_providers (
    id             TEXT PRIMARY KEY,
    name           TEXT NOT NULL,
    homepage       TEXT NOT NULL,
    source_kind    TEXT NOT NULL,
    enabled        BOOLEAN NOT NULL DEFAULT true,
    last_synced_at TIMESTAMP
);

CREATE TABLE IF NOT EXISTS esim_plans (
    id               TEXT PRIMARY KEY, -- "<provider_id>:<external_id>"
    provider_id      TEXT NOT NULL,
    external_id      TEXT NOT NULL,
    name             TEXT NOT NULL,
    scope            TEXT NOT NULL,    -- "local" | "regional" | "global"
    region_name      TEXT,
    data_mb          BIGINT,           -- decimal MB (1 GB = 1000 MB); NULL when unlimited
    unlimited        BOOLEAN NOT NULL DEFAULT false,
    throttle_note    TEXT,
    validity_days    BIGINT NOT NULL,
    has_voice        BOOLEAN NOT NULL DEFAULT false,
    voice_minutes    BIGINT,
    voice_note       TEXT,
    has_sms          BOOLEAN NOT NULL DEFAULT false,
    sms_count        BIGINT,
    has_phone_number BOOLEAN NOT NULL DEFAULT false,
    hotspot_allowed  BOOLEAN,
    network_tech     TEXT,
    price            DOUBLE NOT NULL,
    currency         TEXT NOT NULL,    -- ISO 4217 uppercase ("USD", "EUR", ...)
    url              TEXT NOT NULL,    -- canonical plan/country URL
    verified_at      TIMESTAMP NOT NULL,
    active           BOOLEAN NOT NULL DEFAULT true
);

CREATE TABLE IF NOT EXISTS esim_plan_countries (
    plan_id      TEXT NOT NULL,
    country_code TEXT NOT NULL,        -- ISO 3166-1 alpha-2 uppercase ("JP", "KR", ...)
    PRIMARY KEY (plan_id, country_code)
);

CREATE SEQUENCE IF NOT EXISTS esim_sync_runs_id_seq;
CREATE TABLE IF NOT EXISTS esim_sync_runs (
    id                BIGINT PRIMARY KEY DEFAULT nextval('esim_sync_runs_id_seq'),
    provider_id       TEXT NOT NULL,
    source_kind       TEXT NOT NULL,
    started_at        TIMESTAMP NOT NULL,
    finished_at       TIMESTAMP,
    status            TEXT NOT NULL,   -- "ok" | "failed"
    plans_upserted    BIGINT NOT NULL DEFAULT 0,
    plans_deactivated BIGINT NOT NULL DEFAULT 0,
    error             TEXT
);
```

**Sync atomicity:** When an adapter syncs a provider, `Store::replace_provider_plans(provider, plans, synced_at)` runs inside one transaction: upserts the provider row, upserts all returned plans and their `esim_plan_countries` rows, marks previously active plans for that `provider_id` not present in the new batch as `active = false`, and records an `esim_sync_runs` row. If a remote API call fails, existing cached plans remain untouched and active, and the failure is recorded in `esim_sync_runs` (with staleness surfaced naturally via `verified_at`).

---

## Hybrid Sync Architecture & Configuration

Mirroring `LLM_CONFIG` (`deploy/llm.example.toml`), eSIM support is enabled when `ESIM_CONFIG` points to a TOML file (e.g. `deploy/esim.toml` or `/etc/scout/esim.toml`). When `ESIM_CONFIG` is unset, `search_esims` is not registered and its preamble rule is stripped via `rules_for_available_tools`.

```toml
# deploy/esim.example.toml (no secrets stored directly; use *_env)

[settings]
default_currency = "USD"
stale_after_days = 14          # warn when a picked plan's verified_at is older than this
sync_interval_hours = 24       # periodic remote sync cadence
max_bundle_plans = 4           # max separate eSIMs in one multi-country bundle
bundle_min_saving_amount = 1.0 # emit best_bundle over best_single_plan only if it saves >= this amount...
bundle_min_saving_pct = 5      # ...or >= this percentage (whichever is met first)

[fx]
as_of = "2026-12-19"
# 1 unit of key currency in USD
USD = 1.0
EUR = 1.08
GBP = 1.27

# Curated local catalog file (zero API keys needed; synced on startup)
[[source]]
kind = "file"
path = "deploy/esim-catalog.toml"

# Optional: Airalo Partner API v2 (synced on schedule when env vars are set)
# [[source]]
# kind = "airalo"
# base_url = "https://partners-api.airalo.com"
# client_id_env = "AIRALO_CLIENT_ID"
# client_secret_env = "AIRALO_CLIENT_SECRET"

# Optional: Generic normalized JSON catalog feed (e.g. aggregator/scraper output)
# [[source]]
# kind = "json_feed"
# name = "esim_feed"
# url = "https://example.com/esim-catalog.json"
# bearer_token_env = "ESIM_FEED_TOKEN"

# Per-provider affiliate decoration (independent of how prices were synced)
[affiliate.airalo]
mode = "template"
template = "https://tp.media/r?marker={partner_id}&p=8310&u={encoded_url}"
partner_id_env = "TRAVELPAYOUTS_MARKER"

[affiliate.saily]
mode = "query"
params = { aff_id = "{partner_id}", utm_source = "scout" }
partner_id_env = "SAILY_AFF_ID"

[affiliate.nomad]
mode = "none"
```

### Sync Adapter Trait

```rust
#[async_trait::async_trait] // or native async fn / boxed future matching scout-core style
pub trait SyncAdapter: Send + Sync {
    fn kind(&self) -> &'static str;
    async fn fetch(&self) -> anyhow::Result<Vec<ProviderBatch>>;
}
```

1. **`FileAdapter`**: Parses a TOML or JSON catalog file into `Vec<ProviderBatch>`. Runs on `Core::start` (fast, local) so a newly deployed container has a populated catalog immediately.
2. **`GenericFeedAdapter`**: Fetches a normalized JSON document over HTTP (with optional bearer auth, 30s timeout, response size cap) — lets any external aggregator, MobiMatter reseller export, or scheduled scraper feed plans into Scout without changing Rust code.
3. **`AiraloAdapter`**: Authenticates via OAuth2 client credentials (`POST /v2/token`) and paginates `GET /v2/packages?include=topup` (filtering out top-ups, mapping local/regional/global packages, voice/SMS counts, validity, net/recommended retail price). Only active when both `client_id_env` and `client_secret_env` are set.

---

## Multi-Country Ranking & Bundle Math (`esim/rank.rs`)

```text
search_esims(countries, data_gb, days, needs_voice, needs_sms, needs_phone_number,
             prefer_unlimited, country_days, currency)
   │
   ├─ 1. Resolve countries -> Vec<Iso2> (1..=10 unique codes; error on unknown name)
   ├─ 2. Fetch active plans covering >= 1 requested country from DuckDB
   ├─ 3. Filter by voice / SMS / phone_number requirement
   │      └─ If 0 matches and voice/SMS was requested: keep data-only pool for fallback
   ├─ 4. Convert prices via FxTable -> integer `cost_cents: u64` (keep native price + currency)
   │      └─ Plans in currencies with no FX entry go to `other_currency_notes`, never silently dropped
   ├─ 5. Compute `covered_mask = OR(plan.countries ∩ C)` & `uncovered_countries`
   │      └─ Group plans by distinct intersection mask `M`; Pareto-prune strictly dominated plans per `M`
   ├─ 6. Downward-closed submask projection -> `best_for_submask[S]` for every non-empty `S ⊆ target_mask`:
   │      ├─ `req_days(S)` = `sum(country_days[c] for c in S)` if provided, else `total_days`
   │      ├─ `req_data_mb(S)` = proportional `ceil(G * req_days(S) / sum(country_days))` (or equal split `ceil(G * |S| / k)`)
   │      ├─ Evaluate every superset mask `M` (`(M & S) == S`) over `M`'s Pareto frontier
   │      └─ Two-pass selection: Pass 1 (`qty == 1`); Pass 2 fallback (`qty <= 4`, `renewal_required = true`) only if Pass 1 is empty
   ├─ 7. Exact 2D Bitmask DP `dp[c][mask]` (`c = 1..=min(k, max_bundle_plans)`):
   │      ├─ Base: `dp[1][S] = best_for_submask[S]`
   │      ├─ Transition: iterate `sub ⊆ mask` containing `lsb(mask)` (`other ⊆ mask ^ lsb`, `sub = other | lsb`, `rest = mask ^ sub`);
   │      │   combine `best_for_submask[sub]` + `dp[c - 1][rest]`
   │      ├─ Deterministic tie-break: `(cost_cents ASC, plan_count ASC, effective_data DESC, min_validity DESC, plan_ids ASC)`
   │      ├─ `best_single_plan = dp[1][target_mask]`
   │      ├─ `best_bundle = min_{2 <= c <= B_max} dp[c][target_mask]`, emitted iff `best_single_plan` is `None`
   │      │   OR `saving_cents >= bundle_min_saving_cents || saving_pct >= bundle_min_saving_pct`
   │      ├─ `best_unlimited`: cheapest unlimited single plan covering `target_mask` (if any)
   │      └─ `runners_up`: up to 5 next-best distinct-provider single plans covering `target_mask`
   └─ 8. Decorate URLs via AffiliateConfig + attach freshness, FX, throttle, split-assumption & disclosure notes
```

### Code Style Example

Following `scout-core` conventions (`thiserror` for tool errors, integer MB, pure functions testable without DB/HTTP, JSON-serializable output struct — never a bare `String`):

```rust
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
    pub verified_at: String, // YYYY-MM-DD (UTC)
}
```

---

## Truthfulness Rules

1. **All arithmetic in Rust:** Total bundle cost, per-GB price, FX conversion, and savings percentage vs. single-plan are computed in `esim/rank.rs`. The prompt directs the model to quote numbers verbatim.
2. **Price freshness is never hidden:** Every `RankedPlan` carries `verified_at`. If any pick is older than `stale_after_days`, `notes` includes an explicit caveat stating the date and advising the traveller to confirm live pricing on the provider page.
3. **Voice/SMS honesty:** If `needs_voice`, `needs_sms`, or `needs_phone_number` is requested and no qualifying plan covers all countries, `best_single_plan` is `None`; data-only alternatives are placed strictly in `data_only_fallback` with an explicit note.
4. **Unlimited plans are never presented without fair-use context:** `throttle_note` is echoed when present, or a note warns that fair-use throttling terms are not recorded.
5. **Affiliate transparency:** Whenever any returned URL has affiliate decoration (`affiliate: true`), `guidance` instructs the model to include a short, plain disclosure.
6. **No invented links:** The model only emits URLs returned by `search_esims`.

---

## What Changes in Existing Code

| Where | Change |
|---|---|
| `crates/scout-core/src/esim/` | New module: `mod.rs`, `countries.rs`, `config.rs`, `affiliate.rs`, `rank.rs`, `sync.rs` |
| `crates/scout-core/src/store.rs` & `store/esim.rs` | Migration `STEP_35_ESIM_CATALOG` + modular store methods (`replace_provider_plans`, `active_plans_for_countries`, `record_sync_run`, `esim_catalog_stats`) |
| `crates/scout-core/src/tools/esim.rs` & `tools/mod.rs` | `SearchEsimsTool` implementing `rig::tool::Tool` |
| `crates/scout-core/src/config.rs` & `core.rs` | Load `ESIM_CONFIG` if set, run startup `FileAdapter` sync, wire `esim` deps into `AgentDeps`, expose periodic sync method |
| `crates/scout-core/src/agent.rs` | Add `"search_esims"` to `ALL_TOOLS`, `available_tools`, `build_agent`, and add conditional `PREAMBLE` rule (including trip-awareness via `ask_flights` and `compare_prices` exemption) |
| `crates/scout-core/src/describe.rs` | Progress line for `search_esims` (e.g. `📱 comparing eSIM plans for JP, KR`) |
| `crates/scout-core/src/links.rs` | Skip probing configured affiliate redirect hosts (extending `is_single_use` / skip-host helper) so generated affiliate links are not falsely stripped or double-counted |
| `crates/scout-telegram/src/bot.rs` | Update `PRICE_REQUEST_NOTE` exception so cheapest-eSIM queries route to `search_esims` rather than `compare_prices` |
| `crates/scout-telegram/src/scheduler.rs` (or `main.rs`) | Background periodic eSIM catalog sync task when remote sources are configured |
| `deploy/esim.example.toml` & `deploy/esim-catalog.example.toml` | Example configuration and curated starter catalog |
| `.env.example` | Document `ESIM_CONFIG` and optional provider/affiliate env vars |

---

## Testing Strategy

1. **Pure unit tests (`esim/countries.rs`, `esim/affiliate.rs`, `esim/rank.rs`)** — no DB, no network:
   - Country resolution: ISO-2 codes, full names, common aliases (`"UK"` → `"GB"`, `"USA"` → `"US"`, `"South Korea"` → `"KR"`, `"UAE"` → `"AE"`), case insensitivity, unknown country returns actionable error.
   - Affiliate URL builder: `none`, `query` (preserving existing query params & fragment), `template` (URL-encoding `{encoded_url}`), missing env var degrades gracefully to canonical URL with warning (never panics or emits broken `{partner_id}` placeholder).
   - Single-country ranking: data GB filtering, validity days filtering, voice/SMS/phone-number filtering, price-per-GB calculation, distinct-provider runners-up.
   - Multi-country bitmask optimizer:
     - Case A: Regional/Global plan is cheaper than separate local plans → `best_single_plan` wins, `best_bundle` omitted.
     - Case B: Local JP + Local KR is cheaper than Asia regional plan → `best_bundle` returned with exact `saving_amount` and `saving_pct`.
     - Case C: Hybrid regional + local (e.g. Europe regional + Turkey local) beats Global plan.
     - Case D: Downward-closed submask projection — a plan covering `{ES, TR}` (5 GB, 7d, `$8`) is selected for the `{TR}` leg alongside `{FR, ES}` even though it would fail the `{ES, TR}` combined requirement.
     - Case E: 2D DP `max_bundle_plans` optimality — with `max_bundle_plans = 2` on `{A, B, C}`, where `A + B ($10)` beats `AB ($11)` on `{A, B}`, the 2D DP still finds valid 2-plan bundle `AB + C ($16)` instead of failing.
     - Case F: Convenience threshold — a bundle saving `$0.20` (1%) over `best_single_plan` is suppressed (`best_bundle = None`), while one saving `>= $1.00` or `>= 5%` is emitted; float drift (`$9.99 + $4.99` vs `$14.98`) never emits a phantom `$0.00` bundle.
     - Case G: No single plan covers all requested countries, only a bundle does → `best_single_plan` is `None`, `best_bundle` emitted regardless of threshold.
     - Case H: `country_days` unlocks shorter per-country plans and enforces proportional non-fungible data vs. conservative full-trip validity when `country_days` is omitted.
     - Case I: Two-pass renewal fallback — 45-day trip falls back to `quantity = 2, renewal_required = true` when max validity is 30d, whereas normal 14-day trips never pick multi-copy plans.
     - Case J: Partial catalog coverage — uncatalogued country reported in `uncovered_countries` while remaining covered countries still return optimal picks with `covers_all_requested = false`.
   - Currency conversion: USD + EUR normalized correctly with `fx_as_of` note; unknown currency separated rather than mis-added.
   - Voice fallback: `needs_voice = true` with no voice match keeps `best_single_plan = None` and populates `data_only_fallback`.
   - Stale catalog note triggers when `verified_at` exceeds `stale_after_days`.
2. **Store & migration tests (`store/esim.rs`, `store.rs`)** — temporary DuckDB file:
   - `STEP_35_ESIM_CATALOG` applies cleanly on fresh and migrated databases.
   - `replace_provider_plans` upserts new plans, updates prices, deactivates removed plans for that provider without touching other providers, and writes `esim_sync_runs`.
3. **Sync adapter tests (`esim/sync.rs`)** — `wiremock`:
   - `FileAdapter` parses `deploy/esim-catalog.example.toml` end-to-end.
   - `GenericFeedAdapter` parses valid JSON, handles HTTP errors / malformed JSON without wiping existing DB rows.
   - `AiraloAdapter` handles token fetch + paginated packages response via `wiremock`, filters out top-ups, maps voice/SMS/unlimited fields.
4. **Tool & integration checks (`tools/esim.rs`, `agent.rs`, `describe.rs`, `bot.rs`)**:
   - `SearchEsimsTool` returns valid JSON (passing `no_tool_answers_with_a_bare_string` test in `tools/mod.rs`).
   - `every_conditional_rule_is_wired_up` in `agent.rs` passes with `"search_esims"` enabled and disabled.
   - `PRICE_REQUEST_NOTE` tests in `scout-telegram/src/bot.rs` updated and passing.

---

## Boundaries

- **Always:**
  - Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings` before finishing each task.
  - Follow Scout's existing Rust error-handling, JSON tool output, UTC timestamp, and modular `store/<table>.rs` conventions.
  - Validate country codes, positive data/day inputs, and URLs at tool boundaries.
  - Keep all secrets in environment variables referenced by `*_env` in TOML.
- **Ask first:**
  - Adding any new external Cargo dependency not already in `Cargo.lock`.
  - Modifying Kubernetes manifests (`deploy/k8s/`) or production secrets/env files (`.env`).
  - Adding Web / Mini App UI routes or templates beyond the chat agent tool.
  - Enabling live scraping of provider storefronts (prefer official APIs, feeds, or curated snapshots).
- **Never:**
  - Commit real API keys, affiliate tokens, or `.env` changes.
  - Let the LLM invent eSIM prices, bundle totals, or affiliate URLs.
  - Silently mix un-converted currencies or silently present data-only eSIMs as voice plans.
  - Delete or weaken existing tests (e.g. `no_tool_answers_with_a_bare_string`, `every_conditional_rule_is_wired_up`).

---

## The Order to Build It In

1. **Core types, country resolver, config & affiliate decorator** (`esim/mod.rs`, `countries.rs`, `config.rs`, `affiliate.rs`) + unit tests.
2. **Pure Rust ranker & multi-country bitmask optimizer** (`esim/rank.rs`) + comprehensive unit tests.
3. **DuckDB schema Step 35 & modular store** (`store.rs`, `store/esim.rs`) + store tests.
4. **Hybrid sync adapters & starter curated catalog** (`esim/sync.rs`, `deploy/esim.example.toml`, `deploy/esim-catalog.example.toml`, `examples/sync_esim.rs`) + `wiremock` tests.
5. **Agent tool & channel wiring** (`tools/esim.rs`, `core.rs`, `config.rs`, `agent.rs`, `describe.rs`, `links.rs`, `scout-telegram/src/bot.rs`, periodic sync hook) + integration tests.

---

## What Is Not Yet Verified / Open Questions

1. **Live Partner API credentials & response shapes:** Airalo Partner API v2 (`partners-api.airalo.com/v2/packages`) and MobiMatter Partner API require approved partner accounts. The `AiraloAdapter` will be implemented against Airalo's published v2 OpenAPI structure and verified with `wiremock` tests, then smoke-tested once credentials are added in `.env`.
2. **Starter catalog prices:** Prices in `deploy/esim-catalog.example.toml` are a curated snapshot (with explicit `verified_at` dates) meant to make the feature immediately useful out of the box and serve as the template for ongoing catalog updates or feed ingestion.
3. **Affiliate program selection:** Travelpayouts covers multiple eSIM brands (Airalo, Saily, Yesim, Drimsim, etc.) under one marker, while Impact covers Airalo/Nomad/Holafly directly. The TOML affiliate config supports both simultaneously per provider so you can plug in whichever affiliate IDs you activate.
