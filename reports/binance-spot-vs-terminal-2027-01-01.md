# Binance Spot vs matchengine Terminal: Product, UX & Feature Comparison

- **Date:** 2027-01-01
- **Binance reference:** <https://www.binance.com/en/trade/BTC_USDT?type=spot> — public, logged-out desktop and mobile view
- **Terminal reference:** <http://127.0.0.1:8080/?view=spot> — local demo `user 1`; adjacent views also inspected at `?view=perp`, `?view=delivery`, `?view=wallet`, `?view=grid`, and `?view=options`
- **Method and tools:** Isolated headless Chrome 159 via the Chrome DevTools Protocol (1440×1000 for Binance desktop, 1440×900 for terminal desktop, 390×844 at DPR 2 for mobile), DOM/text/control inspection, read-only source inspection of `trading_terminal/src`, and visual review of screenshots. The existing Rune browser tab was not disturbed because the terminal showed a cross-tab lease overlay.
- **Terminal state at review:** the review finished against terminal `0.5.0-layout1`, which removed the embedded trade-view wallet panel, consolidated all wallet surfaces into General wallet, and enlarged/reordered the wallet tables. Spot desktop/chart/Data/Advanced and both General wallet screenshots were refreshed after that rollout (11:47–11:48 local); the remaining terminal captures were taken after the wallet-panel removal.
- **Working-tree impact:** Report and screenshots only, under `reports/`. No application source was modified, no commit was created, and no order, cancellation, or transfer was submitted.
- **Evidence note:** All times below are the times displayed by each product during capture. Binance market values moved continuously during the session (roughly 49,210–49,330 USDT); numbers are representative samples unless a specific screenshot is cited.

## Executive summary

**Binance is the stronger public market surface; matchengine terminal is the stronger ledger/risk workbench.** Binance wins on market breadth, discovery, live-data credibility, chart completeness, dense order-book/trade-tape presentation, bracket order entry, and tabbed mobile information architecture. The terminal wins on explicit multi-product account visibility, transferable ledger context, advanced order controls, confirmation before posting, market-session gating, keyboard shortcuts, and the mobile trade-sheet interaction pattern.

The terminal also looks recognisably Binance-derived: its CSS tokens deliberately mirror Binance's dark palette (`#0b0e11` background, `#181a20` panels, `#f0b90b` accent, `#2ebd85`/`#f6465d` buy/sell), but expresses that palette with more panel borders and compact 11–12px typography. The result feels like a purpose-built execution console rather than a market portal.

The main risks for the terminal are not missing polish; they are **trust and expectation gaps**:

1. **The Spot demo does not yet look like a credible market on first load.** There are only three Spot pairs (`GBP/USD`, `SPYI/USD`, `XAU/USD`), the default `1s` chart is nearly empty, trade prints repeat `BUY 1.30071 1` / `SELL 1.29939 1`, and the XAU book showed distant, ladder-like bids around 2,049 against a 3,577 market.
2. **Wallet scope is internal-ledger only.** Trade views no longer carry an embedded wallet panel; the General wallet consolidates Spot, Perpetual, Delivery and Options cards, internal transfers, risk, history and positions, but exposes no external deposit address or withdrawal flow, so that boundary should be labeled clearly.
3. **Binance-style Spot context and discovery are missing.** At 1440×900 the terminal Spot header has no 24h change/high/low/volume block, no searchable market picker or watchlist, and the pair picker is a native select with three options. Binance shows searchable categories, quote tabs, hot pairs, 24h stats, and token/network metadata.

### Where Binance leads

- Searchable market discovery with category tabs (`All`, `New`, `bStocks`, `tCommodities`, `RWA`, etc.), quote tabs, `Top Movers`, and a searchable market list.
- Rich public market context: 24h change/high/low/volume, hourly interest in margin mode, `Networks BTC (5)`, and token tags.
- Mature chart module: `Chart / Info / Data / Square`, `1s` through `1W`, `Original / Trading View / Depth`, MA7/25/99 and volume overlays, plus dense candlesticks.
- Dense order book and tape: ~20 visible levels per side, depth shading, buy/sell pressure bar, and `Market Trades / My Trades`.
- Broader public Spot order vocabulary: the Stop Limit menu exposes `Stop Limit`, `Stop Market`, `Trailing Stop`, `OCO`, `TWAP`, and `POV`; the Limit ticket exposes a `TP/SL` bracket with Take Profit, Stop Loss, offsets, and limit fields.
- Clear logged-out conversion path: prominent `Log In` and `Sign Up`, side-by-side green/red ticket buttons, and inline `Log In or Register Now to trade` in the orders area.
- Responsive mobile information architecture: `Chart / Order Book / Trades / Info / Data` tabs, a two-sided mobile ladder, and sticky green/red `Log In` actions.

### Where the terminal leads

- **One visible workspace for four products.** Spot, Perpetual, Delivery, and Options are first-class top-level views; the General wallet shows all four accounts, internal transfers, risk/funding, history, and positions in one place.
- **Explicit pre-trade guardrails.** A filled Spot ticket shows an estimated freeze, then a separate `Confirm order` review with exact side, type, price, amount, notional, and freeze before the final `Confirm Buy …` button. A closed market (`SPYI/USD`) disabled entry and explained the session hours and next open.
- **Unusual advanced controls for Spot:** TIF (`GTC`), post-only, iceberg with display tranche, stop trigger, and maker/taker fee fields are exposed under `Advanced`; Perpetual and Delivery add conditional mark-trigger orders and reduce-only.
- **Risk transparency in Product views:** Perp shows mark/index/funding countdown, margin account summary, positions, TP/SL/Close, and isolated-margin wording; Delivery shows expiry, settlement, multiplier, margin asset, mark, and basis.
- **Usability moments Binance does not show logged out:** `Data` OHLCV table, clickable order-book levels, trade side/min-qty filters, keyboard shortcuts, notification panel, CSV export, hide-zero balances, and a `role="dialog"` mobile trade sheet that moves focus to its close button.

### Highest-priority actions

- **P0:** make the Spot demo data/default view credible and clearly labelled; add searchable Spot market discovery and 24h context.
- **P1:** add bracket TP/SL and richer order-type depth to Spot; improve Perp/Delivery risk clarity; unhide help/keyboard affordances and remove the first-load GitHub star gate; tighten mobile information architecture; finish General wallet transfer/history states.
- **P2:** polish visual density, chart/order-book enhancements, wallet microcopy and edge states, and support/theme/localisation affordances.

## Comparison matrix

| Area | Binance Spot (logged out) | matchengine terminal (demo `user 1`) | Edge |
|---|---|---|---|
| Navigation & market discovery | Global nav (`Buy Crypto`, `Markets`, `Trade`, `Futures`, `TradFi`, `Earn`, `Square`, `Institutional`, `AI & More`), search, sign-in/sign-up, category and quote tabs, scrollable pair list with prices/change | 6-tab product switch (`Spots`, `Perpetuals`, `Delivery`, `Grids`, `Options`, `Wallet`), native pair select with 3 pairs, no search/watchlist/categories | **Binance** |
| Spot market context | 24h change, high, low, volume in BTC and USDT, network count `BTC (5)`, tags `Payments \| Vol \| Hot \| Price Protection` | Pair, last price, and “last buy/sell · in USD”; 24h stats are absent on Spot (Perp/Delivery have dedicated stat strips) | **Binance** |
| Chart | Realistic candlesticks with range selector, MA7/25/99, volume studies, timeframes, chart modes, tool icons, large historical range | Candlestick chart with MA/EMA/BOLL/VWAP toggles, `1s`–`1D`, fullscreen, `Data` OHLCV table, 500-bar history; default `1s` is nearly flat, `1m` looks populated | **Binance** (depth); **Terminal** (data table/interval breadth) |
| Order book | 0.01 tick, ~20 levels, depth shading, buy/sell ratio bar, clickable-looking rows (fill behaviour unverified while logged out) | Precision select (`0.00001`–`0.01`), `Total` currency toggle, live badge, depth bars, spread/mid row, clickable rows with `Fill sell/buy price` accessible names | **Binance** (liquidity/density); **Terminal** (click-to-fill clarity) |
| Trade tape | `Market Trades / My Trades`, varied sizes, per-second live updates | `All sides / Buy / Sell` filter, `Min qty` filter, count `53/53`, mono columns `TIME / SIDE / PRICE / QTY`; demo prints are repetitive | **Split** |
| Ticket layout | Side-by-side Buy and Sell forms in two columns under the chart; green/red solid `Log In` buttons | Single side toggle (`Buy`/`Sell`), vertical ticket in right rail; green `Review Buy …` button; mobile bottom sheet | **Binance** desktop breadth; **Terminal** mobile sheet |
| Order types & extras | `Limit`, `Market`, `Stop Limit`; Stop Limit menu shows `Stop Limit`, `Stop Market`, `Trailing Stop`, `OCO`, `TWAP`, `POV`; Market shows `Minimum 5 USDT` and `Slippage Tolerance`; Limit reveals `TP/SL` fields (`Take Profit`, `TP Limit`, `Offset %`, `Stop Loss`, `SL Trigger`, `SL Limit`) | `Limit`/`Market`; Spot Advanced: TIF, post-only, iceberg + display tranche, stop trigger, maker/taker fee; Perp/Delivery add conditional mark trigger, reduce-only, leverage | **Binance** Spot bracket/order depth; **Terminal** advanced TIF/iceberg/conditional |
| Margin / leverage | `Spot / Cross / Isolated / Grid` tabs; Cross preview exposes `Margin trading steps`, `Normal / Borrow / Repay`, hourly interest, `Calculator`, `Margin Tutorial`; execution login-gated | Spot unlevered; Perp/Delivery show `10x`, isolated/BTC collateral, margin summary; no cross-margin view observed | **Terminal** visible derivatives; **Binance** spot margin education (execution unverified) |
| Wallet & risk | Wallet/balances/transfers inaccessible logged out; only login prompts visible | General wallet with four product cards (Spot/Perp/Delivery/Options), perp risk/funding strip, internal transfer form, full-width asset history and all-accounts tables, side-by-side perp/delivery positions, CSV export; trade views keep a ticket-only right rail | **Terminal** (observed); Binance unverified |
| Funding & external transfers | Login-gated; unverified | Internal transfer form (`Spot account` → `Perpetual collateral`, etc.) with free balances, Max, async bridge note; **no external deposit/address or withdrawal flow found**; the trade-page wallet card that previously advertised “Deposit, withdraw…” was removed in the consolidation | **Gap** in terminal; Binance unverified |
| Orders / positions / history | Lower tabs `Open Orders (0)`, `Order History`, `Trade History`, `Holdings`, `Bots` show “Log In or Register Now to trade” | Spot: `Open orders`, `Parked stops`, `History` (`My trades` / `My orders`, filters, `Export CSV`); Perp: `Positions`, `Conditional`, `TP/SL`, `Close` | **Terminal** (observed); Binance unverified |
| Data freshness & realism | Live multi-second updates, large varied order book and tape, coherent 24h stats, 1586px page with lower sections | Live connection chips and updating trades, but sparse/round book levels, seed-like repeated prints, 3 pairs, huge demo balances; one transient Wallet render briefly showed empty accounts / “Ledger enforcement is off…” | **Binance** |
| Visual hierarchy & density | Dense, restrained; yellow primarily for brand/CTAs/links; strong green/red primary actions; BinanceNova typography | Same dark palette and trading colours; Inter + mono numerics; more bordered cards, heavier nav pill; Spot trade view right rail now carries the ticket alone; General wallet tables use larger 12px text with 9px × 12px cells | **Binance** (refinement); **Terminal** (numeric scanning) |
| Desktop responsiveness | 3-column desktop layout with page scroll to lower order tabs; ticket below chart | Fixed 1440×900 viewport, internal panel scroll; order tabs stay visible; at 1440 the trade header hides `?`/`Debug` controls | **Split** |
| Mobile (390×844) | Condensed header, stats, `Chart / Order Book / Trades / Info / Data` tabs, two-column order book, sticky green/red `Log In` | Wrapped 6-tab nav, pair/BBO, user ID + Notifications block, order book then trades, fixed bottom `Trade` CTA opens a focus-managed bottom sheet | **Binance** (information architecture); **Terminal** (bottom-sheet semantics) |
| Accessibility & keyboard | All visible buttons/inputs named in DOM sample; 5 tablists / 11 tabpanels; however no `<main>`/`<nav>`/`<footer>` landmarks were found and some clickable order controls are spans | Skip link, `<header>/<main>/<footer>`, H1/H2s, named buttons, ARIA labels/roles, visible focus ring, reduced-motion CSS, detectable shortcuts sheet, dialog focus restoration; one visible select lacked an accessible label | **Terminal** (keyboard/a11y affordances); Binance partly unverified |
| Onboarding / demo / login | Prominent `Log In` / `Sign Up`; disabled ticket actions read `Log In`; `Log In or Register Now to trade`; cookie consent with reject option; no forced modal over public data | First-load star gate modal (`Star matchengine-raft`, `I've starred it`, `Skip for now — continue to demo`) blocks the workspace; editable `USER 1`; no auth/signup; footer says `demo`, Wallet chip says `demo account` | **Binance** for account lifecycle; **Terminal** for instant demo access |
| Extra product breadth | Grid tab navigates to `?type=grid` strategy catalogue (`AI / Popular / Manual` templates); no Options view on this Spot page | Grid bot builder (`Spot Grid Bot`, chart ladder, price range, grids, order size, `Create Grid`, `My Grids`); Options page with chain, Greeks, strategy/IV tabs, order ticket, positions | **Terminal** for integrated options; **Split** for grid |

## Detailed observations

### 1. Layout, navigation and market discovery

**Binance** uses a 64px global navigation row above a market context bar, then a three-column trading area (order book left, chart center, market list/trades right) with the ticket below the chart. Open orders/history sit below the fold at 1440×1000 (`scrollHeight` 1586), which keeps the top of the page focused on market watching. The global nav and market list are visually dominant and advertise breadth immediately.

![Binance Spot desktop logged out, 1440×1000](assets/binance-vs-terminal/binance-spot-desktop-1440x1000.png)

**Terminal** uses a 58px application header with six product tabs, a native pair selector, price block, user field, and status chips. The whole Spot workspace fits in one 1440×900 viewport: order book and trades on the left, chart and orders in the center, and the order ticket alone on the right; the four-product General wallet is a separate top-level tab. This is efficient for an execution desk, but Spot has no watchlist, search, categories, or 24h stats. The selector is a `<select>` with only `GBP/USD`, `SPYI/USD`, and `XAU/USD`.

![matchengine terminal Spot desktop, 1440×900](assets/binance-vs-terminal/terminal-spot-desktop-1440x900.png)

Key differences:

- **Market discovery:** Binance offers search, quote tabs, category tabs, a ranked list, `Top Movers`, and dozens of visible pairs. Terminal offers one three-item select. Anyone evaluating the terminal as a Binance alternative will immediately notice the missing discovery layer.
- **Information placement:** Binance’s ticket sits below the chart and spans the chart width; its right rail is market data. Terminal’s ticket occupies a dedicated right rail with no embedded wallet panel, so account balances and order entry no longer compete for attention; balances and risk live in the separate General wallet tab. The ticket remains visible without scrolling, which is a plus.
- **Page scroll:** Binance scrolls to reach orders/history and footer links; terminal keeps the trade workspace fixed with internal panel scrolling. For high-frequency work, the terminal’s always-visible ticket and order tabs are better.

### 2. Market context and metadata

Binance’s market bar gives traders immediate context: 24h change and percentage, high/low, volume in base and quote, network count, and token tags. In Cross mode, it also adds `Hourly Interest / Next (USDT)`.

The terminal’s Spot header shows only the pair, last price, and a small `last buy · in USD` caption. Perpetual and Delivery do have dedicated metric strips, so Spot is the outlier. Adding at least 24h change/high/low/volume and quote/network metadata would bring Spot in line with the rest of the terminal and with Binance.

### 3. Chart and data tools

**Binance** loads with a populated candlestick chart spanning months; hovering/selecting `1H` updated the active timeframe and redrew the chart. The chart header has `Chart / Info / Data / Square`, timeframe options (`1s 15m 1H 4H 1D 1W`), chart mode (`Original`, `Trading View`, `Depth`), and multiple indicator/tool icons. Visible overlays include `MA(7)`, `MA(25)`, `MA(99)`, `Vol(BTC)`, and `Vol(USDT)`.

![Binance Spot chart with 1H timeframe selected](assets/binance-vs-terminal/binance-spot-chart-1h-1440x1000.png)

**Terminal** exposes four overlay toggles (`MA`, `EMA`, `BOLL`, `VWAP`), nine intervals (`1s` through `1D`), fullscreen, and a `Data` view showing `Recent bars · newest first` with `Time / Open / High / Low / Close / Volume`. The `Data` table is excellent for verification and debugging, and interval switching works cleanly (`1m` rendered real bars). However, a fresh profile opens at `1s`, which produced a nearly flat line with a single last bar in the first capture. That is a poor first impression for a trading terminal.

![Terminal Spot chart switched to 1m](assets/binance-vs-terminal/terminal-spot-chart-1m-1440x900.png)

![Terminal Spot Data table showing recent OHLCV bars](assets/binance-vs-terminal/terminal-spot-data-table-1440x900.png)

**Assessment:** Binance’s chart is materially richer at first glance (range, drawing/tool icons, multiple overlays, longer history). The terminal’s chart is clean and its `Data` table is a differentiated trust feature, but it needs a better default interval/range and indicator controls to feel comparable.

### 4. Order book and trade tape

**Binance order book** shows a tick selector (`0.01`), depth bars, `Price (USDT) / Amount (BTC) / Total`, roughly 20 levels per side, and a buy/sell pressure bar at the bottom (`B 5.47%` / `S 94.52%` in one capture). Levels vary naturally from tiny amounts to tens of BTC. The trade tape has `Market Trades / My Trades` and continuously changing prices, amounts, and timestamps.

![Binance Spot lower page with Market ticket and Open Orders login prompt](assets/binance-vs-terminal/binance-spot-desktop-lower-1440x1000.png)

**Terminal order book** has precision selection, a `Total` currency toggle, spread/mid row, depth bars, clickable rows, and accessible labels (`Fill sell price`, `Fill buy price`). Its trade tape adds side and minimum-quantity filters that Binance’s public tape does not show—useful trader controls. The weakness is the data: Spot prints repeated exactly `BUY 1.30071 1` and `SELL 1.29939 1`, and order-book levels are sparse/round. In the XAU capture, bids appeared at `2,049.32`, `2,047.95`, and lower against a `3,578` market, which looks like seeded ladder data rather than a plausible book. Perp and Delivery books look richer (fractional BTC sizes, more varied prices), though still thin in absolute size.

Taken together, the terminal tape filters and click-to-fill book are good ideas; the demo feed behind them needs to look plausible.

### 5. Order ticket: order types, TP/SL, validation and buy/sell UX

**Binance logged-out ticket:**

- Tabs: `Spot / Cross / Isolated / Grid`, with `Calculator` appearing in margin mode.
- Limit mode presents two independent forms side by side: Buy on the left, Sell on the right. Each has price, `BBO`, amount, a percentage slider, `TP/SL` checkbox, `Avbl`, `Max Buy`/`Max Sell`, and a `Log In` action.
- The Stop Limit caret opens a menu with `Stop Limit`, `Stop Market`, `Trailing Stop`, `OCO`, `TWAP`, and `POV` (`New`).

![Binance Spot Limit ticket with Stop Limit order-type menu open](assets/binance-vs-terminal/binance-spot-stop-limit-menu-1440x1000.png)

- Checking `TP/SL` on the Limit ticket expands bracket controls for both sides: `Take Profit`, `TP Limit`, `Offset %`, `Stop Loss`, `SL Trigger`, `Offset %`, and `SL Limit`. This is a notable Spot feature the terminal does not currently match.

![Binance Limit ticket with TP/SL bracket fields expanded](assets/binance-vs-terminal/binance-spot-tpsl-open-1440x1000.png)

- Market mode shows `Market Price`, total/amount fields, `Minimum 5 USDT`, a slider, `Slippage Tolerance` checkbox, available balances, and the same `Log In` actions.
- Cross tab switched the page to margin mode with a `Margin trading steps: Transfer Collaterals > Borrow/Trade > Repay/Trade` strip, `Normal / Borrow / Repay` order modes, hourly interest in the market bar, and a `Margin Tutorial` link. All execution remains login-gated.

![Binance Spot Cross margin mode preview while logged out](assets/binance-vs-terminal/binance-spot-cross-click-1440x1000.png)

**Terminal ticket:**

- Spot offers `Buy`/`Sell` toggle, `Limit`/`Market`, price with `Bid`/`Ask`/`Mid` shortcuts, amount with base/quote selector, `25% / 50% / 75% / 100%`, `Max`, `Avbl`, and an `Advanced` drawer with `TIF` (`GTC` shown), `Post-only`, `Iceberg` + display tranche, `Stop trigger` (`0 = not a stop`), and maker/taker fee inputs. The order-type select also exposes a `Spot` tag.
- Filled orders produce a clear `Estimated freeze` preview and then an inline `Confirm order` card with side, symbol, type, limit price, amount, notional, estimated freeze, `Edit`, and `Confirm Buy XAU/USD`. The final confirmation was intentionally not clicked.

![Terminal Spot ticket with Advanced controls expanded](assets/binance-vs-terminal/terminal-spot-ticket-advanced-1440x900.png)

![Terminal Spot inline order confirmation card](assets/binance-vs-terminal/terminal-spot-order-confirm-1440x900.png)

- The ticket supports state-aware gating: when `SPYI/USD` was selected, a banner read “Market closed — regular session 09:30–16:00 America/New_York. Next open 2027-01-04 09:30 (in 3d 11h). New orders and amends are disabled; open orders can still be cancelled,” and the submit button was disabled. During one transient backend state, the ticket also showed “Trading unavailable — market status: unavailable. New orders are disabled.”
- The terminal’s confirmation step is stronger than Binance’s visible logged-out flow, and its advanced TIF/post-only/iceberg controls go beyond Binance’s basic Spot ticket. But Binance offers `TP/SL` brackets and additional `Stop Market / Trailing Stop / OCO / TWAP / POV` order types in the Spot UI, while the terminal Spot ticket only has a single stop-trigger field in Advanced.
- For validation, the terminal shows disabled/closed states and exact review terms. An empty submit in our test produced no visible inline message (browser-native required-field handling may be doing the work); explicit inline validation would be clearer.

### 6. Leverage, margin, Perpetual and Delivery

Binance’s Spot page exposes Spot, Cross, and Isolated margin modes and margin education, but actual leverage, borrowing, liquidation, and execution data are behind login and remain unverified.

The terminal exposes derivatives as separate top-level workspaces:

**Perpetual (`?view=perp`)** — `BTC/USDT · PERP` and `ETH/USDT · PERP`; isolated margin badge; mark price, index price, funding countdown and rate, 24h change/high/low, 24h volume, open interest. The order book uses fractional BTC sizes and the chart overlays mark/index lines. The ticket shows `Buy / Long`, `Sell / Short`, `Limit`, `10x`, `Conditional (mark trigger)`, `Leverage 10`, `Reduce-only`, price/amount, percentage buttons, available collateral, advanced TIF/post-only/fees, estimated margin + fee, and `Review Buy BTC · 10x`. The Positions tab shows a live position with `Unrealized PnL`, `ROE`, `Margin`, `LIQ`, plus `TP/SL` and `Close` actions.

![Terminal Perpetual workspace, isolated margin](assets/binance-vs-terminal/terminal-perp-desktop-1440x900.png)

![Terminal Perpetual Positions tab with TP/SL and Close controls](assets/binance-vs-terminal/terminal-perp-positions-1440x900.png)

**Delivery (`?view=delivery`)** — inverse contracts such as `BTCUSD_NEXT_QUARTER`, with a dedicated metadata strip: type, phase, expiry countdown, expiry/settlement time, multiplier (`100 USD/contract`), margin asset (`BTC`), mark, and basis. The ticket is coin-margined (`BTC collateral`), supports leverage and `Contracts`, conditional orders, reduce-only, TIF/post-only, and an estimated margin + fee panel.

![Terminal Delivery workspace, coin-margined contract metadata and ticket](assets/binance-vs-terminal/terminal-delivery-desktop-1440x900.png)

**What works:** derivatives have clear product identity, risk statistics, TP/SL on positions, and confirmation flows. **What needs work:** numeric values truncate in tight spaces (`Margin balance 103,678.2923…`, contract `BTCUSD_NEXT_QU...`), risk metrics such as margin ratio appear in multiple places with little explanation, and there is no visible onboarding explaining isolated-only margin, inverse collateral, expiry settlement, basis, or liquidation mechanics. These are important for users coming from a Spot-first exchange.

### 7. Wallet, balances, transfers and history

Binance’s wallet/balances/transfers cannot be observed without authentication. Logged out, the page shows only login/sign-up controls and an empty orders pane; clicking Grid opened a strategy catalogue at `?type=grid` (templates with `Copy` and `Customize Parameters`), but no balance or transfer UI.

The terminal’s General wallet (`?view=wallet`) is a strong multi-account overview:

- Header: `General wallet`, `spot · perpetual · delivery · options`, user/updated time, `Hide zero balances`, `Refresh`, and account selectors for Perpetual, Delivery, and Options.
- Four account cards: Spot (7 assets with available/locked), Perpetual (isolated collateral, balance/available/margin used/unrealized PnL, open positions, `Fund from Spot`), Delivery (inverse base-coin collateral), Options (premiums and stress margin).
- Perpetual risk strip: funding countdown/rate, insurance pool, margin ratio, ADL rank, mark price, funding index, mark source/age.
- `Fund transfer`: From/To selects for all four account types, swap button, free balances, amount with `Max`, and an explanatory note: “No fee · the bridge worker applies each leg asynchronously.”
- `Asset history`: `All / In / Out`, account filter, date-range fields, `Export CSV`, transfer ID copy buttons, `Time / Transfer / Route / Amount / State / Updated / Reason`, pagination.
- Table layout: Perp and Delivery positions sit side by side above the full-width `Asset history` and `All accounts` tables; table typography is 12px with 9px × 12px cells, the two position panels stack below 1120px, and all panels stack on mobile.

![Terminal General wallet overview](assets/binance-vs-terminal/terminal-wallet-desktop-1440x900.png)

![Terminal General wallet lower tables after the layout update: positions, asset history and all accounts](assets/binance-vs-terminal/terminal-wallet-lower-1440x900.png)

**Strengths:** this is much more transparent than a typical exchange wallet because internal movement between product ledgers is visible, auditable, and tied to risk metrics. **Gaps:**

- **Internal-ledger scope, no external deposit/withdraw flow.** The earlier Spot trade-page wallet card copied “Deposit, withdraw or transfer in the general wallet”; that embedded card has been removed, so the current UI no longer promises external funding. The General wallet still covers internal Spot/Perp/Delivery/Options transfers only, which is appropriate for the demo but should be stated explicitly if external funding is out of scope.
- Seeded balances are enormous and shown with full precision (`999,995.9992 GBP`, `999,949.196623 USD`, `1,000,000 USDT`), which makes the demo feel like a test fixture rather than a realistic account. A persistent `demo` label on the trade workspace would help.
- Wallet loading/error transitions should be explicit. In one capture during a dev reload, the page briefly rendered empty accounts, `0 assets · spot ledger`, zeroed risk cards, and a warning that transfers were disabled because ledger enforcement was off; the next load returned the populated data. Even if this was a local dev reload, a skeleton/stale-state indicator would avoid alarming users.

### 8. Orders, positions and history

Binance’s lower section exposes `Open Orders`, `Order History`, `Trade History`, `Holdings`, and `Bots`, but logged out it is just a login prompt and large empty panel. Its full history, filtering, and positions UX are therefore unverified.

The terminal keeps order management inside the workspace:

- Spot tabs: `Open orders` (8 seeded orders with `Cancel` and `Amend`), `Parked stops`, `History`. History switches to `My trades` / `My orders` with symbol search, side, role (`Maker`/`Taker`), date range, `Refresh`, and `Export CSV`.
- Perp tabs: `Open orders`, `Parked stops`, `Positions`, `Conditional`, `History`; the positions view exposes margin/PNL/ROE/liq and `TP/SL`/`Close`.
- Delivery exposes the same pattern with contract positions.

![Terminal Spot History tab with trade/order filters](assets/binance-vs-terminal/terminal-spot-history-1440x900.png)

This is a clear advantage for the terminal’s demo and ledger narrative, though the seeded Spot orders (`SELL 1.30072`, etc.) look artificial and history has no fills until real activity occurs.

### 9. Mobile and responsive behaviour

**Binance mobile (390×844, DPR 2)** condenses the header to logo, `Sign Up`, menu, and wallet icon; shows pair stats and tags; then `Chart / Order Book / Trades / Info / Data` tabs. The default Chart tab gets the full vertical space, with a compact toolbar and sticky green/red `Log In` buttons. Switching to `Order Book` reveals a two-sided ladder with bid/ask columns and depth shading; `Trades` shows a compact tape. The mobile order ticket is not accessible logged out, so its logged-in bottom sheet/ticket UX is unverified.

![Binance Spot mobile default Chart tab](assets/binance-vs-terminal/binance-spot-mobile-390x844.png)

![Binance Spot mobile Order Book tab](assets/binance-vs-terminal/binance-spot-mobile-orderbook-390x844.png)

**Terminal mobile** wraps the six-tab product nav into a wide pill bar, then shows pair/BBO, a separate `USER` input and `Notifications` button as large blocks, followed by order book (only a couple of levels fit) and trades. A fixed bottom bar shows the pair and a yellow `Trade` button. Tapping `Trade` opens a bottom sheet (`role="dialog"`, `aria-modal`, close button labelled `Close trade ticket`) containing the full ticket; focus moves to the close button and the background is inert. The sheet is well executed semantically, but the top of the page spends a lot of height on navigation and account controls, and the chart is not visible above the fold.

![Terminal Spot mobile initial viewport](assets/binance-vs-terminal/terminal-spot-mobile-390x844.png)

![Terminal Spot mobile Trade bottom sheet](assets/binance-vs-terminal/terminal-spot-mobile-trade-sheet-390x844.png)

**Recommendation direction:** borrow Binance’s module tabs for mobile Spot (Chart / Book / Trades / Ticket) or at least make the chart and trades switchable without scrolling; collapse the user/notification row into the header; keep the Trade bottom sheet and its keyboard/focus handling because it is a genuine strength. Review touch target dimensions—compact percentage buttons look small for thumbs.

### 10. Visual hierarchy, typography and colour

Both products use the same core dark trading palette, and the terminal’s CSS explicitly mirrors Binance’s values. The terminal uses `Inter` for UI and `SFMono-Regular`/`JetBrains Mono` fallback for numbers; Binance uses `BinanceNova` with tabular numeric columns. In practice:

- **Binance** feels more spacious and confidently hierarchical: yellow is reserved for brand, links, tags, and primary CTAs; green/red solid buttons create unmistakable actions; cards are separated more by spacing than borders.
- **Terminal** feels denser and more instrument-like: monospace numbers align well in books/trades, but nearly every section is boxed with a border, the nav pill has a strong yellow outline, and the Spot ticket’s advanced controls add density to the right rail. The green `Review` button is clear, and the yellow accents are consistent.
- **Density:** terminal packs more trading information into one viewport (order book, chart, orders and ticket) and stays fixed while the General wallet is one tab away; Binance keeps the trading canvas airier and pushes order/history tabs below the fold. Neither is strictly better—they optimise for different tasks—but the terminal could reduce border noise and reserve the accent colour more selectively.

### 11. Accessibility and keyboard

These are DOM/visual spot checks, not a full WCAG audit.

**Terminal strengths observed:**

- `<header>`, `<main>`, and `<footer>` landmarks; visible `H1` (“Spot trading workspace”) and panel `H2`s (`ORDER BOOK`, `TRADES`, `CHART · HISTORY 500`).
- Skip link (`Skip to trading workspace` → `#terminal-main`), ARIA labels on many controls, 54 visible buttons all with accessible names in the DOM sample.
- `role="tablist"` / `role="tab"` / `role="tabpanel"` on tabs; `role="dialog"` for notifications and the mobile trade sheet; `aria-modal` on the mobile sheet; `aria-live="polite"` status regions.
- Focus-visible styling (`2px solid var(--accent)`), reduced-motion media rules, notification focus restoration to the bell after close (observed), and a keyboard shortcuts sheet listing `?`, `Alt+1…5`, `Alt+B/S`, arrows, `B/S/C/P`, `Enter`, and `Esc`.

![Terminal keyboard shortcuts modal](assets/binance-vs-terminal/terminal-hotkey-help-1440x900.png)

**Terminal gaps:**

- At 1440px the trade header hides the `?` help and `Debug` buttons via CSS (`max-width: 1460px` rule), so the shortcuts sheet is effectively undiscoverable on a common desktop viewport unless the user already knows `?`. Wallet and Options show the `?` control because their header differs.
- One visible select lacked an accessible label in the sampled DOM.
- No full screen-reader or contrast verification was performed; complex canvas/SVG chart content still needs a complete alternative-data story (the `Data` table helps).

**Binance observations:** good native semantics for visible buttons/inputs (17 visible buttons, 9 visible inputs, all visibly named in the sample), 5 `tablists` and 11 `tabpanels`, 26 `aria-label`s, one `aria-live` region, and keyboard-focusable custom checkbox (`role="checkbox"`, `tabindex="0"`). However, no `<main>`, `<nav>`, or `<footer>` landmarks were found in the desktop DOM sample, only one `H1` (`BTC/USDT`), and many order-type/timeframe controls are spans rather than buttons. Logged-in keyboard shortcuts could not be verified.

### 12. Onboarding, demo and account state

Binance’s logged-out experience is clear: public data is immediately visible; trading controls show `Log In`; empty order tabs invite `Log In or Register Now to trade`; `Sign Up` is yellow and `Log In` neutral in the header; cookie consent can be rejected. No forced account wall blocks browsing.

The terminal’s first load is gated by a GitHub star modal before the workspace is visible. It is well-designed and honest about being optional (`Skip for now — continue to demo`, “You can continue to the demo without opening GitHub”), but it interrupts the first task and is unrelated to trading. There is no sign-up/login/account switcher; the user is an editable `USER 1` text field with seeded demo balances. This is fine for a lab terminal, but the demo status is only obvious in small places (footer, Wallet chip, star modal), not on the Spot trade header.

![Terminal first-load GitHub star modal](assets/binance-vs-terminal/terminal-first-load-star-modal-1440x900.png)

### 13. Extra product breadth: Grid and Options

The terminal goes beyond a Spot clone: `Grids` has a `Spot Grid Bot` with a chart ladder, price range, grid count, order size, `Create Grid`, `My Grids`, and ledger-side status; `Options` has a strike chain with Greeks/IV, `Strategy & IV`, and an option ticket with collateral controls. Binance also owns Grid as a product—clicking its Grid tab navigated to a template catalogue (`AI / Popular / Manual`, `Copy`, `Customize Parameters`)—but Options and the integrated multi-ledger wallet were not part of this Binance Spot page. These views are outside the core Spot comparison but reinforce that the terminal is an execution console rather than a full exchange portal.

![Terminal Spot Grid bot workspace](assets/binance-vs-terminal/terminal-grid-desktop-1440x900.png)

![Terminal Options chain workspace](assets/binance-vs-terminal/terminal-options-desktop-1440x900.png)

## Missing, extra and unverified inventory

### Binance features/affordances not present in the observed terminal Spot view

- Searchable market list, category tabs, quote tabs, watchlist, `Top Movers`, and large market coverage.
- Spot 24h change/high/low/volume, token tags, and network metadata.
- Chart range/drawing-tool surface and richer default history; `Original / Trading View / Depth` modes.
- Spot `TP/SL` brackets on Limit orders and `Stop Market`, `Trailing Stop`, `OCO`, `TWAP`, `POV` order menu entries.
- Cross/isolated spot margin preview, margin tutorial, and hourly interest display.
- External funding/on-ramp entry points (login-gated on Binance, absent in terminal).
- Footer announcements/support/cookie preference links, global search, theme/language controls.

### Terminal features/affordances not present in the observed Binance Spot logged-out view

- Four-product General wallet with total/available/locked per account, internal transfers, consolidated history, and positions.
- Perpetual and Delivery dedicated workspaces with mark/index/funding/expiry/basis metadata, isolated/BTC collateral labels, liquidation/ADL/margin-health panels.
- Advanced order drawer: TIF, post-only, iceberg tranche, stop trigger, maker/taker fee fields, reduce-only, conditional mark trigger.
- Explicit pre-submit `Confirm order` review with exact terms and separate `Edit` action.
- Market-session gating with explanation and disabled trading when closed.
- `Data` OHLCV table, trade side/min-qty filters, clickable order-book levels, CSV export, hide-zero balances, notification panel, keyboard shortcuts, and mobile bottom-sheet trade ticket.

### Unverified on Binance (login required)

- Wallet balances, holdings, account modes, deposits/withdrawals, transfers, and funding history.
- Actual Spot order placement, error handling, fee display, slippage controls, and TP/SL bracket behaviour after submission.
- Cross/Isolated margin borrowing, leverage limits, liquidation, repayment, and tutorial content beyond the preview.
- Logged-in order/trade history, holdings, bots, positions, and mobile order ticket.
- Logged-in keyboard shortcuts, screen-reader behaviour, and state updates after login.

## Prioritized recommendations

| Priority | Area | Recommendation | Why / evidence |
|---|---|---|---|
| **P0** | **Spot demo trust** | **Make demo data credible and unmistakably demo.** Seed realistic Spot books/trades/bars, remove far-off/symmetric ladder levels, vary trade sizes and timestamps, and fix the Spot first load (default `1m` or auto-range instead of a near-empty `1s` chart). Add a visible `Demo data` badge on the trade header. | Binance’s credible public book/chart is its strongest anchor; terminal currently shows repeated 1-unit prints, sparse ladders, `XAU` bids near 2,049 vs 3,577 spot, and a flat first chart. Users cannot evaluate order entry against implausible data. |
| **P0** | **Spot** | **Add Binance-level Spot discovery and context.** Searchable market selector, at least quote/category grouping and favourites/recent pairs, plus a compact Spot 24h change/high/low/volume strip. If only three demo markets are available, make search a “switch market” palette and label demo coverage honestly. | Terminal Spot select has 3 pairs and no 24h stats; Binance presents search, category/quote tabs, ranked markets, 24h stats, networks, and tags. |
| **P1** | **Spot** | **Close the Spot ticket feature gap.** Add optional bracket `TP/SL` directly on Limit orders (Take Profit/Stop Loss with limit/offset validation), and surface additional order types (`Stop Market`, `Trailing Stop`; evaluate `OCO`/`TWAP`/`POV` against backend support) without losing the existing Advanced drawer and confirmation step. | Binance visibly exposes bracket TP/SL and a six-entry stop-order menu logged out; terminal Spot only has a single stop-trigger field in Advanced. |
| **P1** | **Perpetual + Delivery** | **Make derivatives risk legible before and after entry.** Add concise inline explanations/tooltips for isolated margin, mark vs index vs last, funding, liquidation, inverse collateral, expiry/settlement, and basis; show a leverage/liquidation preview in the ticket; fix numeric truncation and long contract aliases; consider whether cross margin is supported or explicitly state isolated-only. | Terminal exposes risk numbers but clipped values (`103,678.2923…`, `BTCUSD_NEXT_QU...`) and no visible onboarding. Binance educates margin users with a step strip/tutorial even while logged out. |
| **P1** | **General / onboarding** | **Stop gating first load with the star modal; make help discoverable.** Move the GitHub star request to a dismissible banner/footer/About panel with persistent dismissal; stop hiding `?` on trade headers at 1440px; surface a visible `Shortcuts` affordance and first-run hints for demo data and shortcuts. | Star modal blocks the workspace before any market context; at 1440px the `?` button is hidden on trade pages while the shortcuts sheet itself is strong. |
| **P1** | **Mobile (Spot first)** | **Adopt a module-first mobile layout.** Use tabs or segmented controls for Chart / Order Book / Trades / Ticket, compact the user ID + Notifications block into the header, surface the chart and BBO above the fold, and audit touch-target sizes (especially 25/50/75/100%). Keep the bottom-sheet ticket and its `role="dialog"`/focus behaviour. | Binance’s `Chart / Order Book / Trades / Info / Data` tabs give one module full focus; terminal mobile stacks a large header, then book/trades, with the chart out of view. |
| **P1** | **General wallet** | **Make transfer/history workflows feel finished.** Add a clear transfer review/confirmation, persist filters, add date-picker hints, add loading skeletons and explicit empty/error copy, and clarify internal-only scope (keep `In`/`Out` unless real external deposit/withdraw flows exist). Keep the new full-width table layout on smaller desktops. | Wallet is one of the terminal’s best differentiators; product-card shortcuts already prefill the transfer form and the tables are now legible, but transient empty states, the missing review step, and the dense filter row remain. |
| **P1** | **Ticket validation** | **Add visible inline validation and state explanations.** Show field-level errors (required price/amount, tick/lot-size multiples, invalid trigger, insufficient balance) instead of relying on implicit/native validation; explain why a control is disabled (closed market, loading, stale mark). | Closed-market and unavailable banners are good, but an empty submit produced no visible terminal-styled message; source already defines validation rules that deserve clear presentation. |
| **P2** | **Chart** | **Add chart polish without losing the Data table:** default range/auto-fit, indicator settings, range selector, and optionally drawing/compare tools or price alerts; remember each user’s last interval/side. | Chart is functional but starts weak; `Data` is a differentiator worth keeping. |
| **P2** | **Order book / tape** | **Add aggregation/view modes and stronger micro-interactions:** depth grouping presets beyond tick precision, cumulative-total emphasis, keyboard navigation over levels, and optional visual side filter; keep click-to-fill, total toggle, and min-qty filter. | Terminal already has useful controls; Binance’s density/pressure presentation is stronger visually. |
| **P2** | **Visual system** | **Reduce border noise and strengthen hierarchy.** Use fewer boxed panels, reserve yellow for primary/active actions and links, unify Buy/Sell button treatments, and align spacing/typography with the existing Binance-derived tokens. | Terminal’s palette and mono numbers are strong, but the nav pill and stacked bordered cards feel busier than Binance. |
| **P2** | **Wallet polish** | **Add asset icons/search, transaction detail drawer with route trace, clearer copy confirmation, and timezone-labelled timestamps.** Consider compact number formatting with full precision on hover. | Improves scanability and auditability of the wallet’s otherwise strong ledger data. |
| **P2** | **Portal completeness** | **Add support/help/announcements links, theme or language affordances, and a clear environment/status page.** Keep the compact app header but expose a footer/utility menu comparable to Binance’s footer and help entry points. | Binance provides obvious help/announcements/footer navigation; terminal’s footer currently only shows connection/demo status. |

## Limitations

- **Logged-out Binance:** private balances, deposits, withdrawals, transfers, positions, order history, and order execution could not be verified. Claims about those areas are marked unverified rather than inferred from other exchanges.
- **Representative numbers only:** Binance prices, volumes, books, and timestamps changed during the capture window (roughly 11:11–11:43 local display time on 2027-01-01). No attempt was made to freeze or normalise the live market.
- **Viewport emulation:** Desktop captures were 1440×1000 (Binance) and 1440×900 (terminal); mobile captures were 390×844 CSS pixels at DPR 2 via Chrome emulation, not physical devices. Soft keyboard, safe-area insets, mobile Safari, and real touch feedback were not tested.
- **Terminal demo state:** test account `user 1`; no final order confirmation, cancellation, amendment, trade, or transfer was submitted. The first-load star modal was skipped only in the isolated headless profile. One transient wallet capture during the session showed empty accounts and “Ledger enforcement is off…”; this occurred during an apparent dev/backend state transition and was not reproducible on the next load, so it is noted as a state-handling risk rather than a confirmed persistent defect.
- **Accessibility scope:** DOM/visual spot checks and keyboard shortcut inspection only; no axe-core/WCAG audit, screen-reader session, contrast measurement, or cross-browser verification. Counts describe the sampled visible DOM at one moment.
- **Tooling:** the `browser` skill load was rejected (`Permission denied: skill`), so the review used Rune browser tools where available plus an isolated headless Chrome/CDP instance. No existing browser tabs were closed or altered.
- **Scope:** Binance was reviewed only on its Spot BTC/USDT page. Binance Futures, Margin portfolio, Wallet, Grid, Options, and logged-in flows were not separately reviewed; local Grid and Options were inspected only enough to note breadth.

## Evidence index

All images are stored in [`reports/assets/binance-vs-terminal/`](assets/binance-vs-terminal/).

| Asset | What it shows |
|---|---|
| `binance-spot-desktop-1440x1000.png` | Binance Spot desktop logged out, Market ticket default |
| `binance-spot-limit-ticket-1440x1000.png` | Binance Limit ticket with TP/SL checkbox and side-by-side forms |
| `binance-spot-tpsl-open-1440x1000.png` | Binance Limit ticket with TP/SL bracket fields expanded |
| `binance-spot-stop-limit-menu-1440x1000.png` | Binance order-type dropdown (Stop Limit, Stop Market, Trailing Stop, OCO, TWAP, POV) |
| `binance-spot-cross-click-1440x1000.png` | Binance Cross margin preview and hourly interest |
| `binance-spot-grid-click-1440x1000.png` | Binance Grid strategy templates |
| `binance-spot-desktop-lower-1440x1000.png` | Binance lower page: login-gated orders/history and Market ticket |
| `binance-spot-chart-1h-1440x1000.png` | Binance chart after switching to 1H |
| `binance-spot-mobile-390x844.png` | Binance mobile Chart tab |
| `binance-spot-mobile-orderbook-390x844.png` | Binance mobile Order Book tab |
| `terminal-spot-desktop-1440x900.png` | Terminal Spot workspace, default 1s chart |
| `terminal-spot-chart-1m-1440x900.png` | Terminal Spot chart after switching to 1m |
| `terminal-spot-data-table-1440x900.png` | Terminal Spot Data OHLCV table |
| `terminal-spot-ticket-advanced-1440x900.png` | Terminal Spot Advanced ticket controls |
| `terminal-spot-order-confirm-1440x900.png` | Terminal Spot inline confirm-order card |
| `terminal-spot-market-order-1440x900.png` | Terminal Spot ticket in Market order mode |
| `terminal-spot-history-1440x900.png` | Terminal Spot History tab and filters |
| `terminal-perp-desktop-1440x900.png` | Terminal Perpetual workspace |
| `terminal-perp-positions-1440x900.png` | Terminal Perpetual Positions with TP/SL and Close |
| `terminal-delivery-desktop-1440x900.png` | Terminal Delivery workspace |
| `terminal-wallet-desktop-1440x900.png` | Terminal General wallet overview |
| `terminal-wallet-lower-1440x900.png` | Terminal General wallet lower tables after the layout update: side-by-side positions, full-width history and all accounts |
| `terminal-first-load-star-modal-1440x900.png` | Terminal first-load GitHub star modal |
| `terminal-hotkey-help-1440x900.png` | Terminal keyboard shortcuts modal |
| `terminal-notifications-1440x900.png` | Terminal notifications dialog |
| `terminal-spot-mobile-390x844.png` | Terminal Spot mobile initial viewport |
| `terminal-spot-mobile-trade-sheet-390x844.png` | Terminal Spot mobile Trade bottom sheet |
| `terminal-grid-desktop-1440x900.png` | Terminal Spot Grid bot workspace |
| `terminal-options-desktop-1440x900.png` | Terminal Options chain workspace |
