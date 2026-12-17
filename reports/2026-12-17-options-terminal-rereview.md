# Options Trading Terminal Re-review — Automation vs Manual Workflow

**Review date:** 2026-12-17, ~04:15–04:29 UTC (12:15–12:29 local)
**Target:** live `http://127.0.0.1:8080/?view=options` — `matchengine-trading-terminal:0.0.38`, bundle **`assets/index-ERV6Yupr.js`** (the terminal was rebuilt/rolled since the 03:09–03:29 review; previous bundle was `index-DSliNDsr.js`)
**Scope:** Options workspace end to end (default landing, chain, ticket, quotes, positions/close, order history/exercise/transactions, chart & book, strategy & IV, mobile) plus a read-only click-count comparison against Spot and Perpetual to test the observation that Options is “less manual”.
**Users exercised:** user 1 (spot/perp maker), user 3 (options maker/market maker), user 4 (clean funded options test account, ~49,995 USD options collateral)
**Products/protocols probed:** live `/options/v1/*`, `/eapi/v1/*`, `/api/v1/backends`, `/md/ws` and `eapi` depth/trades; source reviewed read-only (`trading_terminal/src/**`, `order_system/src/**`, `options_ledger/src/**`).
**Changes made:** none to exchange, terminal, BFF, or Kubernetes. **No orders were submitted, amended, or cancelled; no transfers were made.** UI clicks were limited to selecting chain cells, the Mark quick-price button, changing tabs, and clicking Close on an expired position to observe its prefill; no submit button was pressed.

> **Live data-plane caveat:** `quick-options-pricer` was `2/2 Running` during most of this pass (restart count rose 29 → 33 over the session), but it is still periodically restarting with `snapshot refresh failed error=underlying sources: stale_underlying` (e.g. 04:22:35 UTC). One page load around 04:17 UTC therefore showed `mark unavailable` + “Mark is stale” for several seconds while chain values were populated; a fresh load at 04:20 UTC was `mark live` within ~1 s. Treat the intermittent stale state as upstream/infra instability (already documented in `2026-12-17-live-terminal-mm-trader-review.md`, TMR-08), not as the terminal inventing stale data.

---

## 1. Executive summary

**Your observation is correct on the happy path: Options is less manual than Spot/Perp — but it is less consistent.**

When the market data is healthy and the user clicks a priced chain cell, Options collapses several manual fields into one action:

| Step | Spot | Perp | Options |
|---|---|---|---|
| Pick instrument/contract | Market fixed | Market fixed | Click call/put Ask or Bid cell → **contract + side + limit price set in one click** (verified: Put 640 bid → `Sell / Write PUT`, price `12.62`; Call 640 bid → `Sell / Write CALL`, price `6.54`; Put 640 ask → `Buy PUT`, price `12.70`) |
| Quantity | Blank → needs typing or 25/50/75/100% click | Blank → needs typing or quick % | Pre-filled `1` contract (min order) |
| Side | Manual Buy/Sell tab | Manual Buy/Long or Sell/Short | Inferred from Ask (Buy) vs Bid (Sell/Write) |
| Quote/risk | Total + freeze preview; then confirmation | Perp terms + margin preview; then confirmation | Margin quote + payoff + risk epoch auto-fetch (~1 s) |
| Submit | `Review Buy GBP` → confirmation card → `Confirm Buy GBP/USD` (**4 clicks total** for book price + 50% quick amount + Review + Confirm) | Same 2-step Review/Confirm (**4 clicks** after book price + 50%) | `Buy CALL` / `Sell / Write PUT` submits directly (**2 clicks total**: chain cell + submit, no confirm screen) |

**However, the first-use defaults and edge flows add manual work or are unsafe:**

1. **P0 — Selecting a pending expiry (e.g. `12-17`) still arms the ticket for a HALTED contract.** The previous default-expiry bug is fixed (fresh `?view=options` now defaults to `12-25`), but 126 of 146 listed contracts are still PENDING/HALTED and remain clickable tabs. Clicking `12-17` shows 21/21 rows with n/a BBO, yet auto-selects `QQQ-261217-635-C` (`listed`, `tradingStatus=HALTED`), seeds `2.79`, gets a 200 margin quote (`Premium 279.00 / Required hold 279.08 / Max 179`), and enables `Buy CALL` for user 4 with no lifecycle warning. `/api/v1/backends` still reports `tradingStatus:"TRADING"` for that pending target while `/eapi/v1/exchangeInfo` and `/options/v1/chain` say `HALTED`.
2. **P1 — Expired/rotated positions are still half-broken.** User 3's row is rendered as raw `contract 685209127`, mark/uPnL/leverage `—`, with active `Add margin` / `Close`. Clicking `Close` seeds the reduce-only ticket for an unavailable contract, the selection effect falls back to a live ATM contract, and the resulting margin quote returns `400 options_invalid_order`; the ticket shows a misleading “The engine rejected the order shape…” banner and leaves `Reduce-only` checked on an unrelated contract. A valid reduce-only quote for an actual live position does return 200, so the failure is specifically the rotated/expired-position path plus wrong-contract fallback.
3. **P1 — Options Order history never loads full history.** Opening `Order history` calls `getOptionOrders(source.id, ..., 512)` where `source.id` is the first listed target (`QQQ-261217-585-C`, pending). With the BFF now honoring `symbol` scope, `/options/v1/orders?symbol=qqq-261217-585-c` returns **0 rows**; no `underlying` scope or `X-Options-Next-Before` pagination is used. The tab stays at `Order history 50` (the private SNAPSHOT recent window) while `/options/v1/overview` has **200 orders** (170 filled + 30 open in one check; 40 open in another) and its CSV exports only those 50 rows. `Exercise history` shows raw legacy IDs (`contract 685209090` …) for all 18 settlements.
4. **P2 — Initial selection is still off-ATM and ticket price stays `0`.** Fresh load at an index of 633.90 highlighted `630.00 ATM` (or 640 at 640.56) but selected `QQQ-261225-650-C`; `Limit price` remained `0` at t+1–3 s until a manual Mark/chain click. Clicking a chain Ask/Bid cell bypasses this, but relying on the default contract requires manual correction and clicking a quick price.
5. **P2 — Chart & book is intermittently empty and churns WebSocket subscriptions.** In one run the live `QQQ-261225-630-C` tab showed “Book is empty / no data” and “0/0 trades” for ~9 s even though `/eapi/v1/depth` and `/eapi/v1/trades` had live data. A repeat run populated the book (15.55 / 15.44) and 50 trades. WS logs show the `qqq-630c` depth/trade streams subscribed/unsubscribed/resubscribed **three times within 46 ms** on contract selection (`useOptionsMarket` effect resets/subscriptions), causing snapshot replay races.
6. **P2 — Mobile Options still needs manual fighting.** At 390×844 the chain is 860 px inside a 380 px horizontal scroller (puts off-screen), the fixed `Trade` FAB overlaps the `Exercise history` and `Transactions` tabs (247–329 px and 329–437 px vs FAB 282–374 px), and the ticket still opens with `Limit price 0` and off-ATM default (`650` vs ATM `640`). The bottom sheet itself works (742 px, scrollable).

**Overall options readiness: 2.4 / 5** — excellent interactive ideas and much less manual on a single-leg order, but not trustworthy for live options/market-making until non-trading tabs are gated and the expired-position/history/initial-selection defects are fixed.

---

## 2. What changed since the previous review (verified)

- **Default expiry fixed:** fresh `?view=options` now selects `12-25` and rewrites the URL to `expiry=1798156800000`, instead of landing on pending `12-17`. Source: new `defaultOptionExpiry(expiries, tradingExpiries, now)` in `trading_terminal/src/lib/optionLifecycle.ts:30-46`, used by `OptionsPage.tsx:226-238`.
- **Live bundle changed:** `assets/index-ERV6Yupr.js`; `quick-terminal-546b75795c-829bf` rolled ~9–20 minutes before this pass. The old default-expiry finding from `2026-12-17-live-terminal-mm-trader-review.md` and the other trader audit is therefore closed for the default landing, but not for manually selected pending tabs.
- **Options maker healthy during the pass:** 20 bids / 20 asks across 20 trading contracts, underlying moved from 633.90 → 640.56 in live pricer data; options chain/bid/ask updated accordingly.
- **Reduce-only quote path itself works:** direct `GET /options/v1/margin/quote?...side=sell&reduce_only=true...` against a real live user-2 position returned 200 (`required_hold:"0"`, `max_contracts:"1000"`). The problem is the expired/rotated Close path.

---

## 3. Findings table

| ID | Sev | Area | Finding | Live evidence / source | Recommended fix |
|---|---|---|---|---|---|
| **OPT2-01** | **P0** | Lifecycle / order entry | Pending/HALTED expiry tabs remain selectable and arm a fully quoted, submit-enabled ticket; discovery still disagrees on status. | Click `12-17` as user 4 → 21/21 chain rows n/a BBO; ticket `QQQ-261217-635-C`, badge `listed`, Mark `2.79`, quote `Premium 279.00 / Required hold 279.08 / Max 179`, submit `Buy CALL` disabled=false, no warning. `/eapi/v1/exchangeInfo` → `status:PENDING, tradingStatus:HALTED`; `/api/v1/backends` → `tradingStatus:TRADING`; `/options/v1/contract` → `status:listed, tradingStatus:HALTED`. `OptionTicket.tsx:87-88`, `OptionsPage.tsx:873` header tabs, `optionLifecycle.ts:16-29`. | Drop or visibly disable non-trading expiry tabs; require ledger `Trading` for quote/quote endpoint and ticket; preserve `tradingStatus` from exchangeInfo; make `/api/v1/backends` use contract status; show a blocking banner on pending series. |
| **OPT2-02** | **P1** | Positions / Close | Expired/rotated positions show raw IDs and dead markers but active Add margin/Close; Close seeds the wrong contract and emits a 400 quote + misleading error. | User 3 row `contract 685209127 SHORT 1 46.41 — — 13,600 — 0 Add margin Close` (status ExpiryHalt, expiry 1797454800000, mark null). Clicking Close checked `Reduce-only` on live `QQQ-261225-630-C`, requested `/options/v1/margin/quote?...user_id=3&side=buy&price=11.31&volume=1&reduce_only=true...` → 400 `options_invalid_order`; banner “The engine rejected the order shape. Check the price tick, quantity step and order type.” `OptionsPage.tsx:630-644, 778-798, 516-545`; `OptionsBottomTabs.tsx:303-386`. | Resolve legacy contract labels from positions/settlement metadata; show ExpiryHalt/Settling status; disable/remove Add margin/Close unless a valid tradable contract exists; never auto-select another contract on miss; map the quote 400 to a meaningful action error. |
| **OPT2-03** | **P1** | Order history / Exercise history | Lazy Order history request uses one pending target symbol and ignores pagination; history stays at 50 recent rows vs 200 overview. Exercise history shows raw old contract IDs. | `OptionsPage.tsx:712-720` uses `getOptionOrders(source?.id, …, 512)`; `options.ts:535-544` sends `symbol=`; live source is `QQQ-261217-585-C` (first target, pricer true); `/options/v1/orders?symbol=qqq-261217-585-c&user_id=3&open=false&limit=512` → 0 rows. UI `Order history 50`; `/options/v1/overview` → 200 orders (30–40 open); contract-scoped endpoint has 512-row pages. Exercise history rows `contract 685209090 ...` all raw. `OptionsBottomTabs.tsx:262,474-520`. | Call `/options/v1/orders?underlying=QQQ&user_id=…&open=false&limit=512` (no `symbol`), follow `X-Options-Next-Before` until exhausted, show loaded/total range and loading/failed state; include contract metadata/symbol lookup for old settlements. |
| **OPT2-04** | **P2** | Initial selection / ticket | Fresh options load selects a non-ATM contract and leaves Limit price at `0`. | At 04:20 UTC user4: index 633.90, ATM row `630.00ATM`, selected `650.00`, ticket `QQQ-261225-650-C`, price `0`, submit disabled `enter a valid price and contract quantity` at t+1–3 s; Mark click fills price and quote. `medianStrike` fallback + selection effect `OptionsPage.tsx:92-120,516-545`; ticket seed `OptionTicket.tsx:159-185`. At 04:17 with index 633.90 it was 650 vs ATM 630; later index 640.56 selected 650 vs ATM 640. | Defer initial selection until live underlying mark exists (or re-center while untouched); seed only from live ask/mark >0; never leave `0` as a valid price; highlight waiting-for-mark state. |
| **OPT2-05** | **P2** | Chart & book / WS | Intermittent empty book and no trades for a live quoted contract; WebSocket subscribe/unsubscribe churn on selection. | First run: Chart & book `QQQ-261225-630-C` showed `no data`, `Book is empty`, `0/0` trades for ~9 s while REST `/eapi/v1/depth` (11.26/11.34) and trades existed; repeat run populated book (15.44/15.55) and 50 trades. Browser WS sent log: for `qqq-630c` SUBSCRIBE id8, UNSUB id9, SUB id10, UNSUB id11, SUB id12 within 46 ms; trade replay frames repeated (150 trade frames = 3×50). `useOptionsMarket.ts:192-430` resets bookRef and resubscribes; no timeout fallback once `sharedSymbol` exists (`:385-400`). | Stabilize effect deps by `feedSymbol`/contract id only; don't reset on spec/row identity churn; if no frame within ~1–2 s or WS stale, fall back to `/eapi/v1/depth` + `/eapi/v1/trades`; suppress duplicate snapshot replay. |
| **OPT2-06** | **P2** | Mobile | 860 px chain inside 380 px horizontal scroller; Trade FAB overlaps bottom tabs; initial price 0 / default off-ATM. | 390×844: `.options-chain-scroll` client 380 / scroll 860; `Trade` rect x282–374 y794–828 overlaps `Exercise history` (x247–329) and `Transactions` (x329–437); bottom-head scrollWidth 550; sheet opens 743 px; price `0`, selected 650 while ATM 640. `styles.css:1397-1400,2089-2160,2421,2447+`. | Add Calls/Puts compact mobile layout or 2-column cards; move FAB above tab bar or reserve bottom padding; make tab strip scrollable without overlap; same initial selection/price fixes as OPT2-04. |
| **OPT2-07** | **P3** | Risk display / metadata | Funded options account with no risk record shows Free margin — / Health — and “No options margin record yet.” | User 4 overview: `account.available:"49995", held:"0", risk:null`; ticket shows Available 49,995, Free margin —, Health —; user 3 has populated risk (health 84.5). | Show explicit “risk checkpoint appears after first risk event” or compute available/free margin from account; don’t present account as incomplete when collateral is funded. |
| **OPT2-08** | **P3** | Keyboard / accessibility | Chain clickable price cells are `<td>` without tab semantics; row keyboard shortcut only selects the call row (B/S/Enter/Space), so keyboard users cannot pick a put or a specific bid/ask price. | `OptionsChain.tsx:308-365,417-447`: row `tabIndex=0`, keydown selects `row = call ?? put`; `PriceCell` is clickable `td`, no role/tabIndex. | Make bid/ask/mark cells focusable buttons or grid cells with arrow navigation; add separate put/call shortcuts; expose selected/reserved states with aria. |

---

## 4. Detailed notes

### 4.1 The “less manual” comparison in practice

**Where Options wins**
- A single click on a chain price cell is a complete order intent seed: contract, side, and limit price all update. Verified live for puts and calls:
  - Put 640 bid (12.62) → selected `QQQ-261225-640-P`, side `Sell / Write`, price `12.62`, auto quote `Premium received 1,262.00 USD`, `Required hold 12,800.00`, `Initial margin 12,800.00`, `Maintenance 12,023.00`, effective leverage `0.10x`, `Max contracts 3`, `Risk epoch 47161`, `Quote age 1s ago`, submit `Sell / Write PUT` enabled.
  - Call 640 bid (6.54) → `Sell / Write CALL`, price `6.54`, required hold `12,800`, Max 3, quote age 1s.
  - Put 640 ask (12.70) → `Buy PUT`, price `12.70`, `Premium 1,270.00 / Required hold 1,270.00 / Max 39`.
- Quantity defaults to 1 contract, contracts are integer-only, and the margin quote + payoff + risk epoch refresh automatically (including `stale_risk` retry logic in `OptionTicket.tsx`).
- No Review-vs-Confirm double step for options, whereas Spot and Perp both present a confirmation card (`Confirm Buy GBP/USD`, `Confirm Buy BTC/USDT`) after `Review`. On live inspection Spot/Perp required: click book ask (price) + click 50% (qty) + Review + Confirm = 4 clicks; Options can be 2 clicks.
- Normal live-position Close seed is conceptually good and its quote path works when a real position exists (verified user-2 live position reduce-only quote returned 200 with required_hold 0). The failure is the expired/rotated path.

**Where Options still forces manual work or breaks automation**
- Initial load selects 650-C instead of the ATM 630/640 strike and shows `Limit price 0`; user must manually click the desired contract or Mark/Bid/Ask.
- Tabs for PENDING expiries look identical to the trading expiry. Once clicked, the chain is n/a and ticket still becomes armed/quoted — this should not be a manual avoidance exercise.
- Order history tab requests a single pending target and returns 0 additional rows; trader cannot inspect fills beyond the 50-row snapshot, and CSV exports only that snapshot.
- Expired/rotated positions can't be closed through the automated Close flow; clicking Close contaminates the ticket for an unrelated active contract and triggers a mockable 400 error.
- Chart & book / WS subscription resets create intermittent empty data; mobile layout/horizontal scroll/overlap still add friction.

### 4.2 Pending expiry behavior (OPT2-01) detail

- Header tabs are rendered from all non-expired chain rows (`expiries` includes 12-17, 12-18, 12-21, 12-25) with no status or quote count (`OptionsHeader.tsx:108-133`, `OptionsPage.tsx:217-226`).
- `12-17` 635-C live:
  - Chain: 21 rows rendered, all 21 have `n/a` in price/IV cells (no engine BBO).
  - Ticket: badge `listed`, Mark `2.79`, `Limit price 2.79` auto-filled only because the row selection with mark fallback seeded it; quote returns from BFF `Premium 279.00 USD / Fee 0.08 USD / Required hold 279.08 USD / Max contracts 179 / Risk epoch 47061`; button `Buy CALL` enabled, no banner.
  - API: `/eapi/v1/exchangeInfo` says `status:PENDING`, `tradingStatus:HALTED`, `phase:"ready"`; `/options/v1/contract` says `status:"listed"`, `tradingStatus:"HALTED"`; `/api/v1/backends` (legacy target) still says `phase:"ready"`, `tradingStatus:"TRADING"`.
  - Ledger accepts new risk only for `ContractStatus::Trading` (`options_ledger/src/types.rs:249-252`), so this flow creates a doomed margin quote / possibly doomed intent if submitted. No order was submitted.
- Source: `OptionTicket.tsx:87-88` treats `listed` as allowed risk; `riskPhaseAllowed` accepts `ready`/`listed`/`feed_pending` (`optionLifecycle.ts:17-29`); BFF `options_flow.rs:222-229` accepts the same phases; `/api/v1/backends` computes status from phase without contract status (`order_system/src/state.rs:1040-1070`).

**Recommended:** Keep pending expiries visible as informational tabs with a clear `Pending / Opens …` badge, disable price cells and ticket submission for them, reject margin quotes and order placement server-side with `contract not trading` before intent creation, and unify `tradingStatus` across all discovery/order endpoints/tests.

### 4.3 Order history / exercise history detail (OPT2-03)

- Live `/options/v1/overview?user_id=3&symbol=QQQ-261225-640-C` contained 200 orders across 20 contracts and 18 settlements; `Order history` count in UI was **50** and remained 50 after clicking the tab and waiting >2 s. Network log showed one `/options/v1/orders` request; source shows it calls `getOptionOrders(source?.id, ..., 512)` where `source` is the first active listed target with a pricer — live `QQQ-261217-585-C` (pending). `/options/v1/orders?symbol=qqq-261217-585-c&user_id=3&open=false&limit=512` returned `[]`. `getOptionOrders` always passes `symbol=<target>` (`options.ts:535-544`), and there is no pagination header handling in the terminal.
- The private SNAPSHOT/recent window is only 50 orders (`Order history 50`); after the empty lazy load, `relevantOrders` merges the 50 recent rows over nothing, so history stays capped at 50; CSV exports the same 50.
- The BFF now scopes by `symbol`; contract-scoped page returns 512 rows for active contracts (e.g. `qqq-261225-640-c` n=512). For ledger-wide history the terminal should query `underlying=QQQ` without `symbol` and follow `X-Options-Next-Before` / `X-Options-Has-More`; it should display total/loaded and expose a loading/error state (currently silent).
- Exercise history table resolves labels via `contractLabel` which only searches current 146 targets; old 12-16 settlement contracts are absent, yielding raw `contract 685209090`, `685209096`, etc. `contractLabel` falls back to `contract ${id}`; `/options/v1/contract?symbol=685209127` returns unknown target. Use settlement/overview contract metadata or a historical contract registry.

### 4.4 Expired/rotated positions & Close detail (OPT2-02)

- `/options/v1/overview` user 3 currently reports position `685209127` size `-1`, state `Open`, status `ExpiryHalt`, expiry `1797454800000` (~12-16 21:00 UTC, >6 hours past), mark `null`. It is not in the current target catalog (current catalog only contains 12-17/18/21/25 expiries; 59 contracts per maker log in 12-16 slot + 20 trading?).
- UI row: `contract 685209127 | SHORT 1 | entry 46.41 | mark — | uPnL — | margin 13,600 | leverage — | realized 0` with active `Add margin` and `Close`.
- Clicking Close triggers `closePosition` seed for contract 685209127; since `chainRow` is null, `optionCloseSeed` still returns a seed with side `Buy` (short close), volume 1, price `""`; selecting the unavailable contract causes the selection effect to fall back to the nearest live chain row (630-C at the time) while the seed applies `reduceOnly=true`. The ticket then asks for a reduce-only quote on 630-C for user 3 (who has no 630-C position), BFF returns `400 options_invalid_order`, and the UI displays the generic “The engine rejected the order shape. Check the price tick, quantity step and order type.” banner; no specific expired-position error is shown. In an earlier 03:1x run the same click visibly moved the ticket from 650-C to 640-C.
- Normal live-position Close is separate: a live reduce-only quote with a matching position returns 200, so the underlying quote endpoint is not universally broken; only the missing/untracked contract path and metadata handling are.

### 4.5 Initial selection / price zero detail (OPT2-04)

- `medianStrike` returns the middle strike (650 for 10 strikes 600–690), and before the live underlying mark arrives `nearestRow` uses that fallback; the effect sets selection + seed once and early-returns when `selectedRow` exists (`OptionsPage.tsx:92-120,516-545`). Later live index updates never re-center.
- Fresh load at 04:20 UTC (index 633.90, header ATM 630): URL `?view=options&underlying=QQQ&expiry=1798156800000&contract=11`; selected strike `650.00`, ATM `630.00ATM`; ticket `QQQ-261225-650-C`, `Limit price 0`, submit disabled until manual click. At 04:25 mobile (index 640.56, ATM 640): same default contract 650, price 0.
- Ticket is otherwise fast once seeded: clicking Mark fills the price and quote appears in ~1s; clicking a chain Ask/Bid cell directly sets a valid price and contract.

### 4.6 Chart & book, WebSocket churn and data fallback (OPT2-05)

- First Chart & book run for live `QQQ-261225-630-C` showed `no data`, `Book is empty — no resting orders right now`, and `TRADES 0/0 no trades yet` for >9 s while the ledger had `11.27/11.35` and `/eapi/v1/depth` / `/eapi/v1/trades` returned data. A separate run populated the book (`15.44/15.55`) and 50 replayed trades within ~3 s.
- Browser WS sent log during selection showed repeated unsubscribe/resubscribe for the same streams:
  - `qqq-650c` streams: SUBSCRIBE id4, UNSUBSCRIBE id5, SUBSCRIBE id6 within ~16 ms.
  - After selecting 630-C: SUBSCRIBE id8, UNSUBSCRIBE id9, SUBSCRIBE id10, UNSUBSCRIBE id11, SUBSCRIBE id12 within 46 ms.
  - Received 3 `depthSnapshot` frames and 150 trade replay frames (3 × 50), 610 kline frames on one page session.
- Source: `useOptionsMarket` effect starts by `reset()`-ing the book/bars/handlers and calls `startShared` when `sharedSymbol` resolves, with a dependency list that includes target/row/identity objects and feed metadata (`useOptionsMarket.ts:192-430`); it chooses WS whenever the symbol exists and has no “no frames received → REST fallback” timeout (`:385-400`). `startRest` exists and uses `/eapi/v1/depth` + `/eapi/v1/trades` but only when `sharedSymbol` is empty or catalog hasn’t loaded.
- Options chart itself shows a flat dotted/step line with “intraday history loaded” (1s/1m only); trades replay includes old timestamps (e.g. 04:17:47) and cost 50 rows per resubscribe.

### 4.7 Mobile recheck (OPT2-06)

At 390×844 (`v2_options_mobile.png`, `v2_options_mobile_sheet.png`):
- Default expiry now `12-25`, header `mark live`, selected contract `QQQ-261225-650-C`, `Limit price 0`; ATM row at index 640.56 is `640.00ATM`.
- `.options-chain-scroll` = 380 px client / 860 px scroll; sticky strike column not visible without swiping; only Calls side visible initially.
- `.options-bottom-head` scrollWidth 550 vs 380; fixed `Trade` button overlaps `Exercise history` and `Transactions` tabs (overlap measured true for both).
- Tapping `Trade` opens the bottom sheet correctly (390×742.7, internal scroll 890 px), so the sheet mechanism itself is good; the overlap and default price/selection remain.

### 4.8 Smaller observations

- `OptionsBottomTabs` tabs use clickable `<button>` elements inside `role=tablist` without `role=tab`/`aria-selected`; keyboard tab semantics incomplete. `OptionsChain` price cells are clickable `<td>` and inaccessible by keyboard; row key shortcuts (`B`, `S`, `Enter`, `Space`) always target the call row (`OptionsChain.tsx:308-365,417-447`).
- `OptionsStrategy` clearly says “Analyse a multi-leg payoff; execute each leg from its own ticket” and presets/IV surface render; atomic multi-leg execution remains absent by design (multi-leg users must manually submit each leg one at a time).
- User 4 has 49,995 USD available but no `risk` record in overview, showing `Free margin —` / `Health —` / “No options margin record yet.”; user 3 has a populated risk record (health ~84.5, free margin ~951,677), so this is specific to accounts with no risk checkpoint yet.
- Account-level `available`/`held` display uses exact strings; option fees show 0.08 USD etc; quote age/risk epoch are visible and helpful.

---

## 5. Binance comparison (options-specific)

| Capability | Binance reference | Current Match terminal | Gap |
|---|---|---|---|
| Expiry selector | Only tradable series actionable; upcoming clearly marked | Default now lands 12-25; pending 12-17/18/21 tabs look identical and arm ticket with n/a quotes | OPT2-01 |
| Contract click → ticket | Clicking bid/ask populates side/price | Works well (also seeds quantity 1) | Strength; preserve |
| Default contract/price | ATM-focused with live price | Off-ATM 650 and price 0 until manual click | OPT2-04 |
| Order confirmation | Optional/default confirmation for orders | Single-click submit, no review step while spot/perp have Review+Confirm | Tradeoff; optionally offer confirmation above configurable size/one-click toggle |
| Order history | Full account history, filters, pagination, CSV | Lazy fetch queries one pending target → no additional rows; stays at 50; CSV only 50 | OPT2-03 |
| Expired/settled positions | Visible with settlement details; no new actions | Raw `contract 685209127`, no mark/uPnL, active Add margin/Close; Close breaks | OPT2-02 |
| Chart & book | Live book/trades or clean fallback | Intermittent empty book/no trades due WS churn; no REST timeout fallback | OPT2-05 |
| Options chain mobile | Compact calls/puts on mobile | 860 px horizontal scroller; Trade FAB overlaps tabs | OPT2-06 |
| Margin/risk visibility | Available/held/IM/MM/health always shown for funded account | User 4 `risk:null` → free margin/health — until first risk event | OPT2-07 |
| Keyboard/a11y | Full keyboard trading | Put/bid/ask cells mouse-only; row shortcuts target calls only | OPT2-08 |
| Multi-leg | Atomic combo orders / strategy execution | Analysis-only; each leg manually submitted separately | Product decision; show copy already explains; queue/send-all enhancement |

---

## 6. Prioritized remediation roadmap

### P0 — gate non-trading contracts (done for default, still open on manual tabs)
1. **OPT2-01:** Disable/remove new-risk ticket for any `PENDING`/`HALTED`/non-`Trading` expiry; show clear status badge on tabs; make BFF `/options/v1/margin/quote` and order placement reject non-trading contracts before intent; unify `/api/v1/backends`, `/eapi/v1/exchangeInfo`, `/options/v1/contract`, `/options/v1/chain` tradingStatus; add E2E test for selecting 12-17 and asserting ticket blocked.
2. **OPT2-02:** Handle rotated/expired contracts explicitly. Resolve labels from positions/settlement metadata, show lifecycle state, disable Add margin/Close for un-tradable/settling contracts, never auto-fallback selection to a different contract when a Close/action targets an unavailable contract. Map `options_invalid_order` quote failures to clear actions (prefer blocking before request).
3. **OPT2-03:** Fix `loadHistory` to query underlying-wide orders (`underlying=QQQ`, no `symbol`) and paginate with `X-Options-Next-Before`; show loading/error/total; include old contract labels for settlements.

### P1 — automation correctness
4. **OPT2-04:** Defer initial selection until live index/mark or re-center ATM while untouched; prefill live ask/mark price once (never `0`), keep synced until user edits; test delayed mark/deep link/default load.
5. **OPT2-05:** Stabilize `useOptionsMarket` effect deps and stop reset/resubscribe churn; add frame-timeout fallback to `/eapi/v1/depth` + `/eapi/v1/trades`; unit/E2E test for empty WS feed.
6. **OPT2-06:** Mobile fixes: Calls/Puts toggle or card layout, reserve space/move Trade FAB so bottom tabs remain clickable, minimum touch/type sizes.

### P2 — polish & parity
7. **OPT2-07:** Show funded-account available/held and explain risk checkpoint absence; optionally treat free margin = available until first risk record.
8. **OPT2-08:** Keyboard/screen-reader access for chain cells (buttons or grid with arrow navigation), tab semantics for lower/workspace/settings tablists, focus management after selecting contract/opening sheet.
9. **Enhancements:** optional one-click vs confirm setting for options; batch leg send from strategy builder (queue into ticket one by one or atomic combo when ledger supports it); expiry strip with quote counts and clickable pending informational view; recent trades/book depth aggregation in chart/book; option chain filters/persistence; direct contract search; richer order history filters/export; aggregate options Greeks by expiry already partially present only in strategy view; notification grouping for MM fills.

---

## 7. Evidence and limits

**Key commands/probes**
- `curl /eapi/v1/exchangeInfo`: four expiries — 3×42 PENDING/HALTED, 1×20 TRADING (12-25); first option symbol `QQQ-261217-585-C` (`pricer:true`, `phase:"ready"`, `tradingStatus:"HALTED"`).
- `curl /api/v1/backends`: options phase counts `[{"phase":"ready","n":126},{"phase":"trading","n":20}]`; pending target `QQQ-261217-635-C` reports `tradingStatus:"TRADING"` (inconsistent with eapi/chain/contract `HALTED`).
- `curl /options/v1/overview?user_id=3&symbol=QQQ-261225-640-C`: 200 orders (170 Filled / 30 Open or 160/40 at another instant), positions including `685209127` ExpiryHalt size -1 mark null, 18 settlements.
- `curl /options/v1/orders?symbol=qqq-261217-585-c&user_id=3&open=false&limit=512` → `[]`; `symbol=qqq-261225-640-c` → 512 rows.
- `curl /options/v1/margin/quote?...reduce_only=true` for a real user-2 option position → 200 (`required_hold:"0"`); same for user-4 no-position / expired-close wrong contract → 400 `options_invalid_order`.
- `/md/ws` probes: `qqq@optionMarkPrice` frames (`E`, `h`, `bo`, `ao`, `contract`) and `qqq-630c` depth/trade streams; browser WS log showed repeated subscribe/unsubscribe cycles for the same contract streams.
- Pricer pod: `2/2 Running`, restart count rose 29 → 33 over the session; logs at 04:22:35 UTC still show `snapshot refresh failed error=underlying sources: stale_underlying`.

**Artifacts in temporary folder (`/private/var/folders/mk/qnkcydv94wj4dkjns3s0h72h0000gn/T/opencode/`)**
- `v2_options_landing.png` — fresh default 12-25 load, selected 650 vs ATM, price 0, stale/health state.
- `v2_options_after_call_ask.png` — chain click seeding call ticket + quote.
- `v2_options_pending_armed.png` — pending 12-17 tab with all n/a chain and armed Buy CALL ticket for user 4.
- `v2_options_chartbook.png`, `v2_options_book_focus.png` — Chart & book empty/populated runs.
- `v2_options_strategy.png` — Strategy & IV analysis-only copy/presets.
- `v2_options_positions_user3.png`, `v2_options_history.png` — expired position Close error and history tab.
- `v2_spot_confirm.png`, `v2_options_mobile.png`, `v2_options_mobile_sheet.png` — spot confirmation flow and mobile options layout/sheet.
- Scripts/outputs: `options_review_v2.out`, `options_focus_v2.out`, `options_book_focus*.console`, `options_mobile_v2.console`.

**Limitations**
- No live order was submitted, so OPT2-01’s ultimate rejection path was inferred from the ledger’s `accepts_new_risk` gate plus the 200 margin quote/enabled submit; no intent was created.
- Options pricer instability is external and periodic; health displays may be briefly stale immediately after a pod restart.
- Full account risk record for user 4 is absent because no risk event has occurred; did not force an order to check display after first fill.
- Multi-leg strategy presets and Add margin panel were not deeply re-exercised in this pass beyond rendering/reading the live UI and source; prior audit covered transfers/strategy interactions.
