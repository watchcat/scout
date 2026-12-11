# No pick from a page nobody read — design

## Purpose

On 2026-12-11 a reply named a "Best per unit" pick, a 5-pack of candles
at EUR 27.00 on amazon.nl, and said in the same breath that the price was
"from the listing's search snippet; I did not open the page". The pick was
`compare_prices`' own: the tool ranks every offer it is handed, and
nothing in an offer says where its price came from.

A price off a search result can be stale, another seller's, or another
pack's. It may still be right, and most offers are of this kind: of 187
offered addresses in sixty days of traces, 109 were never asked of
`fetch_page`, 60 of them shops' pages
(`docs/2026-11-18-unread-pages.md`). So an unread offer is not dropped.
What changes is that it is not a **pick** until its page has been looked
at.

## What is there today

| what | where |
|---|---|
| The prompt forbids an offer whose url is "a search result you did not read". The model does it all the same, and says so | `agent.rs`, the product rule |
| `compare_prices` ranks every offer; `best_single` and `best_per_unit` are chosen from all of them | `tools/prices.rs`, `compare_with` |
| Since step 1 (this branch): each row has `page_read`, true when `fetch_page` read that address in this request, and `page_price`, what the page's own data gave. A page price that differs from the offered one is a note. Nothing is ranked differently | `tools/prices.rs`, `tools/delivery.rs` (`ShopPages::note_read`, `page_key`), `tools/fetch.rs` (`remember`) |
| `fetch_page` opens five pages a request, repeats free | `tools/fetch.rs`, `MAX_OPENS` |
| The delivery desk already reads pages for a comparison without the model asking: four new shops a request, 45 s in all | `tools/delivery.rs`, `NEW_SHOPS_PER_REQUEST`, `LOOKUP_BUDGET` |
| A wall is an error from `fetch_page`, and its host is closed for the request | `tools/fetch.rs`, `unreadable`; `ShopPages::closed` |

## Decisions

| question | decision |
|---|---|
| Who opens the unread pick's page | The model, told to by the tool. The tool does not fetch it itself: a product page is 6,000 characters the model has to read to find a pack size, and `fetch_page` is where the walls, the render and the page budget already are |
| What the tool returns when a pick is unread | An error, not a comparison: "open these pages with fetch_page, then call compare_prices again with what they say". At most two addresses, the two picks |
| How often | Once a request. A second call is answered whatever was read: a loop that cannot read a page must still end in a reply |
| When the page cannot be read | The offer stays in the comparison and may be the pick, marked: the row says `page_read: false`, and a note says its price is a search result's and could not be checked, to be said in the reply. A closed host is known before asking, so its offers never trigger the error |
| What counts as read | `fetch_page` read that address in this request; or the offer came from a tool whose data is the shop's own: `ask_shops` (a browser read it), `search_bol`, and the eBay and Marktplaats searches. Those tools note their addresses in the request's memory as `fetch_page` does |
| A page read whose own data gives a price | The step 1 note stays: a difference is named. The tool does not replace the offered price with the page's: the offer may be a pack the page's data does not describe |
| Offers that are not picks | Left as they are, read or not. Runners-up from `rows` keep their `page_read` mark, and the prompt says to mark an unread one in the reply |

## How a comparison flows

```
compare_prices(offers)
   │
   ├─ rank as today ──► best_single, best_per_unit
   │
   ├─ is either pick unread, on a host not closed,
   │  and has this request not been sent back before?
   │        │
   │        ├─ no ──► the comparison, as today
   │        │
   │        └─ yes ─► error: "open <url> [and <url>] with fetch_page,
   │                  then compare again". Remembered: sent back once.
   │
   └─ (second call) rank again with what was read; an unread pick
      is now a pick with a note
```

The error is `PriceCompareError`, which the model already receives as a
tool's words. It names the addresses and nothing else of the ranking, so
the model cannot answer from a comparison it was refused.

## What it costs

One more model turn in a comparison whose pick is unread, and one or two
of the five page opens. A request that has spent its opens is not sent
back: the tool asks the page budget first (a count `fetch_page` shares
through the request's memory), and with none left it answers at once,
marked. So is a run with too little time left; the tool is given the
run's deadline as the desks are.

How many comparisons this touches is not known. The traces say 60 of 187
offered addresses were unread shop pages; they do not say how often a
pick was one. Step 1's `page_read` is in every trace from its deploy on,
so a week of it says how often before this is built.

## Truthfulness rules

- A pick whose page was not read is never presented without saying so.
  The note is the tool's, not left to the prompt.
- A price is never corrected silently. Where the page disagrees, both
  figures are in the notes.
- "Read" means read in this request. A page read last week is not read.

## What changes in the existing code

| where | change |
|---|---|
| `tools/prices.rs` | The send-back in `ComparePricesTool::call`, after ranking; the note for an unread pick that stays; tests |
| `tools/delivery.rs` | `ShopPages::note_listing`; `Looked::reads_known`; with the send-back, that a comparison was sent back and that `fetch_page` has opened its last page |
| `tools/fetch.rs` | Tells the memory its opens as it spends them |
| `tools/bol.rs`, `tools/secondhand.rs`, `shops.rs` | Each notes the addresses it returns as read, with their prices |
| `agent.rs` | The product rule says what to do with the error, and to mark an unread runner-up |

No schema change and no new configuration.

## Testing

- A pick that is unread sends the comparison back once, naming its
  address; the second call answers.
- A pick on a closed host, a request with no opens left, and a run
  short of time are answered at once, with the note.
- An offer from `search_bol`, the second-hand search or `ask_shops` is
  read without `fetch_page`.
- Both picks unread names two addresses; the same address once.
- With every pick read, the tool answers as it does today, to the
  letter.

## The order to build it in

0. Read a week of traces after step 1: how often a pick is unread, and
   how often the step 1 note fires. If a pick is unread in fewer than
   one comparison in ten, build only the note and not the send-back.
   Step 0's count is Task 1 of
   `docs/superpowers/plans/2026-12-11-unread-picks.md`:
   `scripts/unread-pages.py`, "a pick whose page was not read".
1. The marketplace tools and `ask_shops` note what they read.
2. The note for an unread pick, with no send-back.
3. The send-back, once a request.

## What is not known

- Whether the model opens the page when told to, or answers without
  comparing again. The prompt rule it already breaks is of the same
  kind; an error from a tool has been obeyed more reliably than a rule
  in the prompt, which is why this is an error.
- amazon.nl, where the reported case was, often refuses a plain
  request. If its pages mostly cannot be read, its offers end as marked
  picks and the reply is as it was on 2026-12-11, but said by the tool.
- Two addresses of one product (`/dp/X` and `/name/dp/X`) are two pages
  to `page_key`. An offer under one, read under the other, is unread.
