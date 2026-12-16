# Demo order system (WebUI) design

> **Status (2026-12-16): implemented and historical design record.** The standalone `order_system/`
> crate is the shared order-entry BFF for Spot, Perpetual and Options targets. The current
> implementation and workflow reference is [`order_system/README.md`](../order_system/README.md);
> the product REST/WebSocket contract is [`API_REFERENCE.md`](./API_REFERENCE.md). This document is
> condensed from the original 2026-11-04 design (which predates ledger-only entry, perp/options
> targets and the shared React terminal); keep it for the BFF rationale, freeze-policy decisions
> and demo limits rather than as a route or test inventory.

Related: [`OPERATIONAL_CONSOLE.md`](./OPERATIONAL_CONSOLE.md),
[`MATCH_RESULTS.md`](./MATCH_RESULTS.md), [`FEE_DEDUCTION.md`](./spot/FEE_DEDUCTION.md),
[`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md), [`PERPETUAL_DESIGN.md`](./perp/PERPETUAL_DESIGN.md),
[`PERPETUAL_MVP.md`](./perp/PERPETUAL_MVP.md), [`API_REFERENCE.md`](./API_REFERENCE.md),
[`AGENTS.md`](../AGENTS.md).

## 1. Summary and current shape

The **demo order desk** at `/demo/` runs as a **separate process** from the matchengine-raft nodes
and never modifies the engine binary or its routes:

1. configure/select a product target before trading,
2. place, cancel and amend orders,
3. watch the visible order book and each order's lifecycle,
4. follow the backend's replicated event stream with a cursor and retention-gap handling,
5. inspect the freeze/settlement estimate for an order and, on ledger-enforced targets, the real
   ledger balances and positions.

The desk was originally two products on separate engines: **Spot** (`--engine`, pair-script
EUR/USD, `received` fee policy) and an optional **Perpetual** engine (`--perp-engine`, BTC/USDT,
`quote` fee policy), because one engine process trades one symbol and the two policies cannot share
a book. It is now multi-product by default:

- **Spot**: with `--ledger-addr`/`ledgerAddr`, the BFF writes `PlaceIntent`/`CancelIntent`/
  `AmendIntent` and returns `202` with the intent status URL; the dispatcher is the only engine
  writer and the ledger ingestor applies ordered events. Without a ledger it keeps the legacy
  inline gRPC-engine path.
- **Perpetual**: with `perpLedgerAddr`/`perpInstrument`/`perpTarget`, the BFF reserves
  `PlacePerpIntent`, `perp-dispatcher` writes the engine and `perp-ingestor` (or the D21 router)
  applies fills to positions. A target without `perpLedgerAddr` keeps the legacy synthetic demo
  overlay described in §6.
- **Options**: with `optionsLedgerAddr`/`optionsContract` (plus optional pricer/market-data
  addresses), the BFF reserves premium/stress margin through `PlaceOptionIntent`, returns a durable
  `202`, and serves native `/options/v1` plus the signed Binance-compatible `/eapi/v1` subset. The
  options dispatcher is the sole engine writer and the private `/private/stream` user-data stream
  is implemented.
- **Shared terminal**: the React `trading_terminal/` is the primary UI for Spot, Perpetual and
  Options; the embedded `/demo/` desk remains a dependency-free developer/demo WebUI. Both use the
  same BFF target catalog and `/demo/api/*` routes (terminal discovery uses the exchangeInfo
  documents, with `/demo/api/backends` as compatibility fallback).

The BFF talks to engines over gRPC `MatchEngineApi` (`Write`, `Read`, `Events`, `EventsStatus`,
`NodeStatus`) and to ledgers over `LedgerApi`. Browser-facing routes remain HTTP/JSON. The original
HTTP `/read`, `/metrics` and `/write` references in older sections are historical; use
`API_REFERENCE.md` and `order_system/README.md` for the current route map. `--order-entry inline`
(or per-target `orderEntry`) remains the controlled migration fallback.

The desk is a **demo and developer tool**, not a production trading terminal: same loopback/private
trust boundary as the console, with gateway-owned TLS/auth absent in the lab. The engine stays
balance-agnostic; real enforcement is the ledger's job, while the desk's freeze/margin figures are
labelled estimates unless `ledger`/`enforced` says otherwise.

## 2. Goals, non-goals and constraints (historical decisions kept)

Goals that shaped the implementation:

- demonstrate the order → write response → event log workflow in one page, including cursor paging,
  retention/gap handling and dedupe;
- show the complete resting book and parked stops on demand for debugging without forcing a
  full-book poll;
- estimate the §6.6 freeze and maker/taker settlement legs from replicated `SymbolConfig`/order
  fields so fee policy is visible;
- reuse the operational console's architecture and CSS (static dependency-free HTML/CSS/JS embedded
  in the demo binary, independent Actix listener, stable server-side schemas instead of raw
  OpenRaft internals, leader-aware client; periodic state/book reads prefer a non-leader member and
  carry the last write's log index as an apply barrier);
- keep the matching path untouched and stay usable on single-node and cluster deployments.

Non-goals and limits retained from the original design:

- public exposure, TLS, authentication or per-user authorization in the BFF;
- the engine holding accounts, balances, positions, margin, funding or liquidation;
- multi-symbol trading inside one engine — one process/cluster trades one symbol, so another
  product/symbol means another engine and backend;
- contract multipliers, inverse contracts, third-asset margin, funding, maintenance margin and
  cross/isolated position management in the legacy demo overlay; the real perp design lives in
  [`PERPETUAL_DESIGN.md`](./perp/PERPETUAL_DESIGN.md);
- historical charts, Aeron/long-term storage and replacing the operational console;
- a reset endpoint — restart with a fresh `--data-dir`.

Constraints: the engine listener is plaintext/unauthenticated by design (trusted network/loopback);
`SymbolConfig` locks once trading starts; writes and events follow the leader; `/read` structured
values are JSON strings; bounded read keys cap pages at 200 rows/levels; `/events` pages are
1–1000 with retention counters; the engine dedupes `client_order_id` in a bounded map; the engine's
console and desk share a trust model, CSP and DOM `textContent` rendering.

## 3. Why a BFF, not browser → `/write` directly?

- Writes and `/events` must reach the leader; the leader-aware client handles forwarding, retries
  and typed errors instead of duplicating that in JavaScript.
- The browser would otherwise double-parse `/read` strings and issue many requests per refresh.
- A stable `/demo/api/state` schema decouples the UI from raw `/read` keys and OpenRaft envelopes.
- The BFF enforces demo-only caps (depth/order counts), validates tickets and applies the
  `X-Demo-Action` write header check in one place.

The BFF is a small facade, not a new consensus or storage path.

## 4. Architecture and reuse

```text
browser / terminal
   │  embedded / static UI
   ▼
order_system Actix BFF
   ├── /demo/api/state, assets, book, events, freeze, orders, wallet, positions ...
   ├── leader-aware gRPC EngineGrpcClient ──► Spot / Perpetual / Options engines
   ├── leader-aware LedgerClient/PerpLedgerClient/OptionsLedgerClient ──► ledgers
   └── EventHub / AssetHub / private sockets ──► terminal + desk
```

The BFF follows leader hints and retries; periodic reads prefer non-leaders with a `min_seq`
ledger barrier or last-write `min_applied_index` barrier and fall back to the leader. State is
cached per-user/depth (at most 256 views, 1 s TTL, bounded to 200 orders and 200 stops) so one
instance shields engines from per-client polling. A write invalidates the cache. The BFF reads
paired asset/freeze data through the target catalog and serves the multi-product wallet, positions,
conditionals, transfers and event streams documented in `order_system/README.md`.

Console reuse decisions: embedded assets (`include_str!`), stable schemas, shared CSS theme and
panels/tables/chips, same CSP/no-CDN/DOM-text policy, same gateway-protected trust model. CSS
coupling remains a risk: renaming console classes requires a visual smoke test of `/demo/`.

The standalone crate at `order_system/` is never compiled into the engine. `scripts/demo-pair.sh`
starts a Spot and Perpetual engine plus the demo; `scripts/demo-perp-mvp.sh`,
`scripts/demo-local-mvp.sh` and the [MVP walkthrough](./perp/PERPETUAL_MVP.md) cover the full
multi-product stacks.

## 5. UI, state and event-tape design

The embedded desk uses the console's radio-tab pattern: **Trade** (instrument, depth ladder, open
orders/parked stops, ticket/result, recent events), **Full book** (complete order-level debug view,
manual refresh), **Events** (cursor tape/filter/detail) and **Symbol** (configuration/lock,
metadata, tick/lot, fee policy, node/event status). The terminal adds the product switcher, chart,
wallet, positions and options chain described in `order_system/README.md` and
[`OPTIONS_TRADING_UI.md`](./options/OPTIONS_TRADING_UI.md).

Key decisions retained:

- **Bounded state vs full book.** Normal polls use per-user pages and cached depth; the full book
  is loaded on demand, pages client-side and warns that large books are slow. `/demo/api/book`
  reads best-price side pages and cached depth instead of cloning the full book and reports
  `truncated` when counts exceed the page.
- **Event tape.** Follow by default, pause/reset cursor, kind/side/order filters, page sizes
  100/500/1000, persisted cursor per pair/backend, status counters and an amber gap banner when
  retention passes the cursor. Multi-page catch-up loops `next_after`; clients dedupe by event id.
  The stream is leader-aware and survives failover with the cursor intact.
- **Tickets.** Limit/market, Base/Quote volume, GTC/IOC/FOK/GTD/Day, post-only, iceberg, stop
  price, signed maker/taker rates and auto-generated UUID `client_order_id` reused on retry. Quote
  volume is disabled for icebergs/stops; a past GTD deadline returns `gtd_already_expired`; exact
  `Fixed` arithmetic is done in Rust, never float in the browser.
- **Feedback/safety.** Follower/stale/no-leader banners, typed errors, disabled submit while in
  flight, `aria-live` announcements, `X-Demo-Action` + JSON content type and origin/host checks on
  writes, no cookies/CORS/CSP violations, no URL input, no destructive reset.

## 6. Freeze preview and legacy perpetual overlay

The engine holds no freeze, so freeze/settlement figures are **demo estimates** derived from
replicated `SymbolConfig`, order fields and fee rates and labelled as such; the policy is
[`FEE_DEDUCTION.md`](./spot/FEE_DEDUCTION.md) §6.6. On ledger-enforced targets the ledger's
available/held balances are the authority and the ticket shows real `Avbl`/`Max` from
`/demo/api/assets`; a target without a ledger reports `ledger: false` and shows `ledger off`.

Estimation rules in `order_system/src/freeze.rs` (preview + estimate):

- Restable limit previews use the worse of maker/taker rates; market/IOC/FOK/stop tickets use the
  taker rate. A base-volume market preview uses the worst visible level its size can sweep plus a
  10 bps protection buffer (falling back to last trade when that side is empty); limit tickets
  never borrow a reference price.
- Reference price is order price, else stop price, else last trade (market ticket preview only).
  Quote-volume limits normalize to floor base at limit price; quote market buys floor/sells ceil
  base.
- `Received`: buy freezes ceil quote notional and withholds base fee from base delivery; sell
  freezes ceil base principal and withholds quote fee from proceeds.
- `Quote`: buy freezes ceil `Q*P*(1+rate)` and deducts fee from frozen quote; sell freezes base
  principal and withholds fee from quote proceeds.
- `Base`: buy freezes ceil quote `max(requested_quote, base*P) + base*rate*P` (base fee withheld
  from delivery; matching quote reserve released); sell uses quote collateral `max(requested_quote,
  base*P)` plus base-fee reserve, with fee withheld/acquired against it.
- Rounding is exact `Fixed` arithmetic: quote freezes round up to quote settlement precision,
  base freezes up to base lot; a zero lot does not disable precision rounding. Fees are signed
  (negative = rebate); row freeze uses remaining open volume including hidden iceberg reserve.

**Legacy synthetic perpetual overlay (targets without `perpLedgerAddr`).** It is a linear
quote-margined demo toy: buy opens long/sell opens short, orders are ordinary cash orders on a
second engine whose symbol must use `fee_asset_policy = quote` (otherwise the preview explains why
and the write route rejects before Raft), leverage is an integer 1–100 (UI offers
1/2/3/5/10/20/25/50/100, default 10), `notional = max(quote_amount, base_amount * ref)`,
`initial_margin = notional / leverage`, `fee = notional * rate`, buffer 0,
`freeze = ceil_quote(initial_margin + fee + buffer)`. Resting previews use the worse of maker/taker
rates; book rows use maker; rebate rates never reduce the freeze below initial margin. The demo
records `{product, leverage}` in process memory keyed by sequence (lost on restart; engine `Order`
has no product/leverage field). No contract multiplier, funding, PnL, liquidation, maintenance
margin, inverse contract or third-asset settlement is modelled. The real perp product uses the perp
ledger and `perp-dispatcher`/`perp-ingestor`.

## 7. Product target evolution and compatibility notes

- **Spot ledger-only handoff.** `--ledger-addr`/`ledgerAddr` reserves the freeze through
  `PlaceIntent` before the engine write; the BFF binds the returned sequence and the ingestor
  applies ordered events. A definite amend rejection releases its delta; a cancel waits for a
  terminal event. An accepted amend binds the identity carried by the engine's `Amended` event
  (same-price reduction keeps sequence; price move binds the new one). Batch placement uses one
  ledger batch, one engine `Batch` and one ledger bind batch; no-fill items finish with
  `BindAndFinish`. An idempotent retry reports the ledger's existing intent; unknown outcomes
  return `202` with `intent_id`/`status_url` instead of inviting a new key. BFF and dispatcher use
  the same deterministic engine cancel/amend keys so recovery cannot duplicate an operation;
  stale rejects cannot close a live order. A pre-intent book must be cleared before a target starts
  at the engine tail (`scripts/cancel-engine-orders.py`).
- **Perp and options targets.** `OrderSystem`/target config carries `perpLedgerAddr`/
  `perpInstrument`/`perpTarget` and options ledger/contract/pricer/market-data fields. One BFF
  process serves all three products; `spec.requireLedger` requires ledger targets in CRD mode.
  Perp/options mutations reserve intents and return the durable `202`; the product dispatcher is
  the sole engine writer and the ingestor/client projections expose positions, conditionals,
  margin, risk and transfers. The BFF's public option target id is the Binance symbol; native
  `/options/v1` reads accept `symbol=` or internal `target=` and responses/status URLs carry the
  symbol. Private data uses `/demo/api/private/stream` for spot/perp and `/private/stream` for
  options listen keys; only one private socket is open per live page. `/demo/api/private/assets`
  remains the wallet-only asset push socket.
- **Wallet/transfers.** `POST /demo/api/wallet/transfer` and `GET /demo/api/wallet/transfers`
  expose durable bridge transfers (spot↔perp, spot↔options; perp↔options are two spot-hub legs,
  rejected with `transfer_asset_mismatch` if quote assets differ). Workers complete asynchronously;
  the UI polls states/reasons. `freeze`/settlement figures remain labelled demo estimates, not
  ledger balances.

## 8. Failure handling, testing and performance (retained decisions)

Failure UX from the original design still applies: no leader → warning + typed error; follower →
banner + forwarding; symbol locked → disabled configuration; precision/tick/lot rejection → show
engine reason and keep ticket; duplicate `client_order_id` retry → original sequence/events, no
duplicates; retention gap → amber banner, never silently drop; multi-page catch-up; transport
error/timeout → retain last data and retry; leader failover → cursor survives. On ledger paths a
`202`/`pending_*` state is normal and must be polled by intent id; a rejected amend releases its
delta; a cancel stays pending until terminal.

Security/safety: same trust boundary and CSP as the console, separate opt-in process, writes
require `X-Demo-Action` + JSON, origin/host checks, no cookies/CORS, same-origin gateway must
protect `/demo/api/*`; user ids are caller-supplied in the demo BFF (production auth is a P0 gate
in `TODO.md`).

Testing/performance decisions: the separate crate is covered by its own `cargo test` / fmt / Clippy;
engine integration coverage remains the source of truth for matching/Raft. The original 47-test
count is historical; current coverage lives in `order_system` tests (ticket conversion, exact fee
rates, depth aggregation, DTO/state, freeze policy and perpetual margin cases, ledger/perp/options
order-entry round trips and API routes). Budgets/knowledge retained: assets stay dependency-free
and small; full-book loads are on-demand only; state polls are per-user bounded and cached so one
BFF shields the engine; freeze previews are debounced and use local `Fixed` arithmetic; the demo
never adds work to `apply`, matching, WAL, snapshots or Raft. Current private-hub/asset-hub
adaptive polling and socket limits are in `order_system/README.md` and `AGENTS.md`.

## 9. Implementation history and alternatives

M0 (standalone crate, state/event routes, embedded console theme, tests/smoke) and M1 (page shell,
instrument/order/stops UI, ticket, event tape, cancel/amend/symbol config) shipped; M2 polish
(canned scenarios, detail drawer, shortcuts, docs) remained optional and was superseded by the
shared React terminal work. Alternatives rejected in the original design: direct browser → engine
calls (leader/encoding/round-trip problems), routes embedded in the engine (coupling/width),
hiding a trading tab in the SRE console (mixed trust/non-goals), a React app for the demo (build
pipeline; the terminal later became its own Vite app), and a JavaScript mock (no real
Raft/event behaviour).

Open questions/history: the synthetic perpetual overlay and its process-memory leverage metadata
remain only for non-ledger targets; CSS coupling is checked visually; `/private/stream` options
support landed after the original document (the historical "not implemented yet (#49c)" note is
obsolete). See `TODO.md` for active terminal/BFF security and hardening work.
