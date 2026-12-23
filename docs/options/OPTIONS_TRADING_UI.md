# Options trading UI — Binance-referenced design

**Status:** implemented (UI-1, UI-2, UI-3 and UI-4), 2026-12-15. The chain-first page,
margin ticket, payoff, positions/orders/exercise/transactions, deep links, windowed chain,
contract/underlying chart, WebSocket book/tape, add-margin flow, private user-data
`/private/stream`, strategy builder, IV surface and mobile bottom sheet live in
[`trading_terminal/src/components/options/`](../../trading_terminal/src/components/options/).
RFQ/blocks and atomic combo orders remain later work; the strategy builder executes individual
legs through the ordinary ticket. This document specifies the options trading screen for the
existing React terminal, using
[Binance Options](https://www.binance.com/en/eoptions) as the interaction reference and **QQQ/USD**
as the concrete instrument (100 shares per contract, USD premium/settlement).

**Companion documents:** [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) §2.8 and §5,
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md),
[`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md).

**Prototype:** [interactive HTML wireframe](./options-terminal-wireframe.html).

![Options terminal wireframe — QQQ/USD chain and margin ticket](./options-terminal-wireframe.jpg)

---

## 1. Design goals

- **Chain first.** The option chain is the home screen, as on Binance: underlying, expiry, strikes,
  IV and Greeks are visible before the ticket.
- **One-click contract selection.** Clicking a call/put premium selects the contract and opens the
  ticket on the matching side; the chain row stays highlighted.
- **Margin is visible before the order.** A sell ticket shows IM, MM, effective leverage, health and
  max contracts; a buy ticket shows premium and fees.
- **Dense but readable.** Compact, tabular numbers; calls left and puts right around the strike;
  IV and premium stacked in the same cell.
- **Fast under a live chain.** Hundreds of strikes update from the 1 s mark stream without
  re-rendering the whole table or the ticket.
- **Same visual language as the existing terminal.** Reuse the dark theme, fonts, green/red
  buy/sell colors and the existing header/wallet/ticket patterns.

The Binance page is the reference for **information hierarchy**, not a pixel copy. The QQQ/USD
product adds margin/leverage and a chain-native ticket that Binance's public page leaves to its
trade panel.

---

## 2. Information architecture

```text
Terminal header
  brand · Spots | Perpetuals | Options | Wallet · user · connection
Options header
  underlying strip (QQQ/USD 500.00 · ATM IV 25%) · expiry tabs · time to expiry
  filter row (Around ATM · Strike Range · Distance · Expected Range · settings)
Main area
  ┌──────────────────────────────────────────────┬──────────────────────┐
  │ Chain / Chart / Strategy tabs                 │ Contract + ticket    │
  │ two-sided option chain (calls left, puts right)│ Buy/Sell, price      │
  │ sticky strike column, ATM marker              │ contracts, margin    │
  │                                              │ leverage, payoff     │
  └──────────────────────────────────────────────┴──────────────────────┘
Bottom panel
  Positions · Open Orders · Order History · Trade History · Exercise History ·
  Transaction History
Footer
  engine/feed status · demo label
```

Routes:

- `/options` → default underlying and nearest expiry.
- `/options?underlying=QQQUSD&expiry=261225&contract=QQQ-261225-500-C` → deep link.
- `/options?view=chart` → chain/chart tab; the ticket remains selected.

State is URL-addressable for underlying, expiry, selected contract and tab; column/filter
preferences (including the Around-ATM window and strike min/max) are persisted in `localStorage`.
Leaving Options strips `underlying`, `expiry`, `contract` and `tab` from spot/perp/wallet URLs, and
a persisted session restores user id, view, market and filters across reloads and the explicit
build-update Reload notice (#64j).

---

## 3. Desktop layout

```text
┌──────────────────────────────────────────────────────────────────────────────┐
│ Header: brand · Spots / Perpetuals / Options / Wallet · user · feed status  │
├──────────────────────────────────────────────────────────────────────────────┤
│ QQQ/USD 500.00  ATM IV 25.0%   │ All  12-11  12-18  12-25  01-29           │
│ Time to expiry 16d 03:12:44    │ Around ATM  Strike Range  Distance  ⚙     │
├──────────────────────────────────────────────────────────────┬───────────────┤
│ Chain | Chart | Strategy                                     │ QQQ-261225-   │
│                                                              │ 500-C  CALL   │
│ Calls                                  Strike      Puts     │ 500 · 16d     │
│ OI  Δ  Ask/IV Mark/IV Bid/IV Pos  │     │ Pos Bid/IV Mark/IV Ask/IV Δ  OI  │
│ ...                               │ 450 │ ...                              │
│ ...                               │ 500 │ ...                              │
│ ...                               │ 550 │ ...                              │
│                                                              │ [Buy][Sell]   │
│                                                              │ Limit 10.00   │
│                                                              │ Contracts 1   │
│                                                              │ [Margin 5x]   │
│                                                              │ IM 10,000     │
│                                                              │ MM 6,911      │
│                                                              │ Health 1.45   │
│                                                              │ Payoff chart  │
│                                                              │ [Sell / Write]│
├──────────────────────────────────────────────────────────────┴───────────────┤
│ Positions(1)  Open Orders  Order History  Trade History  Exercise  Transactions│
│ [positions / orders table]                                                   │
└──────────────────────────────────────────────────────────────────────────────┘
```

### 3.1 Header and underlying strip

- Reuse the existing terminal header and keep the **Spots / Perpetuals / Options / Wallet** page
  tabs; the user id is selected once in the header.
- Underlying tabs: `QQQ/USD 500.00`, optionally `SPY/USD`, `IWM/USD`; each shows the index price
  and **ATM IV** (a VQQQ-style index can replace ATM IV later).
- Show the quote asset, 24 h change and feed freshness as a tooltip.

### 3.2 Expiry tabs

- `All` plus each listed expiry, sorted ascending.
- `All` shows expiry sections in one scrollable chain (or a compact term-structure matrix); a
  single expiry shows one chain. The Around-ATM ±N window is applied per expiry in `All`, so each
  expiry remains reachable and keeps its own ATM marker. Default is the **nearest non-expired
  expiry containing a `TRADING` contract**, not `All`, to keep the first paint tradeable and
  small.
- Each tab shows `Daily`/`Weekly`/`Monthly` and the time to expiry; the active expiry header shows a
  live countdown (`16d 03:12:44`) and the settlement timezone. Non-trading expiries stay visible
  for inspection but carry a `Pending`/`CloseOnly`/`ExpiryHalt`/`Settling` badge, their price
  cells are not clickable, and selecting them shows a blocking lifecycle banner with the ticket
  disabled and no margin-quote request (#64b). The selected contract's `status`, `tradingStatus`
  and cutoff metadata come from the exchangeInfo catalog/chain rows and are shown in the ticket.

### 3.3 Filter row

| Filter | Behaviour |
|---|---|
| Around ATM | Show N strikes above/below the nearest strike per expiry (5/10/20/50); in `All`, each expiry keeps its own window |
| Strike Range | Explicit min/max strike, remembered per underlying |
| Strike to Index Price Distance | Keep strikes within ±% of the index |
| Expected Price Range | Draw a ±1σ expiry range from ATM IV; highlight strikes inside it |
| Settings | Columns (OI, volume, Greeks, IV), compact/comfortable density, calls/puts visibility |

Filters apply to the chain only; the ticket keeps its selected contract even when it is filtered
out, with a "selected contract hidden by filter" chip.

### 3.4 Two-sided chain

Calls are on the left, puts on the right, strike in the middle. This is the Binance layout and
keeps the ATM strike anchored.

**Call columns:** Open Interest, Delta, Ask price / Ask IV, Mark price / Mark IV, Bid price / Bid IV,
Position. **Put columns:** Position, Bid price / Bid IV, Mark price / Mark IV, Ask price / Ask IV,
Delta, Open Interest. Strike column is sticky.

- Each price cell shows premium on the first line and IV on the second line; the mark cell shows
  mark price/mark IV with a subtle background.
- The bid cell is a **Sell** affordance; the ask cell is a **Buy** affordance. Clicking a price
  selects the contract and pre-fills the ticket side.
- OI is shown in contracts with a USD tooltip; delta is signed; IV is a percentage.
- The nearest strike to the index is the **ATM row**, highlighted with an `ATM` badge and a thin
  accent line. A floating spot label sits between the two strikes around the index, like Binance's
  `47,395.9` marker.
- A position cell shows the user's long/short contracts and highlights when non-zero.
- Rows are virtualized; the header and strike column stay sticky.

### 3.5 Contract and ticket panel

The right panel is 320–360 px on desktop and contains:

1. **Contract header:** `QQQ-261225-500-C`, `CALL`, strike `500`, expiry `2026-12-25`, `16d`.
2. **Mark strip:** mark price, mark IV, delta/gamma/vega/theta, last/BVol; stale mark tagged.
3. **Buy/Sell segmented control** (green/red), default side from the clicked cell.
4. **Order type:** Limit / Market (extension); limit price in USD per share; contracts; TIF
   (`GTC`, `IOC`, `FOK`, `GTX`); reduce-only toggle.
5. **Account strip:** available USD, free margin, IM/MM, health; "Add margin" shortcut. The
   terminal **Wallet** page now lists spot, perpetual and options accounts together, with a
   from/to transfer form and one merged transfer history; options collateral is read from the
   options ledger (`GET /demo/api/assets` on an options target).
6. **Sell-only margin block:** margin mode (`Cash-secured` / `Margin`), leverage slider 1–8,
   IM, MM, effective leverage, max contracts, post-trade health, indicative liquidation price.
7. **Preview:** premium received/paid, fee, payoff at expiry, breakeven, max profit/loss (short call
   `Unlimited`). A compact SVG payoff chart.
8. **Action:** `Buy` / `Sell / Write`; disabled with a reason when stale, close-only, insufficient
   margin, expired or no contract. After submit: `Pending` (202), then status updates through the
   user-data stream; a link opens Open Orders.

**Buy mode:** hide margin mode/leverage; show premium cost, fee and max contracts by available
USD. **Sell mode:** show stress margin; cash-secured puts hide leverage; short calls always margin.
**Reduce-only mode:** hide the opening-short margin/leverage block, show **No new margin** on the
quote, cap Max by the closable position, and stop/clear quote refresh once the position closes.
**On-demand margin quote (#64k):** quotes refresh when inputs change or the user clicks
**Refresh quote**, not on a background timer; the ticket age warns when old and submit retries
once with a fresh quote if the ledger rejects a stale risk epoch.

**Add margin / collateral (#64k):** the transfer result badge follows the live overview transfer
state (Pending → Completed/Failed), and the spot USD “available” line refreshes when the bridge
completes; switching direction refreshes the relevant source balance on demand.

**First-use selection and price seeding (#64g):** first load waits for the live underlying mark
before choosing the nearest ATM call; explicit deep links and user clicks still resolve
immediately. The ticket treats empty, zero and negative prices as unset, seeds from the first
positive ask (Buy) or bid (Sell) with mark/last fallback, and keeps following live quote updates
until the user edits the price. Header and ticket derivation share the active mark stream, and
stale order-result/close-seed banners clear when the contract, expiry or underlying changes.

### 3.6 Bottom panel

Tabs match Binance:

| Tab | Columns |
|---|---|
| Positions | contract, side, contracts, entry, mark, uPnL, IM, MM, health, liquidation, **Close** |
| Open Orders | contract, side, type, price, quantity, filled, status, **Cancel** |
| Order History | contract, side, type, price, quantity, filled, avg, status, time |
| Trade History | contract, side, price, quantity, fee, liquidity, realized PnL, time |
| Exercise History | contract, exercise price, quantity, amount, fee, position side, time |
| Transaction History | asset, amount, type, symbol, time |

Positions show `CALL`/`PUT` badges, long/short signed contracts and a health bar; a row click
selects the contract in the chain/ticket. Close pre-fills the reduce-only opposite side, assigns
the order no new margin (the quote hides opening-short IM/MM/leverage and caps Max by the closable
position), and stops/clears quote refresh once the position closes. Pending 202 intents appear in Open Orders with a `Pending`
badge until the dispatcher binds. Order history loads lazily when its tab opens with **one
bounded page** from the underlying-wide `GET /options/v1/orders?underlying=…&open=false&limit=100`
cursor API (`X-Options-Next-Before`/`X-Options-Has-More`); older pages append only on explicit
**Load more** clicks and stop at 5 pages / 500 loaded rows so the UI stays bounded. The live
50-row snapshot is clamped to its newest rows and overlaid only inside the loaded page range
(rows older than the loaded boundary stay hidden until **Load more**), the status line reports
loaded/recent counts with loading/loading-more/error/retry states, and CSV export contains the
currently loaded rows.
Historical order and exercise-history labels resolve retained ledger contract metadata
(`GET /options/v1/contracts?underlying=…`) so retired contracts keep their public symbols, terms
and lifecycle status.

### 3.7 Strategy builder and IV surface

The **Strategy & IV** workspace tab is a multi-leg analysis surface, not an atomic combo order:

- Presets build the common structures from the active expiry: long call, long put, bull call
  spread, bear put spread, straddle, strangle and iron condor. Presets use the nearest ATM strike
  and the next wing; a chain with too few strikes refuses the preset instead of silently
  substituting a different payoff.
- A manual leg picker chooses right, strike, side and quantity on the nearest/active expiry. The
  currently selected chain contract can be added with one click as a buy or sell leg.
- Legs are editable (side/quantity) and removable. The payoff chart updates live from the chain
  marks; the summary shows net debit/credit, max profit, max loss (`Unlimited` for unbounded
  tails) and all breakevens.
- **Ticket** on a leg selects that contract and seeds the ordinary single-leg ticket with the leg's
  side. The page explicitly does not pretend that this is an atomic spread; RFQ/blocks and combo
  execution remain later work.
- The IV surface is computed from the same chain marks: a single expiry renders the call/put IV
  smile, while `All` renders a wireframe across strike × expiry × IV. Calls, puts or both can be
  shown. Deep ITM/OTM sentinel IVs (below `1e-4`) are omitted so they do not flatten the surface;
  the underlying/ATM marker stays visible. The surface follows the 1 s mark stream and adds no
  BFF/pricer request.

### 3.8 Mobile layout (`<= 767px`, #64h)

- The terminal is a full-height shell with internally scrolling views, a
  compact mobile header BBO line (last/Bid/Ask/Spread), and hidden desktop
  footer. Interactive controls use 44×44 px touch targets.
- **Spot/perp tickets** open as a bottom sheet from an in-flow Trade bar;
  the sheet has a 44 px close button and the desk order table scrolls without
  truncating seq/side/price.
- **Options chain** compacts to five columns: Call Bid | Call Ask | centered
  Strike | Put Bid | Put Ask. Rows are 46 px tall, the strike column stays
  pinned in the center, and the trimmed thead is replaced by a mobile column
  header. Bottom tabs wrap into two rows (no 550 px horizontal rail), and the
  in-flow mobile Trade bar sits below the scroll region so it cannot overlap
  Exercise history / Transactions. The ticket remains a bottom sheet with a
  44 px close button.
- The order book renders up to 20 levels per side when the snapshot supplies
  them; side-column asset/book/wallet tables fit at 1440×900 without clipping.

### 3.9 Session and multi-tab behavior (#64j)

- The terminal persists user id, last view, selected spot/perp market, chart interval, order-book
  precision/Total mode, trade-tape filters, wallet transfer filters and options window/strike
  filters in `localStorage` (`src/lib/persistence.ts`). Options underlying/expiry/contract/tab stay
  in the URL. Reload or the build-update **Reload** action restores user, view, market and filters.
- A redeploy that changes the hashed Vite bundle no longer reloads the page silently:
  `watchForNewBuild` only reports the new entry and the terminal shows a "new terminal build is
  available" banner with **Reload** and **Later** actions.
- Only the lease-owning tab runs live feeds/order entry. Any inactive tab (spots, perps, wallet or
  options) shows "Terminal is live in another tab." with the persisted user id and a **Use here**
  takeover button instead of an inert placeholder workspace/ticket.
- `src/lib/session.ts` canonicalizes `?view=` and strips options-only parameters when leaving
  Options; an explicit `?view=` overrides the `/options` pathname.

---

## 4. Interaction rules

### 4.1 Selecting a contract

- Clicking a call ask → select call, ticket `Buy`.
- Clicking a call bid → select call, ticket `Sell`.
- Clicking a put ask → select put, `Buy`; put bid → `Sell`.
- Clicking the strike or row background → select contract, keep the last side.
- Double-click / Enter → focus the ticket amount.
- Arrow keys move row selection; `B`/`S` switch side; `Esc` clears; `/` focuses the filter.
- The chain keeps the selected row visible when filters change; if it is filtered out, show a
  removable chip above the table.

### 4.2 Ticket submission

1. Validate contract status, precision, TIF, reduce-only and side.
2. For a sell, call `/options/v1/margin/quote`; show IM/MM/effective leverage/health. The BFF
   rejects a non-trading contract with `options_contract_not_trading` before quoting, so a
   pending/halted expiry never arms a quote or submit button.
3. For a buy, compute premium = price × 100 × contracts + fee.
4. Submit through the BFF (`/eapi/v1/order` or the native intent path); show `Pending`.
5. Follow `/demo/api/orders/{id}` or the private stream until `FILLED`/`CANCELED`/`REJECTED`;
   refresh positions/account.
6. A stale `risk_epoch` fetches a fresh quote and retries the same submit once; a second stale
   rejection stops with the review-and-submit message instead of silently placing a different
   margin. Quotes are on demand (input changes or **Refresh quote**) and are not refreshed on a
   background timer (#64k).

The contract symbol (`QQQ-261225-600-C`) is the only target identifier the browser uses. The
lowercase engine/CR target id (`qqq-600c`) stays in the BFF target file and operator tooling; the
terminal never sends it to the BFF or renders it. The selected contract's market-data feed name is
resolved from the market-data `/info` registry by the contract's engine symbol id, so it is not
part of the BFF target payload either.

### 4.3 Chain and account updates

- Mark/IV/Greeks/BBO arrive from `@optionMarkPrice` when the underlying mark data changes; when
  the service advertises `optionMarkPrice@batch` the terminal subscribes to one batched frame
  carrying every contract (falling back to the legacy per-contract fan-out on older services). A
  500 ms map patches only changed chain rows, the selected ticket and the header. There is no BFF
  `/options/v1/mark` polling fallback; health comes from the stream's `h` flag and WebSocket state.
- The chain **structure** (expiry/strike/right/contract ids) comes from the BFF target catalog.
  One bulk chain snapshot at load seeds the full REST quote projection (bid/ask/mark/IV/Greeks/
  stress/volume/OI) for the first paint and is merged into the catalog rows; live WebSocket
  frames override those quotes. A failed read keeps the last good rows, shows a degraded status
  chip plus retry banner and retries with bounded jittered backoff (1 s → 2 s → 5 s → 15 s → 30 s
  max, with a circuit breaker after repeated failures). A pricer failure sends one request per
  retry interval and never fans out across contract targets; legacy ledger-only deployments cap
  the per-target fallback. `symbol` names the ledger/pricer cell, so the response is
  underlying-wide and does not change when another contract is selected.
- **Last/volume** then arrive in the `optionMarkPrice` frame; **open interest** arrives on the
  `<underlying>@optionOpenInterest@<expiry>` stream (one subscription per expiry, sequenced per
  contract; market data replays its cached latest batch to a late subscriber). The load-time
  chain snapshot is a seed, not a recurring poll.
- The selected contract's book/tape joins the single `/md/ws`; its subscription identity is keyed
  by feed/contract id, and duplicate wanted-set changes are coalesced so selection does not churn
  subscribe/unsubscribe pairs or replay snapshots. If no WebSocket depth frame arrives within
  1.8 s, the page falls back to `/eapi/v1/depth` + `/eapi/v1/trades` while keeping the socket
  subscribed, then returns to the WebSocket once a depth snapshot arrives. Binance `bookTicker`
  frames without an `e` field are recognized, and the ladder distinguishes waiting for depth,
  BBO-only, an empty book and a stale snapshot.
- Account, positions, orders, transfers and settlements come from the private stream's full
  `SNAPSHOT` frame on connect/resync, then only changed sections in `OVERVIEW_PATCH` frames.
  The frame is the ledger-wide `UserOverviewView`; the request `symbol` only selected the cell, so
  every contract in the family sees the same rows. `GET /options/v1/overview?symbol=<selected-contract>&user_id=…`
  is the first-paint/disconnected fallback, plus a 1 s authoritative reconciliation while a
  collateral transfer is pending so the transfer badge, Transactions tab and available balances
  reach Completed/Failed promptly (#64k). The stream also pushes
  `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` for Binance-compatible clients.
  The page never polls `/options/v1/state` once per contract target. Spot USD for the Add margin
  deposit source is fetched on demand when the panel opens/switches to deposit and on transfer
  completion/visibility rather than a 5 s poll.
- **Rotated/expired positions:** each overview position embeds its replicated
  `OptionContractSpec`. The terminal resolves the historical symbol/expiry/strike/right from that
  spec when the contract is no longer in the live chain or a pricer row is missing, showing the
  ledger lifecycle state (`Trading`, `Listed`/pending, `CloseOnly`, `ExpiryHalt`, `Settling`,
  `Settled`, `Expired`, `Delisted`) and settlement progress ("Expiry halted — awaiting settlement",
  "Settlement pending — past expected settlement time", "Settlement in progress", "Settlement
  complete"). Add margin is enabled only for a live trading/close-only target; Close is enabled
  only when the combined contract/target state permits reduction and a live positive quote exists;
  a listed/pending contract blocks new risk and reduction with a blocking banner. Blocked rows show the
  reason/state instead of action buttons. Selecting a rotated/expired contract keeps that contract
  selected and blocks the ticket (with a Clear selection action when it has no BFF target); it
  never auto-retargets to another live ATM contract. Clearing the selection shows an explicit
  empty prompt and stays cleared until the user picks a contract (unlike an unavailable selection).
  Deep links to unavailable contracts follow the
  same no-fallback rule. `options_invalid_order` responses map to actionable contract/position
  copy rather than the generic order-shape message.
- The terminal owns **one** `/md/ws` across products. While the options view is active the active
  spot/perp base streams are suspended; leaving options unsubscribes the option-mark/OI/contract
  streams and closes `/private/stream`, then resubscribes the active spot/perp symbol. Selecting a
  different contract unsubscribes the old contract's book/tape/chart streams and subscribes the new
  one; open-interest subscriptions follow the displayed expiry, so changing the expiry swaps one OI
  stream instead of retaining every expiry. The `/mdopt/ws` fallback is used only when the global
  feed does not advertise the contract and is closed on unmount; the page never opens a second
  global `/md/ws`, so an undiscovered contract falls back to the BFF REST depth/trades reads until
  discovery catches up. A cross-tab live-tab lease (a 2 s localStorage claim read back after write,
  with BroadcastChannel/storage wake-ups and a 6 s stale takeover) makes only the visible/interacted
  browser tab keep the public and private sockets; background tabs release them, and a socket still
  connecting is closed only after it opens. The page-wide private-socket
  singleton closes the desk or wallet socket when the options listen-key socket
  opens (and vice versa), so a product switch never leaves both private feeds
  connected; `data-private-sockets` reports `1`/`0`.
- A stale feed dims the affected cells and shows a banner; the ticket disables new risk.

---

## 5. Data mapping

| UI element | Source |
|---|---|
| Underlying index/24 h | `@optionMarkPrice`/`!index@arr` from the market-data feed (`i`/`E`/`h`); the terminal does not poll the BFF `/options/v1/mark` (the endpoint remains available for one-shot clients) |
| Expiry calendar | `GET /options/v1/expiries` / `GET /eapi/v1/exchangeInfo` |
| Chain rows | `GET /options/v1/chain?symbol=QQQ-261225-600-C&expiry_ts=...` |
| Mark/IV/Greeks | `@optionMarkPrice` (`underlying@optionMarkPrice` or `@optionMarkPrice@batch`) and `GET /eapi/v1/mark` |
| BBO/depth | `@bookTicker` / `@depth` for the selected contract (REST `/eapi/v1/depth` + `/trades` fallback after 1.8 s without depth) |
| Contract spec | `GET /eapi/v1/exchangeInfo` (`unit=100`, tick/lot, filters) |
| Account/positions/orders/transactions | `/private/stream` `SNAPSHOT` (full ledger-wide overview on connect) plus incremental `OVERVIEW_PATCH` (changed sections only), `ORDER_TRADE_UPDATE` and `ACCOUNT_UPDATE`; `GET /options/v1/overview?symbol=<selected-contract>&user_id=…` is the first-paint/disconnected fallback; the `/eapi/v1` account reads remain for Binance-compatible clients |
| Margin quote | `GET /options/v1/margin/quote` |
| Orders/history/trades | Overview orders; `/eapi/v1/openOrders`, `/historyOrders`, `/userTrades` for Binance clients |
| Exercise/transactions | Overview settlements/transfers; `/eapi/v1/exerciseRecord`, `/bill` for Binance clients |
| Private updates | `/private/stream` (`SNAPSHOT`, `OVERVIEW_PATCH`, `ORDER_TRADE_UPDATE`, `ACCOUNT_UPDATE`, `RISK_LEVEL_CHANGE`) |

The chain endpoint is bounded: one expiry, a strike window and a row cap. A page load issues one
bulk snapshot read per underlying (pricer-backed) and retries failures with bounded backoff and a
circuit breaker instead of fanning out over every contract target; legacy ledger-only targets cap
the per-target fallback. The selected contract's book/tape and the
`<underlying>@optionMarkPrice` stream ride the terminal's single market-data WebSocket (`/md/ws`);
the contract feed is resolved from the exchangeInfo catalog by `marketDataSymbol`/contract id.
`/mdopt/ws` remains a fallback only for a deployment whose global feed does not cover options;
otherwise, and when WebSocket depth does not arrive within 1.8 s, the page falls back to the public
BFF `/eapi/v1/depth` and `/eapi/v1/trades` endpoints. The contract chart uses
`kline_1s`/`kline_1m` plus tape-derived bars; the underlying chart samples the pricer mark because
the options ledger has no index history.

---

## 6. States and errors

| State | UI |
|---|---|
| Loading chain | Skeleton rows around ATM; ticket skeleton; expiry tabs already visible |
| Empty expiry | Empty state with "No listed strikes"; offer the next expiry |
| Feed stale | Amber banner, cells dim, ticket submit disabled with `risk_stale` |
| Disconnected | Reconnect banner; chain/ticket keep the last snapshot with a stale timestamp |
| Close-only account | Red/amber account chip, Buy/Sell disabled for risk-increasing sides, reduce-only allowed |
| Insufficient margin | Ticket shows the shortfall and a "Deposit USD" link; submit disabled |
| Expired contract | `Expired` badge, ticket disabled, exercise history link |
| Pending intent | `Pending` badge, status link, cancel allowed while pending |
| Rejected order | Toast plus inline reason (`price band`, `leverage cap`, `close-only`) |
| No account/key | Public chain remains; ticket shows a sign-in/API-key prompt |

---

## 7. Responsive behaviour

- **≥1280 px:** chain + 320–360 px ticket; bottom panel 240–320 px.
- **768–1279 px:** chain full width; ticket in a right drawer opened by row click; bottom panel
  tabs become a horizontal scroller.
- **<768 px:** chain becomes a strike list (calls/puts segmented), floating `Trade` button opens a
  bottom-sheet ticket; expiry tabs scroll horizontally; positions/orders are full-screen tabs.
- The strike column and expiry header stay sticky on all sizes.

---

## 8. Visual system

- Reuse the terminal's CSS variables: `--bg #0b0e11`, `--panel #181a20`, `--panel-2 #1e2329`,
  `--border #2b3139`, `--text #eaecef`, `--muted #848e9c`, `--accent #f0b90b`, `--buy #2ebd85`,
  `--sell #f6465d`.
- Prices/quantities: tabular mono, right-aligned; premium 2 decimals, IV 2 decimals with `%`,
  Greeks 4–6 significant decimals, contracts integer, USD with thousands separators.
- Buy/sell are color + sign + label, never color alone. ATM uses an accent outline and `ATM` text.
- Row height 28–32 px comfortable; 24–26 px compact. Sticky header with a 1 px bottom border.
- Motion: 120–160 ms row highlight; no animated price flashes that obscure numbers; respect
  `prefers-reduced-motion`.
- Dark theme only in V1; the terminal's light theme is a later item.

---

## 9. Performance

- Virtualize the chain (one expiry can have hundreds of strikes; `All` can have thousands).
- Keep a normalized `Map<contract, row>` and patch rows by contract; `React.memo` on rows and
  ticket; do not re-create the chain array on every mark tick.
- Coalesce mark updates to one animation frame; the 1 s stream should not trigger a 60 fps render.
- Fetch chain on underlying/expiry/filter change with request generation; abort stale requests.
- Ticket state is independent of chain updates; only the selected row and mark strip subscribe to
  the selected contract.
- Target: 500 visible strikes, 1 s mark updates, no long tasks >50 ms on a mid-range laptop.

![Options 500-strike virtualization stress view](./trading-terminal-options-stress.jpg)

*The `?optionsStress=500` Vite dev fixture: 500 synthetic QQQ strikes, 31 mounted rows, ATM auto-scroll and a preserved 14.5k px scroll body. The production bundle strips the fixture and uses the live chain.*

The live QQQ reference cell now lists the full **82-contract** `qqq-261225` chain (strikes 400–800 in 10-point steps, calls and puts) in one 3-pod supervisor shard with one engine child per contract per pod. The 500-strike image above remains the dev-only `?optionsStress=500` fixture; the live chain is 41 strikes. The terminal shows the tradeable targets.

---

## 10. Implementation map (`trading_terminal/`)

| Area | Change |
|---|---|
| `src/App.tsx` | Page switch `trade`/`options`/`wallet`; render `OptionsPage`; keep header/wallet/footer |
| `src/components/Header.tsx` | Add **Options**; keep wallet/user/connection |
| `src/components/options/OptionsHeader.tsx` | Underlying strip, expiry tabs, filters |
| `src/components/options/OptionsChain.tsx` | Two-sided chain, ATM marker, row selection, windowed body |
| `src/components/options/OptionTicket.tsx` | Buy/Sell, margin/leverage, mark strip, preview, submit |
| `src/components/options/PayoffChart.tsx` | Expiry payoff SVG |
| `src/components/options/OptionsBottomTabs.tsx` | Positions/orders/history/exercise/transactions |
| `src/components/options/OptionsPage.tsx` | Selection, persisted filters, deep links, portfolio merge, chain/chart/strategy workspace and mobile sheet |
| `src/lib/persistence.ts` / `src/lib/session.ts` | Session/user/symbol/filter storage, view canonicalization, options-param stripping on product switch (#64j) |
| `src/components/options/OptionsStrategy.tsx` | Preset/custom legs, strategy summary, per-leg ticket handoff |
| `src/components/options/StrategyPayoffChart.tsx` | Multi-leg expiry payoff SVG |
| `src/components/options/OptionsIvSurface.tsx` | IV smile and multi-expiry wireframe |
| `src/lib/optionsStrategy.ts` | Pure preset selection, payoff/breakeven summary and IV-surface grouping |
| `src/components/options/OptionsChart.tsx` | Contract candles, live underlying line and interval/mode tabs |
| `src/components/options/OptionTicket.tsx` | Ticket, mark strip, margin quote, add-margin panel and payoff |
| `src/hooks/useOptionsMarket.ts` | Contract WebSocket/REST book, tape and bars for the selected row |
| `src/hooks/useUnderlyingSamples.ts` | Rolling underlying samples from the published `@optionMarkPrice` stream |
| `src/hooks/useOptionMark.ts` | `optionMarkPrice@batch`/`optionMarkPrice` stream consumers for underlying marks, per-contract marks and open interest (no REST mark poll) |
| `src/lib/options.ts` | Chain/expiry/margin/account API client and normalization |
| `src/hooks/useOptionsChain.ts` | Chain fetch, tradeable-row filter, request generation |
| `src/hooks/useOptionsAccount.ts` | Selected-contract state/mark and refresh |
| `src/hooks/useOptionsPortfolio.ts` | Per-contract positions/transfers/settlements |
| `src/styles.css` | Options grid, chain table, ticket, responsive breakpoints |

Reuse `Chart` for the underlying chart tab, `format` for decimals, `useMarketFeed` for the
underlying/selected contract streams, and the wallet/transfer components for USD collateral.

---

## 11. Accessibility

- **Options chain grid (#64m):** use `role="grid"`/`row`/implicit `gridcell` with `aria-selected`;
  the strike column is the row header. Call/put bid and ask price cells are semantic buttons inside
  a single roving tab stop. Arrow keys move between calls, puts and rows (skipping unavailable or
  non-trading cells); Home/End reach row edges; Enter/Space selects the focused contract side and
  price; B/S buy/sell the focused call or put; C/P select the call or put mark for that strike.
  Rows and the table carry keyboard instructions via `aria-describedby`.
- **Tablists:** workspace, options-bottom, orders/history, kline/contract intervals, expiry,
  history and IV-surface tabs expose `role="tab"`, `aria-selected`, `aria-controls`, roving
  `tabIndex` and labelled `role="tabpanel"` regions. Left/Right (or Home/End) change and focus the
  selected tab; clicks still work as before.
- **Charts and SVG summaries:** candlestick charts and payoff/IV SVGs are focusable (`tabIndex=0`)
  with dynamic `role="img"` summaries. The main chart Data button opens an accessible OHLCV table
  overlay with focus-in on open, Escape close and focus restoration to Data; the options chart has
  a summary line and collapsible data table; payoff/IV labels carry the contract/strategy/range
  summary.
- **Focus and live announcements:** closed mobile spot/perp and options sheets are inert; opening
  a sheet focuses its close control and closing restores focus to the Trade trigger. The
  notification popover focuses its controls on open, closes on Escape/Close and restores focus to
  the bell. Fill, partial-fill, cancel, reject and expiry notifications are mirrored into a polite
  `aria-live` region regardless of the popover state.
- **Visual cues and sizing:** do not rely on red/green alone; include explicit `ASK`/`BID`,
  `Up`/`Down`/`Flat`, `+/-`, `LONG`/`SHORT`, `CALL`/`PUT` and Buy/Sell text. Visible text is at
  least 11 px; mobile controls (including favorite strikes, order-book rows, popovers and modals)
  are at least 44×44 px. Minimum contrast is 4.5:1 for text and focus rings stay visible on the
  dark theme.
- **Payoff chart:** keeps a text summary (`max profit`, `max loss`, `breakeven`) for screen readers.

---

## 12. Phased delivery and acceptance

1. **UI-1 — read-only chain (implemented).** Underlying/expiry/filters, two-sided chain,
   mark/IV/Greeks, ATM marker, deep links, windowed 500-strike body and ATM auto-scroll. Gate:
   deep link restores the chain; a 500-strike chain updating every second while scrolling produced
   zero long tasks >50 ms in Chromium and kept ~31 mounted rows for a 14.5k px scroll body.
2. **UI-2 — trade and margin (implemented).** Ticket, buy/sell, limit/TIF, margin quote, payoff,
   pending intents, positions/open orders, reduce-only close prefill. Gate: quote fields and the
   durable 202 handoff are wired; 5×/8× caps are ledger-enforced.
3. **UI-3 — history and wallet (implemented).** Order history, expiry exercise/settlement
   records, collateral transfers, a dedicated trade tape, the add-margin/collateral panel (spot →
   options bridge) and a true <768 px bottom sheet are implemented. The Positions tab computes
   per-position leverage; the ticket's lower-leverage control applies to new orders because an
   existing position's opening leverage is fixed in the ledger.
4. **UI-4 — advanced (implemented).** Strategy builder, multi-leg payoff/breakevens, IV smile and
   surface, and per-leg ticket handoff. RFQ/blocks and atomic combo execution remain later work.

Acceptance checks:

- Deep link restores underlying, expiry, contract and tab.
- A call ask click opens Buy; a call bid click opens Sell; put clicks mirror.
- Sell shows IM/MM/effective leverage/health; Buy hides them and shows premium.
- A 500-strike chain with 1 s mark updates keeps the mounted body bounded (~31 rows) and
  produced no long task >50 ms in Chromium while scrolling.
- Stale feed/close-only/expired/insufficient margin disable the right action with a reason.
- Keyboard-only and screen-reader paths cover selection, side, amount and submit.
- Mobile bottom-sheet ticket keeps the selected strike and side.
- Strategy presets build the expected strikes/sides; a leg handoff seeds the ticket without
  duplicating the order; payoff breakevens/max values match the pure helper tests.
- The IV surface renders a single-expiry smile or an all-expiry wireframe, follows the live marks
  and ignores sentinel zero-ish IVs.

---

## 13. Open decisions

1. **Default landing** — nearest expiry vs `All`; V1 recommends nearest expiry.
2. **Chain vs chart priority** — chain-first; chart as a tab or collapsible panel.
3. **ATM volatility index** — reuse an external BVOL/VQQQ or compute ATM IV from the surface.
4. **All-expiry layout** — sections vs term-structure matrix; performance and clarity.
5. **Column defaults** — OI, delta, IV and premium; Greeks optional.
6. **Demo identity** — API key/session vs the current demo `user_id`; the UI must not expose raw
   `user_id` once API keys are live.
7. **Expired contract view** — read-only chain section vs hidden with an exercise-history link.
8. **Order ticket placement** — fixed right panel vs bottom sheet on mobile; the design uses both.

---

## 14. References

- Binance Options: <https://www.binance.com/en/eoptions> (accessed 2026-12-09).
- [`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md) — REST/WS contracts used by the UI.
- [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md) — ticket margin fields.
- [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) — component architecture and gates.
- [`../../trading_terminal/README.md`](../../trading_terminal/README.md) — existing spot/perp
  terminal and reuse map.
