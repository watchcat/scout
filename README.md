# Scout

**A shopping and flight researcher, on Telegram, in the browser, and as a Telegram Mini App, that doesn't make things up.**

### 🟢 [goodscout.fyi](https://goodscout.fyi) — invites are open

Scout admits people in rounds, and there is room in the current one. The site
reports the live state and hands you the link to start; if a round fills while
you are reading this, it will say so rather than send you to a door that does
not open.

You do not need to host anything to use it. The rest of this page is for
running your own.

---

Scout finds products and flights, compares real prices, and remembers what you
bought. It never buys anything — you get verified links, arithmetic done in
Rust rather than guessed at, and the purchase stays in your hands.

Ask it to fly you somewhere and a flight gets the same suspicion as a bottle of
detergent. Live fares from the airlines themselves, every connection and how
long you wait there, bags counted, the whole trip drawn on one line:

```
AMS 20:15 15.09 ✈ PVG 3h 20m ✈ HKG 20:35 16.09
```

And every price labelled by whether you can actually pay it — because "from
€180" somewhere else and €220 you can book right now are not the same number,
and putting them in one list without saying so is how a comparison lies.

Multi-city trips get built a message at a time and priced only when you say
they're done — because an offer expires in minutes and a plan doesn't, so the
only honest thing to do with a week-old itinerary is search it again.

### Trips in the browser

The web client turns that durable plan into an airport timeline. It shows every
segment and layover, keeps flight numbers and saved-fare provenance attached to
each option, and recalculates the next connection as soon as you choose another
flight. Tight connections, impossible joins, and airport changes are called out
before you continue. Download the current plan as a print-ready PDF with every
segment, saved alternative, selected flight, local time, connection check, and
fare caveat in one hand-off document. A trip is not only flights: tell Scout
"I've booked the Alfama hotel for the 12th to the 15th" and the stay lands on
the timeline in date order beside the legs, with activities and trains the
same way, each marked when it is booked and with its confirmation code.

On a day of the trip the page knows it. Today gets a row of its own in the
day rows, even inside a run of free days; the page opens on today's cards;
and a message typed from the Trips tab tells Scout which trip it came from
and what day it is, so "move the ferry to tomorrow" has a tomorrow.

Anything but a flight can be moved to another day, from **Move to…** in its
⋯ menu or, on a desktop, by dragging its chip onto another day's row. A stay
moves as a block and keeps its nights. A plan moves at once; a held item asks
first, because moving the card does not move the booking. Either way Scout
then checks the move — are you in that city that day, does it clash with
something timed, is the place open — and a problem appears as a line on the
card and a message on your phone. The check counts as one request.

Every account also has a booking address, `you@goodscout.fyi`. Give it to a
hotel or a museum shop at checkout, or forward a confirmation to it. Each
message is forwarded to your own email first, so nothing is ever only in
Scout; one that arrives from your own address is not sent back, since you
hold it already. Then it is read into a pending row on the trip it belongs
to — the one whose dates it overlaps, or a draft trip started for it.
Nothing lands on a trip until you click Add. Everything else — newsletters, mail Scout could not
read, arrivals you ignored — sits under Other mail for thirty days.

A trip is shared by a link. Anyone on it copies one from the **People** line
under the trip's title — `goodscout.fyi/join/<token>`, or a `t.me` link that
opens the Mini App when it is pressed inside Telegram. The link lasts 14 days
and admits at most 10 new people; the owner can replace it or turn it off.
Someone without a Scout account signs in on the join page, by email or
Telegram, and lands back on the trip — the link is also their invitation, so
it gives them a seat. Everyone on a trip edits it as the owner does: items,
notes, moves, flight choices, bookings pressed in from the chat. Every item
says who added it and how — *Added by Masha, via Scout* — on the page and on
the printed plan. The owner alone deletes the trip, changes its address,
manages the link and takes people off it, and can hand the trip to another
participant and stay on it as an editor.

A kept trip also has an email address of its own: `lisbon-4f9qa@goodscout.fyi`,
drawn from the trip's name, or one the owner chooses (`lisbon2026`: letters,
digits, dots and dashes). Give that one to the hotel instead of your own. Mail
to it is filed on that trip for everyone on it, forwarded to each person once
— never back to whoever sent it — and announced to each on Telegram with
**Add** and **Ignore** under it. An address that is let go — a trip address
changed, a trip deleted, a personal handle changed — is held for 90 days for
whoever let it go, so a hotel's next confirmation cannot reach a stranger who
took the name.

### Trips inside Telegram

The same trip page opens inside Telegram as a Mini App: a **Trips** button
beside the input, and an **Open <trip>** button under any reply in which Scout
changed a trip, which opens straight onto it. It is the website's own page,
not a second client — the chat is left out because the bot is the chat — so
the day rows, the notes, the ⋯ menu, flight choice and the booking address all
work the same, and it signs you in with the launch data Telegram signs rather
than asking you to log in again. Tickets and the printed plan open in your
browser through links that expire after five minutes. Telegram's own ⋯ menu
over the page gets a **Settings** entry that opens the booking address for
editing.

Send the bot your location on a trip day and it answers with what is next,
nearest first — how far, how long on foot, a map link — and says which days
have nothing on them. Share a live location and it says once, as you come
within 500 m of a place on today's plan, that you are there. Places are
geocoded the first time this asks about them and never again; a map link
pasted in an item's note with coordinates in it needs no lookup at all.

Bookings reach the chat too. When a confirmation arrives at your booking
address, the bot says what came and for which trip, with **Add** and
**Ignore** under it, so a hotel booked from the phone is on the trip without
opening anything. Mail to a trip's own address says so to everyone on the
trip, and a late press on a booking somebody else already decided says who
did. And a PDF ticket or confirmation sent to the bot is read
the same way the mailed kind is: same extraction, same pending row, same
buttons — it is not mailed back to you, since you have it already.

<p align="center">
  <img src="crates/scout-web/src/assets/trips-desktop.webp" alt="Scout trip planner on desktop: the route across the top, then a row for each day of the trip with what falls on it, a booking address in the sidebar, and each item marked held or still to book" width="900">
</p>

<p align="center">
  <img src="crates/scout-web/src/assets/trips-mobile.webp" alt="The same trip on a phone: the day rows keep their date column, and each day&apos;s items wrap beneath it" width="320">
</p>

Built in Rust with [teloxide](https://github.com/teloxide/teloxide),
[rig](https://rig.rs), DuckDB, and a deep suspicion of what language models
say about prices.

<p align="center">
  <img src="docs/img/scout-demo.gif" alt="Scout comparing prices, handling a follow-up, and streaming its progress" width="800">
</p>

Real output, unedited: every price per kilo, every link verified, and a running
commentary while it works — including the moment it catches its own wrong URL
and goes to find the right one.

---

## Why this exists

Ask any chat model to find you the cheapest detergent and it will answer
confidently. It will also invent product URLs, quote a price from a
recommendations carousel, compare a 3-pack against a single bottle, and
recommend something the shop stopped selling last March.

Scout is what's left after fixing each of those, one production failure at a
time. Every row below was a real bug reported by a real user, and every fix
is pinned by a test.

| What went wrong | What Scout does now |
|---|---|
| Four Amazon links, all fabricated. An invented `/dp/<ASIN>` looks perfectly real and always 404s. | Every link in every reply is probed before sending. Dead ones trigger a correction turn, then get struck from the text. |
| Quoted €12.99 for a bottle the page priced at €13.80 — the €12.99 came from a "related items" strip. | Prices are read from the page's **structured data** (JSON-LD, microdata, or the shop's embedded app state) for the exact URL opened — never from flattened page text. |
| **€640 for a €6.48 bottle of cola.** The shop published two JSON-LD blocks: `"6.48"` and `"648"` (cents), and we picked the wrong one. | Relative URLs resolve properly, a price written with decimals beats a bare integer, and anything exactly 100× the page's OpenGraph price is corrected. |
| Recommended a bol.com listing marked *Niet leverbaar*. The page returns HTTP 200, so nothing looked wrong. | Stock status comes from schema.org markup. Prose is ignored — that page says "Niet leverbaar" once and "In winkelwagen" seven times, all from its carousel. |
| Compared a €15 3-pack against a €35 single and called the 3-pack cheaper. | A `compare_prices` tool does the arithmetic **in Rust**: landed cost (item + shipping), price per unit, exact ranking. The model reports numbers, it doesn't compute them. |
| A user was left staring at a half-written progress message forever. | Every run is bounded — stalled stream, total runtime, wrap-up. Running out of steps produces a partial answer from what was found, never silence. |
| Sticker price ranked a €15.17 listing above a €35.25 one; shipping was €16.98 vs €2.21. | Comparisons are on **landed cost**. Offers that don't state shipping still compete, but their prices are labelled item-only. |
| Reddit's bot wall answers **HTTP 200** with a plausible shell, so it came back as a page that merely had nothing on it — and the model opened three more just like it, then stalled. | A bot check is an **error**, not content, and it tells the model to stop opening that host. Reddit threads are read through `old.reddit.com`, which serves the whole thread to a plain GET: 8 KB of interstitial becomes 69 KB with every comment. |

The theme: **the model decides what to look for, Rust decides what's true.**

---

## What it does

**Finds things**
- Conversational search with follow-ups — "only under €20", "what about second-hand?"
- Two search engines (Kagi + Perplexity) merged and deduplicated. On the same
  Dutch query their results overlapped by **2 URLs out of 20** — each finds
  small shops the other misses
- Searches in your local languages as well as English, all in one call.
  "laundry detergent" finds nothing on a Dutch shop; "wasmiddel" does
- Favourite shops, scoped by category — "always check 123schoon.nl for
  cleaning products". Small shops never rank organically, even under their
  product's exact name; a `site:` query is the only way to reach them
- Send a **photo**, get a drafted search description to edit and confirm

**Verifies things**
- Opens product pages and extracts the real link, price, seller and stock
- Pages that block plain HTTP get re-opened in **headless Chrome**, which
  clears the challenge shops like action.com put in front of them. In
  production that Chrome runs in a pod of its own, which holds no key and
  reaches nothing but the public internet
- Live APIs where they exist: eBay Browse, Marktplaats, and bol.com Catalog
  if you have an approved affiliate account — current prices, no scraping.
  Each is optional; without one, those shops still arrive through search and
  get read the same way as any other page
- Second-hand search across eBay / Marktplaats / Vinted in parallel, with
  sold and deleted listings filtered out

**Flies you places** *(optional — needs a Duffel and/or Ignav key)*
- Live fares with times, stops, flight numbers and baggage, grouped **in
  Rust** into cheapest, fastest and best balance — one to two each, never
  the same flight twice, and the balance heading is dropped when no option
  genuinely beats both extremes. Each leg draws itself on one line:
  `AMS 20:15 15.09 ✈ PVG 3h 20m ✈ HKG 20:35 16.09` — copied into the reply
  verbatim, because a model retyping departure times is a model that can get
  one wrong
- Says **where you change and how long you wait**, and shouts when a
  connection moves you between airports or the trip is two separate tickets
- `flex_days` prices a **±3 day window** in one call and reports the cheapest
  fare per day. Measured on AMS–LIS: €101 to €143 across one week
- **Two providers, merged and labelled.** Duffel sells live bookable offers;
  Ignav sells fare data that its own docs say to show as *"from $299"*. Every
  row carries its source and whether the price is bookable, and Rust says so
  loudly when an approximate fare undercuts one somebody could actually pay
- **Booking links** open the airline's own page with the flight already
  selected. The fare is re-checked at that moment, and a price that moved
  since it was quoted is reported rather than glossed over
- Scout never takes a payment or a passenger detail — there is nothing to leak

**Plans whole trips** *(same keys)*
- A **trip** is a named multi-city plan you build across as many messages as
  it takes — "Amsterdam → Lisbon on the 3rd, Lisbon → Rome on the 7th, home
  on the 12th, call it September" — and come back to tomorrow
- Undecided between a nonstop and a connection? Park **both** on the same
  segment and choose later. Extra options cost nothing: a segment is priced
  by one search, and that search returns every option sitting on it
- A trip stores the **itinerary**, never an offer. Offers expire in minutes
  and a plan outlives the conversation that made it, so finalising re-prices
  every segment from scratch rather than repeating a number from Tuesday
- Finalising also asks Duffel what the **whole itinerary costs as one
  ticket**, and shows both totals. Booking a link per segment is buying a
  ticket per segment: bags re-checked at every join, and nobody obliged to
  rebook you when a leg runs late. That difference is priced, not implied
- A flight you chose that is **no longer sold** is reported, never
  substituted. You picked a flight, not a price band
- Totals refuse rather than lie: no sum across mixed currencies, and no
  comparison between two prices quoted in different ones. A missing
  single-ticket price says it is missing — it never reads as a verdict for
  booking separately
- **A trip is not only flights.** *"I've booked the Alfama hotel for the 12th
  to the 15th"* puts the stay between the legs it belongs between; activities
  and trains land the same way. Positions are recomputed from the dates on
  every change, so the list always reads in the order you will live it.
  Finalising prices the flights and sums the rest as fixed costs — a hotel is
  never quietly treated as a segment to search

**Remembers things**
- **A conversation survives a restart.** History lives in DuckDB, not in
  memory, so a deploy or a crash no longer costs you the thread. Scout was
  restarted 24 times in 20 minutes once when Telegram's API went quiet, and
  every conversation in flight went with it. That no longer costs anything
- **The whole thread is kept.** The model is shown its last 20 messages; the
  page shows everything said. Those used to be the same thing, and a run
  with a dozen tool calls would push the earlier exchanges out of both
- **Threads, in the browser.** The web chat lists your conversations; switch
  between them and each keeps its own context, and the thread you last used
  is the one your Telegram chat continues. A thread nobody touches for two
  days is deleted — pin it from the web and it stays until you delete it
  yourself
- **You are an account, not a Telegram id.** A Telegram login is one identity
  pointing at an account, which is what will let the same purchase history,
  trips and profile answer to a web login later without a second copy of you
- **Your trips, inside Telegram.** The **Trips** button beside the input opens
  the trip page as a Mini App, on the account the bot already knows you by,
  and a reply in which Scout changed a trip carries an **Open <trip>** button
  that opens on that trip. Only Telegram Web may frame the page, only the
  Mini App pages allow it, and Telegram's own script is never loaded
- Purchase history: *"where did I buy this last time?"* — react 👍 to a
  suggestion and Scout offers to save it
- Your profile: delivery country, sizes, preferred marketplaces, languages.
  Injected into every request so it stops re-asking
- Reorder reminders for things you buy periodically, delivered in Telegram
- **Price watches.** *"Tell me when it is under €300."* Scout reads the
  page's own price there and then and says what it read, so a wrong number
  shows on day one. After that the page is read again once a day with no
  model in the loop: a fetch, the same structured-data reading every other
  price gets, and a comparison in Rust. You get exactly one message: when
  the price is at or under what you named, with the link and what it was
  when you asked; or when the page has had no price at three checks
  running; or when nothing at all could be read for seven days running,
  with the day a price was last read; or at sixty days, with the lowest
  price it read. List your watches or stop one by asking. Ten at a time,
  and only where Scout has a Telegram chat to tell you in — a watch is a
  promise to come back
- **A price behind a choice.** Some pages show a size's or a colour's
  price only after it is chosen, and give that variant no address of its
  own. For those Scout has a shop desk that opens the page in a browser,
  chooses the variant and reads what the page then shows. It signs in
  nowhere, puts nothing in a basket and types nothing personal. A price
  it reports is given as the shop's only when a page it was shown wrote
  it; one no page bore out is said to be unconfirmed. It is
  slow, about a minute a page, and costs far more than reading a page, so
  it is used for nothing else, and for now only for the admins' accounts
  (`SHOP_DESK`)
- `/stat` for usage with a text bar chart — your own numbers, or everyone's
  if you're the admin. Flight searches are counted separately, because
  those are the ones a provider bills for, and so are the model's tokens —
  input, cached and output, as the provider reported them for each run
- `/advert <text>` — admin only, announces something to everyone who has
  used the bot. It goes to the chat each person actually talks in, says who
  sent it, and reports who could not be reached

**In the browser**
- **Sign in** with the Telegram Login Widget or an email link, and it is the
  same account either way — link the other later and the two merge, history
  and all
- **The same Scout, in a page.** Ask, watch the tools run and the answer
  stream in, exactly as in Telegram. Every link is verified before it is
  shown, the same as in the chat
- **Threads.** A sidebar of your conversations: switch, rename (or ask Scout
  for a name), pin, delete. The thread you last used is the one your
  Telegram chat continues, and a thread nobody touches for two days is
  deleted unless pinned
- **Trips you can see, not just read.** Every saved itinerary has an airport
  timeline, dated segments, flight numbers, saved fares and layovers. Parked
  flight options can be selected in place, and the connection time between
  the chosen flights is recalculated immediately — including airport-change
  and tight-connection warnings. Stays, activities and trains stand in the
  same date-ordered column beside the legs, each marked when it is booked
  and with its confirmation code
- **A booking address of your own.** Every account gets `you@goodscout.fyi`.
  Give it to a hotel or a museum shop at checkout, or forward a confirmation
  to it. Each message is forwarded to your real inbox first — nothing is ever
  only in Scout — unless it arrives from your own address, which you already
  hold a copy of. Then it is read into a pending row on the trip whose dates
  it overlaps, or on a draft trip started for it. The row waits there, dashed,
  until you press Add: mail never changes an itinerary on its own. Tickets
  come with it, PDFs included. Newsletters, mail Scout could not read and
  arrivals you ignored sit under Other mail for thirty days, then go
- **Trips you plan together.** Share a trip by link — from the People line
  under its title, or a `t.me` link inside Telegram — and whoever opens it is
  on the trip, with or without an account yet: the join page signs them in
  and brings them back to it. A link lasts 14 days and admits at most 10 new
  people; the owner can replace it or turn it off. Everyone on a trip edits
  it as the owner does, every item says who added it and how, and the owner
  can hand the trip to another participant and stay on as an editor
- **An address per trip.** Every kept trip gets `<name>-<5 chars>@goodscout.fyi`,
  or one the owner chooses. Mail to it is filed on that trip for everyone on
  it, forwarded to each person once, and announced to each on Telegram. An
  address let go is held 90 days for whoever let it go
- **Your phone follows along.** A toggle sends the browser thread to your
  Telegram chat as it happens, so a question asked at a desk is answered on
  the train
- **Findable.** The site serves a robots.txt and a sitemap, the landing
  page carries a description and Open Graph tags, and `www.` is redirected
  to the apex, so a search engine sees one site and a pasted link unfurls
- **A trace behind every answer.** An admin types `/debug on` and each
  Scout reply gets a Trace button: every tool the run called, with its
  arguments, how long it took, whether it failed and what it returned, the
  flight desk's nested calls indented under it, and the run's own events —
  a cut-short run, a stripped dead link. Rows stream in while the run is
  going, and a run that failed keeps its trace. Traces are recorded for
  every run, so a bad answer from yesterday can be opened today; the newest
  300 runs are kept. `/debug` is a web command; on Telegram the word reaches
  the model

**Lets people in without a redeploy**
- **Invite rounds.** `/invite new autumn 100` opens a named round and hands
  back a `t.me` link. The first 100 people who press START are admitted;
  everyone after them is told the round is full — and put on a waitlist
- **A click is not a countable event.** Telegram never reports that a link
  was opened, so a round counts arrivals, which is the better number anyway
- `/invite status` shows every round, its seats and its state, plus how many
  people are waiting. It is the answer to *"why can this person talk to the
  bot?"*
- `/invite announce autumn` tells the waitlist a round is open, oldest first,
  so if the round is smaller than the queue the people who waited longest
  hear first. It stamps each person as it reaches them, so running it again
  retries only the ones it missed, and drops anyone who has blocked the bot
- `/kick` and `/unkick`, both reversible. A revoked seat stays spent — a
  round of 100 admits 100 people **once**, and moderation never quietly
  reopens it
- A daily request cap per invited member (`INVITE_DAILY_REQUESTS`, default
  20), so a hundred strangers cannot run up an unbounded bill. Founders are
  exempt; they are the ones paying

**Behaves itself**
- Streams progress live — which tool is running and on what — then the answer
  as it's written, all in one edited message, with the typing indicator held
  up throughout so a slow step never looks like a crash
- Sessions reset after 10 idle minutes, with an LLM check that restores
  context when you're clearly continuing the same topic — and because the
  thread is on disk, that check still works after a restart
- A group chat keeps its own thread. Your private chat and, later, the web
  app share one; a room with other people in it never merges into it
- Hard caps on searches, page opens and turns per request, so no single
  question can run away with your API budget. Asking the same route twice in
  one request is answered from memory rather than bought twice
- And a cap on runs in flight across everyone (8), so a burst of people is a
  short queue rather than a long bill. Anyone waiting is told so, and a wait
  past two minutes ends with "try again in a minute" — nothing spent
- **A paid API gets one more try.** A 429, a 5xx or a refused connection from
  Kagi, Perplexity, Duffel, Ignav, eBay, bol.com or Marktplaats is retried
  twice with a short wait, honouring `Retry-After`. A timeout is not: the
  request may have run and been billed, and a second one is a second charge
- **Nothing takes the whole bot down with it.** A panic inside one request
  used to poison the database lock and fail every request after it, with
  the health check still reporting fine. The lock recovers now, and a member
  admitted on the web is known to the Telegram gate without a restart
- **Deploys without cutting anyone off.** `scripts/deploy.sh` builds the new
  image while the old one is still serving, then hands over: the bot stops
  taking messages and finishes what it is already doing before it exits

---

## Quick start

This is for running your own instance. To use the hosted one, go to
[goodscout.fyi](https://goodscout.fyi) — there is nothing to install.

```bash
git clone https://github.com/watchcat/scout && cd scout
cp .env.example .env    # fill in the four required keys
docker compose up -d --build
```

You need four things:

1. A bot token from [@BotFather](https://t.me/BotFather)
2. Your numeric Telegram id from [@userinfobot](https://t.me/userinfobot) —
   Scout only answers people on the allowlist
3. A key for an OpenAI-shaped chat API — [MiniMax](https://www.minimax.io) by default; see the `LLM_*` variables
4. A [Kagi API key](https://kagi.com/settings?p=api) (search, paid)

Everything else is optional and makes Scout better as you add it.

Prefer to run it directly? `cargo run` — the first build takes a while, DuckDB
compiles from source.

### Configuration

| Variable | Required | Default | Purpose |
|---|---|---|---|
| `TELEGRAM_BOT_TOKEN` | **yes** | — | bot token from @BotFather |
| `TELEGRAM_WEBHOOK_URL` | no | — (poll) | `https://<domain>/telegram/webhook`: Telegram posts updates there instead of the bot asking. The k3s deployment sets it from `SCOUT_DOMAIN`; leave it unset for a local run, which Telegram cannot reach. The secret Telegram sends back is derived from the bot token |
| `ALLOWED_TELEGRAM_USER_IDS` | **yes** | — | comma-separated numeric ids |
| `SCOUT_ADMIN_USER_IDS` | no | first allowed id | who sees everyone's numbers in `/stat` and may run `/advert`, `/invite` and `/kick`; everyone else sees only their own |
| `INVITE_DAILY_REQUESTS` | no | `20` | messages per day for someone admitted through `/invite`. Founders are exempt |
| `LLM_API_KEY` | **yes** | — | the model provider's key. `MINIMAX_API_KEY` is still read when this is unset |
| `LLM_BASE_URL` | no | `https://api.minimax.io/v1` | where the OpenAI-shaped chat API lives: another provider, or a proxy of your own. `MINIMAX_BASE_URL` is still read |
| `LLM_MODEL` | no | `minimax-m3` | the model every agent runs on |
| `FLIGHT_MODEL` | no | `LLM_MODEL` | the model the flight agent runs on |
| `SIDE_LLM_MODEL` | no | — | a second model for the tool-less side calls only (titles, the continuation check, mail extraction, photo and page reading, a shop's delivery page); `/metrics` counts each call's tokens and time by model |
| `SIDE_LLM_BASE_URL` + `SIDE_LLM_API_KEY` | no | the main provider's | where that model lives, if elsewhere |
| `LLM_CONFIG` | no | — | a file of model targets, tiers and roles, for more than one provider with retry and failover between them; see `deploy/llm.example.toml`. When set, it decides every route |
| `JEV_API_KEY` | no | — | the key of the chooser a `[chooser]` in the `LLM_CONFIG` file turns on: [Jev](https://docs.typesafe.ai), asked once per run which tier of models should answer. In `shadow` its answer is only recorded. The prompt of each run — the user's message with Scout's own notes around it, or the flight desk's brief — and a little of the thread are sent to TypeSafe for it |
| `KAGI_API_KEY` | **yes** | — | search: small-retailer coverage, `site:` scoping |
| `PERPLEXITY_API_KEY` | no | — | second engine, merged with Kagi; carries the multi-language fan-out cheaply |
| `EBAY_CLIENT_ID` + `EBAY_CLIENT_SECRET` | no | — | eBay Browse API: live prices, condition, shipping |
| `EBAY_MARKETPLACE` | no | `EBAY_NL` | eBay marketplace id |
| `BOL_CLIENT_ID` + `BOL_CLIENT_SECRET` | no | — | bol.com Catalog API; needs an **approved** affiliate account, which bol.com may decline |
| `BOL_COUNTRY` | no | `NL` | `NL` or `BE` |
| `DUFFEL_API_KEY` | no | — | flight search. A `duffel_test_` key is free and returns Duffel's fake airline; a live key bills per search |
| `DUFFEL_MARKUP_RATE` | no | — | booking fee as a rate (`0.03` = 3%). Applied to quoted prices **and** the checkout, so they cannot diverge; refuses to start without `DUFFEL_LINKS_ENABLED` |
| `DUFFEL_LINKS_ENABLED` | no | `false` | Duffel gates hosted checkout on new accounts — set once they enable it |
| `IGNAV_API_KEY` | no | — | second flights provider. 1,000 free requests, then $0.002 each. Prices are approximate, not bookable, and labelled as such |
| `SECONDHAND_SITES` | no | `ebay.com,marktplaats.nl,vinted.com` | second-hand domains |
| `SCOUT_CHROME` | no | auto-detected | Chrome/Chromium for the headless fallback |
| `SCOUT_BROWSER_URL` | no | — | the browser pod, e.g. `http://scout-browser:8091`: renders are asked of it and no Chrome is started here for one. Unset, a render starts a Chrome of this process's own. Must be an http address and port alone; anything else stops the bot at start |
| `SHOP_DESK` | no | `off` | who is offered the shop desk, which reads a variant's price in a browser session: `off`, `admins` or `all`. Anything but `off` needs `SCOUT_BROWSER_URL`, and stops the bot at start without it. A page costs about 83,000 tokens and a minute |
| `SCOUT_DB_PATH` | no | `scout.duckdb` | DuckDB file |
| `SCOUT_WEB_BIND` | no | `0.0.0.0:8080` | where the website listens; the bot serves it from the same process |
| `SCOUT_SESSION_KEY` | web sign-in | — | signs session cookies; 32+ bytes. All four web variables must be set or sign-in does not mount and the site serves the public page only |
| `RESEND_API_KEY` | web sign-in | — | sends the email sign-in link |
| `SCOUT_MAIL_FROM` | web sign-in | — | the address that link comes from, unquoted |
| `SCOUT_BASE_URL` | web sign-in | — | the site's own https address, used in the link and to send plain http to https. When it is https, the bot also sets the **Trips** menu button to `<base>/tg`, the Mini App |
| `RESEND_WEBHOOK_SECRET` | inbox | — | signing secret of the `email.received` webhook that delivers mail to `/inbound/resend`; unset means no booking address |
| `NOMINATIM_EMAIL` | no | — | a contact for the geocoder's User-Agent, as Nominatim's usage policy asks. Places on a trip are looked up once each, when a location first asks about them |
| `NOMINATIM_BASE_URL` | no | `https://nominatim.openstreetmap.org` | a Nominatim of your own, if you run one |
| `RESEND_BASE_URL` | no | `https://api.resend.com` | where the Resend API lives; the worker fetches each message's body and attachments from it |
| `INBOX_DOMAIN` | no | `goodscout.fyi` | the domain the booking addresses are on; must be the one Resend receives for |

Keys are read from `.env` at runtime and never baked into the image. Memory
lives in the `scout-data` volume and survives rebuilds.

### Deploying

Three more variables live in `.env` but are read by `scripts/deploy-k3s.sh`
rather than by the bot:

| Variable | Purpose |
|---|---|
| `SCOUT_DOMAIN` | the hostname the ingress and its certificate are issued for |
| `SCOUT_ACME_EMAIL` | where Let's Encrypt sends expiry warnings |
| `SCOUT_SSH` | the node to build on and ship to, e.g. `root@203.0.113.4` |

The ingress also answers on `www.<SCOUT_DOMAIN>`, and that name needs an A
record at the DNS provider **before** the first deploy that carries it:
cert-manager proves ownership by serving an HTTP-01 challenge on the name,
so a `www` that does not resolve fails the `scout-www-tls` certificate and
each retry counts against Let's Encrypt's rate limit.

The booking address needs three things in Resend and one in DNS. Add
`goodscout.fyi` as a receiving domain in Resend and copy the MX record it
shows into Porkbun — the docs do not print the record, the dashboard does,
and the sending domain `send.goodscout.fyi` is unaffected. Create a webhook
for `email.received` pointing at `https://goodscout.fyi/inbound/resend`. Put
its signing secret into `.env` as `RESEND_WEBHOOK_SECRET` and deploy. Until
then the inbox is off and the Trips tab shows no address.

The script runs here and **builds there**, because this repository is
developed on arm64 and the server is x86_64 — emulating the DuckDB C++
compile locally takes hours rather than minutes. The source crosses as
`git archive HEAD`, so a deploy refuses to run with uncommitted changes and
nothing untracked can reach the image.

A deploy ends by asking the pod which commit it runs, and fails when the
answer is not the one it deployed. The image build names the commit
(`--build-arg SCOUT_COMMIT`) and the binary says it on its metrics page,
`scout_build_info{commit="<commit>"} 1`, read from the node like the rest of
that page (`scripts/metrics.sh scout_build_info`); the site itself does not
say which commit runs. An image's name alone proves nothing: a build of a
commit older than the node's last build used to compile nothing and leave
that build's binary under the new name. A rollback to a commit without
`scripts/shipped.sh` runs that commit's script and Dockerfile, which
neither check nor guard against this: safe while its image is still on the
node, and the old trap again if it has to be built.

**`.env` cannot be `source`d.** Values are unquoted, so a line like
`SCOUT_MAIL_FROM=Scout <scout@example.com>` is a redirect to bash. The
script never sources it — it pipes it to `kubectl create secret
--from-env-file` — but a shell that wants these three should extract them,
not source the file:

```bash
export SCOUT_DOMAIN="$(grep -m1 '^SCOUT_DOMAIN=' .env | cut -d= -f2-)"
```

`.env` is the single source of truth for secrets, and it is split three ways
on the way in. `AWS_*` and `RESTIC_*` go to a separate Secret that only the
backup CronJob reads, so the bot cannot reach the credentials that could
delete every backup. These three deploy variables go into neither Secret —
they configure the ingress, the issuer and the script itself, and nothing in
the bot reads them. Everything else becomes the bot's own environment.

The rule for anything added to the file: if the running bot does not read it,
it should not be in the bot's Secret. That process fetches arbitrary web
pages and feeds them to a language model, so its environment is worth
keeping small.

The model routes are a file and not a secret. When there is a
`deploy/llm.toml` (copy `deploy/llm.example.toml`; git ignores yours), the
deploy ships it as the `scout-llm` ConfigMap, mounted in the pod at
`/etc/scout`, and restarts the pod when the file changed. Scout reads it
only when `.env` says `LLM_CONFIG=/etc/scout/llm.toml`. No key goes in the
file: each target, and the chooser, names the `.env` variable its key is in,
and that key reaches the pod with the rest of the bot's Secret. Deploy a
file together with a build that knows everything in it: a build that meets a
table it does not know, a `[chooser]` before the chooser existed, refuses to
start.

Rendering those pages in headless Chromium happens in neither of those
places. The deploy runs a second pod from the same image, `scout-browser`
(`deploy/k8s/browser.yaml`), and Scout asks it for every render. It gets no
Secret, no service-account token and no database, and its root cannot be
written. Its NetworkPolicy lets in Scout's pod alone. It lets out DNS, and
TCP to the public internet with every private, link-local and multicast range
excepted. The node's own addresses are excepted too: they are read from the
node at each deploy and written nowhere. `scripts/check-browser-fence.sh`
proves it in two phases. The first runs once the browser pod is up and before
Scout's new pod is: it asks for each thing the pod must not reach from inside
the pod, and again, as a control, from a pod no policy holds. It checks what
the pod holds and renders a page in it. The deploy fails when the browser pod
reaches what it should not, or, where the check must be proved, when the
control could not reach it either; a browser pod this deploy changed is then
rolled back. The second runs after Scout's rollout: Scout's pod asks the
browser pod for a render, and Scout's own start-up line must say it renders
through it.

`scripts/deploy-k3s.sh` takes **no database backup**. DuckDB is
single-writer, so the only consistent copy comes from `/backup`, an admin
command inside the running bot. Take one before anything that changes
data.

---

## How it works

```
Telegram ──► bot.rs ─────┐
Browser  ──► scout-web ──┴► core ──► rig agent ──────► 15 tools + the flight desk
                │                                    │
                │  streams progress + answer         ├─ search_web        Kagi + Perplexity, merged
                │  back into one edited message      ├─ search_secondhand eBay / Marktplaats / Vinted
                │                                    ├─ search_bol        bol.com catalogue *
                ▼                                    ├─ fetch_page        + headless-Chrome fallback
        link verification                            ├─ compare_prices    deterministic, in Rust
        (nothing dead ships)                         ├─ query_purchases   ─┐
                                                     ├─ record_purchase    ├─ DuckDB
                                                     ├─ remember_fact      │
                                                     ├─ forget_fact       ─┘
                                                     ├─ reminders (create/list/cancel)
                                                     ├─ price watches (watch/list/stop)
                                                     ├─ ask_shops *    ──► one browser session a page, in the browser pod
                                                     └─ ask_flights *  ──► flight agent ──► 13 tools
                                                                             ├─ search_flights    Duffel + Ignav, merged
                                                                             ├─ flight_booking_links  airline pages, pre-filled
                                                                             ├─ create_booking_link   Duffel hosted checkout
                                                                             ├─ add / update / drop segment,
                                                                             │  add / choose option, add item, show, delete
                                                                             │  a named multi-city plan
                                                                             └─ finalise_trip     re-prices it all

        * registered only when its credentials are set — bol.com needs an
          approved affiliate account, and they do reject applications;
          Duffel and Ignav both hand out free keys, though Duffel gates
          hosted checkout until they enable it for you
```

Mail arrives on a path of its own, and it never meets an agent that holds a
tool:

```
Resend ──► POST /inbound/resend ──► inbox worker ───────► extractor ──► arrival
 MX for     signature over the      forwards it to you,   one model     waits on a trip
 the apex   raw bytes; the hook     fetches the body      call, no      until you press
            carries no body         and the PDFs          tools         Add
```

The extractor is the only thing that ever reads a stranger's email, it is
built without a single tool, and its answer is parsed as fields and checked
one by one — a date that is not a date, a kind that is not one of the four,
and the booking is downgraded rather than shown with holes. An instruction
buried in a confirmation therefore has nothing to act on and nowhere to act:
the only way onto an itinerary is a click on the page.

The flight agent is a second rig agent with its own prompt, called by the
first as one tool. It sees only the brief the main agent writes, and it
answers with findings — the real tool outputs — plus the rules for
presenting them, generated in Rust from what it actually did. A shopping
question never carries a word about flights; a flight question carries only
the rules its findings need. The same wrapper (`specialist.rs`) is how a
trip builder, a hotel agent and an experience agent will be added.

Every model call, from either agent, the wrap-up or one of the six
tool-less side calls, goes through one gateway inside `scout-core`
(`src/llm/`):

```
 who asks                      the gateway (scout-core, src/llm/)             providers

                    ┌──────────────────────────────────────────────────┐
 main agent ───────►│ chooser     main and the flight desk only:       │
 flight desk ──────►│  (optional) which tier should this run go to?    ├──► Jev (TypeSafe)
                    │             one try, one second                  │
 wrap-up ──────────►│     │                                            │
 six side calls ───►│     ▼                                            │
  title, extract,   │ routes      role ─► tier ─► its targets in order │
  photo, page, …    │     │                                            │
                    │     ▼       for each target, until one answers:  │
                    │ breaker     skipped 30 s to 5 min while failing  │
                    │ retry       twice more on a 429, a 5xx, a refusal├──► target 1  model A, provider X
                    │ failover    on to the next, until the first      ├──► target 2  model B, provider Y
                    │     │       chunk has been handed on             ├──► target 3  model C, provider Y
                    │     ▼                                            │
                    │ recorder    one row per target tried             │
                    └─────┬────────────────────────────────────────────┘
                          ├─► DuckDB    model_calls, model_choices (90 days)
                          └─► /metrics  scout_model_*
```

A target is one model at one provider. A call moves to the role's next
target until its first chunk has been handed on, and a run then stays on the
target that answered. Each target tried leaves a row in `model_calls` (role,
provider, model, how it ended, tries, time to first chunk, tokens, cost at
list price; kept 90 days) and a count under `scout_model_*` on the metrics
page.

A side call asked the same question twice is not asked of a model the
second time. The answer to a PDF's page, a booking's extraction, a photo
and a shop's delivery page is kept in `model_answers` under a hash of the
call, its tier, the preamble and the whole prompt, and given again: a
page and an extraction for a day, which covers the three tries a mail
gets; a delivery page for a week; a photo for thirty days. An answer is
kept only once its caller could read it, an extraction only when it
found a booking, and a delivery page only when it settled what the shop
charges, so a reply that was not the JSON asked for, or a file
sent again after nothing was found in it, is asked again. A hit is a row
in `model_calls` that says `cached` and how many tokens it saved, and a
count in `scout_model_answer_cache_total`.

With only the `LLM_*` variables set, each role has a single target and the
gateway retries it. `LLM_CONFIG` names a file that says more: targets with
their prices, tiers that order them, and which tier each role starts on and
falls back to (`deploy/llm.example.toml`). The file is checked whole when
Scout starts, and Scout does not start on one it cannot serve every role
from.

The same file can turn on a chooser. [Jev](https://docs.typesafe.ai),
TypeSafe's decision model, is asked which tier a run should go to: once per
run for the main agent, once per brief for the flight desk, never for a side
call or the wrap-up. It gets one try and one second. In `shadow` it is asked
in the background and its answer is only written down, in `model_choices`
and `scout_model_choices_total`; in `on` the run goes to the tier it picked
when it was sure enough and in time, and to the role's own tier otherwise.
Measured against the real API: 0.2 s an answer, about $0.000017 each.

The agent chooses tools; the tools enforce the rules. Page budgets, search
budgets, dead-link probes, price extraction and the price maths all live in
Rust, where they can be tested — `cargo test` runs **1,930 tests** with HTTP
mocked via wiremock and DuckDB on temp files. No network, no API keys, no
flakiness. The schema migration that moved every table onto account ids was
rehearsed against a copy of the live database before it ran on the real one,
and the row counts were compared either side.

That middle arrow is a crate boundary, not a convention. Scout is a cargo
workspace, and four of its crates are that picture:

```
scout-core       36,000 lines  the agent, the tools, the database — everything
                               that answers a question, and nothing that knows
                               who asked
scout-telegram    3,100 lines  teloxide, streaming into one edited message,
                               chunking, flood control, delivery
scout-api           500 lines  the events core emits and a channel renders,
                               so the two cannot disagree about what one is
scout-web        12,200 lines  the website and the browser chat: sign-in, the
                               thread list, streaming into the page, the
                               inbound webhook and the mail worker
```

A fifth, `scout-browser`, is the browser pod. Scout's renders run there:
`POST /render` is scout-core's own renderer, the one-shot `--dump-dom` that
used to run in Scout's pod, behind the same check on the address and the same
two slots. It also drives a shop's page over HTTP, for the shop desk
(`ask_shops`, `scout-core`'s `shops.rs`). A session is opened on one page, in a Chrome of
its own behind the same guard as the render's, and each of six actions
answers with the page as an outline. The rules: one shop a session, nothing
personal typed, no checkout, no sign-in, no downloads; three at once, 25
actions, 180 seconds, and over when the shop says no. The pod serves those
sessions too, to the shop desk alone. Run anywhere else, `cargo run -p
scout-browser` listens on loopback and nowhere else unless told what fences
it. Its own documentation says what it keeps to and where each number came
from.

`scout-core` does not export its store. The adapter cannot open a database,
run a query, or name the type that would let it — writing
`scout_core::store::Store` in the Telegram crate is `error[E0603]`, checked by
the compiler on every build rather than by whoever reviews the diff.

Drawing that line found a bug the old shape was hiding: acknowledging a
delivered reminder took only its id, and ids are sequential — so once a
second channel exists, one channel could advance another's reminder, and the
person waiting would simply never be reminded, with nothing logged anywhere,
because an advance looks the same whoever asked for it.

That is what makes the second front end cheap. A web app talks to the same
core, and neither side can reach around the other, because the crate graph
will not compile it.

Roughly 52,000 lines of Rust across 72 focused modules, plus 2,800 lines
of JavaScript in the browser client.

---

## Honest limitations

- **Curated marketplaces.** eBay, bol.com, Marktplaats and Vinted are wired in
  deliberately; everything else arrives through general web search. Excellent
  for NL/EU, thinner elsewhere.
- **Some of those APIs are gated.** eBay and bol.com both want developer or
  affiliate accounts, and bol.com turns applications down. Each integration
  is optional and Scout runs fine without it — the shop just goes back to
  being an ordinary page found by search and read for its structured data.
- **Flight prices are quotes, not seats.** A Duffel offer expires minutes
  after it is made, so a fare Scout quoted is a fare that *was* available.
  Ignav's are weaker still — approximate by its own documentation, which is
  why they are labelled rather than merged in silently. Scout never books, and
  never repeats a price from earlier in the conversation; it searches again.
  Airport codes are the model's job, so a wrong one is a wrong answer rather
  than a silent one.
- **A range is one search per day.** Scout prices a range one day at a
  time, so ±3 days is the ceiling; the big sites answer month views from
  caches of indicative fares, which is a different and less honest product.
  Duffel prices one day per search. Ignav's pricing page now lists a
  cheapest-dates search over up to 31 dates as one request, which Scout does
  not use yet.
- **A finalised trip hands out links unevenly.** Ignav segments resolve to
  real sellers; Duffel segments give you the airline and the flight numbers
  and nothing to click, because Duffel gates hosted checkout until they
  enable it for an account. The single-ticket comparison is Duffel-only
  because Scout asks Ignav only for one-ways and round trips. Ignav's
  pricing page lists multi-city search too, without saying whether that is
  one ticket, and Scout does not use it. Without a Duffel key that
  half of finalising simply says it could not be done, which is deliberately
  not the same as saying separate booking won.
- **Not every wall falls.** Headless Chrome clears Cloudflare on some shops and
  not others. When a page can't be verified, Scout says so rather than
  guessing.
- **A shop that lies convincingly wins.** If a page publishes only a
  bare-integer cents price with nothing to cross-check, Scout reports that
  number instead of inventing a division.
- **The shop desk reads what a page writes, not what it means.** A price
  it reports is checked for being written on a page of its session, and a
  variant for being named there. Nothing checks that the two belong
  together: a page that shows another size's price beside the one chosen
  can be misread, which is why the answer names the variant, the link and
  the minute. A shop that refuses automated browsers is not read at all;
  Scout does not work around a bot check.
- **A watch reads the page's own number, once a day.** The price watched
  is the one the page's structured data states for that exact address. If
  a shop writes a "from" price there, another seller's, or an amount that
  needs a discount switched on, that is the number compared — which is why
  the first answer names the price it read, and beside it the amount the
  page strikes through where there is one. A sale that comes and goes
  inside a day can be missed. A day the shop refuses Scout's request, or
  the request fails, says nothing about the page and is not held against
  it; a week of such days ends the watch, with a message that says the
  page could not be read and when a price last was. An address can come to
  show another product, a discontinued one redirecting to its accessory,
  and the price there is read as the watched one: when the name differs
  from the name the watch began with, the message says what the page now
  calls it and asks you to check. Stock is not watched, only the price: a
  hit on a page whose data says out of stock is sent, and says so. And a
  watch tells you; it never buys.
- **An invite link only works on an empty chat.** Telegram delivers a deep
  link's payload through the START button, and START only appears to someone
  who has never messaged the bot. So a link is right for a public post and
  wrong for anyone already in a conversation — including everyone on the
  waitlist, since being turned away is itself a message. That is why
  `/invite announce` sends the join *command* (`/start autumn`, tap to copy)
  rather than a link, and why a dead round's link stays dead: codes do not
  carry between rounds.
- **A booking address reads; it never acts.** A confirmation Scout misreads
  is a pending row with the wrong date, which you refuse — not an itinerary
  that changed behind you. A PDF with no text in it — printed to PDF as
  shapes, or scanned — is drawn and read from its pictures, three pages at
  most and a model call each; an image that is not a PDF arrives attached
  and unread. Mail to an address nobody holds is dropped without a bounce,
  because answering would tell a stranger which addresses exist, and an
  address you let go is held rather than forwarded. Raw messages are
  deleted after thirty days; what you added to a trip stays.
- **Sharing is all or nothing.** Everyone on a trip can change everything on
  it; there are no read-only guests. What somebody added stays when they
  leave or are taken off. A link admits at most ten people and lasts
  fourteen days; a trip is passed on only to someone already on it.
- **Threads expire, and only the web can pin.** A conversation untouched
  for 48 hours is deleted, in every scope. The pin that exempts one lives in
  the browser's sidebar; there is no Telegram command for it yet. History
  that was trimmed before the full log landed is gone for good.
- **Invited, not isolated.** Conversation state, purchase memory and `/stat`
  are scoped per account — but everyone admitted shares one process, one
  database file and one API budget. Rounds bound how many people there are
  and the daily cap bounds each of them; neither bounds what a single
  question can cost.
- **Costs real money.** Kagi bills per query, the model provider per token, and each
  flight search is billed by whichever provider answered it. Budgets are
  capped per request: 15 search queries, 5 page opens, 20 model turns, and
  flight searches that start at 4 and grow with what you actually asked for —
  a ±3 day window is seven searches because Scout prices a range one day at
  a time, and finalising an N-segment trip is N+1. Parking extra options on
  a segment adds nothing, because they are all priced by the one search that
  segment was going to cost anyway. Measured in November 2026: a flight
  search over a flexible window costs about **8 to 9 cents** at list prices,
  about two-thirds of it the two flight providers, and the flight desk spent
  its whole search allowance on every flexible search
  (`docs/how-flight-search-works.md`, section 7.9).
- **A chooser sends what you asked to a third party.** With a `[chooser]`
  in the routes file, in `shadow` as much as in `on`, each run's prompt goes
  to TypeSafe: the message with the notes Scout's channel put around it, or
  the flight desk's brief, which can repeat what the profile says, and up to
  four earlier turns, cut short. Never the system prompt or a tool's result.
  Without the table nothing is sent. It has been run in `shadow` only; no
  run has yet gone where Jev said.
- **Failover is between targets you configured.** One provider and one
  model, the default, gets retries and nothing else. A run that has begun
  answering on one target does not move to another mid-answer.
- **A kept answer is not asked again.** A page read wrongly is read the
  same for a day, and a photo described wrongly for thirty, unless its
  caption changes. Kept answers hold what was read, a page's text or a
  booking, with no account beside them, in the same database as the mail
  they came from.

---

## Development

```bash
cargo test --workspace      # 1004 tests across four crates, no network
node --test 'crates/scout-web/src/*.test.mjs'  # the chat client's own tests
cargo clippy --workspace --all-targets  # clean
cargo sweep --maxsize 15000 # target/ back under 15 GB (it reached 50); the next build refills what it needs
RUST_LOG=debug cargo run    # verbose logs
docker compose logs -f      # what the bot is doing right now
scripts/deploy.sh           # compose: test, build, drain, hand over
scripts/deploy-k3s.sh       # production: build on the node, apply, wait
scripts/deploy-k3s.sh --dry-run # show the plan, change nothing
scripts/check-render-chromium.sh # the renderer's live tests and the sessions' tests, against the image's Chromium
scripts/check-browser-fence.sh <tag> # the browser pod's fence, proved from inside it (the deploy runs it)
python3 scripts/build-airports.py airports.csv # the airport names the trip page shows, from OurAirports
```

What is being worked on, what is next and what is waiting lives in
[`docs/BOARD.md`](docs/BOARD.md), one line per card; the design docs and
plans under `docs/superpowers/` carry the detail.

A handful of tests are `#[ignore]`d because they call the real APIs. They are
how the local-time trap, the USD-instead-of-EUR default and a booking lookup
that rejects its own market parameter were all found — each after a mocked
test had happily asserted the opposite:

```bash
cargo test -- --ignored --nocapture   # needs the relevant keys in .env
```

The renderer's ignored tests want a real Chrome and no keys. They say what a
page can do from inside a render — send UDP round the proxy, read the
machine's addresses, have Chrome load ahead — and what a render cut short
leaves behind. On a laptop they run against the laptop's Chrome, which is not
the one production runs: `scripts/check-render-chromium.sh` builds them
beside the image's Chromium and runs them there, and with `--on-node` on the
node a deploy builds on.

Docker builds use BuildKit cache mounts: a code change rebuilds in **~20s**, a
dependency change in ~5s, because Cargo's registry and `target/` survive layer
invalidation. Only a cold cache pays the full compile.

---

## License

[MIT](LICENSE) — do what you like with it.

The airport names in `crates/scout-web/src/airports.json` come from
[OurAirports](https://ourairports.com/data/), whose data is in the public
domain.
