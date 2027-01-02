# 🖥️ Trading terminal

> **Shared UI:** one SPA with **Spots / Perpetuals / Delivery / Options / Grid / Wallet** pages for
> the [services](../README.md#three-services-one-platform).

An exchange-style spot, perpetual, **inverse delivery futures** and options trading terminal for the
matchengine fleet: order book, trade tape, candlestick chart, order ticket,
ledger wallet, collateral bridge, chain-first option workspace and positions
panels, deployed to the OrbStack cluster as a static React SPA behind nginx.

**Delivery futures V1 is implemented.** The **Delivery** tab (`?view=delivery`) trades inverse
COIN-M quarterly contracts with base-coin collateral and no funding. The contract selector shows
the current/next-quarter alias and delivery date (`BTCUSD_QUARTER · 2026-12-25`), the header keeps
the tabs and selector separate at narrow desktop widths, and the contract strip shows contract
type/phase, expiry countdown, expiry/last-trade/settlement timestamps, contract multiplier, margin
asset and mark/basis. The ticket works in integer contracts with isolated leverage, base-coin
IM/MM and fee/hold estimates, reduce-only, conditionals and durable 202 orders; the Positions and
Orders panels reuse the derivative layout and show inverse entry/margin/liquidation/mark. The
Wallet page adds a **Delivery** account selector and spot↔delivery base-coin bridge.

**Options V1 is implemented.** The chain-first options mode lives in this
SPA: an underlying/expiry strip, strike filters, a two-sided call/put chain, an option
margin/leverage ticket with payoff, and positions/open orders/history/exercise/transactions. See
[`docs/options/OPTIONS_TRADING_UI.md`](../docs/options/OPTIONS_TRADING_UI.md) and the
[interactive wireframe](../docs/options/options-terminal-wireframe.html). The chain is windowed for
hundreds of strikes, the chart/book tab streams the selected contract, and the mobile layout uses
a trade bottom sheet. The private options user-data stream (`/private/stream`) is implemented; the
strategy builder/IV surface (UI-4) is implemented in the **Strategy & IV** workspace tab with
presets, custom legs, multi-leg payoff/breakevens and a live smile/wireframe surface.

**One public and one private socket.** The SPA keeps a single `/md/ws` for every product's market
data (the optional `/mdopt/ws` options-cell fallback is the only exception) and a single private
socket at a time: the desk's `/api/v1/private/stream` (balances plus
match events) on Spots/Perpetuals, the options listen-key `/private/stream` on Options, or the
wallet's `/api/v1/private/stream` on its perp target when the desk stream is not mounted (the
connect `SNAPSHOT` and AssetHub frames push perp + shared spot balances while `ACCOUNT_UPDATE`
patches positions/risk; `/api/v1/private/assets` remains the BFF balance push route). A 2 s
`LiveTabProvider` lease elects one visible/interacted browser tab; background tabs release the
lease and close both sockets, and a stale claim is taken over after 6 s. `data-live-tab` and
`data-private-sockets` expose the state for diagnostics.

The private WebSocket `SNAPSHOT` is the terminal's initial user-state read: it carries assets,
own open orders/stops with freeze economics and the user-scoped perp/delivery account block (no
node, engine book, catalog or routing internals). Live changes then arrive as normalized
`executionReport` (spot) or `ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` frames; `patchDeskStateOrder`,
`patchDeskAccountState` and the SNAPSHOT handler update open orders, account, positions, mark,
instrument risk and account risk in place. The SPA never calls `/api/v1/state` or
`/api/v1/backends`; focused user-scoped REST reads (`openOrders`/`perp/account`) run only for
explicit writes/errors, a one-shot disconnected fallback and bounded reconciliation. For a perp
target the pushed asset frame includes the shared spot escrow balances as `spot_balances`, so the
collateral bridge does not poll `/api/v1/assets` either. The options `SNAPSHOT` carries a
bounded 50-order recent window and the history tab clamps its live preview to the same window;
opening the tab loads one 100-row page from `/options/v1/orders?underlying=…` and appends older
cursor pages only on explicit **Load more** clicks, capped at 5 pages / 500 loaded rows so the
table and DOM stay bounded. Live rows overlay only the loaded range (older snapshot rows beyond
the page boundary stay hidden), the status line shows loaded/recent counts with
loading/loading-more/error/retry states, CSV export contains the currently loaded rows, and
retired contracts' symbols/terms resolve through `/options/v1/contracts?underlying=…`. Private
sockets share a per-user connection cap and close a slow consumer with `1013`.

**First-run star gate.** The SPA opens with a dialog that invites the visitor to star
[`raymondshe/matchengine-raft`](https://github.com/raymondshe/matchengine-raft) on GitHub, but it is
non-blocking: **Skip for now — continue to demo** persists `matchengine-terminal-starred = skip`
alongside an explicit "I've starred it" acknowledgement. GitHub does not expose star verification
from a public browser session without OAuth, so the gate is an optional local acknowledgement
rather than a server-side check.

**Trader UX and accessibility (2026-12-17).** The header has a notification centre (fills,
partial fills, cancels, rejects, expiries, triggers, transfers, options orders/transfers) with
unread count, history, clear and optional sound; the ticket result banner follows live private
order state. Notifications are partitioned by `(userId, account)` (`spot`/`perp`/`options`/`wallet`):
switching user or product hides other buckets without destroying them, every row/panel carries
its user and account label, and mark-read/Clear act only on the active account bucket. Repeated
amend broadcasts coalesce into one row per client order id (even across sequence changes),
partial fills coalesce and upgrade into one fill row per order, duplicate fills are ignored, and
transfer updates advance one row per transfer id. Internal target ids never leak into notification
copy: spot/perp use display labels (`GBP/USD`, `BTC/USDT Perp`), options use the public contract
symbol, and cancel/reject reasons map to typed copy (`fok_unfillable`, `post_only_would_cross`,
`stop_would_trigger`, `amend_would_cross`, `self_trade_prevented`, `invalid_order`,
`insufficient_collateral`); a reasonless cancel says `Order cancelled` without the perp
mark-band phrase, and the options page emits one fill notification per order instead of a
duplicate "submitted" + "filled" pair. The Orders panel includes per-user Trade/Order History sourced from the BFF history
endpoints (role, fee asset/amount, realized PnL, symbol, filters, cursor pagination, CSV) and keeps
the raw engine stream as a collapsed debug disclosure. Trade history renders newest-first by
intake time (then trade id and order id), matching the BFF time cursor. History is request-based,
not live: it loads on opening the History view or changing target/tab/date filters and otherwise
refreshes only when the user clicks **Refresh** (or a trimmed live-event resync bumps the history
version), so active trading never polls history in the background. The ten-column history tables
size to their content inside a horizontal scroll wrapper instead of the orders table's six fixed
column tracks. Tickets reset per product/target/user and
show a review-before-post summary; spot Mid snaps via exact decimal helpers; perp conditionals
support limit or market-at-trigger, TP/SL move/ROE helpers, OCO pair cancel-on-trigger and edit;
options keep expiry/ticket/lifecycle phase in sync with intrinsic IV as `n/a` and `<0.01x` tiny
leverage. Responsive CSS removes the 980 px desktop floor (single-column narrow layout, mobile
options bottom sheet), and a hotkey sheet (`?`, Alt+1–4, Alt+B/S), quick 25/50/75/100% buttons,
skip link, page headings, labelled inputs, aria-live/status banners and focus-visible styles are
present. Operational telemetry (frame count, engine address, feed source, raw book notes) sits
behind the Debug toggle/`?debug=1`, and user-facing errors/time formats go through shared
formatters (local dates/times, consistent separators and humanized error copy). The 2026-12-22
`#60s` slice adds chart MA/EMA/BOLL/VWAP overlays (enabled indicators persist in `localStorage`),
a crosshair OHLCV legend, mark/index lines, fullscreen and 30m views, and a recent-bars data-table
alternative; options add direct contract search and per-underlying favorite strikes with a
favorites-only chain filter; the wallet adds a persisted hide-zero-balances toggle and copy buttons
for transfer IDs. Chart drawings/alerts, multi-layout/named workspaces, localization and the
remaining `#60s` backlog stay open.

**Keyboard and accessibility semantics (#64m).** Both call/put bid and ask price cells in the
options chain are semantic buttons in a roving `role="grid"` tab stop: arrow keys move between
calls, puts and rows (skipping unavailable/non-trading cells), Home/End reach the row edges,
Enter/Space selects that exact contract side and price, B/S buy or sell the focused call/put
contract, and C/P select the call or put mark for that strike. Workspace, options-bottom, orders,
chart interval, expiry, history and IV tablists expose `role="tab"`/`aria-selected`/`aria-controls`
with one roving tab stop, arrow-key switching and labelled tabpanels. Charts and SVGs are focusable
with detailed keyboard/screen-reader summaries; the main chart's Data overlay moves focus into the
table and restores it on close, and the options chart adds a collapsible data table. The mobile
spot/perp and options sheets are inert while closed, focus their close control on open, and restore
focus to their Trade trigger on close; the notification popover moves focus inside, closes on
Escape/Close and returns focus to the bell. Fill, partial-fill, cancel, reject and expiry outcomes
are announced in a polite live region even when the popover is closed. Visible text is at least
11 px and mobile interactive targets are at least 44×44 px (including favorite strikes, order-book
levels, modals and sheet controls); order-book rows show explicit ASK/BID tags and chart legends
show Up/Down/Flat alongside color so buy/sell state never relies on red/green alone.

![Spot trading terminal with order book, trade tape and live candles](../docs/spot/trading-terminal-spot.png)

The screenshot is the live OrbStack lab at
`http://terminal.match-eu-1.example/`: the spot GBP/USD page with the order
book, recent trades and the `1s` chart view. The `1m`/`5m`/… views and the
`HISTORY 500` header load up to 500 windows from the TDengine-backed
`GET /md/klines` endpoint (see `../docs/trading-terminal-history.png`); the bars
are lab/demo data, not exchange history.

## 🏗️ Architecture — frontend/backend separation

This is a **pure frontend project**: React + TypeScript with its own
`package.json` and Vite build. There is no Rust here, no crate dependency, and
the build is never embedded into a Rust binary. The terminal is a third client
of the existing engine-adjacent services (market data, order BFF, options
ledger/pricer) and shares only their wire contracts:

| Concern | Backend | Contract |
| --- | --- | --- |
| Market data | `market_data_system` (global terminal service) | Exchange-style WebSocket: `SUBSCRIBE`/`UNSUBSCRIBE`/`LIST_SUBSCRIPTIONS`, `bookTicker`, `trade` (last 50 cached prints on subscribe, then live), `depthSnapshot` + `depthUpdate` (contiguous `U`/`u`), `kline_1s`/`kline_1m`, `status`, `resync`; `GET /info` and `GET /ready` remain service/ops and discovery endpoints and are not polled by the SPA |
| Order entry | `order_system` BFF | `GET /api/v3/exchangeInfo`, `/fapi/v1/exchangeInfo`, `/eapi/v1/exchangeInfo`, `/delivery/v1/contracts` for public discovery; `GET /api/v3/openOrders` / `/fapi/v1/openOrders`, `/api/v1/perp/account`, `/api/v1/wallet/transfers` for scoped reads/reconciliation; `POST /api/v1/orders`, `/api/v1/orders/cancel`, `/api/v1/orders/amend`, `/api/v1/perp/conditional`, `/api/v1/wallet/transfer`, `/api/v1/freeze` — every POST carries `X-Demo-Action: submit` |
| Spot/perp private data | `order_system` BFF | `/api/v1/private/stream?target=…&user_id=…` multiplexes `assets`, match `events` and normalized frames on one socket (the wallet reuses it for pushed perp + shared spot balances and `ACCOUNT_UPDATE` position/risk); `/api/v1/private/assets` remains the standalone balance push route; `/api/v1/assets` and `/api/v1/events` remain REST fallbacks |
| Options | `order_system` BFF + `options-pricer` | `GET /options/v1/contract`, `/chain`, `/mark`, `/state`, `/orders`, `/overview`, `/margin/quote`; `POST /options/v1/orders`; `DELETE /options/v1/orders/{id}`; private `/private/stream`; public `/eapi/v1/depth`, `/trades`, `/klines` |
| Delivery futures | `order_system` BFF + delivery ledger/mark workers | `GET /delivery/v1/contracts` for public discovery; shared `/api/v1/perp/account`, `/fapi/v1/openOrders`, `/api/v1/orders*`, conditionals, `/api/v1/wallet/transfer` and `/api/v1/private/stream` for user-scoped account/entry updates; engine book/tape over the shared `/md/ws` |
| Options book | global market-data service | the selected contract's `bookTicker`/`depth`/`trade`/`kline_*` streams ride the shared `/md/ws`; `/mdopt/ws` is only a fallback for a deployment whose global feed does not cover the contract, otherwise the page reads BFF `/eapi/v1/depth|trades` |

The browser never talks to the matching engine directly; the order path is
terminal → nginx → order-system BFF → engine. The BFF's same-origin
(`Origin` host) guard stays intact because the terminal proxies
same-origin instead of using CORS.

### Deployment plumbing only

`nginx/default.conf.template` serves the static SPA and reverse-proxies
same-origin:

- `/md/ws`, `/md/stream`, `/md/*` → the global market-data service (spot, perp and the
  selected option contract share this socket)
- `/mdopt/ws`, `/mdopt/stream`, `/mdopt/*` → an optional dedicated options-cell feed, used only
  when the global feed does not advertise the contract
- `/private/stream` → the options listen-key user-data WebSocket on the order-system BFF
- `/api/v1/private/stream`, `/api/v1/private/(assets|events)` → the desk and wallet private
  push sockets on the order-system BFF (WebSocket upgrade headers are preserved)
- `/api/v1/*`, `/api/v3/*`, `/fapi/v1/*`, `/delivery/v1/*`, `/options/v1/*` and `/eapi/v1/*` → the order-system BFF
- `Host $host` is preserved so the BFF's `X-Demo-Action`/Origin check passes.

Upstreams resolve at request time through `resolver ${DNS_UPSTREAM}` (the
cluster DNS ClusterIP injected by the manifest), so the terminal pod can start
before or after either backend.

Access logs are error-only: the nginx template maps `$status` so successful
API and market-data polls are not logged, while 4xx/5xx responses remain
visible and `/healthz` stays silent. The lab's automated makers poll the desk
at roughly 100 requests/second, which previously rotated the terminal pod's
log several times per hour and obscured operational warnings.

## ♻️ Reused logic

The client logic is ported from the two existing WebUIs rather than
reinvented:

- `src/lib/feed.ts` — socket + control frames + symbol switching from
  `market_data_system/web/app.js`
- `src/lib/book.ts` — the snapshot/diff assembler (`U <= lastUpdateId + 1 <= u`,
  gap → stale until resync) from the same page
- `src/lib/desk.ts` — the order-desk REST client (`fetchJSON`/`postJSON`,
  ticket bodies)
- `src/lib/options.ts` — options chain/contract/mark/state/order/margin
  client, including the durable 202 intent and cancel path
- `src/lib/optionTicket.ts` — pure option deep-link parsing, positive-price
  seeding, nearest-ATM selection, tick snapping, reduce-only position
  availability, mark-staleness resolution and the reduce-only Close seed,
  covered by `tests/options.test.ts`
- `src/hooks/useMediaQuery.ts` — shared reactive breakpoint hook used by the
  compact mobile chain and options layout (#64h)
- `src/lib/optionsStrategy.ts` — pure strategy presets, multi-leg expiry payoff,
  breakevens, max profit/loss and IV-surface grouping, covered by
  `tests/optionsStrategy.test.ts`
- `src/lib/socket.ts` — close/lifecycle helpers: it defers `close()` on a CONNECTING socket
  until it opens, enforces one registered private socket per page and exposes the diagnostic
  `data-private-sockets` state.
- `src/hooks/usePrivateFeed.ts` — the desk's one private socket; applies the connect `SNAPSHOT`
  assets plus later AssetHub `assets` frames (including shared `spot_balances`), multiplexes
  `events` and normalized frames, patches `ACCOUNT_UPDATE` for the wallet, resumes from the event
  cursor after a reconnect and keeps the REST assets read only as a disconnected fallback.
- `src/hooks/useOptionsPrivateStream.ts` — the options listen-key private socket; a `SNAPSHOT`
  frame seeds the ledger-wide overview and later `OVERVIEW_PATCH` frames apply only changed
  sections, so a fill or cancel does not resend every order and position. The 5 s/30 s REST reads
  are fallback only; pending collateral transfers additionally reconcile the overview at 1 s
  until the bridge reaches a terminal state (#64k).
- `src/hooks/useLiveTab.tsx` — the cross-tab 2 s lease; only the visible/interacted tab keeps the
  public and private feeds, with a 6 s stale-claim takeover and an explicit **Use here** takeover
  from the inactive-tab notice (#64j).
- `src/lib/persistence.ts` / `src/lib/session.ts` — safe `localStorage` helpers for user id, last
  view, market, chart interval and view filters, plus URL session canonicalization: the active
  `user_id` is mirrored into the query (replacing stale values), leaving Options strips
  `underlying`, `expiry`, `contract` and `tab` from spot/perp/wallet URLs and an explicit
  `?view=` wins over the `/options` pathname on reload (#64j).
- `src/hooks/` — the desk state sync (initial/after-write/reconnect; no 1 s poll), debounced
  freeze preview (250 ms), options catalog chain built from exchangeInfo terms with one bulk
  snapshot per underlying (capped legacy per-target fallback, bounded 1→2→5→15→30 s jittered
  retry/circuit breaker, last-good rows and a degraded chip/banner; the REST BBO/mark/IV/Greeks/
  stress/volume/OI projection is merged into catalog rows and WebSocket marks are live overrides),
  selected-contract market feed (shared `/md/ws` keyed by stable feed/contract identity, coalesced
  wanted-set diffs, and `/eapi/v1/depth`+`/trades` fallback after 1.8 s without a depth frame). The
  terminal consumes the change-only `optionMarkPrice@batch` stream when advertised (one frame when
  any mark changes) and falls back to the legacy per-contract stream; it does not poll the BFF
  `/options/v1/mark` endpoint. Open-interest frames accept both payload spellings and replay the
  cached expiry batch. `bookTicker` without an `e` field is recognized for both spot/perp and
  options, and the ladder distinguishes waiting depth, BBO-only, empty and stale states. The legacy
  1.2 s `useOptionsOrders` hook is not mounted; the options history comes from the private-stream
  overview and on-demand `/options/v1/orders` reads. The options chain re-seeds only when the target
  structure or the BFF `chain_revision` (LiveContract family revision) changes; a
  `close_only`/`settling` target shows a banner and blocks new risk. For spot symbols carrying
  `marketHours` (for example SPYI/USD), a session strip below the header shows the current market
  status, regular session hours, next open/close countdown, and a holiday/early-close calendar, while
  a closed session disables the ticket with the next-open banner. `MarketFeedProvider` loads the
  three exchange-style `exchangeInfo` discovery documents once (and on tab visibility, at the next
  market-hours boundary, or after a `target_closed` rejection) and shares targets plus feed symbols
  with `useDesk`; there is no periodic `/md/info`, `/md/ready` or a target-phase endpoint poll. Live per-symbol readiness comes
  from the public `/md/ws` `status` frame (and requires a depth snapshot when no status frame is
  present). `feed_pending` is allowed alongside `trading`/`listed`/`ready` to match the BFF. A
  blocked spot market disables the Buy/Sell side tabs and ticket with a “Trading unavailable /
  close-only” banner, and `target_closed` rejections refresh the catalog and show humanized copy
  (`src/lib/marketPhase.ts`, `src/lib/deskErrors.ts`).

The terminal uses the standard exchange trade-page layout (book+tape left, chart over
order tabs center, ticket right), cumulative depth bars on a ladder anchored
on the spread, amend via a form and ticket `Max` described below. Trade views contain no
embedded wallet panel: every wallet surface lives on the separate **General wallet** tab, one
card per product — **Spot wallet**, **Perpetual wallet** (wallet balance, available, margin used,
unrealized PnL and balances), **Delivery wallet** (inverse base-coin collateral and unrealized
PnL) and **Options wallet** (premium/stress-margin collateral) — plus perp risk/funding,
the cross-account transfer form, filterable history, perp and delivery positions and the
all-accounts table. Each product card links directly into the transfer form prefilled from or
to that account. Order-book snapshots carry up to 20 levels per side
(engine `--market-data-depth` default 20) and the ladder renders the deeper
levels when the book has them.

**Responsive layout (#64h).** At 1440 px the fixed side columns keep the
book and wallet tables inside their panels (fixed-layout compact
tables, wrapped book controls). On phones (`<= 767 px`) the app is a full-height
shell with internally scrolling views and 44×44 px touch targets: the header
keeps a compact last/Bid/Ask/Spread line; spot and perp tickets move into a
bottom sheet opened from an in-flow **Trade** bar, with an untruncated
horizontally scrollable order table and a 44 px close button; options switch to
a five-column compact chain (Call Bid/Ask | centered Strike | Put Bid/Ask) with
48 px rows and an in-flow Trade bar above a bottom sheet (never overlapping the
Exercise history/Transactions tabs); the options bottom tabs wrap into two
rows instead of a 550 px horizontal rail. Viewport/no-overlap assertions cover
1440×900 and 390×844 layouts. #64m then raised every visible text style to at
least 11 px and phone targets to 44×44 px, including the favorite strike star
and order-book levels.

**Session, multi-tab and build updates (#64j).** User id, last page view,
selected spot/perp market, chart interval, order-book precision/Total mode,
trade-tape filters, wallet history filters and options Around-ATM/strike-range
filters persist in `localStorage`; options underlying/expiry/contract/tab stay in
the URL. Reloads and the build-update Reload button therefore keep the session
rather than falling back to user 1. `watchForNewBuild` only reports a changed
hashed bundle: the terminal shows a "new terminal build is available" banner
with **Reload** / **Later** actions instead of silently reloading mid-session.
A tab that does not own the `LiveTabProvider` lease renders the same standing-by
panel for every view — spots, perps, wallet and options — showing the persisted
user id and a **Use here** takeover button, never an empty placeholder ticket or
default user 1. The active trading user id is mirrored into the URL `user_id`
query and stale values are replaced on load/switch, so the address bar always
matches the header input. Leaving Options strips its query parameters from
spot/perp/wallet URLs, and an explicit `?view=` takes precedence over the
`/options` pathname.

**Push-first wallet and on-demand options margin (#64k).** The Wallet page reuses the desk
private stream on its perp target: the connect `SNAPSHOT`/AssetHub asset frames push perp
collateral plus shared spot `spot_balances`, and `ACCOUNT_UPDATE` frames patch positions, mark
and account risk without a 3 s `/api/v1/assets`/`/api/v1/wallet/transfers` loop; the wallet's
private-stream `SNAPSHOT` also seeds the selected perp account in place of the old state read.
Options collateral and merged transfer history are read on initial paint, on tab visibility and
a 30 s idle reconciliation; while any bridge leg is pending the page polls transfers at 1 s and
refreshes the affected perp/spot/options assets on the Pending→Completed/Failed transition. The
wallet notice tracks the same transition, and the options Add margin panel derives its transfer
badge from the live overview/polled transfer state and refreshes the spot USD source balance on
completion. On the options page spot USD is fetched on demand when the margin panel opens or
switches to deposit and after completion (no 5 s background poll), and margin quotes are on
demand (inputs or **Refresh quote**) with submit-time stale-risk retry instead of a 4 s
background refresh; passive live ask/bid seed ticks keep the existing quote and submit re-quotes if
the displayed price moved. Bridge intermediate `*_applied` stages stay Pending until the ledger's
terminal `complete`/`failed` state, so transfer badges, notices and balances never report Completed
early.

### Wallet and ticket balances

The desk's balances arrive over `/api/v1/private/stream` (the first `assets` frame is the
snapshot, later frames only on change); the options page opens `/private/stream` with a listen key
from `POST /options/v1/private/listen-key` and applies its `SNAPSHOT` frames. If either socket is
unavailable the page falls back to `GET /api/v1/assets` or `/options/v1/overview`. For a spot
target the BFF aggregates every spot-ledger asset code advertised by the target catalog — the
selected pair plus bridge collateral advertised by perp/options targets, for example USDT and USD —
so the Wallet spot card shows the full spot account instead of only one pair. `enforced` stays
false for a symbol without `ledgerAddr`, so the ticket says `ledger off` and does not offer `Max`;
the wallet balances are still real ledger accounts. Rows are exchange-style
`Total / Free / Locked` (`free` = ledger available, `locked` = held for orders). Transfer surfaces
validate against the exact source balance, floor Max to asset precision, map technical leg states
and plain-text 4xx errors, and show filterable/paginated history with CSV export.

The ticket adds the `Avbl` line for the asset the order spends (quote
for a buy, base for a sell) and a `Max` button. `Max` floors to the symbol's
`base_lot` for base-volume orders (and to the quote asset precision for
quote-volume orders), so the value always passes the engine's tick/lot check.
On a symbol that is not ledger-enforced, such as GBP/USD, the wallet still
shows the selected pair plus the enforced pair while the ticket shows
`ledger off`. When the private raw-event tail is trimmed, the terminal refreshes
user-scoped REST state and reloads the History tab's trade/order tables from the
PostgreSQL-backed `allOrders`/`myTrades` endpoints instead of pausing for new
events; the raw event stream is kept as a live-tail debug view.

![General wallet page with spot and perp balances, margin ratio, ADL rank and spot↔perp transfers](../docs/trading-terminal-wallet.png)

### Perpetual mode

An exchange-style contract strip above the chart consumes
`<symbol>@markPrice@1s` from the market-data service and the 5-minute klines
from `/md/klines`: **Mark Price**, **Index Price**, funding rate with a live
countdown to `T`, **24h Change**, **24h High/Low**, **24h USDT volume** and
replicated **Open Interest** (base × mark). The ticket adds the isolated
account's **margin balance**, **maintenance margin** and **margin ratio**, and
the order book has a tick-based **precision** selector. The chart draws a
dashed `Mark` price line and offers `1s/1m/5m/15m/1H/4H/1D` intervals; the
Positions tab shows symbol, size, entry, mark, uPnL, ROE, margin and
liquidation price with a reduce-only **Close**. The values are public
stream/history data; the terminal never calls the private `perp-mark` HTTP
API. The mark/index feed reaches the market-data service over NATS
(`<prefix>.mark.<instrument>`, with the mark HTTP API only as its fallback),
and the same service projects exchange-shaped `/md/fapi/v1/premiumIndex`,
`/md/fapi/v1/markPriceKlines` and `/md/fapi/v1/indexPriceKlines` from the
durable TDengine tick history. The strip appears only for a perpetual target.

![Perpetual trading terminal with the mark/index strip, order book and positions](../docs/perp/trading-terminal-perp.png)

The capture is the shared terminal on `btcusdt-perp`: public mark/index from
`/md/ws`, the maker ladder, the 1m chart with the dashed mark line, and the
isolated margin/positions panel.


The market selector lists every market-data symbol and matches it to the order
desk target with the same id. When that target's `product` is `perpetual`, the
terminal switches to the isolated perp layout:

- a `PERP` badge and `isolated` pair metadata in the header;
- leverage (1–20x), long/short ticket sides, base-volume-only amount and a
  **Reduce-only** toggle that closes/reduces a position without reserving new
  initial margin;
- limit and IOC/FOK/GTD limit orders plus market orders; stop, iceberg and
  quote-volume tickets are rejected before the dispatcher;
- the ledger-backed **Collateral bridge** in the wallet (deposit/withdraw plus
  recent transfer state) and a **Positions** tab with size, entry, mark,
  unrealized PnL, margin and liquidation price;
- durable pending intents are polled through `/api/v1/orders/{id}` so the
  ticket reports `Open`/`Filled`/`Rejected` after the dispatcher writes and the
  ingestor applies the engine event.

Perp `Avbl`/`Max` use quote collateral and leverage; a reduce-only `Max` uses
the opposite position size. Unrealized PnL uses the replicated mark checkpoint
published by the perp mark service; if no fresh mark is available the table
shows `—` and the position's realized PnL/margin/liquidation price remain
authoritative.

The feed book is market-data-fed; the BFF state sync is only for orders and
positions. Balances and match events arrive over the private socket.

The local V1 MVP starts a BTC/USDT perp engine, market-data WebSocket service,
the spot and perp ledgers, dispatcher, ingestor, bridge and BFF with
[`scripts/demo-perp-mvp.sh`](../scripts/demo-perp-mvp.sh). Run the terminal
against it with:

```sh
cd trading_terminal
TERMINAL_MD_UPSTREAM=http://127.0.0.1:24800 \
TERMINAL_DESK_UPSTREAM=http://127.0.0.1:24500 \
npm run dev -- --port 24600
```

### Delivery futures mode

The **Delivery** page (`?view=delivery`) is a client of the delivery targets in the shared BFF
catalog. Each target maps to a `delivery` product and an inverse contract; the catalog carries
the contract id/target, expiry, last-trade and settlement timestamps, `currentQuarter`/
`nextQuarter` type, display alias and multiplier:

- the contract selector lists each delivery target with its alias and UTC delivery date
  (`BTCUSD_QUARTER · 2026-12-25`, `BTCUSD_NEXT_QUARTER · 2027-03-26`, same for ETH) rather than a
  plain pair, while the header tabs compact badges/help/debug at narrow widths so tabs and the
  selector do not overlap;
- the contract strip (`DeliveryInfoBar`) shows contract alias/id, quarter type, lifecycle phase
  and trading status, countdown to expiry, expiry/last-trade/settlement timestamps, contract
  multiplier, base-coin margin asset and live mark/index/basis when the market-data feed is
  present;
- the ticket places integer contract quantities with isolated leverage, shows base-coin initial
  and maintenance margin, worst-case fee and hold, supports reduce-only and conditional TP/SL, and
  displays a `DELIVERY` derivative badge; limit/IOC/FOK/market shapes are validated against the
  replicated contract tick/step/min/max. Durable intents poll through `/api/v1/orders/{id}` and
  report Open/Filled/Rejected after the dispatcher binds and ingestor applies the fill;
- positions/orders reuse the perp workspace projected from the delivery ledger (inverse entry,
  mark, uPnL, margin, liquidation price, realized PnL) and a close-only/settling/expired contract
  disables new risk while allowing reduction where the ledger permits it;
- the Wallet page has a **Delivery** account selector for the per-cell collateral asset, shows
  delivery collateral and open positions, and routes base-coin deposits/withdrawals through the
  spot escrow bridge (`account: "delivery"`); direct delivery↔perp/options transfers are
  intentionally blocked and show the transfer-to-spot hint.

The OrbStack quickstart serves the page at `http://127.0.0.1:8080/?view=delivery` with BTC and ETH
current/next-quarter contracts, one packed supervisor engine shard and the per-cell delivery
worker supervisors.

![Live OrbStack delivery futures terminal with date-qualified BTC/ETH contracts, contract strip, inverse ticket and positions](../docs/delivery/trading-terminal-delivery.png)

*Live BTC/USD and ETH/USD delivery futures terminal on the OrbStack quickstart: date-qualified contract selector, phase/expiry/mark strip, inverse contract ticket, positions/orders and the Delivery wallet bridge.*

### Options mode

The **Options** page (`?view=options`, deep-linked as
`?view=options&underlying=QQQ&expiry=…&contract=…`) is a pure client of the
order-system options BFF and the off-ledger pricer. Option API symbols follow
`UNDERLYING-YYMMDD-STRIKE-C|P` (for example `QQQ-261225-500-C`); the lowercase
engine/CR symbol is internal and the manager displays the same canonical label:

- the underlying strip shows the index price, ATM IV, expiry and a live
  countdown; every live expiry remains in the expiry strip and a fresh page
  defaults to the nearest expiry containing a `trading` contract while still
  allowing listed/pending expiries to be inspected. Non-trading expiry tabs
  are clearly marked (`Pending`/`CloseOnly`/`ExpiryHalt`/etc.), their price
  cells are not clickable, and selecting them shows a blocking lifecycle
  banner with the ticket disabled and no margin-quote request (#64b); the
  catalog/chain/ticket preserve `status`, `tradingStatus` and cutoff metadata,
  and the server rejects non-trading quotes/intents before intent creation;
  expiry tabs and the Around-ATM/strike-range filters are applied in the
  browser, with the **All** view applying the ±N Around-ATM window per expiry
  so every expiry stays reachable and each expiry keeps its own ATM marker
  (#64g);
- the two-sided chain puts calls left of the sticky strike and puts right;
  an ask click selects **Buy**, a bid click selects **Sell**, and the ATM row
  keeps the accent marker. Initial load waits for the live underlying mark
  before selecting the nearest ATM call (deep links and row clicks still
  resolve immediately), then seeds the first positive ask/mark and keeps the
  untouched price synced until the user edits it; mark staleness is shared
  with the header so `mark live` and a stale ticket cannot contradict (#64g);
- the ticket quotes stress margin from
  `GET /options/v1/margin/quote` before submitting, shows IM/MM/effective
  leverage/max contracts and the quote age for a write, keeps quotes on demand
  (inputs or **Refresh quote**) instead of background polling, hides the margin
  block for a buy, draws the expiry payoff
  and polls the durable `202` intent until the dispatcher binds it. A
  reduce-only close quote presents **No new margin** (opening-short IM/MM/
  leverage are hidden), stops and clears polling once the position closes, and
  stale result/seed banners clear on contract or expiry changes (#64g). If the
  ledger still rejects a submit with `options_stale_risk`, the ticket
  re-quotes and retries the submit once, then shows an actionable "review and
  submit once more" message if the fresh quote also expired;
- the bottom panel merges per-contract positions across the cell and shows
  open orders, order history, expiry settlement/exercise records and USD
  collateral transfers. Close pre-fills the reduce-only opposite side; cancel
  writes a replicated `CancelOptionIntent`. The **Chain / Chart & book** tabs
  keep the ticket in place: the chart draws the selected contract's candles
  (service klines plus tape-derived bars) or a live underlying-price line, and
  the book/tape use the selected contract's streams on the shared `/md/ws`.
  `/mdopt/ws` is used only when the global feed does not advertise the
  contract; otherwise the page reads the public BFF `/eapi/v1/depth|trades`
  until discovery catches up. The same REST reads take over after 1.8 s without
  a WebSocket depth snapshot and yield back once one arrives. The selected
  chain row is patched from the live BBO so the ticket reacts before any chain
  read.
- the **Strategy & IV** tab adds preset multi-leg structures (long call/put,
  bull/bear spreads, straddle, strangle, iron condor) and a manual leg picker.
  Legs are editable, can be sent one at a time to the ordinary ticket, and feed
  a live multi-leg payoff with net debit/credit, max profit/loss and all
  breakevens. The same tab renders the live IV smile for one expiry or a
  strike × expiry wireframe for **All**, with call/put/both selection; it is
  computed from `@optionMarkPrice` and makes no extra BFF/pricer poll. Atomic
  combo orders and RFQ/blocks remain later work.
- the ticket's **Add margin** panel deposits/withdraws USD collateral through
  the options-ledger bridge; the Positions tab computes per-position leverage
  and opens the same panel. A position keeps its opening leverage, so the
  panel's lower-leverage choices apply to new orders and extra collateral
  raises account health. Historical/rotated positions resolve their symbol,
  terms and lifecycle state (`Trading`/`Listed`/`CloseOnly`/`ExpiryHalt`/
  `Settling`/`Settled`/`Expired`/`Delisted`) from the embedded ledger contract
  spec plus the target catalog, show settlement progress, and replace blocked
  actions with the state/reason. Add margin requires a live trading/close-only
  contract; Close requires a reduction-permitting state and a live quote; a
  listed/pending contract blocks new risk and reduction with a banner.
  Selecting an unavailable contract keeps it selected and shows a blocking
  banner/ticket (with Clear selection when unlisted) instead of retargeting to
  another ATM contract; a deep link to an unavailable contract does the same.
- below 768 px the ticket becomes a floating **Trade** bottom sheet; the chain
  keeps its sticky header/strike column and the expiry row scrolls
  horizontally.

With one pricer-backed target, `/options/v1/chain` returns all configured
strikes; when the BFF only maps some contracts to engine targets the UI keeps
only the tradeable rows. Without a pricer the capped legacy per-target fallback
still renders ledger marks. The chain body is windowed: a
500-strike surface renders ~31 rows and updates every second without a long
task over 50 ms in Chromium, with the full scroll height preserved by spacer
rows.

![Live OrbStack quickstart options terminal with 146 targets, 21 strikes per daily expiry and the ledger-backed margin ticket](../docs/options/trading-terminal-options.png)

![Options chart and book tab with the contract/underlying chart, live book and trade tape](../docs/options/trading-terminal-options-chart.jpg)

![Options 500-strike virtualization stress view](../docs/options/trading-terminal-options-stress.jpg)

*The Vite dev-only `?optionsStress=500` fixture: 500 synthetic QQQ strikes, 31 mounted rows, ATM auto-scroll and a preserved 14.5k px scroll body. It is used for the long-task/performance proof and is not served live; the production page uses the live QQQ chain.*

The production QQQ reference cell lists the full **82-contract** `qqq-261225` chain (strikes 400–800 in 10-point steps, calls and puts) in one 3-pod packed supervisor shard, with one engine child per contract per pod and one BFF target per contract. The 500-strike image above is the dev-only `?optionsStress=500` fixture; the production reference chain is 41 strikes. The first screenshot is the quickstart lab: 146 target contracts across four expiries and 21 strikes per daily expiry.

The QQQ/USD reference cell is
[`k8s_control_plane/deploy/options-qqq.yaml`](../k8s_control_plane/deploy/options-qqq.yaml);
add its target to the shared BFF's `targets.json` (the same shape as the
`order_system/README.md` options target) and deploy this terminal image. The
terminal image must be rebuilt because nginx proxies `/options/v1/*`, `/eapi/v1/*`,
`/md/ws`, `/api/v1/private/stream` and `/private/stream`; `/mdopt/*` is only an optional
options-cell fallback, not a second global feed.

### Grid mode

The Spot Grid workspace (`?view=grid`) is the fifth product terminal. It follows the standard spot
grid bot layout: a market hero and target selector, a `/md/klines` chart offering the same
`1s/1m/5m/15m/30m/1H/4H/1D` intervals and MA/EMA/BOLL/VWAP overlays as the spot terminal (with the
configured price band, arithmetic grid levels and TP/SL lines, falling back to a ladder preview when
history is unavailable), and a numbered create ticket for **Price Range**, **Number of Grids** (with
slider and arithmetic badge), **Order Size**, optional TP/SL/range exit, indicative profit/grid
and per-grid notional. The chart's **Lower** and **Upper** handles are draggable (pointer or
arrow keys) and tick-snapped so the chart doubles as interactive price-range controls; **Fit**
resets the recent-bars zoom (last 72 windows). The selected interval and enabled indicators are
remembered with the shared terminal chart preferences. **My Grids** defaults to the **Live** filter and also offers All/History, visualises each strategy's range and
working children, exposes pause/resume/stop/close actions, and expands into balance and live
add/take transfer controls. The terminal reuses the shared `lightweight-charts` stack, price
formatting and time-axis helpers used by the spot/perp/options pages.

Selecting **Details** on a strategy opens per-strategy detail with ladder levels, working/terminal
managed child orders, projected fill history with exact fees/notional and replay PnL, PnL
(realized/unrealized/total/gross, fees, funding, matched cycles, inventory and average entry) and
parent↔strategy transfer history. It also shows drain/close progress and strategy alerts, and
offers a revisioned TP/SL/range-action editor whose exact-decimal validation covers tick alignment,
long/short orientation and explicit clears; saving sends `expected_revision` and applies the
returned grid. The workspace subscribes to an opt-in `GRID_*` projection on the existing private
desk socket (`grid=1&grid_limit=500`): the connect/resync `GRID_SNAPSHOT` replaces the list and
alerts, `GRID_UPDATE`/`GRID_ALERT` patch them by cursor, and reconnects resume with `afterSeq`.
A grid `resync` drops the cursor until the fresh snapshot, including when a reconnect lands on a
different BFF replica or the bounded replay is trimmed; when no stream is ready the page keeps a
1.5 s delayed polling fallback on a 5 s interval and once live reconciles with REST every 60 s. Selected-detail reads
remain tab-scoped and single-flight: a stream wave starts at most one request and queues one
trailing read for the newest context. Transfer retries reuse the same `client_transfer_id`. Shared bot widgets
(`src/components/bots/BotWidgets.tsx`) provide status pills, range meters, metric grids and empty
states with product labels for spot, perpetual and delivery bot views.

![Live OrbStack Spot Grid terminal with GBP/USD range chart, spot-grid create ticket and active grid portfolio](../docs/grid/trading-terminal-grid.png)

*The live OrbStack quickstart Grid workspace for GBP/USD: grid-level chart overlay, create ticket
and the active strategy in **My Grids**.*

### Chart data path

The engine's feed publishes a live kline bar on the first fill in a window and
gates updates to 1 Hz, but it has no bar timer, so a quiet market produces no new
`kline_*` frames. The terminal therefore builds bars from the trade stream
itself (`src/lib/bars.ts`): every print folds into the `1s` and `1m` windows, and
a service kline frame overwrites the window it covers, because it carries the
exact volume/trade count and the closed flag. The feed publishes immutable bar
snapshots, and the chart classifies each publication as unchanged, tail, append
or replacement: unchanged snapshots are skipped, a changed tail or appended bar
uses `series.update` for candles, volume and every enabled overlay, and only a
symbol/interval/history replacement or unexpected shape falls back to a full
`setData`. Tail updates recompute only the newest indicator point and verify
shape before using the incremental path. A single fill paints a candle
immediately. The service replays its retained bars on subscribe, which gives a
cold page load its history.

With `--history` on the market-data service, the chart also fetches
`/md/klines?symbol=…&interval=…&limit=500` on every symbol/interval change and
seeds `BarStore` from the TDengine-backed rows. A closed history bar is final;
live trade/kline frames only update the open window. The chart header reports
the number of seeded bars (`HISTORY 500` in the screenshot), so a cold load is
visibly backed by the store rather than by an empty tape.

The terminal resolves price/quantity accuracy from the desk `symbol_config`, then the
billboard-projected order-system target (`price_decimals`/`price_tick`/`quantity_decimals`/
`quantity_step`/`quote_decimals`), then the exchangeInfo chunk precision; an entirely unconfigured symbol caps observed
digits at 8 so scaled wire values never render as 18-decimals. The chart's price axis uses the
instrument's `price_tick`/`price_decimals`
(`src/lib/chartPrice.ts`), taken from the desk `SymbolConfig`, exchangeInfo's
registration precision or the selected option contract, so a 5-decimal order
book such as GBP/USD (`0.00001`) paints 5-decimal axis/crosshair/last/Mark
labels instead of Lightweight Charts' 2-decimal default. The market-data wire,
`/klines` and TDengine history preserve exact decimal price strings; chart
series narrow them to JavaScript numbers for painting.

The same precision contract now covers every tabular display
(`src/lib/symbolFormat.ts`): order-book levels and cumulative depth, the trade
tape, open orders/stops, conditional orders, fills, positions/TP-SL and the
perp mark/24h strip. Price uses the instrument tick; base size uses
`base_lot`/the base asset decimals; quote values use the quote asset decimals.
Level aggregation and cumulative totals use exact signed `BigInt` decimal
helpers (`src/lib/decimal.ts`), so summing `2.79 + 1.18` renders `3.97` rather
than the former floating-point `3.9699999999999998`, and a 5-decimal GBP/USD
price stays `1.25000` instead of `1.25`/`1.250000`. When the desk config is not
loaded yet, exchangeInfo supplies additive `price_decimals`/`price_tick` and
`quantity_decimals`/`quantity_step` from the market-data registration; static
`--symbol` feeds fall back to the observed decimal digits.

### Trade tape

On a terminal subscription the market-data service replays its last 50 cached
prints (oldest first) before the live `trade` stream, so switching to a quiet
symbol shows a populated tape immediately. Replayed frames carry
`"snapshot": true`, are deduplicated by the stable trade id `t`, and
are not folded into `BarStore` once history has seeded the chart; before that
(or when history is unavailable) they still seed the derived bars. The fast
single-symbol stream remains live-only, matching the standard `<symbol>@trade` stream.

## 💻 Development

```sh
cd trading_terminal
npm install
npm run dev          # proxies /md, /mdopt, /api/v1, /api/v3, /fapi/v1, /delivery/v1, /options/v1 and /eapi/v1
npm run check        # tsc --noEmit
npm test             # unit suites: catalog, desk patches/history, notifications, options, validation, formatting…
npm run build        # dist/
```

For the complete local spot+perp stack and the simulator commands, see
[the bare-metal demo](../docs/RUNBOOK.md#spot-perpetual-and-options-simulators).

## ☸️ Deploy (OrbStack lab)

The minimal quickstart (`./scripts/quickstart-orbstack.sh`) serves this terminal at
`http://127.0.0.1:8080/` through the shared ingress-nginx controller and the managed
`match-quickstart-frontdoor` Docker front door (control plane `8099`, order BFF `18081`); no
port-forward shell is needed.

```sh
npm run build                                     # or let Docker build it
docker build -t matchengine-trading-terminal:arm64-v66 .
# create a TradingTerminal CR through the manager (GUI or API):
curl -X POST http://console.match-eu-1.example/api/v1/trading-terminals \
  -H 'content-type: application/json' \
  -d '{"name":"terminal-eu","spec":{"cell":"eu-1","image":"matchengine-trading-terminal:arm64-v66","ingress":"terminal.match-eu-1.example","mdUpstream":"http://global-marketdata.match-eu-1.svc.cluster.local:24804","deskUpstream":"http://orders.match-eu-1.svc.cluster.local:24300"}}'
open http://terminal.match-eu-1.example/
```

The operator renders the terminal from the `TradingTerminal` CR: Deployment (nginx with the pinned
`MD_UPSTREAM`/`DESK_UPSTREAM` and an inline `/etc/resolv.conf` resolver for `DNS_UPSTREAM`), Service,
Ingress, PDB, HPA and two NetworkPolicies. The policies admit ingress from the gateway namespace and
egress to DNS, the global market-data service on 24804 and the order-system BFF on 24300, plus a
supplementary additive policy admitting terminal pods to the operator-rendered global market-data
pods (whose own policy otherwise only admits gateway/observability/control-plane namespaces). Images
can be rolled with `POST /api/v1/trading-terminals/{name}/upgrade` using the manager's image picker.

`k8s_control_plane/deploy/terminal.yaml` is a **legacy fallback** for labs that still bootstrap the
terminal with `kubectl`; do not apply it while a `TradingTerminal` CR is active, and do not add the
`deploy/terminal` component to an overlay that relies on the operator.

## 📝 Notes

- The spot freeze/estimate panel is a demo estimate from the order-system BFF;
  the engine holds no balances. Private `executionReport`/`ORDER_TRADE_UPDATE`
  frames patch open orders locally with no follow-up REST read; only explicit
  writes, errors or a bounded reconciliation refresh the scoped snapshot. Spot
  rows estimate freeze locally from the patched terms so the Freeze column
  updates immediately. For a perp target the SNAPSHOT/openOrders projection
  resolves each resting order's leverage and reduce-only flag from the perp
  ledger order, exposing freeze/IM/fee economics (with a breakdown tooltip in
  the Freeze column); reduce-only shows only the estimated fee and the ledger
  remains the authority for account holds (#64l). Perp and inverse delivery
  rows that change after patches are re-priced immediately with the same
  18-scale fixed math as the ledger, recovering per-order
  leverage/multiplier/fee metadata from the previous row or a sibling resting
  order (`OrdersPanel` also fills a snapshot row whose ledger bind lagged).
  Options open orders live on the options page, which reads
  `/options/v1/overview` and has no Freeze column; the terminal never reads
  the internal demo state view.
- Symbols/targets: the terminal loads the three exchange-style `exchangeInfo` documents plus
  `/delivery/v1/contracts` (with the shared catalog refreshed on tab visibility) and pairs each
  with the public order-desk target of the same id; it never reads the internal BFF backends
  catalog. A target whose engine is stopped shows the desk's transport error in the warning banner.
- `client_order_id` is generated per submit, so double-clicks place two
  orders — same semantics as the order desk.
