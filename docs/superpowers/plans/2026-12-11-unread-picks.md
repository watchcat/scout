# No Pick from a Page Nobody Read — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.
>
> This repository's owner prefers another executor: one `muse exec` per file-disjoint task, Claude wiring, compiling, reviewing and committing. The waves for that are at the end.

**Goal:** A comparison's pick whose page nobody read is said to be one by the tool, and, once a week of traces says it is worth a turn, is sent back once to have its page opened.

**Architecture:** The request's memory of pages (`ShopPages`, written by `fetch_page` since `2bf5fb8`) is also written by the tools whose listings are the shop's own data: `search_bol`, the eBay and Marktplaats searches, and `ask_shops`. `compare_with` stays pure and adds a note for a pick that is unread. The send-back lives in `ComparePricesTool::call`, after the ranking, and asks the same memory whether it has sent this request back before and whether a page can still be opened.

**Tech Stack:** Rust, tokio, wiremock 0.6, rig; Python 3 standard library for the trace script.

**Spec:** `docs/superpowers/specs/2026-12-11-unread-picks-design.md`.

**The gate:** Tasks 1 to 4 and 6 are built now. Task 5, the send-back, is built only after the reading the spec's step 0 asks for: a week of traces with `page_read` in them, read with Task 1's script. If a pick is unread in fewer than one comparison in ten, Task 5 is not built and the board says so.

---

## Where this departs from the spec

| the spec says | this plan does | why |
|---|---|---|
| Step 0 is a reading | Task 1 adds the count to `scripts/unread-pages.py`; the reading itself waits a week | The script does not count it yet |
| `ShopPages` remembers "how many page opens are left" | `fetch_page` tells the memory when its budget is spent, yes or no | The send-back needs only to know whether one more page can be opened |
| The tool "is given the run's deadline as the desks are" | The delivery desk already holds the observer, which knows what the run has left (`Observer::left`) | Nothing new to pass |
| The unread-pick note is the tool's whenever a pick is unread | Only where the comparison knows what was read: `Looked::reads_known`, set by the tool's call | `compare()` with nothing looked up is used by forty tests and by a tool with no desk; there every offer would read as unread |

## What is there today

Read on 2026-12-11, at `cc59a05`.

- `crates/scout-core/src/tools/delivery.rs`: `ShopPages` with `note_read(key, price)`, `page_read(key) -> Option<Option<String>>`, `closed(host)`; `page_key(&Url)`; `Looked { by_host, not_looked_up, country, pages }`; `DeliveryDesk` with `shops`, `observer`, `pages_read(&[Url])`; test fixtures `fixtures::World` with `desk()`, `desk_with(shops)`, `url(path)`.
- `crates/scout-core/src/tools/prices.rs`: `compare_with(args, looked)`; `Row { …, page_read, page_price }`; `ComparePricesTool { delivery }` and its `call`; test helpers `offer(title, price, units, shipping)`, `args`, `args_in`.
- `crates/scout-core/src/tools/fetch.rs`: `FetchPageTool` with `opens`, `budget`, `shops`; `remember` notes each page read; `MAX_OPENS = 5`.
- `crates/scout-core/src/tools/bol.rs`: `BolSearchTool { client }`, `BolItem { url, price: Option<String> }` with price as `"23.95 EUR"`.
- `crates/scout-core/src/tools/secondhand.rs`: `SecondhandSearchTool { client, web, ebay, marktplaats, sites, budget }`; the Marktplaats and eBay branches of `call` map API items to `SearchResult`. An item's `price` is `"15.00 EUR"`, or on Marktplaats sometimes `"35.00 EUR (bidding from)"` or `"price negotiable"`.
- `crates/scout-core/src/shops.rs`: `ShopDesk { pod, agent, observer, country, budget, asked }`; `read` builds the finding; `ask_shops(d, sessions, account_id, facts, observer)`; the tests' `desk(pod, turns)`.
- `crates/scout-core/src/agent.rs`: the wiring near line 800 (`shops`, `shops_for_watches`), and tests that read the file's own source.
- `scripts/unread-pages.py` and `scripts/unread-pages.test.py`.
- `cargo test --workspace` passes 2,022 tests. The README states that number twice.

Run from the repository root. One test: `cargo test -p scout-core --lib <part of its name>`. Everything: `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

Commits go on `main`, in the house style: `type(scope): a prose subject`, a blank line, a prose body, and the trailer the session gives.

## File structure

| file | responsibility |
|---|---|
| `scripts/unread-pages.py`, `.test.py` | Counts comparisons whose pick was unread, and price disagreements |
| `tools/delivery.rs` | `ShopPages::note_listing`; later the send-back's two flags; `Looked::reads_known` |
| `tools/bol.rs`, `tools/secondhand.rs` | Note the listings they return |
| `shops.rs` | The shop desk notes an offer a page bore out |
| `tools/prices.rs` | The unread-pick note; later the send-back |
| `tools/fetch.rs` | Later: says when its page budget is spent |
| `agent.rs` | Wiring, and the product rule |

---

### Task 1: The trace script counts unread picks (spec step 0)

**Files:**
- Modify: `scripts/unread-pages.py`
- Modify: `scripts/unread-pages.test.py`

- [ ] **Step 1: Write the failing tests**

In `scripts/unread-pages.test.py`, add this class before the `if __name__` line. `up`, `compare` and `offer` are the file's own.

```python
class Picks(unittest.TestCase):
    """What compare_prices says of its picks' pages, since rows carry page_read."""

    A = offer("https://shop-a.example/p/1", 10.0)
    B = offer("https://shop-b.example/p/2", 27.0)

    @staticmethod
    def answered(single_read, per_unit_read, bulk=True, notes=()):
        row = lambda o, read: dict(o, shipping_source="unknown", page_read=read)
        return json.dumps({
            "best_single": row(Picks.A, single_read), "best_per_unit": row(Picks.B, per_unit_read),
            "bulk_advantage": bulk, "rows": [row(Picks.A, single_read), row(Picks.B, per_unit_read)],
            "notes": list(notes),
        })

    def picks(self, result):
        return up.measure([compare(1, 0, [self.A, self.B], result=result)])["picks"]

    def test_a_comparison_with_an_unread_pick_is_counted_once(self):
        p = self.picks(self.answered(True, False))
        self.assertEqual((p["marked"], p["unread_pick"], p["unread_single"], p["unread_per_unit"]), (1, 1, 0, 1))
        both = self.picks(self.answered(False, False))
        self.assertEqual((both["unread_pick"], both["unread_single"], both["unread_per_unit"]), (1, 1, 1))

    def test_the_second_pick_counts_only_where_it_is_one(self):
        # With no bulk advantage the reply has one pick, and best_per_unit is not it.
        p = self.picks(self.answered(True, False, bulk=False))
        self.assertEqual((p["marked"], p["unread_pick"], p["unread_per_unit"]), (1, 0, 0))

    def test_a_trace_from_before_the_mark_is_not_counted_at_all(self):
        for result in ("{}", None, "", json.dumps({"best_single": dict(self.A), "best_per_unit": dict(self.B)})):
            p = self.picks(result)
            self.assertEqual((p["marked"], p["unread_pick"]), (0, 0), result)

    def test_a_price_the_page_does_not_give_is_counted_by_its_note(self):
        note = "\"A thing\" was offered at 27 EUR, and the page's own data gives 31.99 EUR for the product at that address"
        p = self.picks(self.answered(True, True, notes=[note, "no offer states shipping"]))
        self.assertEqual(p["disagreed"], 1)

    def test_the_report_says_how_many_comparisons_had_an_unread_pick(self):
        m = up.measure([compare(1, 0, [self.A, self.B], result=self.answered(True, False)),
                        compare(2, 0, [self.A, self.B], result=self.answered(True, True))])
        text = up.report(m, top=5, window="two runs")
        self.assertIn("a pick whose page was not read: 1 of 2", text)
```

- [ ] **Step 2: Run them to see them fail**

Run: `python3 scripts/unread-pages.test.py Picks`
Expected: errors, `KeyError: 'picks'`.

- [ ] **Step 3: Count them**

In `scripts/unread-pages.py`, beside `shipping_sources`, add:

```python
PRICE_DISAGREES = "the page's own data gives"


def picks_read(result):
    """What a comparison says of its picks' pages: (single unread, per-unit
    unread, notes of a price the page does not give), or None for a trace
    from before rows carried page_read. best_per_unit is a pick only with a
    bulk advantage; without one the reply has one pick."""
    answered = loads(result)
    if not isinstance(answered, dict):
        return None
    single, per_unit = answered.get("best_single"), answered.get("best_per_unit")
    if not isinstance(single, dict) or not isinstance(single.get("page_read"), bool):
        return None
    second = answered.get("bulk_advantage") is True and isinstance(per_unit, dict) and per_unit.get("page_read") is False
    notes = answered.get("notes") if isinstance(answered.get("notes"), list) else []
    return (single["page_read"] is False, second, sum(1 for n in notes if isinstance(n, str) and PRICE_DISAGREES in n))
```

In `measure`, beside `offers = collections.Counter()`, add `picks = collections.Counter()`. In the `compare_prices` branch, after the `for source in shipping_sources(...)` loop, add:

```python
                said = picks_read(result)
                if said is not None:
                    picks["marked"] += 1
                    picks["unread_single"] += said[0]
                    picks["unread_per_unit"] += said[1]
                    picks["unread_pick"] += said[0] or said[1]
                    picks["disagreed"] += said[2]
```

Add `"picks": picks` to the dictionary `measure` returns, beside `"offers"`.

In `report`, bind `k = m["picks"]` beside the other short names, and after the line that begins `f"  shipping as compared:` add:

```python
        f"  comparisons that say whether their pages were read: {k['marked']}; "
        f"a pick whose page was not read: {k['unread_pick']} of {k['marked']} ({pct(k['unread_pick'], k['marked'])}) — "
        f"the smallest pack's {k['unread_single']}, the per-unit pick's {k['unread_per_unit']}",
        f"  offered prices the page's own data does not give: {k['disagreed']}",
```

- [ ] **Step 4: Run the script's tests**

Run: `python3 scripts/unread-pages.test.py`
Expected: `OK`, five more tests than before.

- [ ] **Step 5: Say how to read it**

In the docstring at the top of `scripts/unread-pages.py`, after the paragraph that begins "The no-shipping figures", add:

```
Since 2026-12-11 a comparison's rows say whether fetch_page read each
offer's address in that request (page_read). "A pick whose page was not
read" counts the comparisons whose smallest-pack pick, or whose per-unit
pick where there was a bulk advantage, was such an offer. Listings from
search_bol, the eBay and Marktplaats searches and ask_shops count as read
from the deploy that made them say so; before it they count as unread.
```

- [ ] **Step 6: Commit**

```bash
git add scripts/unread-pages.py scripts/unread-pages.test.py
git commit -F - <<'EOF'
chore(scripts): the trace reading counts comparisons whose pick's page was not read

compare_prices marks each row with whether its page was read. The script
now says in how many comparisons a pick was an unread offer, and how
often an offered price was not the one the page's own data gives: the
reading that decides whether a comparison is sent back to open a page.
EOF
```

---

### Task 2: The marketplace searches note the listings they return (spec step 1)

A listing from bol's catalogue API, eBay's Browse API or Marktplaats' search JSON is the shop's own data, read by Rust. It is as good as a page read.

**Files:**
- Modify: `crates/scout-core/src/tools/delivery.rs`
- Modify: `crates/scout-core/src/tools/bol.rs`
- Modify: `crates/scout-core/src/tools/secondhand.rs`
- Modify: `crates/scout-core/src/agent.rs` (two constructions)

- [ ] **Step 1: Write the failing tests**

In `crates/scout-core/src/tools/delivery.rs`, in the first `#[cfg(test)] mod` that has `use super::*;`, add:

```rust
    #[test]
    fn a_listing_a_tool_brought_is_a_page_read_with_its_price_when_it_is_one_amount() {
        let pages = ShopPages::default();
        pages.note_listing("https://www.bol.com/nl/nl/p/widget/9300/", Some("23.95 EUR"));
        pages.note_listing("https://link.marktplaats.nl/m111", Some("35.00 EUR (bidding from)"));
        pages.note_listing("https://link.marktplaats.nl/m222", Some("price negotiable"));
        pages.note_listing("https://www.ebay.nl/itm/1", None);
        pages.note_listing("not an address", Some("1.00 EUR"));

        let read = |address: &str| pages.page_read(&page_key(&Url::parse(address).unwrap()));
        assert_eq!(read("https://bol.com/nl/nl/p/widget/9300"), Some(Some("23.95 EUR".to_string())));
        // A price with words in it is a listing read, and no amount to hold an offer to.
        assert_eq!(read("https://link.marktplaats.nl/m111"), Some(None));
        assert_eq!(read("https://link.marktplaats.nl/m222"), Some(None));
        assert_eq!(read("https://www.ebay.nl/itm/1"), Some(None));
        assert_eq!(read("https://www.ebay.nl/itm/2"), None);
    }
```

In `crates/scout-core/src/tools/secondhand.rs`, in `mod tests`, after `marktplaats_sites_use_the_public_search_json`:

```rust
    #[tokio::test]
    async fn a_listing_from_a_marketplaces_own_search_is_noted_as_read_for_the_request() {
        use crate::tools::delivery::{page_key, ShopPages};
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/lrp/api/search"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "listings": [{"itemId": "m111", "title": "Hub",
                              "priceInfo": {"priceCents": 1500, "priceType": "FIXED"},
                              "location": {"cityName": "Delft"}}]
            })))
            .mount(&server)
            .await;
        let pages = std::sync::Arc::new(ShopPages::default());
        let mut tool = tool(&server, &["marktplaats.nl"]);
        tool.pages = Some(pages.clone());

        tool.call(SearchArgs { query: "hub".into(), also_queries: Vec::new() }).await.unwrap();

        let key = page_key(&reqwest::Url::parse("https://link.marktplaats.nl/m111").unwrap());
        assert_eq!(pages.page_read(&key), Some(Some("15.00 EUR".to_string())));
    }
```

In `crates/scout-core/src/tools/bol.rs`, in `mod tests`, after `searches_the_catalogue_and_reuses_the_token`, add a test of the tool. Copy the two `Mock` blocks that test mounts for the token and for the search (they are the first statements of its body) in place of the comment:

```rust
    #[tokio::test]
    async fn the_products_a_search_returns_are_noted_as_read_for_the_request() {
        use crate::tools::delivery::{page_key, ShopPages};
        let server = MockServer::start().await;
        // The token and the search, mounted as in
        // `searches_the_catalogue_and_reuses_the_token`.
        let pages = std::sync::Arc::new(ShopPages::default());
        let tool = BolSearchTool { client: client(&server), pages: Some(pages.clone()) };

        let items = rig::tool::Tool::call(&tool, crate::tools::kagi::SearchArgs { query: "widget".into(), also_queries: Vec::new() }).await.unwrap();

        let first = &items[0];
        let key = page_key(&reqwest::Url::parse(&first.url).unwrap());
        assert_eq!(pages.page_read(&key), Some(first.price.clone()));
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib noted_as_read`
Expected: it does not compile: no `note_listing`, no field `pages`.

- [ ] **Step 3: `note_listing`**

In `crates/scout-core/src/tools/delivery.rs`, in `impl ShopPages`, after `note_read`:

```rust
    /// A listing a tool brought with its facts from the shop's own data:
    /// bol's catalogue, eBay's and Marktplaats' searches, a page the shop
    /// desk read in a browser. As good as the page read. `price` is kept
    /// where it is one amount and a currency, "23.95 EUR", and nothing
    /// else: "35.00 EUR (bidding from)" is a listing read and no amount to
    /// hold an offer to.
    pub fn note_listing(&self, address: &str, price: Option<&str>) {
        let Ok(url) = Url::parse(address.trim()) else { return };
        let price = price.map(str::trim).filter(|price| {
            let mut parts = price.split(' ');
            matches!(
                (parts.next(), parts.next(), parts.next()),
                (Some(amount), Some(currency), None) if amount.parse::<f64>().is_ok() && currency.len() == 3
            )
        });
        self.note_read(page_key(&url), price.map(str::to_string));
    }
```

- [ ] **Step 4: bol**

In `crates/scout-core/src/tools/bol.rs`, replace the struct and the body of `call`:

```rust
pub struct BolSearchTool {
    pub client: BolClient,
    /// The request's memory of pages read, where it has one: a product
    /// this search returns is bol's own word for it.
    pub pages: Option<std::sync::Arc<super::delivery::ShopPages>>,
}
```

```rust
    async fn call(&self, args: Self::Args) -> Result<Self::Output, Self::Error> {
        let items = self.client.search(&args.query, 8).await?;
        if let Some(pages) = &self.pages {
            for item in &items {
                pages.note_listing(&item.url, item.price.as_deref());
            }
        }
        Ok(items)
    }
```

- [ ] **Step 5: The second-hand search**

In `crates/scout-core/src/tools/secondhand.rs`, add the field to `SecondhandSearchTool`, after `budget`:

```rust
    /// The request's memory of pages read, where it has one. A listing
    /// from eBay's or Marktplaats' own search is noted in it; a hit of
    /// the web search for another marketplace is not, being a snippet.
    pub pages: Option<std::sync::Arc<super::delivery::ShopPages>>,
```

In `call`, beside `let budget = self.budget.clone();`, add `let pages = self.pages.clone();`.

In the Marktplaats branch, change `Ok(items) => PlatformResults {` to:

```rust
                        Ok(items) => {
                            if let Some(pages) = &pages {
                                for item in &items {
                                    pages.note_listing(&item.url, item.price.as_deref());
                                }
                            }
                            PlatformResults {
```

and close the added block with one more `}` after that `PlatformResults { … }`'s closing `},`, so the arm reads `Ok(items) => { …; PlatformResults { … } }`. Do exactly the same in the eBay branch. In the tests' `tool(server, sites)`, add `pages: None,`.

- [ ] **Step 6: Wire them**

In `crates/scout-core/src/agent.rs`: in the `SecondhandSearchTool { … }` construction add `pages: Some(shops_for_watches.clone()),`, and change the bol line to

```rust
        builder = builder.tool(crate::tools::bol::BolSearchTool { client: bol.clone(), pages: Some(shops_for_watches.clone()) });
```

`shops_for_watches` is the clone of the request's `ShopPages` made a few lines above both. Rename it `pages` in all its uses, since watches are no longer its only reader, and bring its comment to: "The same memo for the tools that read a page or a listing themselves: `watch_price`, the marketplace searches and the shop desk."

- [ ] **Step 7: Run the tests**

Run: `cargo test -p scout-core --lib`
Expected: all pass. `agent.rs` has tests that read its own source; if one names `shops_for_watches` or the old bol line, bring the string it looks for to the new text.

- [ ] **Step 8: Commit**

```bash
cargo clippy --workspace --all-targets -- -D warnings
git add crates/scout-core/src/tools/delivery.rs crates/scout-core/src/tools/bol.rs crates/scout-core/src/tools/secondhand.rs crates/scout-core/src/agent.rs
git commit -F - <<'EOF'
feat(core): a listing from bol's, eBay's or Marktplaats' own search is a page read

compare_prices marked every offer fetch_page had not opened as unread,
the listings these searches bring with their facts among them. They are
the shop's own data, and are now noted in the request's memory as a page
read is, with the price where it is one amount.
EOF
```

---

### Task 3: The shop desk notes an offer a page bore out (spec step 1)

**Files:**
- Modify: `crates/scout-core/src/shops.rs`
- Modify: `crates/scout-core/src/agent.rs` (one call)

- [ ] **Step 1: Write the failing test**

In `crates/scout-core/src/shops.rs`, in `mod tests`, after `a_variants_price_is_read_by_choosing_it_and_comes_back_verified`:

```rust
    #[tokio::test]
    async fn an_offer_a_page_bore_out_is_noted_as_read_for_the_request_and_no_other() {
        use crate::tools::delivery::{page_key, ShopPages};
        let read = |pages: &ShopPages| pages.page_read(&page_key(&url::Url::parse(WIDGET).unwrap()));

        let pod = Scripted::opening(Ok(step(WIDGET, "Widget\nMaat [3]\nM € 12,99"))).then(Ok(step(WIDGET, "Widget\nMaat [3]\nXL € 14,49")));
        let (mut desk, _model, _observer) = desk(
            pod,
            vec![
                call("t1", "page_select", json!({"n": 3, "option": "XL"})),
                call("t2", "report_offer", json!({"title": "Widget", "variant": "XL", "price": 14.49, "currency": "EUR"})),
                says("Done."),
            ],
        );
        let pages = Arc::new(ShopPages::default());
        desk.pages = Some(pages.clone());
        ask(&desk, &[WIDGET]).await.unwrap();
        assert_eq!(read(&pages), Some(Some("14.49 EUR".to_string())));

        // A price no page of the session wrote is not a page read.
        let pod = Scripted::opening(Ok(step(WIDGET, "Widget\nMaat [3]\nM € 12,99")));
        let (mut desk, _model, _observer) = desk(
            pod,
            vec![call("t1", "report_offer", json!({"title": "Widget", "price": 9.99, "currency": "EUR"})), says("Done.")],
        );
        let pages = Arc::new(ShopPages::default());
        desk.pages = Some(pages.clone());
        let report = ask(&desk, &[WIDGET]).await.unwrap();
        assert_eq!(report.findings[0].output["status"], "unverified");
        assert_eq!(read(&pages), None);
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib an_offer_a_page_bore_out`
Expected: it does not compile: no field `pages` on `ShopDesk`.

- [ ] **Step 3: The field, and the note**

In `ShopDesk`, after `asked`:

```rust
    /// The request's memory of pages read, where it has one: an offer a
    /// page of the session bore out is noted in it, so that the
    /// comparison knows its price was read at the shop.
    pub pages: Option<Arc<crate::tools::delivery::ShopPages>>,
```

In `read`, replace the arm

```rust
            (Some(offer), _) => {
                let outcome = if offer.verified { Outcome::Offer } else { Outcome::Unverified };
```

with

```rust
            (Some(offer), _) => {
                let outcome = if offer.verified { Outcome::Offer } else { Outcome::Unverified };
                if let (true, Some(pages)) = (offer.verified, &self.pages) {
                    // By the address the offer goes on under, and the one
                    // that was asked for: the parent may carry either.
                    let price = format!("{:.2} {}", offer.price, offer.currency);
                    for address in [offer.url.as_str(), url.as_str()] {
                        pages.note_listing(address, Some(&price));
                    }
                }
```

In `ask_shops`, add a parameter `pages: Arc<crate::tools::delivery::ShopPages>` after `observer`, and `pages: Some(pages),` in the `ShopDesk { … }` it builds. In the tests' `desk(pod, turns)`, add `pages: None,`.

In `crates/scout-core/src/agent.rs`, the call becomes `crate::shops::ask_shops(d, sessions, account_id, facts, observer.clone(), pages.clone())` (`pages` being Task 2's rename).

- [ ] **Step 4: Run the tests**

Run: `cargo test -p scout-core --lib shops:: && cargo test -p scout-core --lib agent::`
Expected: all pass. If the second half of the new test finds the status is not `unverified` for a price no page wrote, read `a_variants_price_is_read_by_choosing_it_and_comes_back_verified`'s neighbours for the test that produces an unverified offer and script the pod as it does.

- [ ] **Step 5: Commit**

```bash
cargo clippy --workspace --all-targets -- -D warnings
git add crates/scout-core/src/shops.rs crates/scout-core/src/agent.rs
git commit -F - <<'EOF'
feat(core): an offer the shop desk read in a browser is a page read

The desk's verified offers went to compare_prices marked as unread:
fetch_page had not opened them, a browser had. The desk now notes an
offer a page bore out in the request's memory, with its price.
EOF
```

---

### Task 4: A pick whose page was not read is said to be one (spec step 2)

**Files:**
- Modify: `crates/scout-core/src/tools/delivery.rs` (`Looked`)
- Modify: `crates/scout-core/src/tools/prices.rs`

- [ ] **Step 1: Write the failing test**

In `crates/scout-core/src/tools/prices.rs`, in `mod tests`, after `each_offer_says_whether_its_page_was_read_and_a_price_the_page_does_not_give_is_named`:

```rust
    #[test]
    fn a_pick_whose_page_was_not_read_is_said_to_be_one_where_that_is_known() {
        let offers = || vec![offer("single", 12.0, 1, None), offer("pack", 27.0, 5, None), offer("runner-up", 13.0, 1, None)];
        let read = |titles: &[&str]| Looked {
            reads_known: true,
            pages: titles.iter().map(|t| (delivery::page_key(&Url::parse(&format!("https://shop.example/{t}")).unwrap()), None)).collect(),
            ..Looked::default()
        };
        let unread_note = |out: &Comparison| out.notes.iter().filter(|n| n.contains("was not read")).cloned().collect::<Vec<_>>();

        // The per-unit pick is the one off a search result.
        let out = compare_with(&args(offers()), &read(&["single", "runner-up"])).unwrap();
        let said = unread_note(&out);
        assert_eq!(said.len(), 1, "got: {:?}", out.notes);
        assert!(said[0].contains("\"pack\"") && !said[0].contains("\"single\""), "got: {}", said[0]);
        assert!(said[0].contains("search result"), "got: {}", said[0]);

        // Both picks: one note, naming both. A runner-up is nobody's pick.
        let out = compare_with(&args(offers()), &read(&["runner-up"])).unwrap();
        let said = unread_note(&out);
        assert_eq!(said.len(), 1);
        assert!(said[0].contains("\"single\"") && said[0].contains("\"pack\""), "got: {}", said[0]);
        let out = compare_with(&args(offers()), &read(&["single", "pack"])).unwrap();
        assert!(unread_note(&out).is_empty(), "got: {:?}", out.notes);

        // With no bulk advantage the reply has one pick, and only it is spoken of.
        let no_bulk = || vec![offer("single", 5.0, 1, None), offer("pack", 27.0, 5, None)];
        let out = compare_with(&args(no_bulk()), &read(&["single"])).unwrap();
        assert!(unread_note(&out).is_empty(), "got: {:?}", out.notes);

        // Where nobody knows what was read, nothing is said of it.
        assert!(unread_note(&compare(&args(offers())).unwrap()).is_empty());
    }
```

- [ ] **Step 2: Run it to see it fail**

Run: `cargo test -p scout-core --lib a_pick_whose_page_was_not_read`
Expected: it does not compile: no field `reads_known`.

- [ ] **Step 3: `reads_known`**

In `crates/scout-core/src/tools/delivery.rs`, in `Looked`, after `pages`:

```rust
    /// Whether `pages` is this request's memory of what was read. False
    /// where nobody kept one: a comparison with no desk, and then an
    /// address missing from `pages` says nothing of whether it was read.
    pub reads_known: bool,
```

In `crates/scout-core/src/tools/prices.rs`, the three test literals that end `pages: HashMap::new(),` each get `reads_known: false,` after it. In `ComparePricesTool::call`, after `looked.pages = desk.pages_read(&addresses);`, add `looked.reads_known = true;`.

- [ ] **Step 4: The note**

In `compare_with`, directly before the `if mixed {` block:

```rust
    // A pick is what the reply leads with. One whose page nobody read has
    // a search result's price: it may be right, and the reply says which
    // it is. `best_per_unit` is a pick only with a bulk advantage.
    if looked.reads_known {
        let mut unread: Vec<&Row> = Vec::new();
        if !best_single.page_read {
            unread.push(&best_single);
        }
        if bulk_advantage && !best_per_unit.page_read {
            unread.push(&best_per_unit);
        }
        if !unread.is_empty() {
            let named: Vec<String> = unread.iter().map(|row| format!("{:?}", row.title)).collect();
            notes.push(format!(
                "the page of {} was not read in this request: the price is a search result's and was not checked on \
                 the page — say so beside it, and do not call it confirmed",
                named.join(" and ")
            ));
        }
    }
```

- [ ] **Step 5: Run the tests**

Run: `cargo test -p scout-core --lib tools::prices`
Expected: all pass. A test that calls the tool with a desk (`compare_prices_looks_up_delivery_for_the_offers_that_state_none` and its neighbours) and counts notes exactly now sees one more, since nothing there was read by `fetch_page`: where such a test asserts `notes.len()`, add the unread note to what it expects, and where it asserts a note is absent, leave it.

- [ ] **Step 6: Commit**

```bash
cargo clippy --workspace --all-targets -- -D warnings
git add crates/scout-core/src/tools/delivery.rs crates/scout-core/src/tools/prices.rs
git commit -F - <<'EOF'
feat(core): a pick whose page was not read is said to be one by the tool

A comparison's pick could be an offer priced off a search result, and
whether the reply said so was the model's to remember. Where the request
kept a memory of the pages read, compare_prices now names the picks that
are not in it and says their price was not checked on the page.
EOF
```

---

### Task 5: A comparison whose pick is unread is sent back once (spec step 3) — GATED

**Do not start before the reading.** A week after Tasks 1 to 4 are deployed, take a backup as the script's docstring says and run `scripts/unread-pages.py <copy> --days 7`. Read the line "a pick whose page was not read: N of M". If N is fewer than one in ten of M, stop: move the board card to Done with the figures and the words "the send-back was not built". Otherwise build this task.

**Files:**
- Modify: `crates/scout-core/src/tools/delivery.rs`
- Modify: `crates/scout-core/src/tools/fetch.rs`
- Modify: `crates/scout-core/src/tools/prices.rs`
- Modify: `crates/scout-core/src/agent.rs` (the product rule)

- [ ] **Step 1: Write the failing tests**

In `crates/scout-core/src/tools/fetch.rs`, in `mod tests`, beside the test of the page budget (it loops `for i in 0..MAX_OPENS`):

```rust
    #[tokio::test]
    async fn the_requests_memory_is_told_when_no_more_pages_can_be_opened() {
        use crate::tools::delivery::ShopPages;
        let server = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(200).set_body_string("<html><body><h1>Widget</h1><p>A page of some length, with words on it.</p></body></html>")).mount(&server).await;
        let pages = std::sync::Arc::new(ShopPages::default());
        let tool = tool_with(&server, None).noting(pages.clone());

        for i in 0..MAX_OPENS {
            assert!(!pages.opens_spent(), "a page can still be opened after {i}");
            tool.call(FetchArgs { url: format!("{}/p/{i}", server.uri()) }).await.unwrap();
        }
        assert!(pages.opens_spent(), "the fifth was the last");
    }
```

In `crates/scout-core/src/tools/prices.rs`, in `mod tests`, at the end:

```rust
    /// A desk over `memory`, in a world whose shop reads well, and the
    /// tool over it.
    async fn tool_over(memory: Arc<delivery::ShopPages>) -> (ComparePricesTool, World) {
        let w = World::with_a_shop_that_reads_well().await;
        let tool = ComparePricesTool { delivery: Some(Arc::new(w.desk_with(memory))) };
        (tool, w)
    }

    fn at(address: &str, title: &str, price: f64, units: u32) -> Offer {
        Offer { url: address.to_string(), ..offer(title, price, units, Some(0.0)) }
    }

    #[tokio::test]
    async fn a_comparison_whose_pick_is_unread_is_sent_back_once_to_have_it_opened() {
        let memory = Arc::new(delivery::ShopPages::default());
        let (tool, _w) = tool_over(memory.clone()).await;
        let offers = || vec![at("https://a.example/single", "single", 12.0, 1), at("https://b.example/pack", "pack", 27.0, 5)];
        memory.note_listing("https://a.example/single", Some("12.00 EUR"));

        let sent_back = tool.call(args(offers())).await.unwrap_err().to_string();
        assert!(sent_back.contains("https://b.example/pack") && sent_back.contains("fetch_page"), "got: {sent_back}");
        assert!(!sent_back.contains("https://a.example/single"), "a page already read is not asked for: {sent_back}");
        assert!(!sent_back.contains("27"), "nothing of the ranking goes with it: {sent_back}");

        // The second call is answered, whatever was read meanwhile.
        let out = tool.call(args(offers())).await.unwrap();
        assert_eq!(out.best_per_unit.title, "pack");
        assert!(out.notes.iter().any(|n| n.contains("was not read") && n.contains("\"pack\"")), "got: {:?}", out.notes);
    }

    #[tokio::test]
    async fn a_comparison_is_not_sent_back_for_a_page_that_cannot_be_opened() {
        let offers = || vec![at("https://a.example/single", "single", 12.0, 1), at("https://b.example/pack", "pack", 27.0, 5)];

        // Every pick read: answered as it always was.
        let memory = Arc::new(delivery::ShopPages::default());
        let (tool, _w) = tool_over(memory.clone()).await;
        memory.note_listing("https://a.example/single", None);
        memory.note_listing("https://b.example/pack", None);
        let out = tool.call(args(offers())).await.unwrap();
        assert!(!out.notes.iter().any(|n| n.contains("was not read")), "got: {:?}", out.notes);

        // The unread pick's host told this request no.
        let memory = Arc::new(delivery::ShopPages::default());
        let (tool, _w) = tool_over(memory.clone()).await;
        memory.note_listing("https://a.example/single", None);
        memory.note_closed("b.example");
        assert!(tool.call(args(offers())).await.is_ok(), "a closed host's page is not asked for");

        // No page can be opened any more.
        let memory = Arc::new(delivery::ShopPages::default());
        let (tool, _w) = tool_over(memory.clone()).await;
        memory.note_opens_spent();
        assert!(tool.call(args(offers())).await.is_ok(), "with the page budget spent it answers at once");
    }
```

- [ ] **Step 2: Run them to see them fail**

Run: `cargo test -p scout-core --lib sent_back`
Expected: it does not compile: no `opens_spent`, `note_opens_spent`.

- [ ] **Step 3: The memory's two flags**

In `crates/scout-core/src/tools/delivery.rs`, in `Known`:

```rust
    /// `fetch_page` has opened its last page of this request.
    opens_spent: bool,
    /// A comparison of this request was sent back to have a pick's page
    /// opened. Once: a pick that cannot be read must still end in a reply.
    sent_back: bool,
```

In `impl ShopPages`:

```rust
    /// `fetch_page` can open no more pages in this request.
    pub fn note_opens_spent(&self) {
        self.known().opens_spent = true;
    }

    pub fn opens_spent(&self) -> bool {
        self.known().opens_spent
    }

    /// True the first time it is asked in a request, and false after:
    /// whether a comparison may be sent back.
    pub fn send_back_once(&self) -> bool {
        !std::mem::replace(&mut self.known().sent_back, true)
    }
```

In `impl DeliveryDesk`, after `pages_read`:

```rust
    /// Which of `picks` the comparison is sent back for: the addresses
    /// nobody read, on hosts that have not told this request no. None
    /// when no page can be opened any more, when the run has under
    /// `SEND_BACK_NEEDS` left, or when this request was sent back before.
    pub fn send_back_for(&self, picks: &[Url]) -> Vec<Url> {
        let mut unread: Vec<Url> = Vec::new();
        for pick in picks {
            let closed = fetch::host_key(pick).is_none_or(|host| self.shops.closed(&host));
            if !closed && self.shops.page_read(&page_key(pick)).is_none() && !unread.contains(pick) {
                unread.push(pick.clone());
            }
        }
        let short_of_time = self.observer.left().is_some_and(|left| left < SEND_BACK_NEEDS);
        if unread.is_empty() || self.shops.opens_spent() || short_of_time || !self.shops.send_back_once() {
            return Vec::new();
        }
        unread
    }
```

and beside `LOOKUP_BUDGET`:

```rust
/// What a run must have left for a comparison to be sent back: a page
/// read, a second comparison and the reply. Reasoned from a render's
/// worst case and two model turns, and not measured.
pub(crate) const SEND_BACK_NEEDS: Duration = Duration::from_secs(60);
```

- [ ] **Step 4: `fetch_page` says when it has opened its last**

In `crates/scout-core/src/tools/fetch.rs`, replace

```rust
        if self.opens.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= self.budget {
```

with

```rust
        let opened = self.opens.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if opened + 1 >= self.budget {
            if let Some(shops) = &self.shops {
                shops.note_opens_spent();
            }
        }
        if opened >= self.budget {
```

- [ ] **Step 5: The send-back**

In `crates/scout-core/src/tools/prices.rs`, in `ComparePricesTool::call`, after `let comparison = compare_with(&args, &looked)?;`:

```rust
        // A pick nobody read is opened before it is presented, once.
        let mut picks = vec![&comparison.best_single];
        if comparison.bulk_advantage {
            picks.push(&comparison.best_per_unit);
        }
        let addresses: Vec<Url> = picks.iter().filter(|row| !row.page_read).filter_map(|row| Url::parse(row.url.trim()).ok()).collect();
        let open = desk.send_back_for(&addresses);
        if !open.is_empty() {
            let named: Vec<&str> = open.iter().map(Url::as_str).collect();
            return Err(PriceCompareError(format!(
                "not compared yet: the cheapest offer's price is a search result's and its page was not read. Open {} \
                 with fetch_page, correct the offer's price, pack size and shipping from what the page says, and call \
                 compare_prices again with every offer. If the page cannot be read, call it again as it was",
                named.join(" and ")
            )));
        }
```

The `desk.count_compared` loop stays after it: a comparison sent back is not counted as compared.

- [ ] **Step 6: The product rule**

In `crates/scout-core/src/agent.rs`, in the preamble, after the sentence that ends `price with no link.`, add (keeping the line-continuation backslashes of the string as its neighbours have them):

```
When compare_prices answers that it has not compared yet and names pages to \
open, open them with fetch_page and call it again: that is one of your five \
pages well spent. A runner-up whose row says page_read: false is given with \
the words that its price was not checked on the page. \
```

- [ ] **Step 7: Run everything**

Run: `cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`
Expected: all pass. A test of `agent.rs` that counts the preamble's characters or tokens names its own limit; if it fails, the number it prints is the new one to weigh against that limit, and the four lines above are cut to what fits before the limit is raised.

- [ ] **Step 8: Commit**

```bash
git add crates/scout-core/src/tools/delivery.rs crates/scout-core/src/tools/fetch.rs crates/scout-core/src/tools/prices.rs crates/scout-core/src/agent.rs
git commit -F - <<'EOF'
feat(core): a comparison whose pick's page was not read is sent back once to open it

compare_prices answered with a pick priced off a search result and a
note saying so. It now refuses once a request, naming the pick's page
for fetch_page, and answers the second call whatever was read. A page on
a host that refused the request, a request with no page left to open and
a run short of time are answered at once, as before.
EOF
```

---

### Task 6: The documents

**Files:**
- Modify: `docs/superpowers/specs/2026-12-11-unread-picks-design.md`
- Modify: `docs/BOARD.md`
- Modify: `README.md`

- [ ] **Step 1: Bring the spec to what was built**

In the spec's table "What changes in the existing code", replace the `tools/delivery.rs` row's text with `` `ShopPages::note_listing`; `Looked::reads_known`; with the send-back, that a comparison was sent back and that `fetch_page` has opened its last page `` and the `tools/bol.rs`… row's `tools/secondhand.rs` stays as written. Under "The order to build it in", after step 0, add the line: `Step 0's count is Task 1 of docs/superpowers/plans/2026-12-11-unread-picks.md: scripts/unread-pages.py, "a pick whose page was not read".`

- [ ] **Step 2: The board**

In `docs/BOARD.md`, as the last line under `## In progress`:

```
- [ ] **A pick from a page nobody read** — spec `docs/superpowers/specs/2026-12-11-unread-picks-design.md`, plan `docs/superpowers/plans/2026-12-11-unread-picks.md`. Reported 2026-12-11: a "Best per unit" pick priced off a search result. Built: each compared row says `page_read` and names a price the page's own data does not give (`2bf5fb8`); listings from `search_bol`, the eBay and Marktplaats searches and `ask_shops` count as read; an unread pick is named in the tool's notes. Owed: a deploy, a week, then `scripts/unread-pages.py <backup> --days 7` and its line "a pick whose page was not read: N of M". One in ten or more: build the plan's Task 5, the send-back. Fewer: close this card with the figures. Known and left: two addresses of one product are two pages to `page_key`; a hit of the web search for a marketplace with no API is a snippet and counts as unread
```

- [ ] **Step 3: The README's test count**

Run: `cargo test --workspace 2>&1 | awk '/^test result/ {p += $4} END {print p}'`

In `README.md`, replace both `2,022` with that number, written with its comma.

- [ ] **Step 4: Commit**

```bash
git add docs/superpowers/specs/2026-12-11-unread-picks-design.md docs/BOARD.md README.md
git commit -F - <<'EOF'
docs(shops): an unread pick is named by the tool, and what is owed before it is sent back

The spec says what was built of it, and the board what is to be read
after a week before a comparison is sent back to open a page.
EOF
```

- [ ] **Step 5: Stop**

Deploying is the owner's word, not this plan's. Say that Tasks 1 to 4 and 6 are committed, that nothing here changes the schema, and that Task 5 waits for the reading.

---

## For `muse exec`: the waves

Muse cannot run cargo. Claude compiles, tests, lints and commits after each wave, and reviews the range at the end.

| wave | tasks, one `muse exec` each | files, none shared within a wave | Claude adds afterwards |
|---|---|---|---|
| A | 1 (script); 2 less its `agent.rs` step (searches) | `scripts/unread-pages.*`; `tools/delivery.rs`, `tools/bol.rs`, `tools/secondhand.rs` | Task 2, Step 6: the wiring and the rename in `agent.rs` |
| B | 3 less its `agent.rs` line (shop desk); 4 (the note) | `shops.rs`; `tools/delivery.rs`, `tools/prices.rs` | the `ask_shops` call in `agent.rs` |
| C | — | — | Task 6, whole |
| later, after the reading | 5 (the send-back) | `tools/delivery.rs`, `tools/fetch.rs`, `tools/prices.rs`, `agent.rs` | — |

Tasks 2 and 4 both edit `tools/delivery.rs`, which is why they are in different waves.

## Self-review

- **Spec coverage.** Step 0, the reading: Task 1 builds its count, and the gate before Task 5 is the reading. Step 1, the tools that note what they read: Tasks 2 and 3. Step 2, the note for an unread pick: Task 4. Step 3, the send-back once a request, not for a closed host, a spent page budget or a run short of time, the second call answered: Task 5. The prompt's rule: Task 5, Step 6. "A price is never corrected silently" and the disagreement note: built in `2bf5fb8`, counted by Task 1.
- **Not built, as the spec says:** the tool fetching the page itself; dropping unread offers; a memory of pages across requests.
- **Names, checked across tasks:** `note_listing(address, price)` (Tasks 2, 3, 5's tests); `pages: Option<Arc<ShopPages>>` on `BolSearchTool`, `SecondhandSearchTool`, `ShopDesk` (2, 3); `Looked::reads_known` (4); `note_opens_spent`, `opens_spent`, `send_back_once`, `send_back_for`, `SEND_BACK_NEEDS` (5); the note's words "was not read" (4, 5's tests, and not Task 1, which reads `page_read` and not the note).
- **Written against the code as read, not compiled.** The places most likely to need fitting: the bol test's two copied mocks in Task 2; the unverified half of Task 3's test; the exact-count note assertions Task 4, Step 5 warns of; and `Option::is_none_or` in Task 5, which needs Rust 1.82 (`map_or(true, …)` otherwise).
