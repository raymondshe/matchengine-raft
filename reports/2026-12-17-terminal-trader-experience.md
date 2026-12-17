# Match Engine Trading Terminal — Trader Experience Audit

- **Date:** 2026-12-17 (UTC; live testing 02:34–03:28 UTC / 10:34–11:28 UTC+8)
- **Auditor:** subagent acting as a trader (desktop + narrow/mobile viewport)
- **Scope:** live `http://127.0.0.1:8080/` (OrbStack `match-quickstart`), `order_system` BFF, `market_data_system` `/md/ws`, options BFF `/options/v1`, wallet/transfers
- **Deliverable:** this report only. No application source, manifests or commits were changed by this audit.

---

## 0. Executive summary and trader-readiness verdict

**Overall verdict: NOT trader-ready for real trading, and only partially demo-ready.** The shell is visually strong and much of the plumbing works (clean Binance-style `exchangeInfo` discovery, live market data over one `/md/ws`, private order/account pushes, a usable perp close/TP-SL path, an attractive chain-first options page, and working collateral transfers). However, the **core spot/perpetual order lifecycle is broken by a repeatable state-synchronisation defect**:

1. **A newly accepted order is often invisible in Open Orders** after placement. The result banner says `Open · intent … engine sequence 137074 · open`, the BFF state contains sequence `137074`, the order book shows the order at `1.10000`, but the Open Orders tab says `Open orders 0 / No resting orders`. It only appears after a full page reload. Reproduced **5/5 attempts** on bundle `index-gM5UH0gA.js` and again on the final live bundle `index-DSliNDsr.js` for both **spot and perp**.
2. **Cancel does not remove the row** from Open Orders. The cancellation succeeds in the BFF (state `orders.total = 0`), but an immediate cached `/api/v1/state` read overwrites the private-stream patch and the row stays visible with Cancel/Amend buttons. Reproduced on spot and on perp conditional OCO orders.
3. **Amend reverts the row to the old order identity.** Amending spot seq `138375` from `1.10000` to `1.10001` succeeds in the BFF (`seq 138394`, price `1.10001`), but the UI keeps showing `138375 / 1.10000` indefinitely. Clicking Cancel on that stale row sends the old sequence and fails; the real amended order cannot be managed without reloading.

These are not cosmetic: a trader cannot see, amend or cancel accepted orders with confidence, and a hidden live order can fill without the trader being able to act on it. I classify them as **P0 blockers**.

The options page has two additional major first-use defects: on first load (and deep links) it defaults to the nearest expiry `12-17`, whose series has no live book and is reported `HALTED/PENDING` by `/eapi/v1/exchangeInfo` and `/options/v1/chain` (only `12-25` is `TRADING`), and the ticket seeds **`Limit price 0`** before live marks arrive, never correcting it. The user sees a chain of empty bid/ask cells, an empty contract book, a disabled Buy button and a `0` price field until they manually click another expiry and a quick-price button.

The live bundle changed **twice during the audit** because another process was rebuilding/rolling out the terminal (`index-_D2QKHUK.js` → `index-gM5UH0gA.js` → `index-DSliNDsr.js`). All P0 findings were reproduced again on the final bundle `index-DSliNDsr.js`; wallet flows were exercised on `index-gM5UH0gA.js` (wallet code unchanged in the final bundle) and spot/perp/options keyboard, mobile, wallet visual and socket checks were also run on `index-DSliNDsr.js`.

**Counts:** 3 P0 blockers, 5 P1 major findings, 12 P2 minor/polish findings, plus a Binance-parity enhancement backlog.

---

## 1. Environment tested

| Item | Value |
|---|---|
| Terminal URL | `http://127.0.0.1:8080/` (nginx → order BFF `/api/*`, `/options/*`, `/eapi/v1/*`; market data `/md/*`, `/md/ws`) |
| Direct BFF | `http://127.0.0.1:18081/` (port-forward) |
| Control plane | `http://127.0.0.1:8099/` |
| Live bundle at start | `/assets/index-_D2QKHUK.js` (as stated in task; HTML mtime 02:28 UTC) |
| Intermediate bundle | `/assets/index-gM5UH0gA.js` (deployed ~02:48 UTC; pod roll interrupted one script with `ERR_CONNECTION_REFUSED`) |
| **Live bundle at end** | **`/assets/index-DSliNDsr.js`** (dist mtime 03:03 UTC, pod `quick-terminal-7bff46dbcf-dzst4` running 25m at 03:28 UTC) |
| Spot target | `gbpusd` — GBP/USD, price tick `0.00001`, base lot `0.01`, ledger-backed |
| Perp target | `btcusdt-perp` — BTC/USDT PERP, isolated, tick `0.01`, qty step `0.0001`, leverage 1–20x, ledger-backed |
| Options | QQQ/USD chain, **146 contracts** across 4 expiries (`12-17`, `12-18`, `12-21`, `12-25`); `12-25` (20 contracts) is the only series with live BBO (`bo`/`ao > 0`) and ledger status `trading`; `12-17/18/21` are `listed` in `/options/v1/contract` but `HALTED`/`PENDING` in `/eapi/v1/exchangeInfo` and `/options/v1/chain` |
| User IDs | `1` default (shared with background liquidity bot), `2` (used by trade-sim), `3` (used by options liquidity bot), **`4` clean test account** (spot 1M GBP/USD/USDT; I funded 5,000 USDT perp and 50,000 USD options via transfers), `42` empty account |
| Viewports | Desktop 1440×900 and 1600×1050; mobile 390×844 (`isMobile`, `hasTouch`, DPR 2) |
| Tooling | Playwright (system Chrome headless), `routeWebSocket` fault injection, curl/Node WebSocket probes, BFF JSON reads; nginx/pod logs consulted only to distinguish environment noise |

**Test account side effects / cleanup:** All audit orders/positions/conditionals for user 4 were cancelled or closed. Final state for user 4: spot orders `0`; perp orders `0`, position `0`, pending conditionals `0` (2 cancelled retained); options open orders `0`, positions `0`. Small test P&L left on user 4: spot market-buy of `0.01 GBP`; one option buy/close lost `5.00 USD` (`0.11` → `0.06` × 100); perp round trip lost `~0.017 USD`; wallet transfers left 5,000 USDT on perp and 50,000 USD on options (plus a 1,000 USD withdraw/deposit round trip).

**Environment caveats (excluded from product findings where appropriate):**
- Another process rebuilt/rolled the terminal twice during the run and a live page's `watchForNewBuild()` auto-reload reset the user id to `1` mid-script. Several `ERR_CONNECTION_REFUSED`/port-forward resets were caused by those pod rolls, not by the terminal.
- One burst of transient `503` responses appeared during a mobile run; re-running the same flow produced zero `503`s, so it is not reported as a reproducible terminal bug.
- `context.setOffline(true)` did **not** tear down already-open WebSockets in headless Chrome, so offline recovery was verified instead with `routeWebSocket` forced server close (see §5).
- Only one spot symbol and one perp symbol are deployed, so multi-symbol switching could not be exercised. Only one options underlying (QQQ) exists. No expired/settling/settled option contract exists live, so those phases could not be exercised.

---

## 2. Test matrix

Legend: **PASS** = verified working live; **FAIL** = defect reproduced; **PARTIAL** = works with defect/limitation; **BLOCKED** = not possible with live data/UI.

| # | Product / Area | Flow attempted | Result | Evidence / note |
|---|---|---|---|---|
| 1 | Cross-cutting | First-load star gate, Skip, persistence | PASS | Modal opens; `I've starred it` disabled until Star clicked; Skip sets `localStorage['matchengine-terminal-starred']='skip'` and survives reload |
| 2 | Cross-cutting | Clean discovery (exchangeInfo only), no forbidden polls | PASS | `/api/v3/exchangeInfo`, `/fapi/v1/exchangeInfo`, `/eapi/v1/exchangeInfo` once each; **no** terminal calls to `/md/info`, `/md/ready`, `/target-phases`, `/demo/api` in any captured session |
| 3 | Cross-cutting | Console/errors/warnings/failed requests | PARTIAL | 0 console errors/warnings & 0 failed requests on spot/perp/wallet and normal options; 3× `400` console errors after options close (P2-2) |
| 4 | Cross-cutting | Reconnect / resync (`/md/ws` + private stream forced close) | PASS | Header `closed / feed waiting` → reconnect (2 WS connections each) → `live / feed ready`; book repopulated; `/api/v1/state` + `/api/v1/assets` resync; 0 console errors |
| 5 | Cross-cutting | Hotkeys (`?`, Alt+1..4, Alt+B/S, Esc), help sheet | PASS | Help lists all shortcuts; Alt+S/Alt+B switch ticket side; Esc closes |
| 6 | Cross-cutting | Input accessibility labels | PASS | 15/15 inputs/selects labelled on spot; 0 unlabeled |
| 7 | Cross-cutting | Empty account (user 42) | PASS | Wallet rows `0`; `Avbl 0 USD`; Max disabled; empty orders state |
| 8 | Cross-cutting | Multi-tab live-tab lease | FAIL | Second tab on spot renders an inert empty terminal with `closed / feed waiting`, blank market, `Review Buy base`, no "live in another tab" notice (P1-4) |
| 9 | Cross-cutting | User id switch + reload persistence | PARTIAL | Switch works (sockets swap, state clears); reload/auto-reload resets user to `1` (P2-5) |
| 10 | Cross-cutting | Mobile 390×844 layout spot/perp/wallet | PASS | No page-level horizontal overflow (`scrollWidth = 390`); stacked cards/panels readable |
| 11 | Cross-cutting | Mobile options chain/sheet | PARTIAL | Floating **Trade** FAB + bottom sheet work; Ask→quote works on 12-25 (`price 0.11`, premium 11 USD); chain is 860px wide requiring horizontal scroll, strike off-screen initially (P2-6) |
| 12 | Spots | Initial load, wallet strip, order book, tape, chart | PASS | 9 requests, 315 WS frames/8s; 5 levels/side; precision aggregation `0.001` correct; Total base/quote toggle; trades filter; 500 history candles; 1s/1m switch re-subscribes `kline_1m` |
| 13 | Spots | BBO/spread/mid normal path | PASS | Derived from depth snapshot/update; header/tape/mid row consistent |
| 14 | Spots | BBO from `bookTicker` only | FAIL | With depth frames dropped but 18 `bookTicker` frames forwarded: Bid/Ask/Spread/Book seq all `—`, book `no data` / `Book is empty` (P2-7) |
| 15 | Spots | Ticket validation (tick/step/GTD/leverage/Max/Avbl/freeze) | PASS | `Invalid ticket — Amount must be a multiple of the 0.01 GBP step`; GTD expiry required; Max `793,968.85`; freeze `0.02 USD`; Avbl exact |
| 16 | Spots | Limit order submit → 202 intent polling → Open Orders | **FAIL** | Banner `Open · intent … seq 137074 · open`, BFF has seq 137074, UI shows `Open orders 0 / No resting orders` (P0-1) |
| 17 | Spots | Cancel resting order | **FAIL** | After reload cancel seq 137074: POST `pending_cancel`, BFF state 0, UI row remains visible with Cancel/Amend after 2.5s (P0-2) |
| 18 | Spots | Amend order | **FAIL** | Amend seq 138375 → BFF seq 138394 @ 1.10001; UI stays 138375 @ 1.10000 after 7s; Cancel then fails to cancel real order (P0-3) |
| 19 | Spots | Market order fill & live balance push | PASS | Market Buy 0.01 GBP filled seq 138677; wallet live-updated to GBP 1,000,000.01 / USD 949,999.987399 without a REST poll |
| 20 | Spots | FOK unfillable | PARTIAL | Rejected; generic copy `check the price tick, quantity step and post-only setting` (P2-3) |
| 21 | Spots | IOC, post-only crossing rejection | PARTIAL/BLOCKED | UI controls present; FOK exercised; IOC/post-only-crossing path not completed end-to-end (script selector issue; no product conclusion) |
| 22 | Spots | History (My trades/My orders) | PARTIAL | Shows fill row (`GBPUSD BUY Taker 1.26006 0.01 0.01 0 GBP … 138677`); also exposes `Raw engine event stream (debug)` when Debug off (P2-9) |
| 23 | Spots | Notifications | FAIL | 25+ unread "Order amended" from user-1 simulator on load; cancel copy mentions perp mark-band sweep (P1-3/P2-3) |
| 24 | Perps | Contract strip (mark/index/funding/24h/OI) | PASS | `Mark 44,706.10`, `Index 44,721.33`, `Funding / 05:05:27 0.0100%`, `24h +3.09% / High 44,997.60 / Low 42,510.70 / Vol 421.10K`, `OI 35.76 USDT`, `mark live` |
| 25 | Perps | Chart + mark price line + intervals | PASS | Dashed `Mark` price line in chart; 1s/1m toggle; history 500 candles; no console errors |
| 26 | Perps | Ticket leverage clamp, step/band validation, preview/risk strip | PASS | 25x clamps to 20; `Amount must be a multiple of the 0.0001 BTC step`; 5% band error with range; preview `Initial margin 4.313733`, `Notional 43.13733`, `Fee 0`; margin balance 5,000 USDT |
| 27 | Perps | Limit place → Open Orders | **FAIL** | Banner `Open … seq 174221 · open`; BFF contains order; UI `No resting orders` after 3s (P0-1) |
| 28 | Perps | Market buy 0.001 BTC, live position/account push | PASS | `Filled … seq 168320`; ORDER_TRADE_UPDATE partial fills + ACCOUNT_UPDATE + assets frame; position Long 0.001 entry 44,722.59 mark 44,710.80 uPnL −0.0118 ROE −0.26% margin 4.472 Liq 40,656.90 |
| 29 | Perps | TP/SL editor (`+1%` / `-1%`) and OCO placement | PASS | Editor closes; two pending conditionals (`Sell Limit 0.001 reduce-only` at 45,169.81 / 44,275.36) with OCO badge; Conditional tab shows both |
| 30 | Perps | Cancel OCO | PARTIAL/FAIL | Both cancel POSTs sent (`…/cancel` twice); UI still shows both `pending` with Edit/Cancel after 2.2s and OCO badge disappeared; ledger later shows both `cancelled` (P1-5) |
| 31 | Perps | Close position (reduce-only market) | PASS | Filled; Positions 0; wallet 4,999.982705 USDT; conditional count 0 after refresh |
| 32 | Perps | Wallet bridge strip on perp page | PASS (UI) | Max spot/Max perp/To Perp/To Spot + transfer history shown; transfer exercised via Wallet page (row 33) |
| 33 | Perps | Idle polling | PASS | 8s idle: **0 HTTP requests**; live mark/account push over `/md/ws` + private WS only |
| 34 | Options | First load `?view=options` | FAIL | Defaults to expiry `12-17` (`listed`, `HALTED` in eapi/chain, bo/ao=0); 21 strikes all bid/ask `—`; selected `QQQ-261217-635-C`, `Limit price 0`, no margin quote, Buy disabled (P1-1/P1-2) |
| 35 | Options | Expiry switch to `12-25` | PASS | 10 strikes, live bid/ask from `optionMarkPrice` (e.g. 600C 41.03 / 40.91 / 40.78; 690C 0.22 / 0.20 / 0.17); ticket auto-selects ATM 640-C `trading` |
| 36 | Options | Row select (690-C) + mark/Greeks strip | PASS | Ticket `QQQ-261225-690-C … trading`; strip Mark/Last/IV/Δ/Γ/Vega/Theta live; selected row patched; Greeks raw scaled (P2-9) |
| 37 | Options | Around ATM ±5, strike min/max, ATM jump | PASS | 650–680 filters yields exactly 4 strikes; All expiry auto-scroll `scrollTop 23`; **All expiry window bug** (P2-1) |
| 38 | Options | All expiry tab | FAIL | Label says 21 strikes / "All expiries are shown in one scroll", but only 21 strikes from earliest expiry (`12-17`) are in the list; other expiries unreachable unless changing window (P2-1) |
| 39 | Options | Chart & book workspace | PASS | Meta `live contract book`; book `0.22 × 1 / 0.17 × 1`, spread 0.05, mid 0.20; 50 tape trades; klines history loaded from `/eapi/v1/klines` |
| 40 | Options | Strategy & IV workspace | PASS | Strategy presets, leg builder, IV surface (`24.99%–25.08%`, calls/puts, ATM anchor) render |
| 41 | Options | Deep link `?view=options&underlying=QQQ&expiry=1798156800000&contract=19` | PARTIAL | Correct contract/expiry selected; ticket **price `0`**, quoteReqs 0, Buy disabled until Ask clicked (P1-1) |
| 42 | Options | Quote debounce & Buy side quote | PASS | Typing volume 2→3→1 in <280ms produced exactly 1 `/options/v1/margin/quote`; quote `Premium 1.00 / Fee 0 / Required hold 1.00 / Max 1000 / Risk epoch / Quote age` |
| 43 | Options | Sell/Write quote, margin mode, leverage | PASS | `Premium received 11.00 / Required hold 13,800 / Initial margin 13,800 / Maintenance 7,101 / Eff. leverage <0.01x / Max contracts 3`; Standard/Market maker, leverage max 5x |
| 44 | Options | Far limit Buy 1 @ 0.01 → 202 → Open Orders → Cancel | PASS | 202 → `pending_submit` → `Open seq 2270`; Open orders shows `QQQ-261225-690-C Buy 0.01 1 0 Open 2270`; Cancel removes row to 0 (contrast to spot/perp P0) |
| 45 | Options | Buy 1 @ Ask (0.11) fill, Position, Notifications | PASS/PARTIAL | `Filled seq 2284`; position `LONG 1 entry 0.11 mark 0.08 uPnL −2.5`; account 49,989.00; two duplicate notifications (P2-3) |
| 46 | Options | Close prefill + reduce-only close | PASS/PARTIAL | Click Close prefills Sell/Write, price = bid 0.06, contracts 1, reduce-only checked, seed note; fills `seq 2286`, positions 0, account 49,995.00; afterwards console `400` loop on quote refresh (P2-2) |
| 47 | Options | Positions → Add margin / Deposit & Withdraw USD | PASS/PARTIAL | Withdraw 1000 → pending → Completed; deposit 1000 → pending → Completed; Transactions tab shows all 3 transfers; validation `Amount exceeds available USD balance`; panel result stays Pending and spot balance lags (P2-10) |
| 48 | Options | Order history / Exercise history / Transactions tabs | PASS | History lazy `GET /options/v1/orders?...open=false&limit=512` shows Sell Filled, Buy Filled, Buy Cancelled; Exercise history empty; Transactions 3 Completed |
| 49 | Options | Product switching sockets | PASS | Options listen-key socket closed on leaving; one `/md/ws` stays; no socket leak (open sockets = md/ws + active private socket). URL keeps stale `underlying`/`contract`/`expiry` params on spot/wallet (P2-5) |
| 50 | Options | Greeks/formatting | PARTIAL | Δ shown `44.99` / `-55.01`, Γ `4.77`, Θ `-218.32` (per-contract scale); `n/a` IV cells; `Health 1000.00` (P2-9) |
| 51 | Options | Closed/settling phase handling, underlying switch | BLOCKED | No settling/expired contract live; only QQQ underlying; `HALTED` metadata not surfaced in UI |
| 52 | Wallet | Cards, risk panel, all-accounts dedupe | PASS | Spot 3 assets / Perp 0 USDT / Options 0 USD; funding countdown, insurance pool, margin ratio, ADL rank, mark age; all-accounts dedupes shared spot ledger (GBP/USD/USDT once, perp USDT, options USD) |
| 53 | Wallet | Spot → Perp 5,000 USDT and Spot → Options 50,000 USD | PASS | POST `/api/v1/wallet/transfer` 202 `pending`; history completes (`Spot → Perp 5,000 USDT Completed`, `Spot → Options 50,000 USD Completed`); cards update after poll; notice says Pending while history shows Completed (P2-10) |
| 54 | Wallet | Validation & Max | PASS | Empty / non-numeric / over-balance / too many decimals each give clear messages; Max floors to `1000000` |
| 55 | Wallet | History filters, swap, refresh | PASS | In/Out and route filters correct; swap swaps from/to; Refresh button present |
| 56 | Wallet | Polling vs push | PARTIAL | Perp collateral uses `/api/v1/private/assets` WS (no perp asset polls); spot/options assets + transfers + `depth=1` perp state polled every 3s (P2-4) |
| 57 | Wallet | Export CSV, perp↔options direct route | NOT EXERCISED | Buttons/route exist in UI; not clicked |

---

## 3. Findings

### P0 blockers

#### P0-1 — Accepted spot/perp orders disappear from Open Orders after the 202 bind

- **Area / layer:** UI + BFF state cache (`useDesk`, `lib/desk.ts`, `getOrderStatus`; `order_system/src/state.rs`).
- **Reproduction (final bundle `index-DSliNDsr.js`, user 4):**
  1. Spot: set user `4`, enter Limit Buy `1.10000`, amount `0.01`, Review → Confirm.
  2. Wait 3 s. Result banner: `Open · intent 269302034594266813019727079219130872260 engine sequence 137074 · open`.
  3. BFF `GET /api/v1/state?depth=20&target=gbpusd&user_id=4&include_backends=false` returns `orders.items = [{order.sequence: 137074, price: "1.1"}]`.
  4. UI Open orders tab renders `Open orders 0` and `No resting orders`.
  5. Reload the page, set user 4 again → the order appears as `137074 Buy 1.10000 0.01 0.02 USD Cancel Amend`.
  6. Same on perp: Limit Buy `43285.94` × `0.001` → banner `Open … seq 174221`; UI `No resting orders`; BFF state contains `174221`.
- **Observed network timeline (spot):**
  - `POST /api/v1/orders` → `202` `{"state":"pending_submit","status":"PENDING_NEW","engine_sequence":null,…}` at t=6512 ms.
  - `GET /api/v1/state?...` immediately at t=6628 ms (before the dispatcher binds the intent).
  - `GET /api/v1/orders/{intent}` at t=6880/6881 ms → `200 {"state":"open","status":"NEW","engine_sequence":137074}`.
  - `GET /api/v1/state?...` at t=6958 ms (330 ms after the first state read) → returns the same cached pre-bind snapshot (no order) because the BFF caches per `(depth,user)` for `STATE_CACHE_TTL = 1000 ms`; the cache is only invalidated by the BFF's own `write_raw`, not by the out-of-process ledger dispatcher's bind.
  - `useDesk.trackIntent` then removes the optimistic pending row and triggers `refreshState()` once; that refresh is served from cache, so the UI ends with zero rows and never retries.
- **Actual vs expected (Binance):** In Binance an accepted order immediately appears in Open Orders with its exchange order ID and can be cancelled/amended. Here the trader gets an "Open" banner while the order is invisible; funds are locked in the ledger (`USD locked 0.02`) and the order can fill unseen. Reproduced 5/5 attempts on `index-gM5UH0gA.js` and 2/2 on `index-DSliNDsr.js`.
- **Suggested fix:**
  - **BFF:** invalidate or version the state cache when ledger events advance / intents bind or finish (e.g. key cache to the engine's latest event/log index, or invalidate from the dispatcher/ingestor), and add a `fresh=1`/`no_cache=1` query used for post-write reconciliation (bypasses/repopulates cache). Alternatively stop caching short-lived post-write reads.
  - **Terminal:** do not fire an eager state refresh that can overwrite private-stream patches with an older snapshot; version state snapshots with `log_index`/event cursor and ignore snapshots older than the last applied executionReport. After `intentStatusResolved`, retry the state read (bounded, e.g. at 0/300/1100 ms) until the order is present or use the private stream `executionReport` (`k:"rested"`, `i`) to insert the row immediately.

#### P0-2 — Cancel succeeds on the backend but the cancelled row stays in Open Orders

- **Area / layer:** UI + BFF state cache.
- **Reproduction (final bundle, user 4, spot):**
  1. After the order from P0-1 is visible (after reload), click **Cancel** on `137074 Buy 1.10000 0.01 0.02 USD`.
  2. `POST /api/v1/orders/cancel` returns `200 {"state":"pending_cancel","status":"PENDING_CANCEL","events":[]}`.
  3. Private WS emits the cancellation executionReport ~8 ms later; `deskPatch` removes the order from UI.
  4. `GET /api/v1/state` at +94 ms returns the cached pre-cancel snapshot (still containing `137074`); `applyState` overwrites the patched state, so the row reappears and stays with working Cancel/Amend buttons for >2.5 s (and beyond) even though BFF state now returns `orders.total = 0`.
  5. Same stale-state symptom for perp conditional OCO cancel (P1-5).
- **Actual vs expected:** Binance removes the order row immediately (or shows a brief "cancel pending" badge and removes on terminal ack). Here the cancelled order remains actionable-looking; a second Cancel sends a cancel for an already-cancelled sequence (`Rejected` / warning) and the row still does not reflect the terminal state.
- **Suggested fix:** same cache/versioning fix as P0-1, plus in `useDesk.cancelOrder`/`amendOrder` track the async intent (`pending_cancel`/`pending_amend`) with the same 250 ms intent polling as placement, mark the row "Cancel pending" optimistically, and only clear it on a terminal state; ignore older state snapshots.

#### P0-3 — Amend leaves the old sequence/price in the UI and breaks subsequent Cancel

- **Area / layer:** UI + BFF state cache; no intent polling for amend/cancel in `useDesk`.
- **Reproduction (final bundle, user 4, spot):**
  1. Order visible (after reload): `138375 Buy 1.10000 0.01`. Click **Amend**, enter `1.10001`, submit.
  2. `POST /api/v1/orders/amend` returns `200 {"state":"pending_amend","status":"PENDING_AMEND","sequence":138375,"events":[]}` at +36 ms; `GET /api/v1/state` at +93 ms returns the cached old snapshot.
  3. BFF state 3 s later: `orders = [{sequence: 138394, price: "1.10001"}]` — the amend succeeded in the engine.
  4. UI row 3 s and 7 s later still reads `138375 Buy 1.10000 0.01 0.02 USD`; the private-stream amendment patch was overwritten by the cached state snapshot.
  5. Clicking **Cancel** on the stale row sends `sequence:138375`; BFF state still shows `138394 @ 1.10001` after 2.5 s; the live amended order is not cancelled. Only a full reload shows `138394` and allows a real cancel.
- **Actual vs expected (Binance):** Amend/replace updates the order row (new order ID/price) atomically and the next Cancel targets the new ID. Here the UI is permanently stale until reload and Cancel targets a non-existent sequence; the trader cannot cancel an amended order.
- **Suggested fix:** poll amend/cancel intents in `useDesk` (same as placement); apply an optimistic amend row; after the promise resolves, fetch a fresh (uncached) state snapshot and retry until the new sequence/price are reflected; never let a state snapshot without a newer cursor overwrite newer executionReport patches. Backend: cache invalidation/versioning as in P0-1.

---

### P1 major findings

#### P1-1 — Options initial load and deep links seed `Limit price 0`; no margin quote and Buy/Sell disabled

- **Area / layer:** UI (`OptionTicket.tsx` seeding effect; `OptionsPage.tsx` selection effect).
- **Reproduction (final bundle):**
  1. Open `/?view=options&underlying=QQQ&expiry=1798156800000&contract=19`, set user 4, wait 5 s (or open `/?view=options` and wait).
  2. Ticket shows contract `QQQ-261225-690-C CALL strike 690.00 · 2026-12-25 ×100 trading`, live mark strip `Mark 0.09 Last 0.06 IV 24.96% …`, but the Limit price field value is **`"0"`**, placeholder says `Enter a price and quantity to quote margin.`, the Buy CALL button is disabled with reason `enter a valid price and contract quantity`, and **0** `/options/v1/margin/quote` requests were made.
  3. Clicking **Ask** sets `0.11`, triggers one quote (`Premium 11.00 USD / Required hold 11.00 USD / Max contracts 1,000`) and enables Buy.
  4. Mobile default page shows the same `Limit price 0`, with Bid/Ask quick buttons disabled on the `12-17` expiry (no book); the sheet is unusable until an expiry with a book is chosen.
- **Root cause:** the ticket seeds price once when the contract/seed changes using `row.mark || row.last` while catalog rows still have zero marks; once live marks arrive, neither the contract nor the seed nonce changes, so the `0` is never replaced. The default auto-selection uses the same pre-mark row.
- **Actual vs expected (Binance):** Binance options pre-fills a valid limit price (e.g. mark/bid/ask) as soon as the contract is selected and shows a live premium/margin quote; the ticket is never left with price `0` and a disabled button on first paint.
- **Suggested fix:** treat `<=0`/empty price as unset; update the ticket price from live mark/ask when the user has not edited the field (track `priceTouched`) and re-seed on first valid tick; for deep links/auto-selected rows wait for the first valid mark before seeding or seed from the chain snapshot's live row; ensure margin quote effect runs once a valid price exists.

#### P1-2 — Options defaults to the halted/illiquid `12-17` expiry instead of the trading `12-25` series; metadata is inconsistent

- **Area / layer:** UI default selection + BFF/feed metadata.
- **Reproduction / evidence:**
  1. Open `/?view=options` (desktop or mobile). Header shows `Expiry 2026-12-17`, `Time left 0d 18:02:22`; selected contract `QQQ-261217-635-C`, badge `listed`.
  2. `/eapi/v1/exchangeInfo` and `/options/v1/chain`: `12-17`, `12-18`, `12-21` rows are `phase:"ready", status:"PENDING", tradingStatus:"HALTED"` (126 contracts); `12-25` (20 contracts) is `trading/TRADING/TRADING`.
  3. `/md/ws` `optionMarkPrice` frames: only the 20 `12-25` contracts have positive `bo`/`ao`; all 126 contracts of the other expiries have `bo:"0", ao:"0"`. `useOptionsChain` clears bid/ask to `0` on zero BBO, so the default chain renders 21/21 strikes with `—` bid/ask and `n/a` IVs.
  4. Selecting the default contract feeds an empty book (`depthSnapshot asks:[] bids:[] lastUpdateId:0`) on `qqq-261217-635-c` and the chart&book workspace shows an empty book.
  5. `/options/v1/contract?symbol=qqq-261217-635-c` says `status:"listed"`; the margin quote endpoint accepts a quote; the ticket allows new risk because `allowedRisk` accepts `listed`, while Binance-shaped exchangeInfo/chain call it `HALTED`. A Binance-compatible client sees a halted contract that the native terminal treats as tradable.
- **Actual vs expected (Binance):** the options chain should default to the nearest **trading** expiry (here `12-25`), or clearly mark halted/listed expiries and disable/flag them consistently. Bid/ask/IV should be real or clearly shown as unavailable rather than a full chain of `—` on first impression.
- **Suggested fix:** choose the default expiry/contract from targets with `phase in {trading, listed}` and live feed/book availability (prefer `trading`), e.g. `12-25`; surface per-expiry status badges (`Halted`/`Listed`/`Trading`); align BFF `tradingStatus` mapping for ledger `listed` contracts across `/options/v1/contract`, `/options/v1/chain` and `/eapi/v1/exchangeInfo`.

#### P1-3 — Demo user IDs collide with background liquidity/trade simulators (environment / demo configuration)

- **Area / layer:** Infra/demo data (not terminal UI), but it directly breaks the "user 1 is demo-funded" trader workflow.
- **Observed evidence:**
  - Loading the terminal as default user `1` showed **Notifications (25)** immediately, filled with `Order amended — Sell 1.68 gbpusd now at …`, `Buy 3.77 gbpusd now at …`, etc., dated at page-load time. Header/Open Orders constantly churn 10 post-only orders owned by user 1 (simulator ladder).
  - Placed user-1 order `333565266916613347137611810629553770427` (`Buy 0.01 GBP @ 1.10000`, seq `128483`) while the order was `open`; ~15 s later it was `state:"cancelled", status:"CANCELED", cancel:"done"` with no cancel action by the browser. Nginx logs show `liquidity-rs/0.1.0` amending its ladder every ~1 s and `liquidity-rs-trade-sim/0.1.0` cancelling orders.
  - A user-2 order (seq 129125) was cancelled within seconds of amendment by `liquidity-rs-trade-sim` (`POST /demo/api/orders/cancel 200`); `liquidity-rs/src/trade_sim.rs` `recover_stale_orders` cancels every open order owned by `SIM_USER_ID` (default 2) on a sweep timer.
  - `liquidity-rs-options` uses user `3` (`/options/v1/overview?user_id=3` in nginx logs). Only user `4` was free of simulator interference.
- **Actual vs expected:** a trader using the documented demo user `1` expects their own orders to rest until they cancel them, and a quiet notification list. Instead orders vanish/cancel outside their control and notifications flood with someone else's amends.
- **Suggested fix:** move simulators to dedicated non-trader user IDs (e.g. 9001/9002/9003) and reserve 1–4 for demo traders; alternatively scope simulator cancellation strictly to its own client order IDs; document a clean demo user ID; disable/coalesce amend notifications.

#### P1-4 — A second terminal tab on spot/perp/wallet renders an inert empty workspace with no explanation

- **Area / layer:** UI (`App.tsx` live-tab gating; catalog/feed gated on `live`).
- **Reproduction:**
  1. Open `/?view=spot` as user 4 in a normal context (tab 1 owns the live lease).
  2. Open the same URL in a second page/tab of the same browser context.
  3. Tab 2 renders the full spot grid but with: market select blank, last price `—`, Bid/Ask/Spread/Book seq `—`, chips `closed` and `feed waiting`, order book `no data`, `WALLET loading`, ticket `Review Buy base` (empty base/quote), header `User 1`, footer `order desk connected`. No "Terminal is live in another tab." notice.
  4. The options view is the only branch that shows the `Terminal is live in another tab.` placeholder; spot/perp/wallet do not.
- **Actual vs expected (Binance):** a second tab either shares/forwards the same live data or clearly tells the user this tab is inactive with an option to take over. An empty, interactive-looking ticket with placeholder `base`/`quote` and a default user 1 is confusing and could lead to unwanted defaults on activation.
- **Suggested fix:** gate the entire trading workspace (or show a clear inactive banner with a "Use here" takeover button) for spot/perp/wallet when `!live`, and do not render a cached-looking ticket with placeholder symbols; keep the options placeholder pattern as the model.

#### P1-5 — Perp conditional/OCO cancel stays `pending` in the UI and drops the OCO badge early

- **Area / layer:** UI + stale state cache (same family as P0-2), perp conditional outbox (`CancelPerpConditional`).
- **Reproduction (bundle `index-gM5UH0gA.js`, user 4 perp):**
  1. Open a 0.001 BTC long; Positions → TP/SL; click `+1%` and `-1%`; Place TP/SL → Conditional tab shows two `pending` rows with `OCO` badges and `Cancel OCO` buttons.
  2. Click **Cancel OCO** on one row.
  3. Requests observed: `POST /api/v1/perp/conditionals/7720101057239533486129/cancel` and `POST /api/v1/perp/conditionals/7720101057106389499952/cancel`.
  4. After 2.2 s the Conditional tab still lists both rows as `pending` with `Edit` and `Cancel`; the `OCO` badges are gone (the local OCO pair map was cleared) while ledger state is already `cancelled` for both (confirmed via `/api/v1/state` afterwards).
- **Actual vs expected:** Binance removes or marks the OCO pair cancelled immediately after the exchange acknowledges. Here the user sees pending working conditionals and a single Cancel button; clicking again would resend cancels for already-cancelled IDs.
- **Suggested fix:** same cache-busting/state-versioning fix; optimistically mark both OCO legs `Cancel pending`; keep the OCO badge until both rows reach terminal state; poll/refresh once after cancel.

---

### P2 minor / polish findings

#### P2-1 — Options "All" expiry tab + Around ATM window only shows the first expiry's 21 strikes

- **Repro (final bundle, desktop, user 4):** Options → expiry tab **All** (default Around ATM ±10) → chain head `21 strikes · 21 rendered`; the visible rows are all from the earliest expiry (`585`–`685` from `12-17`, 21 rows; scroll height only 718 px). The catalog has 73 unique expiry/strike pairs (146 contracts across 4 expiries), and the UI note claims `All expiries are shown in one scroll`.
- **Cause:** `visible` slices the combined expiry-major list around a single `atmIndex`, so the ±10 window covers only the first expiry's block.
- **Actual vs expected:** "All" should display all expiries (likely grouped by expiry, or apply the Around-ATM window per expiry) and allow reaching `12-18`, `12-21`, `12-25` without changing the window to `All`. Suggested: apply window per expiry when `expiry === "all"`, or show all rows for all expiries with a scroll cap / tabs.
- **Layer:** UI (`OptionsChain.tsx`).

#### P2-2 — Options reduce-only close leaves a background margin-quote 400 loop and misleading reduce-only quote fields

- **Repro (final bundle, user 4, QQQ-261225-690-C):** Buy 1 @ 0.11 → click **Close** → Sell reduce-only 1 @ 0.06 fills; position becomes 0; account 49,995 USD. For at least the next 9 s the page issues `GET /options/v1/margin/quote?symbol=qqq-690c&user_id=4&side=sell&price=0.06&volume=1&reduce_only=true&margin_mode=standard&leverage=5` every 4 s and the browser console logs `400 (Bad Request)` each time (3 errors in 9 s). Direct probe returns `{"code":-1013,"kind":"options_invalid_order","msg":"options rejected: invalid_order"}`.
- **Also:** the close prefill quote showed `Required hold 0.00 USD` but `Initial margin 13,800.00 USD`, `Maintenance 7,101.00 USD`, `Effective leverage —` for a **reduce-only** sell (an opening-short margin presentation on a closing order).
- **Actual vs expected:** once the position is closed the ticket should clear the close seed/quote (or stop refreshing) and present a neutral "no position to reduce" state; console should not spam failed polls. Suggested: stop the background quote interval when `reduce_only` has no matching position / after close fills; clear quote & result seed after successful close; label reduce-only quotes as "no new margin".
- **Layer:** UI (`OptionTicket.tsx` quote refresh & close flow) + BFF quote validation.

#### P2-3 — Notification scoping, copy and duplicate/noisy notifications

- **Observed:**
  - **Cross-user leakage:** notifications are global in `NotificationProvider` and never scoped/filtered by user or target. On a fresh load as user 1, 25 notifications appear immediately; after switching to user 4, the panel still shows user-1 simulator entries (`Order amended Buy 1.15 gbpusd now at 1.25824`) above user 4's `Order cancelled Buy 0.01 gbpusd at 1.1`.
  - **Misleading cancel copy:** `cancelReasonText("")` returns `"Cancelled by the backend (no explicit reason; a perp mark-band sweep cancels resting orders outside the band)."` This appears for a normal spot user cancel: `Order cancelled — Buy 0.01 gbpusd at 1.1 · Cancelled by the backend (no explicit reason; a perp mark-band sweep cancels resting orders outside the band).` It should say "Cancelled" (or user cancelled) on spot; only mention a perp band sweep for perp orders with an explicit band reason.
  - **Duplicate/contradictory options notifications:** one option fill emitted both `Options order submitted — Buy 1 CALL qqq-690c · Filled` and `Options order filled — Buy 1 contracts · QQQ-261225-690-C · Filled`; the first uses the internal target id `qqq-690c` and title "submitted" even though it was already filled.
  - **Internal ids / lowercase symbols:** spot/perp fill/amend notifications use `gbpusd`, `btcusdt-perp` instead of `GBP/USD`, `BTC/USDT PERP`.
  - **Generic FOK rejection copy:** unfillable FOK shows `Rejected · intent … the engine rejected the order; check the price tick, quantity step and post-only setting` — wrong cause (liquidity, not tick/step/post-only).
  - Per-partial-fill notifications (`Order partially filled` twice + `Order filled` twice for one closing market order) could be coalesced by order id.
- **Suggested fix:** scope notifications by `(target,userId)` (clear or separate buckets on user change); suppress amend notifications for orders that are not user-initiated or batch them; emit one fill notification on terminal/partial state; map target ids to display symbols; add specific rejection reasons (`fok_unfillable`, `post_only_would_cross`, `insufficient_collateral`); remove the perp mark-band phrase from the default cancel message.
- **Layer:** UI (`notifications.ts`, `useNotifications`, `OptionTicket`, `useDesk`) + environment noise.

#### P2-4 — Wallet and options pages still poll REST periodically

- **Measured (bundle `index-gM5UH0gA.js`; wallet code unchanged in `DSliNDsr`):**
  - Wallet idle 9 s: `GET /api/v1/assets` ×6 (2 per 3 s cycle: spot `gbpusd` + options target), `GET /api/v1/wallet/transfers` ×3, `GET /api/v1/state?depth=1&target=btcusdt-perp` ×3. Total session 68 requests (30 `/api/v1/assets`, 15 transfers, 15 state, 2 transfer POSTs). The perp collateral `/api/v1/private/assets` WS is correctly used and removes perp asset polling, but positions/transfers/spot/options still poll every 3 s.
  - Options idle 10 s: `GET /api/v1/assets` ×2 (spot USD every 5 s for Add margin) and `GET /options/v1/margin/quote` ×3 (background quote refresh every 4 s while a ticket quote is active). Options session total included 24 `/api/v1/assets` and 30 margin-quote requests over ~110 s.
  - Spot/perp desk idle is clean: 12 s spot idle and 8 s perp idle produced **no** `/api/v1/state` or `/api/v1/assets` requests (only the 60 s `/?build-check=` shell poll from `watchForNewBuild()`).
- **Actual vs expected:** the event-driven design is only fully realised on the spot/perp views. Wallet should push spot/options balances and transfer state over existing private sockets or increase idle intervals; options spot USD could come from the private asset socket rather than 5 s REST; margin quote refresh can be on-demand + submit-time stale-risk retry instead of 4 s polling.
- **Layer:** UI hooks (`useWallet`, `OptionsPage`) / BFF.

#### P2-5 — Session state is not persisted: reload resets user id to 1; options query params linger on other views

- **Observed:** After reloading any view, the header `USER` input returns to `1` (`after-reload-user-before-set: 1`), even if the trader was user 4. `watchForNewBuild()` auto-reloads a live tab within 60 s of a new bundle deployment, which also resets the active user to 1 mid-session (observed during this audit).
- **Also:** switching from Options to Spots/Wallet leaves `underlying=QQQ&contract=19&expiry=1798156800000` in the URL (`/?view=spot&underlying=QQQ&contract=19&expiry=…`).
- **Suggested fix:** persist user id (and symbol/view/expiry/filters) in `localStorage` or URL; strip options-only params when leaving the options view; consider preserving form/user state across build reloads (sessionStorage).
- **Layer:** UI (`App.tsx`, `Header`, `OptionsPage`).

#### P2-6 — Mobile options chain hides the strike column and requires horizontal scrolling; mobile spot header drops BBO stats

- **Evidence (390×844, DPR 2):**
  - Options chain table renders at **860 px** width inside a horizontal scroll container; at initial scroll position the viewport shows `OI/VOL, Δ, ASK/IV, MARK/IV, BID/IV, POS, CALLS` and the `STRIKE` column (`x≈390–480`) is off-screen to the right. The user must scroll right to learn which strike a row belongs to, then scroll back to click a price (the sticky strike column is not visible at scroll 0).
  - Options mobile bottom sheet works: FAB `Trade` opens a 390×742 sheet at `y=101`, close `✕` visible, Ask → quote works on `12-25` (`0.11` → `11.00 USD` premium).
  - Spot mobile header hides last price/Bid/Ask/Spread/Book seq (only brand, tabs, pair select, user/chips remain); BBO/spread/mid still visible in the book mid row. Perp contract strip wraps to 4 rows and remains readable; wallet cards stack cleanly; no page-level horizontal overflow.
- **Suggested fix:** on narrow widths use a compact mobile chain (strike sticky in the centre/left, fewer columns or tap-to-expand, e.g. show Bid/Ask/Mark + OI), or keep the strike column sticky with visible offset; keep a compact last/Bid/Ask line in the mobile header. **Layer:** UI/CSS.

#### P2-7 — `bookTicker` frames are ignored; BBO relies solely on depth snapshots

- **Live reproduction via `routeWebSocket` (final bundle):** intercept `/md/ws`, forward all frames except `depthSnapshot`/`depthUpdate`.
  - Intercepted: `droppedDepth: 18`, `forwardedBookTicker: 18` (frame shape: `{"A":"0.01","B":"1.1","a":"1.26015","b":"1.25814","s":"gbpusd","u":138186}` — Binance bookTicker has no `e` field).
  - Header rendered: `Bid — | Ask — | Spread — | Book seq —`, chip `feed ready`; order book rendered `no data` badge plus `Book is empty — no resting orders right now`; tape still worked (`258` other frames).
- **Cause:** `useMarketFeed` and `useOptionsMarket` dispatch BBO only when `kind === "bookTicker"` (`data.e`), but the market-data bookTicker payload carries no `e` field (consistent with Binance's payload shape); the handler never matches. In normal runs depth masks the bug because `bookTick` is overwritten by `bookRef.best()` once depth arrives.
- **Suggested fix:** recognise bookTicker frames by shape (`b`/`B`/`a`/`A` without `e`) or add `e:"bookTicker"` consistently if not required to match Binance exactly; prefer the freshest source; show `Waiting for depth and BBO` rather than "Book is empty" when no depth snapshot has arrived; don't label `feed ready` when depth is absent. **Layer:** UI (`useMarketFeed.tsx`, `useOptionsMarket.ts`) + feed shape contract.

#### P2-8 — Options WebSocket subscription churn and full-chain mark frame volume

- **Observed in one 13b session (~44 s):** `/md/ws` sent **36 SUBSCRIBE/UNSUBSCRIBE frames** including immediate pairs such as `qqq-640c` subscribe id10 → unsubscribe id11 → subscribe id12 → unsubscribe id13 → subscribe id14, the same for `qqq-690c` during selection/workspace changes, and id34/35/36 repeated on returning to Options. No leaked sockets (open sockets were exactly one `/md/ws` + active private socket), but the churn is unnecessary server/subscribe work.
- **Volume:** in 10 s on the Options page `/md/ws` delivered **2,636 frames**, of which **1,192 were `optionMarkPrice`** (146 contracts × ~1 Hz); in 13a ~100 s delivered **16,854 frames** (~168/s). The chain correctly throttles React updates at 500 ms, but for a 500-strike chain this would be ~500 frames/s per tab.
- **Suggested fix:** stabilise `useOptionsMarket` effect dependencies (avoid unsubscribe/resubscribe when contract/filter identity did not change), de-duplicate `setWanted` diffs, and consider a single batched `optionMarkPrice` frame or client-side subscription limited to visible/Around-ATM strikes. **Layer:** UI + market-data protocol (enhancement/perf).

#### P2-9 — Greeks formatting, health display and debug copy visible to traders

- **Observed:** Ticket/chains display raw per-contract Greeks without units: `Δ 44.99`, `Γ 4.77`, `Vega 11.39`, `Theta -218.32`; put `Δ -55.01`; deep ITM call `Δ 96.37`. The project's Binance API docs show decimal-style `delta:"0.50", gamma:"0.01", vega:"0.10", theta:"-0.05"`. A Binance-trained trader will read `44.99` as delta 44.99 (or 4499%) rather than `0.45`/`44.99 per contract`.
- Account strip shows `Health 1000.00` for a long-only account; chain shows `n/a` in many IV cells; Spot/Perp History shows a `Raw engine event stream (debug) · N retained` summary even with Debug off; options ticket result/seed copy stays visible after close (`Filled · 2923…`) while the ticket is already seeded for a new order; perp notifications use lowercase target ids.
- **Suggested fix:** normalise Greeks to per-share decimals (or explicitly label "per contract ×100"), format health capped (`>999` / `∞` when no maintenance), use `—` instead of `n/a`, hide the raw event stream unless `Debug` is enabled, clear the result banner on contract/seed change. **Layer:** UI.

#### P2-10 — Transfer/margin status messages lag behind actual completion

- **Observed (wallet):** after spot→perp 5,000 USDT: notice array contained `Spot → Perp Pending. The state updates below.` and `Transfer …4920844325 · Completed` simultaneously; Perp card still showed `0` at 2.5 s while last-transfer showed Completed, updating to `5,000` only after the next 3 s poll. Same for spot→options 50,000 USD (card still 0 at capture, updated later).
- **Options margin panel:** after withdraw/deposit 1,000 USD, panel result stays `Pending` until closed even though Transactions later shows `Completed`; Spot available label stayed `950,000` after the withdraw completed (5 s poll).
- **Suggested fix:** update the top notice when `lastTransfer.state` transitions; refresh affected assets on completion transition (push or targeted fetch); subscribe the margin panel to the live transfer state. **Layer:** UI (`WalletPage`, `useWallet`, `OptionTicket`).

#### P2-11 — Options All-expiry/ticket mobile usability and minor UI polish

- Options mobile chain has a 860 px table with only calls visible at scroll 0 (see P2-6); expiry tabs don't indicate which series is halted/trading; OI/Vol cells show `0/0` for every contract (OI stream `qqq@optionOpenInterest@261225` subscribed but no live OI updates observed; REST chain OI also `0` in quickstart); options chain header `Bid → Sell / Ask → Buy` wraps awkwardly on 390 px.
- Spot order book shows only 5 levels/side in the quickstart depth snapshots; consider requesting deeper snapshots (Binance default 20 levels).
- Perp ContractStats showed `Open Interest 0 USDT` in the mobile run while Wallet risk panel showed `open interest 0.0016` (~71.68 USDT) two minutes later; likely a transient snapshot timing/OI update path worth instrumenting (not conclusively reproduced).
- **Suggested fix:** compact mobile chain, show live OI via stream when available, verify ContractStats open-interest source stays in sync with account/risk pushes, request deeper depth levels.

#### P2-12 — Follower-tab default user and query-string residue

- Covered in P1-4 (follower tab shows user 1 default) and P2-5 (options params linger in spot/wallet URLs). When switching from Options → Spots/Wallet, the URL kept `underlying=QQQ&contract=19&expiry=1798156800000`; reloading the shared spot URL still opened spot (good) but the canonical URL is misleading; strip view-specific params.

---

### Enhancement ideas (Binance reference)

1. **Ticket speed / one-click trading:** currently every spot/perp submission needs `Review …` → `Confirm …` (2 clicks + form submit). Add a Binance-style "One-click trading" toggle (Enter submits directly or a single Slide/Confirm), keyboard submit, and remember the preference; keep the confirmation summary for large orders or first-time users.
2. **Order-type parity:** expose engine-supported features not currently in the ticket UI: STP mode selector (`cancel_resting`/`cancel_taking`/`both`), trailing stop (`trail_offset`), pegged orders, market-to-limit, OCO/bracket for spot, last-price triggers for perp TP/SL (currently mark-only and explicitly disabled "Last price (unsupported)"), and GTD presets. Perp ticket currently rejects stop/iceberg with a message; Binance perp supports STOP_MARKET/TAKE_PROFIT_MARKET natively in the order form (the BFF exchangeInfo advertises STOP/TAKE_PROFIT order types, yet the terminal says "not supported yet"). Align UI with advertised capabilities.
3. **Positions management:** add inline TP/SL editing, partial close / limit close, margin add/remove per isolated position, realized PnL column, leverage/margin-mode editing, and a reduce-only checkbox path in the perp ticket that can prefill size (currently Close is full-size market only; TP/SL is full position only). Options positions: partial close, position-level margin add (exists), manual exercise if supported by ledger.
4. **Chart depth:** add indicators (MA/EMA/BOLL/VWAP), drawing tools, fullscreen, crosshair OHLC readout, more intervals (3m/30m/2h/6h/12h/1w) and a mark/index overlay toggle; show the mark line for reference on the perp chart clearly (already present) and add mark/index lines to the options underlying chart.
5. **Order book / tape:** add deeper levels (20+) and a visible depth bar scale, grouping presets as buttons in addition to the select, "show more levels" mode, and cumulative mode labels matching Binance (`Total` vs `Notional`). Consider a sticky/compact mobile ladder.
6. **Options chain:** per-expiry trading-status pills and default to active expiry; group/compact mobile layout with pinned strike; display OI/Volume (live stream) and let users toggle Greeks visibility; normalise delta/gamma/theta/vega to Binance-style decimals with a per-contract toggle; add cross-expiry all view that actually shows all expiries; add watchlist / favourite strikes; support options order amend (BFF has amend routes) and cancel buttons in chain row hover; consider leg-builder "execute all legs" flow (currently each leg must be sent separately).
7. **Options ticket:** seed valid price, clear stale result banners after fill/close, show reduce-only quote without opening-short margin numbers, add an exercise/close-at-expiry hint near expiry, show max loss/max profit from payoff, add hotkeys (`B`/`S` on chain row already supported via keyboard), and stop background quote polling when ticket is untouched/flat.
8. **Wallet:** show USD-equivalent portfolio total and per-account valuation, hide-zero toggle, direct perp↔options route indication with progress, live-updating transfer states, copyable transfer/transaction IDs, and export/import history; optionally support deposits/withdrawals (currently transfers only).
9. **Notifications & session:** per-user/per-target notification buckets, coalesce amend/fill bursts, optional browser notification/webhook, persist user id and view filters in localStorage/URL, show a build-update notice with "Reload" instead of silently reloading and resetting user state.
10. **Performance & transport:** batch or delta-publish `optionMarkPrice` (or subscribe only visible strikes), de-duplicate WS subscription diffs, use `bookTicker` for BBO and depth for ladder, avoid eager post-write state reads until cache can be made consistent, and add ETag/304 support for exchangeInfo/chain polling where retained.
11. **Accessibility:** charts/canvas are not keyboard/screen-reader readable (provide price summary/table alternative), add focus management for the mobile sheet and notification popover, announce fill/cancel toasts in one aria-live region, and ensure color is not the only buy/sell cue (labels SIDE/BUY/SELL exist in tables/tape; chain uses color + column grouping).

---

## 4. What worked well / verified end-to-end

- **Clean discovery and no legacy calls from the terminal:** spot/perp/options metadata came exclusively from `/api/v3/exchangeInfo`, `/fapi/v1/exchangeInfo`, `/eapi/v1/exchangeInfo` (one request each per load; no 60 s polling). No terminal request to `/md/info`, `/md/ready`, `/demo/api/*`, `/demo/api/target-phases`, or `/options/v1/state`. (Simulators still call legacy `/demo/api/*` in nginx logs — not the SPA.)
- **Market data:** single `/md/ws` socket with live `depthSnapshot`/`depthUpdate`/`trade`/`kline`/`markPriceUpdate`/`optionMarkPrice` streams; order book precision aggregation and cumulative Total base/Notional USD toggle correct; tape side/min-qty filters; chart history (500 candles) + live updates; perp mark line visible.
- **Perp flow:** header/contract strip values live (mark, index, funding countdown/rate, 24h change/high/low/volume, open interest); tick/step/band validation messages clear; leverage clamp works (25→20); freeze/margin preview clear; market buy filled and updated position/account live over `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE` assets frames; position table showed entry/mark/uPnL/ROE/margin/liq; TP/SL helpers and OCO placement worked; Close filled reduce-only and flat; wallet balance updated to 4,999.982705 USDT; zero HTTP requests while idle for 8 s.
- **Options on the active `12-25` expiry:** chain-first layout, underlying/ATM-IV strip, expiry tabs, Around-ATM + strike min/max filters, auto-scroll ATM, live bid/ask/mark/IV/Greeks patching from `optionMarkPrice`, chart&book&tape (live contract book with real depth/trades), Strategy & IV surface; margin quote debounce (one request for rapid typing), Buy and Sell/Write quotes with margin/leverage/health; far limit order 202→Open→Cancel worked cleanly (orders visible and cancel removed them); marketable buy filled, position and account updated, Close prefill (reduce-only, price=bid, note) filled and closed; Add margin deposit/withdraw and Transactions tab worked; Order history lazy load and empty exercise history correct; product switching closed the listen-key socket and opened the right private socket with no leaks.
- **Wallet:** clean, readable layout; account cards, risk panel (funding countdown, insurance, margin ratio, ADL rank, mark source/age), all-accounts table dedupes shared spot balances; transfer validation (empty, invalid, over-balance, decimals) helpful; Max floors correctly; spot→perp and spot→options transfers completed with durable history rows; swap and filters work; perp private assets push socket closes old user's socket on switch.
- **Resilience:** forced `/md/ws` + private-stream close recovered automatically (`closed/feed waiting` → `live/feed ready`), book repopulated, `/api/v1/state` + `/api/v1/assets` resync fired, 2 sockets each, 0 console errors. Star gate skip persists. Hotkey help sheet and Alt+B/S work. Empty user 42 shows clean zero states with disabled Max and no console errors. Mobile spot/perp/wallet are readable with no page-level horizontal overflow; mobile options bottom sheet works after choosing a live expiry.
- **Precision/formatting:** spot 5-decimal prices, perp 2/4, options 2/0/2 displayed consistently; balances preserve long ledger decimals in tooltips; USD/GBP/USDT values formatted with thousands separators; no NaN/undefined text observed outside `n/a` IV cells.

---

## 5. Network / WebSocket / console evidence summary

### Request counts and polling behavior (representative sessions)

| View / session | Duration | Requests observed | Idle-period requests | Notes |
|---|---|---|---|---|
| Spot initial load (`index-_D2QKHUK`/`DSliNDsr`) | 8 s | **9** (`/` + 3 exchangeInfo + `assets` + `state` + `md/klines`) | Spot idle 12 s: **0 API requests** (only `GET /?build-check=` at 60 s cadence) | `/md/ws` 315 frames/8 s (probe: 1 depthSnapshot, 15 depthUpdate, 54 trade, 215 kline, 17 bookTicker); private WS 57 frames/8 s (snapshot/assets/resync/events/executionReports) |
| Spot order flow | ~24 requests/session | 5 state, 3 freeze, 2 order POST (both 202), 4 status GET, 2 cancel/amend, 2 klines | — | 202→status open ≈ 250–350 ms; state reads immediately after bind returned stale cached snapshot |
| Perp initial + trading | 66 requests/session | 17 state, 8 klines, 6 assets, 3 freeze, 3 order POST (202), 2 conditional POST, 3 cancel/conditional-cancel, 1 userTrades | Perp idle 8 s: **0 requests** | `/md/ws` 556–703 frames/session; private WS 14–59 frames; 1 failed cancel request was test-harness abort during cleanup (not product) |
| Options initial/session | 18 requests initial; 75 over ~2 min in trade session; 58 in margin session | Initial: 3 exchangeInfo, 1 chain, 1 contract, 2 listen-key, 1 assets, 2 eapi klines. Trade session: **30 margin/quote**, **24 assets**, 4 overview, 2 order POST (202), 2 order GET, 2 listen-key, 1 chain, 1 contract | Options idle 9–10 s: **3 `/options/v1/margin/quote` + 2 `/api/v1/assets`** (and no overview/chain/mark polling) | `/md/ws` 2,636 frames/10 s initial (1,192 `optionMarkPrice`), 16,854 frames/~100 s trade session; private options WS 22 frames; no `/options/v1/mark` polls while stream live (fallback only) |
| Wallet | 68 requests/session | 30 `/api/v1/assets`, 15 `/api/v1/wallet/transfers`, 15 `/api/v1/state?depth=1`, 2 transfer POST (202), 3 exchangeInfo | Wallet idle 9 s: **6 assets + 3 transfers + 3 state**; after transfers 6 s: 4 assets + 2 transfers + 2 state (3 s cadence) | Perp assets from `/api/v1/private/assets` WS; spot/options assets REST; `/md/ws` subscriptions on wallet: `btcusdt-perp@markPrice@1s` + `gbpusd@markPrice@1s` (spot mark subscription unnecessary) |
| Options mobile (`390×844`) | — | Initial load requests; 0 `503` in recheck; normal options quote after Ask | — | Chain table 860 px inside scroll container; doc width 390; FAB/sheet works |
| Reconnect fault test | ~12 s | state+assets resync after WS recover (2× md/ws, 2× private stream) | — | Header `closed/feed waiting` → `live/feed ready`; book recovered; 0 console errors |
| BookTicker fault test | ~5 s | — | — | 18 depth frames dropped, 18 bookTicker frames forwarded → BBO all `—`, book `no data`; proves bookTicker handler dead |
| Multi-tab | ~8 s | — | — | Tab 2 spot: `closed`, `feed waiting`, blank market, user 1, no private socket; tab 1 stayed live (`data-private-sockets="1"`) and tab 2 did not show inactive notice |

### WebSocket inventory

- **Public feed:** one `ws://127.0.0.1:8080/md/ws` per live tab.
  - Spot/perp subscription: `gbpusd@bookTicker`, `gbpusd@depth@100ms`, `gbpusd@trade`, `gbpusd@markPrice@1s`, `gbpusd@kline_1s` (or `kline_1m`; interval switches send UNSUBSCRIBE old / SUBSCRIBE new). `markPrice@1s` on spot produces no frames (expected).
  - Options adds `qqq@optionMarkPrice`, `qqq@optionOpenInterest@<YYMMDD>`, and `qqq-<strike><C|P>@bookTicker|depth@100ms|trade|kline_1s|kline_1m` for the focused contract. Subscription churn observed (36 frames/session; repeated same-contract UNSUBSCRIBE/SUBSCRIBE pairs).
  - Frame counts: option marks dominate (~146 contracts × ~1 Hz), spot/perp modest (~40–70 frames/s combined); no dropped-frame or GAP issues observed; console/page errors 0.
- **Private spot/perp:** `ws://…/api/v1/private/stream?target=<id>&user_id=<u>&limit=500`, multiplexes `SNAPSHOT`/assets, `resync`, event pages, and normalized `executionReport` (spot) / `ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` (perp). Closed cleanly on user/target/view switches; one superseded close observed on user 1→4 swap (`closedAt 3196 ms`) with no reconnect loop; old private assets socket closed on user switch (`closedAt 3344 ms`).
- **Private options:** `POST /options/v1/private/listen-key` then `ws://…/private/stream?listenKey=…`; one `SNAPSHOT` on connect, later `OVERVIEW_PATCH`; listen-key socket closed on product switch and recreated with new key on return; 2 listen keys per user switch (user 1 then user 4), old closed (`closedAt 2378 ms` in 13b). No socket leaks (open sockets always `md/ws` + active private socket).
- **Socket singleton:** `data-private-sockets` attribute tracked `1` while a private socket is open, `0` when closed/on hidden/pagehide; no case of >1 simultaneous private socket observed.

### Console / page errors

- **Spot, perp, wallet, normal options, reconnect, hotkeys, multi-tab, mobile:** 0 console errors, 0 warnings, 0 page errors (apart) from the close-quote loop below and transient infra connection resets during pod rollouts).
- **Options after close:** 3× `Failed to load resource: 400 (Bad Request)` for `GET /options/v1/margin/quote?...side=sell&price=0.06&volume=1&reduce_only=true...` at 4 s intervals (P2-2).
- **Rollout noise:** `net::ERR_CONNECTION_REFUSED` + WS reconnect errors during terminal pod roll (`index-gM5UH0gA` → `DSliNDsr`) at 03:04 UTC; port-forward resets; excluded from product findings. One transient `503` burst on mobile run did not reproduce.
- **No failed REST requests** in normal sessions; no HTTP 5xx from terminal calls in steady state.

### Forbidden/legacy endpoint check

- Terminal requests observed across all sessions: `/`, `/assets/index-*.js`, `/api/v3/exchangeInfo`, `/fapi/v1/exchangeInfo`, `/eapi/v1/exchangeInfo`, `/api/v1/state`, `/api/v1/assets`, `/api/v1/freeze`, `/api/v1/orders*`, `/api/v1/perp/conditionals*`, `/api/v1/wallet/transfer`, `/api/v1/wallet/transfers`, `/md/ws`, `/md/klines`, `/api/v1/private/stream`, `/api/v1/private/assets`, `/options/v1/contract|chain|mark|overview|orders|margin/quote|private/listen-key`, `/private/stream`, `/eapi/v1/klines`, `/eapi/v1/depth` (fallback only if feed unavailable). **Zero** `/md/info`, `/md/ready`, `/demo/api/*`, `/demo/api/target-phases`, `/options/v1/state` calls from the SPA.
- Legacy `/demo/api/*` traffic in nginx logs comes from `liquidity-rs`, `liquidity-rs-trade-sim`, `liquidity-rs-options` background simulators (not the terminal).

---

## 6. Prioritized roadmap toward Binance-grade spot/perp/options UX

### Sprint 0 — Restore trust in order state (P0)
1. **Fix the state-cache/private-patch race (P0-1/2/3):**
   - BFF: version or invalidate `/api/v1/state` per `(target,user)` on ledger event progress / intent bind/cancel/amend; add `fresh=1` (uncached) for post-write reconciliation; return `last_event_id`/`log_index` with state.
   - Terminal: apply private-stream executionReports as authoritative patches with a sequence/cursor guard; don't let an older state snapshot overwrite newer patches; keep optimistic rows with `Cancel pending`/`Amend pending` states; poll amend/cancel intents like placement; after resolution fetch fresh state with bounded retry until the order reflects the expected state.
   - Add regression tests with a delayed dispatcher bind (>100 ms) and immediate state cache refill (e.g., `trackIntent` paused) covering place/cancel/amend spot+perp+OCO.
2. **Stop ship-state regressions from bundle churn:** make `watchForNewBuild` reload only after user confirmation or preserve session/user in sessionStorage; keep user id stored locally.

### Sprint 1 — First-use options + demo isolation (P1)
3. **Options ticket price seeding (P1-1):** never show price `0`; seed from first valid mark/ask; react to live mark until user edits; re-seed on expiry/contract changes; ensure quote request fires automatically; add deep-link regression test.
4. **Options default expiry & status alignment (P1-2):** default to nearest `trading` (or live-BBO) expiry (`12-25`); show per-expiry status chips; align BFF `tradingStatus`/`contract.status` for `listed` contracts; don't render a chain of `—` without an explanation; consider hiding or clearly marking halted expiries.
5. **Demo simulator account isolation (P1-3):** move bots to dedicated user IDs; reserve user 1–4; reset session defaults; document clean demo user.
6. **Follower-tab inactive notice (P1-4):** show the `Terminal is live in another tab.` / "Take over here" UI for spot/perp/wallet (not only options), and prevent rendering interactive placeholder tickets.
7. **Conditional/OCO cancel state (P1-5):** optimistic pending-cancel on both legs, retain OCO badge until terminal, refresh after cancel.

### Sprint 2 — Correctness, polling and polish (P2)
8. Fix `All` expiry + Around ATM window per expiry (P2-1); add per-expiry grouping/status.
9. Stop reduce-only quote 400 loop; clear ticket/seed after close; show reduce-only quote without opening-short margin; suppress console errors (P2-2).
10. Rebuild notification handling: per-user/target buckets, no cross-user leakage, coalesce amend/fill bursts, display symbols not internal ids, correct cancel/FOK copy, single options fill notification (P2-3).
11. Reduce polling: wallet push/adaptive polling (spot/options/transfers/positions), options spot USD via private asset socket, on-demand margin quote with submit-time stale-risk retry (P2-4).
12. Persist user/symbol/view/filters; strip stale query params; preserve state across build reload (P2-5).
13. Mobile options compact/sticky strike chain; compact BBO in mobile spot header (P2-6).
14. Handle bookTicker shape / prefer BBO source; fix "no data vs empty" copy and feed-ready semantics (P2-7).
15. De-churn WS subscriptions and batch option mark updates for large chains (P2-8).
16. Normalise Greeks/labels/health/n-a/debug copy (P2-9); sync transfer notices/cards/panel live (P2-10).

### Sprint 3 — Binance parity enhancements
17. One-click trading mode + richer hotkeys; order-type parity (STP, trailing, peg, market-to-limit, spot OCO, perp last-price TP/SL, STOP_MARKET/TAKE_PROFIT_MARKET in ticket).
18. Position management (partial/limit close, inline TP/SL edit, per-position margin, realized PnL); options amend/manual exercise if ledger supports it; options leg-builder batch execution.
19. Chart indicators/tools/intervals/fullscreen; deeper book levels/grouping presets; options chain OI/volume live, Greeks toggle/normalisation, watchlist/favourites.
20. Wallet valuations/hide-zero/live statuses; accessibility upgrade (chart alternative data, focus management, live-region announcements).

---

## 7. Final notes

- All application code, manifests and git state were left untouched by this audit; only this report file was created under `reports/`.
- Because the live terminal was being rebuilt/rolled out concurrently, the final live bundle audited and re-verified was **`/assets/index-DSliNDsr.js`** on pod `quick-terminal-7bff46dbcf-dzst4` (not the `index-_D2QKHUK.js` named in the task context). Earlier observations on `index-_D2QKHUK.js`/`index-gM5UH0gA.js` were consistent; the P0 order-state defects were reproduced again on `index-DSliNDsr.js` after the final rollout.
