# Live Trading Terminal Review — Market-Maker and Trader Perspective

**Review date:** 2026-12-17, ~03:09–03:29 UTC (11:09–11:29 local)
**Target:** `http://127.0.0.1:8080/` — `matchengine-trading-terminal:0.0.38` against the live `match-quickstart` stack
**Products reviewed:** Spot GBP/USD, BTC/USDT perpetual, QQQ/USD options, Wallet, Orders/Positions, History, Notifications, responsive layouts
**Users exercised:** demo user 1 (active spot/perp maker), user 3 (options maker), plus state checks for user 2
**Code reviewed read-only:** `trading_terminal/src/**`, `order_system/src/**`, `options_ledger/src/**`
**Changes made:** none to exchange, terminal, BFF, or Kubernetes code/configuration. No orders were submitted, amended, or cancelled during this review; no transfers were made. Two Options ticket UI buttons (`Mark`, `Close`) were clicked as read-only display checks, and one expired-position `Close` was clicked; no order was posted.

> **Live infrastructure caveat:** during the last few minutes of the review (~03:26–03:29 UTC) `quick-options-pricer` went into `CrashLoopBackOff` because its `index-feed` sidecar failed its liveness probe. `GET /options/v1/chain` began returning `503 options_pricer_unavailable`, and the live options maker degraded from 20 bids / 19 asks to 20 bids / 0 asks as its sell placements hit `stale_risk`. This exposed a serious terminal request-amplification bug (TMR-02) and is also reported as an exchange/infra incident (TMR-08). Spot/perp books and the trade simulator remained alive. **Post-outage (~03:32 UTC):** the pod auto-restarted to `2/2 Running`, `chain` returned HTTP 200, and the options maker recovered to 20 bids / 20 asks; pricer logs still briefly reported `stale_underlying` on the fresh pod. This report is the only file added.

---

## 1. Executive summary

When its data plane is healthy, the terminal is a polished, credible Binance-style multi-product desk: live spot/perpetual books with cumulative depth, chart and trade tape, a contract strip with mark/index/funding/OI, per-user order/trade history, live ticket result banners, a chain-first options workspace with margin quote/payoff/strategy tools, and a unified wallet. Several defects from the 2026-12-15 review are clearly fixed (spot is tradable, perp user-switch state isolation works, wallet funding widgets are live, per-user history exists, inputs have accessible names, page `h1`s and a skip link exist). It is not yet safe enough to treat as a hands-off production terminal, especially for a market maker.

**Top risks found in the live instance:**

1. **The options landing page defaults to a pre-open/HALTED expiry and arms the ticket for an untradable contract** (TMR-01). `?view=options` opened on `12-17`, `QQQ-261217-635-C`, status `listed`, with n/a quotes. After filling the price via `Mark`, the ticket obtained a `200` margin quote and enabled `Buy CALL`, even though the contract endpoint says `status=listed`, `tradingStatus=HALTED`. Ledger gates allow new risk only for `Trading`. Multiple BFF surfaces disagree on the same contract (`/api/v1/backends` reports `tradingStatus=TRADING`, `/eapi/v1/exchangeInfo` and `/options/v1/chain` report `HALTED`).
2. **A failed pricer chain call fans out to every option target and retries every second** (TMR-02). In source, one failed `getOptionChain(source)` falls into `Promise.all(targets.map(getOptionChain))` across all 146 contracts and the catch path reschedules the same tick after 1 s. During the live 503 outage the browser emitted repeated per-target `/options/v1/chain?symbol=qqq-261217-...` failures. One open options tab can amplify a transient pricer outage into hundreds of BFF requests/second. The same hook also discards REST bid/ask/mark/IV/Greeks on its catalog path, so chain quotes depend entirely on the public WS mark projection.
3. **Expired/rotated option positions remain actionable, render as raw `contract 685209127`, and clicking Close silently retargets the ticket to an unrelated live contract** (TMR-03). Live user 3 held an `ExpiryHalt` 12-16 680-P position; its row showed `—` mark/uPnL/leverage and active `Add margin` / `Close`. Clicking `Close` moved the ticket from `QQQ-261225-650-C` to `QQQ-261225-640-C` with no error or notice.
4. **The notification centre is global, not scoped by user** (TMR-04). User 1's 19 order-amendment notifications were still present after switching the header to user 3; the store is created once outside the user state.
5. **The initial options contract selection and ticket price are wrong on first load** (TMR-05). On the 12-25 expiry (`QQQ` index 640.56, ATM highlight 640), the page selected 650 and kept `Limit price 0` even after 8.5 s of live marks; clicking `Mark` finally filled 5.46 and showed a valid quote.
6. **Responsive layout breaks trading controls** (TMR-06). At 1440×900 the spot wallet table is wider than its panel/viewport (LOCKED column off-screen) and the order-book header clips; on 390×844 the spot/perp ticket starts ~1,595–1,804 px down the page with no sticky Trade button, order rows truncate Seq/Side/Price, and in Options the floating Trade button overlaps the Exercise history and Transactions tabs.

### Readiness scorecard

| Dimension | Score (1–5) | Assessment |
|---|---:|---|
| Spot/perp desktop trading surface | 3.5 | Live, dense, fast; polished ticket/history; minor clipping and raw-precision display. |
| Options chain and ticket | 2.0 | Best-in-class feature set when healthy; default expiry/ATM/price bugs, HALTED-contract ticket, expired-position retarget, and outage amplification make it unsafe. |
| State correctness / account isolation | 3.0 | Desk state keying and perp user-switch isolation now work; notifications still leak across users; options selection can silently change contracts. |
| Resilience / data fallback | 1.5 | Chain fallback fanout is dangerous; REST chain fields ignored on catalog path; pricer outage immediately degrades the UI and maker. |
| Notifications / history | 3.0 | Per-user trade/order history and notification centre now exist; history ordering is non-chronological, notifications cross accounts and are noisy for makers. |
| Responsive / accessibility | 2.0 | Mobile sheets/tab layout exist; core table data is truncated, controls overlap, type is 8.5–10 px, many tap targets < 24 px. |
| Binance parity (trader-facing) | 3.0 | Layout/feature DNA is close; lifecycle gating, bulk/maker workflows, alerting controls, and data resilience lag. |

**Overall:** **~2.9 / 5** live-readiness for a trading desk; **not recommended** as an unattended market-maker UI until TMR-01–TMR-04 are fixed.

---

## 2. Live state observed

| Surface | Observation at review time |
|---|---|
| Terminal build | `matchengine-trading-terminal:0.0.38`, assets `index-DSliNDsr.js` / `index-CRXOGuXx.css`; `/health` 200. |
| Spot GBP/USD | Two-sided book (5 bid / 5 ask levels displayed), last ~1.2584, queue ~52 trade prints, user 1 open orders ~10–12. No console errors. |
| Perp BTC/USDT | Two-sided book, mark ~44,866–44,805, OI ~8.99 USDT, user 1 open orders ~9–17 and a live short position; Positions table showed Mark/uPnL/ROE correctly. |
| Options expiries | `/eapi/v1/exchangeInfo`: `1797541200000` (12-17) PENDING ×42, `1797627600000` (12-18) PENDING ×42, `1797886800000` (12-21) PENDING ×42, `1798156800000` (12-25) TRADING ×20. Catalog count = 146. |
| Options quotes (healthy window) | User 3 maker: ~20 bids / 19 asks across 20 trading contracts; account health ~63; options ticket margin quote path working (quote age/requote present). |
| Options positions (user 3) | Live `Open` position on an old 12-16 contract `685209127` (680 Put, status `ExpiryHalt`, mark `null`), plus live 12-25 positions; overview orders = 200 (160 Filled + 40 Open) while UI initially showed `Order history 50`. |
| Options outage window (~03:26–03:29 UTC) | `quick-options-pricer` 0/2 Pods `CrashLoopBackOff` (25 restarts; index-feed exit 137 after liveness-probe timeout); `/options/v1/chain` → HTTP 503 `{"kind":"options_pricer_unavailable", ...}`; maker logs `stale_risk` on sell placements, asks fell 19 → 0; underlying timestamp aged >5 s. |
| Browser health | Zero uncaught JS exceptions. Console errors only observed HTTP 503s during the pricer outage. |

---

## 3. Findings table

| ID | Sev | Area | Finding | Key live/source evidence | Recommended first fix |
|---|---|---|---|---|---|
| **TMR-01** | **P0** | Options lifecycle | Default landing opens a pre-open/HALTED expiry and allows an armed ticket with a successful margin quote for a `listed`/`HALTED` contract; BFF discovery surfaces disagree. | Fresh `?view=options` → tab `12-17`, `QQQ-261217-635-C`, all BBO `n/a`; `/options/v1/contract` `status=listed, tradingStatus=HALTED`; `/api/v1/backends` same target `tradingStatus=TRADING`; `Mark` click → quote 200 + enabled `Buy CALL` for user 3. `OptionTicket.tsx:87-88`, `OptionsPage.tsx:222-226`, `optionLifecycle.ts:20-29`, `catalog.ts:215-240`. | Preserve `tradingStatus`; default to nearest `TRADING` expiry; disable ticket for non-`Trading` contracts; reject non-trading contracts in quote/BFF dispositions. |
| **TMR-02** | **P1** | Options resilience | On any failure of the primary chain read, the terminal fans out to all 146 targets and retries every 1 s; catalog/REST merge ignores quotes/marks/IV/Greeks. | `useOptionsChain.ts:147-159` fallback `Promise.all(targets.map(...))`; `:215` 1 s retry; live 503 outage produced repeated `/options/v1/chain?symbol=qqq-261217-...` 503s; catalog merge `:191-203` keeps only last/volume/OI. | Single bulk chain read per underlying; bounded exponential backoff/circuit breaker; never fan out; merge full REST projection when WS is unavailable. |
| **TMR-03** | **P1** | Options positions | Expired/rotated position shows raw `contract 685209127`, blank mark/uPnL/leverage, active Add margin/Close; clicking Close switches the ticket to an unrelated live contract. | Live row `contract 685209127 SHORT 1 46.41 — — 13,600 — 0 Add margin Close`; clicked Close → ticket changed `QQQ-261225-650-C` → `QQQ-261225-640-C`, no banner; `OptionsPage.tsx:618-632, 766-784, 508-533`, `OptionsBottomTabs.tsx:303-374`. | Resolve rotated contract labels/metadata; show lifecycle/settlement state; disable/remove new-risk actions; never auto-fallback selection to a different contract. |
| **TMR-04** | **P1** | Notifications / account isolation | Notification centre is shared across user IDs; switching from user 1 to user 3 keeps user 1's order notifications. | User 1 bell 19 rows (`Order amended Sell 1.85 gbpusd ...`); after switch to user 3 bell showed same 19 rows (`sameFirst:true`). `useNotifications.tsx:76-77`, `main.tsx:14`, `Header.tsx:292-303`, `useDesk.ts:165`. | Scope notification store/stream by `(userId, account)`; clear or separate tabs on switch; label account on every row; regression test. |
| **TMR-05** | **P2** | Options ticket UX | Initial trading-expiry selection lands one strike off ATM and ticket Limit price stays `0`; first live marks do not refresh the seed. | 12-25 expiry, index 640.56, ATM row 640, still selected 650 at 4.5 s and 8.5 s; price `0`; click `Mark` → `5.46` + valid margin quote. Fresh 12-17 landing also showed “Mark is stale” while header said `mark live`. `OptionsPage.tsx:477-533`, `OptionTicket.tsx:138-139, 159-185`. | Wait for fresh underlying/quote before choosing initial contract or re-center ATM while untouched; seed only from positive live price; keep price synced until user edits; test delayed marks. |
| **TMR-06** | **P2** | Responsive / layout | Desktop 1440 clipping in wallet/book; mobile table truncation, no sticky spot/perp trade bar, overlapping Options Trade button and bottom tabs. | At 1440: `.assets-panel` client 288 / scroll 332, table right 1477; `.book-panel` 248 / 281; wallet All Accounts table right 1464. At 390: spot ticket y=1595, perp y=1804; order table `1… / B… / 1.256…`; options chain 860 px in 380 px scroll; Trade button overlaps Exercise/Transactions tabs (`styles.css:365-369, 644-672, 1677, 2138, 2402-2440`). | Stack/scroll tables with non-truncated columns; remove fixed table layout on narrow panes; sticky Trade bar on spot/perp; place Trade button above bottom sheet/tabs or reserve gutter; full-width options tabs without overlap. |
| **TMR-07** | **P2** | Perp order display | Perp Open orders Freeze column is `—` for every order; BFF state returns `economics: null`. | `/api/v1/state?target=btcusdt-perp&user_id=1` orders `economics:null`, account held ~888 USDT; screenshot shows all rows Freeze `—` while spot rows show freeze amounts. `OrdersPanel.tsx:379`. | Populate per-intent/order freeze or IM economics for perp, or hide the column with a tooltip; expose aggregate held per order. |
| **TMR-08** | **P0 (ops / exchange-side)** | Live options data plane | `quick-options-pricer` crashloops because its `index-feed` sidecar stops refreshing `/tmp` files; chain 503 and risk checkpoints stale, degrading the options maker to one-sided quotes. | Pod `0/2 CrashLoopBackOff`, 25 restarts, `index-feed` exit 137 “liveness probe timed out after 1s”; pricer logs `snapshot refresh failed error=underlying sources: stale_underlying`; `/options/v1/chain` 503; BFF `options_pricer_unavailable`; maker logs `stale_risk`, bids 20 / asks 0. | Infra: make index-feed write the fallback file independently of external HTTP and relax liveness probe timeout/period; monitor file age. BFF: treat stale underlying as degraded with cached snapshot. Not changed by this review. |
| **TMR-09** | **P3** | Spot/perp history | “My trades” rows are not chronological; BFF returns descending trade-ID order across mixed times. | UI rows: `03:03:54, 03:03:52, 03:03:50, 02:48:00, 02:52:05, 01:52:45, 01:55:09`; `/api/v3/myTrades?symbol=gbpusd&userId=1` order matches. `deskHistory.ts` renders as received. | Sort by time desc (or BFF cursor by time) and test ordering; keep trade-ID tiebreak. |
| **TMR-10** | **P3** | Accessibility / chrome | Very small text (8.5–10 px), many mobile targets 19–23 px high; several `role=tablist` containers lack `role=tab`/`aria-selected`; chain/orders require horizontal scroll. | Audit: options 99 leaf texts <10 px, perp 14, spot 2; mobile nav 19 px high, expiry tabs 23 px, quick-price 22 px; bottom/workspace/orders tablists buttons have no tab roles/selected state. Good: 0 unnamed inputs/buttons, `lang=en`, page `h1`s, skip link. | Raise minimum text/target sizing; add tab semantics/aria-controls; keyboard navigation for chain rows/menus; verify with screen reader. |
| **TMR-11** | **P3** | Precision / counts | Ticket `Avbl` renders raw 18-dp ledger dust; options history count shows loaded window (`50`) rather than total (`200`). | Spot `Avbl 999,986.337431016520381273 USDT`; perp `99,274.396895490707165893 USDT`; options `Order history 50` vs overview 200; `OptionsPage.tsx:711-730`. | Use compact formatter with exact tooltip in Avbl; show loaded/total or “recent 50” label and refresh total on history load. |
| **TMR-12** | **P3** | Market-maker notifications | Notification feed is noisy under quote churn: every amend/fill is an ungrouped row + beep, no symbol/type filter/mute/grouping, 100-item cap. | Live bell rose 18→48 in minutes; first four rows all `Order amended` within ~1 s for different orders; `useNotifications.tsx`, `notifications.ts`. | Group amends per order/symbol, mute-by-symbol/type, fill-size threshold, per-page filtering, coalescing and rate-limit for sound. |

---

## 4. Detailed findings and remediation

### TMR-01 — Options default expiry and HALTED-contract ticket (P0)

**Observed**

- Fresh load `http://127.0.0.1:8080/?view=options` (no query parameters) after ~4.5 s:
  - URL rewritten to `?view=options&underlying=QQQ&expiry=1797541200000&contract=685213204`.
  - Active expiry tab `12-17`; selected strike `635.00ATM`; contract `QQQ-261217-635-C`; badge `listed`; all BBO columns `n/a`; header says `mark live` while ticket shows `Mark is stale; new risk is disabled until a fresh checkpoint.` and `Limit price 0`.
  - API for the same contract:
    - `/options/v1/contract?symbol=qqq-261217-635-c` → `status:"listed", tradingStatus:"HALTED"`.
    - `/eapi/v1/exchangeInfo` → `status:"PENDING", tradingStatus:"HALTED", phase:"ready"`.
    - `/options/v1/chain` → row `tradingStatus:"HALTED"`.
    - `/api/v1/backends` → same target `phase:"ready", tradingStatus:"TRADING"` (contradicts the options endpoints).
- With user 3 and the 12-17 expiry, clicking `Mark` seeded `6.82`. After 1.6 s the ticket showed a live margin quote (`Premium 682.00 USD`, `Required hold 682.20 USD`, `Quote age 1s ago`, `Risk epoch 44500`) and the `Buy CALL` button became **enabled** with no lifecycle warning. No order was submitted.
- `/options/v1/margin/quote` returns HTTP 200 for this contract (`required_hold:"279.0837"` in a separate probe), even though the ledger's risk gate is `ContractStatus::Trading` only (`options_ledger/src/types.rs:250-252`). A real submit therefore creates a durable pending intent that can only fail at ledger dispatch (`contract_not_trading` / `options_contract_not_trading`).

**Source path**

- `trading_terminal/src/components/options/OptionsPage.tsx:222-226` picks `nearestExpiry = expiries.find(ts > now)` across every non-expired row, including pending series.
- `trading_terminal/src/lib/optionLifecycle.ts:9-40` hides only expired/settling/settled/delisted phases; `ready`, `listed`, `feed_pending` all pass `riskPhaseAllowed`.
- `trading_terminal/src/lib/catalog.ts:14-44,215-240` parses `phase` but drops `status`/`tradingStatus` from option targets; `options_pricer` rows also drop `tradingStatus`.
- `trading_terminal/src/components/options/OptionTicket.tsx:87-88` treats `status === "listed"` as allowed risk; `:356-374` gates submit on that status.
- BFF: `options_flow.rs:222-229` treats `phase` `ready`/`listed` as new-risk allowed; `state.rs:1040-1070` computes legacy `/api/v1/backends` option `tradingStatus` without the contract spec, yielding `TRADING` for a pending contract while `/eapi/v1` uses ledger status → `HALTED`.

**Trader / market-maker impact**

- The first thing a trader sees is a dead chain on the nearest expiry with n/a quotes, not the actively quoted 12-25 expiry. A trader or demo reviewer must know to click `12-25` manually.
- More seriously, the ticket can be fully filled and quoted on a HALTED/`listed` contract and then fail only after submission, wasting time and potentially creating/reserving a doomed intent. A market maker cannot trust “armed” means “exchange accepts new risk”.
- Inconsistent `tradingStatus` between discovery surfaces will break any automated client that relies on `/api/v1/backends` or `exchangeInfo`.

**Binance reference:** Binance only presents currently tradable expiries as active trading surfaces (or clearly marks upcoming/pending series) and rejects non-trading contracts before an order/quote flow; status is consistent across discovery and order-entry endpoints.

**Remediation**

1. Preserve `status`, `tradingStatus`, `cutoffTime`, and `lastTradeTs` in `ExchangeSymbol` → `DeskTarget`/`OptionChainRow`; treat `HALTED`/`PENDING` as non-tradable for new risk.
2. Default expiry = nearest expiry containing at least one `TRADING` contract (12-25 in this state). Show pending expiries separately with an `Opens`/`Pending` badge or hide them by default.
3. Compute ledger gate once in BFF and return identical `tradingStatus` from `/api/v1/backends`, `/api/v3`, `/fapi/v1`, `/eapi/v1`, `/options/v1/contract`, `/options/v1/chain`, and margin quote; reject quotes and placements for non-`Trading` contracts before creating an intent.
4. In `OptionTicket`, allow new risk only when contract/market is truly trading (not merely `listed`), show a blocking banner for `PENDING/HALTED`, and use the real ledger/phase gate for the submit button.
5. Tests: default landing picks trading expiry; user cannot obtain an enabled submit on a PENDING contract; discovery status golden test across all endpoints.

---

### TMR-02 — Options chain fallback request fanout and data-loss fallback (P1)

**Observed**

During the live outage (03:26–03:29 UTC):

- `GET /options/v1/chain?symbol=qqq-261225-640-c&limit=500` → `503`, body `{"kind":"options_pricer_unavailable","error":{"message":"pricer chain: error sending request for url (http://quick-options-pricer.match-quickstart.svc.cluster.local:24810/v1/chain?limit=500&offset=0)", "retryable":true}}`.
- Loading the Options page in one browser session produced a burst of failed per-target requests, including `/options/v1/chain?symbol=qqq-261217-585-c&limit=500`, `...590-c`, `...585-p`, `...595-c`, etc., all HTTP 503.
- The healthy primary chain read is `/options/v1/chain?symbol=<first target>`; in this catalog the first target is a pending 12-17 contract (`QQQ-261217-585-C`), not the active expiry's contract.

**Source**

- `trading_terminal/src/hooks/useOptionsChain.ts:145-159`:
  - primary call `getOptionChain(source.id, undefined, 500)`;
  - on any error `catch` → `Promise.all(targets.map((target) => getOptionChain(target.id, undefined, 500)))` across every listed target (146 in the live catalog).
- `:215-220` schedules another retry after 1 s; because `tick()` repeats the same fallback, an open page issues ~146 requests per second for as long as the pricer returns 503 (and each waits on the 1.5 s BFF timeout).
- Even when the chain read succeeds, the catalog merge at `:191-203` copies only `last`, `volume`, and `openInterest` from the REST response. `bid`, `ask`, `mark`, `iv`, `greeks`, `tsMs` from REST are ignored; those cells remain zero/n/a unless the public `/md/ws` `optionMarkPrice` frames arrive. Only the selected contract has a separate REST mark fallback (`useOptionMark`), and that fallback does not populate bid/ask.

**Impact**

- Transient pricer/network failures are amplified into a self-inflicted load spike on the shared BFF and port-forward, exactly when the system is already unhealthy. This can starve spot/perp/wallet traffic sharing the BFF.
- If the public market-data WS is down/slow while REST is healthy, the chain shows blank marks/IV/BBO; the terminal has no graceful read-only fallback. The selected ticket can still show a price while the chain says n/a.

**Remediation**

- Never fan out over `targets` on a failed pricer call. There should be one bulk chain call per underlying; if it fails, keep the last good chain, set a degraded status chip, and retry with exponential backoff + jitter (e.g. 1 s → 2 s → 5 s → 15 s, max 30 s) and a circuit breaker.
- If a per-target fallback is retained for legacy deployments, cap it at one or few requests with concurrency limits, never all 146, and only on deployments without a pricer.
- Merge the full REST chain projection (BBO/mark/IV/Greeks/stress) into catalog rows; use WS frames as live overrides, never as the sole source.
- Tests: mock a 503 chain response and assert the client sends at most one request per retry interval; simulate `!md/ws` and assert REST quote data still renders.

---

### TMR-03 — Expired/rotated option position and Close retargeting (P1)

**Observed**

User 3's Positions tab showed:

```text
CONTRACT             SIDE   SIZE ENTRY  MARK UPNL MARGIN LEVERAGE REALIZED
QQQ-261225-630-P     SHORT  1    4.97   4.96 +1.5 12,678 0.04x    0
contract 685209127   SHORT  1    46.41  —    —    13,600 —        0
```

Both rows carried `Add margin` and `Close`. The `685209127` row is an old 12-16 680-P contract (`/options/v1/overview`: `status:"ExpiryHalt"`, `expiry_ts:1797454800000`, `mark:null`, `state:"Open"`), absent from the current 146-target catalog. It also remains open more than 6 hours after its 12-16 21:00 UTC expiry.

Clicking `Close` on that row produced **no error, result banner, or notification**; instead the ticket changed from `QQQ-261225-650-C` to `QQQ-261225-640-C` (contract 9) and the URL ended with `?contract=9`. The close seed was for contract 685209127, which is not in `activeChainRows`, so the selection effect re-selected the nearest live ATM contract while the ticket carried the reduce-only close seed.

**Source**

- `OptionsPage.tsx:618-632` `contractLabel` falls back to `contract ${id}` because the old target is no longer in `targetsForUnderlying`; the overview row actually carries contract metadata (`expiry_ts`, `strike`, `right`, `status`) that could label it.
- `OptionsPage.tsx:766-784` `closePosition` builds `optionCloseSeed(size, chainRow?.bid ?? "", ..., mark ?? row.mark ?? "")`; with no chain row and null mark it still creates a seed for the unknown contract.
- `OptionsPage.tsx:508-533` selection effect treats any `selectedRow === null` as “nothing selected” and auto-selects the nearest ATM row; so selecting a non-chain contract silently becomes a different contract.
- `OptionsBottomTabs.tsx:303-374` renders `Add margin` and `Close` for every non-zero position regardless of tracking status/tradability.

**Trader impact**

- The operator sees an opaque ID instead of a contract name and loses all mark/uPnL context on a real open leg.
- Clicking an action on an expired position silently switches the order form to a different live instrument, with a reduce-only seed. That is a wrong-instrument trading hazard; at best the order is rejected, at worst the operator acts on the wrong contract without realizing.
- `Add margin` similarly opens margin for a selected target that may resolve to the fallback source contract rather than the expired position.

**Remediation**

- Keep legacy/settling contract metadata available to the UI (symbol/expiry/strike/right/status at minimum; already in the overview contract payload) and render the proper symbol for historical/rotated positions/orders/settlements.
- Show lifecycle state (`ExpiryHalt` / `Settling` / `Settled`) and disable or relabel actions for untradable positions. If `ExpiryHalt` permits reduce-only closing per ledger rules, only enable it when a valid tradable target/chain price exists; never auto-retarget to another contract on selection miss.
- In selection resolution, distinguish “user cleared selection” from “selected contract unavailable”; show an explicit unavailable banner and keep the ticket blocked.
- Ops/data: investigate why old contract `685209127` remains `Open`/`ExpiryHalt` hours after expiry; expose settlement progress if settlement is pending.
- Tests: expired position row shows resolved symbol/status, Close/Add margin blocked or clearly explained, no ticket selection change to another contract.

---

### TMR-04 — Notification centre not scoped per user (P1)

**Observed**

- User 1 spot page: bell read `Notifications (18)` and panel held 19 rows, first rows:
  - `Order amended · Sell 1.85 gbpusd now at 1.26108`
  - `Order amended · Buy 2.16 gbpusd now at 1.25643`
  - etc.
- After setting header user to `3` and waiting 2.5 s: bell read `Notifications (1)` and the panel still held the same 19 user-1 rows, byte-identical first row (`sameFirst:true`). No account label distinguishes rows.

**Source**

- `trading_terminal/src/main.tsx:14` mounts one `NotificationProvider` above `App`; `useNotifications.tsx:76-77` keeps a single unkeyed `notifications` array.
- `useDesk.ts:165` calls `notifyOrderReport(report)` without a user/account identity; `OptionsPage` and `useWallet` notifications also push into the same store.
- No effect clears or partitions notifications on `userId` change; `Header.tsx:292-303` renders the flat list with title/message/time only.

**Impact**

- Shared/demo workstation: fills, cancels, amendments, and transfer notifications from another account remain visible and may sound; operator can misattribute another user's order activity. This is an account-isolation regression in the newly added feature.

**Remediation**

- Scope notification state by `userId` (store map keyed by user or reset + archive on switch), include `userId`/account in each notification record and row; clear or mark read per account; don’t play sound for non-active account. Add an E2E test: generate user 1 order event, switch to user 2/3, assert bell and list contain no user-1 rows.

---

### TMR-05 — Options initial selection off-ATM and ticket price `0` (P2)

**Observed**

- Fresh `?view=options&underlying=QQQ&expiry=1798156800000` at t=4.5 s and t=8.5 s:
  - underlying 640.56; `ATM` highlight on `640.00ATM`;
  - selected row `650.00`, URL `?contract=11`; ticket header `QQQ-261225-650-C`, `Mark 5.46`, `Last 3.45`;
  - `Limit price` input value `0`; submit disabled with “enter a valid price and contract quantity”.
- Clicking `Mark` set price `5.46` and after 1.8 s displayed a live margin quote (`Premium 546.00 USD`, `Fee 0.00 USD`, `Required hold 546.00 USD`), proving the quote path itself works.
- Fresh 12-17 landing showed the “Mark is stale” banner while header said `mark live` and marks/IV were visible — partly because the selected row/fallback timestamps and the underlying feed use different timestamp paths and the pending contract has no BBO.

**Source**

- `OptionsPage.tsx:477-481`: `underlyingPriceNum` falls back to `medianStrike` until `underlyingMarkNum` arrives; `nearestRow` chooses 650 from median before live index arrives.
- `OptionsPage.tsx:508-533`: selection effect depends on `underlyingPriceNum` and `activeChainRows`, but early-returns when `selectedRow` exists, so once seeded off-ATM it never re-centers on live index.
- `OptionsPage.tsx:515-532`: seeds `price = Number(row.ask) > 0 ? row.ask : row.mark`; catalog rows are initialised with `"0"`, so first render seeds `"0"`.
- `OptionTicket.tsx:159-185`: contract/seed effects set price only when contract ID or seed nonce changes; live mark updates later don’t refresh an untouched zero price.
- `OptionTicket.tsx:138-139`: staleness uses `mark?.underlyingTsMs || mark?.tsMs || row?.tsMs`; when the stream mark is fresh `selectedFallbackMark` is null, and pending/row timestamps can produce a contradictory banner.

**Remediation**

- Do not pick the initial contract until either live underlying mark or a valid quote exists; if the user has not interacted, re-center to ATM when the live index arrives.
- If the seeded price is zero/empty, leave it empty until a live ask/mark >0 and update it automatically on first live mark (show “waiting for live quote” rather than a numeric 0). Map `0` price as invalid and never prefill `0`.
- Derive ticket staleness from the same live mark frame/timestamp used by the header; don’t show “mark live” + “mark stale” simultaneously; for pending contracts show the lifecycle banner instead.
- Tests: delayed mark (fresh load with catalog zero rows) selects ATM and pre-fills a positive price once marks arrive; warning state matches header.

---

### TMR-06 — Desktop clipping and mobile layout breaks (P2)

**Desktop 1440×900 measurements**

| Selector | Client width | Scroll width / right edge | Result |
|---|---:|---:|---|
| `.assets-panel` | 288 px | scroll 332 px; table right 1477 > 1440 | LOCKED column off-screen; TOTAL/FREE digits clipped |
| `.book-panel` | 248 px | scroll 281 px | Order-book header controls (live/precision) clip |
| Wallet `.wallet-table.compact` (All Accounts) | ~348 px panel | table right 1464 > 1440 | FREE/LOCKED clipped, requires undiscoverable horizontal scroll |

The spot/perp wallet strip also showed raw 18-dp totals in the ticket while the wallet card used compact formatting.

**Mobile 390×844 measurements**

- Spot: document height 2,186 px; ticket begins at **y=1595** (after book 330, trades 260, chart 320, orders 440, assets 126). Perp: height 2,445 px; ticket begins at **y=1804**, far below the first viewport; no sticky “Trade” affordance (options has one).
- Orders table (`styles.css:644-672`): fixed table layout, ellipsis on every cell; screenshot shows `SEQ 1…`, `SIDE B…/S…`, `PRICE 1.256…`, and cramped `Cancel`/`Amend` buttons. Fields are unrecoverable (not horizontally scrollable because the table laid out to 376 px). For a mobile operator, an order cannot be identified before cancelling/amending it.
- Options:
  - chain is `min-width:860px` inside a 380 px horizontal scroll (`.options-chain-scroll`); only the CALLS side is visible initially; puts require horizontal swipe.
  - bottom tabs `scrollWidth=550` in 380 px; floating Trade button (`fixed right:16px; bottom:16px`, rect x282–374, y794–828) overlaps the `Exercise history` (x247–329) and `Transactions` (x329–437) tabs at 390 px. The tabs are horizontally scrollable, but the overlay intercepts taps where it sits.
  - ticket sheet opens correctly as a bottom sheet (743 px tall, internal scroll) — good — but initial selected contract was 650 while ATM was 640, and price was `0` (TMR-05).

**Remediation**

- Desktop: make asset table compact-fit (reduce padding, compact fractions with tooltip, or allow panel width/grid adjustment); make book header wrap or hide secondary chips; stack wallet sidebar at ≤1460 or let tables wrap.
- Mobile: replace fixed `table-layout` tables with horizontally scrollable tables with min-widths or card rows; add a sticky Buy/Sell trade bar on spot/perp (like options Trade button) that opens the ticket; reserve bottom space for the Trade button and move it so it does not overlap tab labels; add a Calls/Puts toggle or mobile chain layout instead of an 860 px horizontal canvas; ensure `44×44` minimum touch targets.
- Tests: Playwright viewport assertions for no clipped actionable cells at 390/768/1024/1440; check overlap of fixed buttons vs tabs.

---

### TMR-07 — Perp Open orders `Freeze` is always blank (P2, BFF/ledger data)

Live `/api/v1/state?target=btcusdt-perp&depth=1&user_id=1` returned 9 orders with `economics: null` on each, while the perp account had `held` ~`888.53 USDT` (and 9–17 orders). The Orders table renders `Freeze —` for every perp order; spot orders show exact freeze amounts (e.g. `4.4 USD`, `1.62 GBP`). A market maker cannot reconcile held margin per resting order or see why total held differs from orders.

**Remediation:** Populate per-order freeze/IM economics in the perp state/order projection (or expose a computed `estimated_freeze`), or hide the Freeze column on perp and surface account-level held plus a tooltip. Add API test asserting economics exists for perp resting orders.

---

### TMR-08 — Live exchange/infra incident: pricer crashloop (P0 ops, not a terminal code defect)

Observed at 03:26–03:29 UTC:

- `quick-options-pricer-6767cd8d49-bs95t` → `0/2 CrashLoopBackOff`, 25 restarts. `index-feed` container last exit 137; `kubectl describe` shows repeated `Liveness probe failed: command timed out after 1s` for the Python file-mtime probe.
- Pricer logs every second: `snapshot refresh failed error=underlying sources: stale_underlying`; `underlyingTsMs` aged >70 s.
- `/md/ready` showed `!index` `event_watermark_ms:0, ready:false` (market-data side); chain endpoint returned 503 `options_pricer_unavailable`.
- Options maker (`options_mm`) logs `options place failed ... options API error (400): options rejected: stale_risk` and `unable to read options chain ... 503`; summary changed from `bids=20 asks=19` to `bids=20 asks=0`, with available ~1.05M and held ~48.9k. The maker is still alive but one-sided.

The `quick-options-index` configmap’s `feed.py` blocks on Yahoo/Nasdaq HTTP (8 s timeout each) before writing both `/tmp/underlying.json` and `/tmp/quotes.json`; its own comment says it must always write fallback data, but it only writes after network attempts, and the `index-feed` liveness probe checks file age with a 1 s command timeout. Under external network slowdown, the probe kills the container before it can refresh files. This is an exchange/quickstart infrastructure defect, documented here rather than modified.

**Recommendations to exchange/quickstart owners:** write a heartbeat/fallback file before network calls or in parallel; give the index-feed liveness/readiness probes a realistic timeout/failureThreshold; make pricer serve last-good chain with an explicit degraded flag rather than connection refused; ensure risk checkpoints don’t go stale solely because the external index is unavailable; monitor `underlying` age and inject an explicit market-status banner.

---

### TMR-09–TMR-12 — Lower-severity items

- **TMR-09 History order:** `DeskHistoryPanel` renders `/api/v3/myTrades` order as received; live rows are out of chronological order because BFF returns descending trade-ID order. Sort client-side by `time` descending or fix BFF pagination/cursor ordering; include tests.
- **TMR-10 Accessibility:** positive — 0 unnamed `input/select/button` in spot/perp/wallet/options audits; `html lang=en`; page `h1`; skip link; reduced-motion CSS. Remaining — 8.5–10 px text (99 options leaf nodes, 14 perp, 2 spot), 19–23 px mobile controls (nav tabs, expiry tabs, Bid/Ask/Mark) vs 44 px target guidance; tablists for workspace/bottom/orders/interval lack `role=tab`/`aria-selected` or pressed state; no roving tabindex or keyboard arrow navigation in chain grid/menus.
- **TMR-11 Precision/counts:** ticket `Avbl` prints raw 18-dp dust (`999,986.337431016520381273 USDT`); show compact display (2–6 dp) with full exact value in `title`. Options `Order history 50` is the bounded snapshot/loaded count while `/options/v1/overview` has 200 orders (160 filled, 40 open); label it “recent 50” or expose total/loading indicator when `loadHistory` completes.
- **TMR-12 Market-maker alert noise:** every amend is a separate unread notification and triggers the beep when sound is on; live unread count climbed 18→48 during normal requoting. Add grouping (one row per order with latest state), coalescing window, mute by symbol/type, minimum fill alert size, and don’t auto-beep for non-fill lifecycle broadcasts by default.

---

## 5. What works well / verified fixed

- **Spot and perp core:** live two-sided books, cumulative depth, precision selector, trade tape, 1s–1D charts, perp contract strip with live mark/index/funding and mark line, ticket validation and confirmation summary, order history with side/role/price/qty/quote/fee/PnL and CSV.
- **Account isolation for desk state:** switching user 1 → 2 on Perps reset Open orders count 17 → 0 and showed user 2's own position/ticket/balance (`Long 0.0002`, margin 99,911.62 USDT); the old 30 s cross-user order bleed from 2026-12-15 was not reproduced.
- **Wallet:** live funding countdown/rate, mark source live, margin ratio/ADL/insurance cards, Spot/Perp/Options cards, transfer history, filter/refresh. Funding/mark widgets are no longer dead.
- **Options features when healthy:** chain-first layout, expiry/filter chips, two-sided chain with greeks/IV/mark/OI, payoff chart, TIF/post-only/reduce-only, margin quote with age, quote refresh and retry-on-stale logic, strategy/IV workspaces, private stream/overview snapshot; chain chain switch to 12-25 works and quotes appeared.
- **Accessibility groundwork:** labels on all tested inputs/selects/buttons, landmark headings, skip link, focus-visible styles, aria-live result banners on options, exact decimal validation helpers.
- **No JS crashes:** console/page ran cleanly except the documented HTTP 503s during the pricer outage.

---

## 6. Binance comparison (market-maker/trader lens)

| Capability | Binance behavior (reference) | Our current behavior | Gap / recommendation |
|---|---|---|---|
| Expiry selection | Tradable expiries only / clearly marked; no order entry on inactive series | Defaults nearest expiry even PENDING; ticket arms HALTED contract; BFF status conflicts | TMR-01: gate by authoritative trading status and default to active expiry. |
| Chain outage behavior | Graceful stale indicator; last-good snapshot; no request storm | 146-way per-target fallback + 1 s retry; REST quotes ignored on catalog path | TMR-02: single bulk read, circuit breaker/backoff, full REST fallback. |
| Ticket defaults | Reasonable default price/BBO, ATM-centric, easy keyboard entry | First load off-ATM and price 0 until manual click; pending shows stale vs live conflict | TMR-05: sync live mark and ATM selection, never seed 0. |
| Expired/settled positions | Symbol resolved, settlement/PnL visible, trading disabled | Raw contract ID, blank mark/uPnL, active Close/Add margin; Close retargets another contract | TMR-03: metadata/lifecycle, block wrong-contract actions. |
| Account isolation | Strict per-user/account data and alerts | Desk state fixed; notifications leak across users | TMR-04: per-user notification store + label. |
| Order/position table density | Notional/margin/freeze per order, filters, export | Perp freeze blank; raw 18-dp ticket balance; history unsorted | TMR-07/09/11. |
| Market-maker workflow | Bulk cancel/modify, MMP/quote protections, symbol/expiry risk view, alert filters | Single-order Cancel/Amend; no mass cancel, no net options Greeks by expiry, no per-alert filters; 39 quotes require 39 clicks | Enhancement roadmap below (bulk cancel, risk aggregate, alert grouping). |
| Mobile/touch | Responsive order ticket bottom bar, card/compact tables, clear calls/puts control | Ticket at 1.6–1.8k px, truncated order cells, overlapping tabs/Trade button, 9 px text | TMR-06/10. |
| Resilience/transparency | Degraded/read-only status visible; reconnect/backoff handled | Pricer outage surfaces raw 503/blank chain; maker sees stale_risk | TMR-02/08; add prominent data-health banner and degraded mode. |

---

## 7. Prioritized remediation roadmap

### P0 — before calling the terminal safe for live trading
1. **TMR-01:** Make trading status consistent across `/api/v1/backends`, `/eapi/v1/exchangeInfo`, `/options/v1/contract`, chain, and margin quote; reject quotes/orders on `PENDING`/`HALTED` before creating an intent; hide pending expiries or mark them non-tradable; default options landing to the nearest `TRADING` expiry and keep ticket blocked on non-trading contracts.
2. **TMR-08 (ops):** Fix the index-feed/ pricer crashloop (fallback file write before network, realistic probe timeouts, degraded last-good chain); verify options maker returns to two-sided quotes (20/19).
3. **TMR-02:** Remove all-target request fanout and 1 s retry storm; use one bulk chain request with bounded backoff/circuit breaker and full REST fallback data.

### P1 — before unattended market-maker use
4. **TMR-03:** Resolve rotated/expired contract labels from overview metadata; expose settlement/ExpiryHalt state; never auto-select a different contract when an action references an unavailable contract; gate Close/Add margin.
5. **TMR-04:** Scope notifications per user/account, include account in rows, clear/partition on user switch.
6. Add E2E tests for options 503s, pending/HALTED tickets, expired positions, user-switch notifications, and mobile no-overlap.

### P2 — trader usability and correctness
7. **TMR-05:** Wait for live index/mark before initial ATM selection; prefill positive live price once; fix contradictory stale banner.
8. **TMR-06:** Fix 1440 clipping in assets/book/wallet; rebuild spot/perp mobile order table/card and sticky ticket bar; options mobile calls/puts layout and Trade button placement.
9. **TMR-07:** Populate perp order freeze/IM economics.
10. Add data-health status (pricer/WS/mark age) and make read-only degraded mode explicit in header/chain/ticket.

### P3 — enhancements
11. **TMR-09–12:** Chronological history, compact precision formatting with full tooltip, accessible text/tap sizes and tab semantics, notification grouping/mute/filters.

### Market-maker enhancement ideas (beyond bug fixes)
- **Bulk actions:** Cancel all for underlying/expiry/market, cancel-all-options, one-click flatten per position, multi-select cancel on Open orders.
- **Quote controls:** one-click post-only default, bps offset quick buttons, mass amend/reprice selected orders, “pause quoting” toggle visible in header.
- **Risk dashboard:** net delta/gamma/vega/theta by expiry and underlying; aggregate initial/maintenance margin and free collateral; per-order freeze; stress-loss summary already computed by pricer is shown only per contract.
- **Options lifecycle:** expiry countdown in expiry tabs with status chip (`Trading` / `Halted` / `Pending`), auto-switch to next trading expiry on roll, settled-position history with settlement price/intrinsic/cashflow.
- **Alerting for MMs:** mute-by-symbol, only alerts on fills/terminal states, group amends, sound only on fills above size threshold, toast vs panel split.
- **Mobile:** bottom dock with Buy/Sell/Positions/Open orders; card rows instead of 6-column tables; calls/puts pill toggle; landscape table fallback.
- **Resilience:** cached last-good chain/overview, explicit “REST fallback / WS reconnecting / pricer degraded” banners, no silent status contradictions.

---

## 8. Evidence appendix

### Key live commands/outputs captured

- `curl /options/v1/contract?symbol=qqq-261217-635-c` → `{"contractId":685213204,"symbol":"QQQ-261217-635-C","status":"listed","tradingStatus":"HALTED",...}`
- `curl /eapi/v1/exchangeInfo` (pending example) → `status:"PENDING", tradingStatus:"HALTED", phase:"ready"`
- `curl /api/v1/backends` (same pending target) → `phase:"ready", tradingStatus:"TRADING"`
- `curl /options/v1/margin/quote?...target=qqq-261217-635-c...` → 200 with `premium:"279", initial_margin:"64056", required_hold:"279.0837", risk_epoch:44298, max_contracts:"1000"`.
- `curl /api/v1/backends` option phase counts at ~03:20 UTC → `[{"phase":"ready","n":126},{"phase":"trading","n":20}]`.
- `curl /api/v1/state?target=btcusdt-perp&user_id=1` → resting orders `economics:null`.
- `curl /api/v3/myTrades?symbol=gbpusd&userId=1&limit=15` → non-monotonic timestamps across trade IDs.
- Options pricer outage: `kubectl get pod` → `quick-options-pricer-... 0/2 CrashLoopBackOff 25`; `kubectl describe` → liveness probe timed out after 1 s; logs `underlying sources: stale_underlying`; `/options/v1/chain` → 503 `options_pricer_unavailable`.
- `options-mm.log` outage tail → `options place failed ... stale_risk`, `bids=20 asks=0`; earlier healthy summary `bids=20 asks=19`.

### Browser evidence artifacts (temporary, outside repo)

Captured under `/private/var/folders/mk/qnkcydv94wj4dkjns3s0h72h0000gn/T/opencode/`:

- `spot_user1.png`, `perp_user1.png`, `options_user1.png`, `wallet_user1.png` — desktop baseline at 1440×900.
- `fresh_options_landing.png` — default PENDING 12-17 landing / n-a chain / stale vs live mismatch.
- `options_trading_1440.png`, `pending_options_armed.png` — 12-25 off-ATM selection + enabled `Buy CALL` on pending contract after `Mark`.
- `opt_active_user3_positions.png`, `options_user1.png` — expired `contract 685209127` row and stale mark.
- `notifications_user3_after_switch.png` — user-1 notifications retained under user 3.
- `mobile_spot_390.png`, `mobile_spot_orders.png`, `mobile_spot_ticket.png`, `mobile_perp_orders.png`, `mobile_perp_ticket.png`, `mobile_options_390.png`, `mobile_options_sheet.png`, `wallet_mobile_390.png` — 390×844 layout/truncation/overlap evidence.
- `perp_positions.png`, `spot_history.png` — perp position table and spot history ordering.

### Limitations

- Not a formal WCAG audit, load test, or screen-reader walkthrough.
- One transient 503 outage dominated the end of the session; no order was submitted to confirm the final rejection text of TMR-01 because doing so would have created a doomed intent in a live account. The ledger's `accepts_new_risk` gate (`Trading` only) and BFF's accepted margin quote/submit-enabled state are sufficient source/live evidence.
- The options maker was degraded by the external pricer outage at the end of the session (03:26–03:29 UTC) and self-recovered to 20 bids / 20 asks after the pod restarted at ~03:32 UTC; no cluster/config changes were applied by this review.
