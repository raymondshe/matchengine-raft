# In-memory asset management and ledger design

**Status:** investigation + design; slices 0–4 are implemented in `ledger/` (accounts, holds, order intents/outbox, fills, engine event ingestion/cursor, batch settlement, Raft/gRPC/snapshots)

**Date:** 2026-12-01

**Scope:** order-system balances, freezes, settlement and database synchronization

**Related:** [`FEE_DEDUCTION.md`](./FEE_DEDUCTION.md) §6.6, [`DEMO_ORDER_SYSTEM.md`](../DEMO_ORDER_SYSTEM.md), [`GATEWAY_ROUTING.md`](../GATEWAY_ROUTING.md), [`MATCH_RESULTS.md`](../MATCH_RESULTS.md), [`STORAGE.md`](../STORAGE.md), [`LEDGER_RAFT_IMPLEMENTATION.md`](./LEDGER_RAFT_IMPLEMENTATION.md), [`order_system/src/freeze.rs`](../../order_system/src/freeze.rs)

---

## 1. Executive summary

The matching engine is deliberately balance-agnostic. It matches orders and reports exact fills and
fees, but it holds no accounts, no available balance and no freeze. Today the order system only
**estimates** what a real order system would freeze (`order_system/src/freeze.rs`); it never enforces
the estimate, and its Kubernetes deployment is stateless with no balance store.

The goal is to make the order system the authority for assets:

- keep each user's available/held balances in memory;
- freeze on place, release on cancel/expiry/reject, settle on fill;
- never put a database transaction on the order path;
- still make every asset change durable and synchronize it to a database for query, reporting,
  audit and recovery.

The recommended design is a **single-writer, event-sourced, double-entry ledger core per cell**:

1. **Authority is an in-memory ledger state machine.** A single writer applies an ordered command
   stream; no locks, no database reads and no database writes are needed to decide a freeze, release
   or fill.
2. **Durability is a write-ahead journal plus snapshots, not a database transaction.** A command is
   acknowledged only after its journal record is durable (group commit). The in-memory state is
   rebuilt from the snapshot and journal after a crash.
3. **The database is a projection, not the hot-path authority.** A projector tails the journal and
   writes append-only entries plus materialized balances to PostgreSQL in batches. The database can
   lag, be rebuilt from the journal, or be unavailable without blocking trading (until the journal
   disk reaches its watermarks).
4. **Freezes are holds**, modelled as a transfer from `user:available` to `user:held` in the same
   asset. A fill consumes the held amount; a cancel releases it. The full chart of accounts is
   double-entry and every asset's postings sum to zero.
5. **One ledger core owns all users and assets in a cell.** A fill is one atomic event touching the
   maker and the taker. A single writer makes the trade atomic without distributed transactions;
   this is the same reason LMAX runs all business logic on one thread [1]. The v1 cell owns the
   whole user base. When one writer saturates, the scale-out axis is a **user-range cell** (D7), not
   one ledger per user and not a ledger per asset or symbol: a fill between two cells is two
   idempotent postings, each consuming a pre-trade hold, with a per-cell clearing account absorbing
   the counterparty. §5.4.1 records the trade-offs and the conditions.
6. **HA is Raft from the start.** The ledger is an OpenRaft group (3 or 5 voters per cell) that
   replicates the command log and runs the same state machine on every replica; the leader is the
   single writer. This reuses the MatchEngine's OpenRaft type-config, log store, gRPC transport,
   read-policy and client patterns. A one-node Raft group is the development mode; there is no
   separate standalone/standby production path. The database stays an async projection.

The clearing service is a **ledger client, not a second ledger**: it consumes fills, applies
settlement policy and submits idempotent instructions (`SettleFill`, adjustments, validated
releases) through the ledger API. It can be stateless and HPA-scaled per engine target. HPA also
covers the BFF, ledger API and admin tiers; the single-writer/raft core is fixed by design, and
§11.5 documents how to scale it vertically or by **user-range cell** rather than by replicating the
writer; asset-domain cells are reserved for genuinely disjoint regulatory or custody boundaries.

**The place-order API is transactional at the ledger boundary, not across services.** `PlaceIntent`
reserves funds, creates the durable order intent and writes the submit-outbox record in one ledger
command. The engine submission is a separate idempotent step driven by that outbox; there is no 2PC
between the ledger and the engine. This is what prevents a lost reservation or a duplicate order
after a crash (§8.6, §9.7).

This document is deliberately broader than the recommendation: §5 catalogues every plausible
solution family, including the ones that are rejected, so the trade-offs are recorded rather than
rediscovered. §7 onward specifies the recommended design in enough detail to implement it.

**What not to do:**

- Do **not** put a synchronous database transaction on `Place`/`Cancel`. It is the obvious design,
  but it adds a database round trip, row contention and a new failure domain to every order, and it
  contradicts the in-memory design target.
- Do **not** use asynchronous write-behind to a database as the only durability mechanism. A crash
  between the in-memory change and the database write loses money. The journal must be durable
  before the response.
- Do **not** shard balances by user or by symbol in memory without a cross-shard atomic protocol.
  Maker and taker are different users; a user trades several symbols against one quote balance.
- Do **not** run active-active ledgers in two regions for the same asset. Last-writer-wins or
  conflict-resolution on balances is not acceptable for money.
- Do **not** treat the matching engine as the ledger. It is per-symbol by design, and balances are
  cross-symbol.
- Do **not** reserve funds in the ledger and then call the engine as two unlinked operations. A crash
  between them leaves a hold with no order. Use `PlaceIntent` (reserve + intent + outbox) and an
  idempotent dispatcher (§8.6, §9.7).
- Do **not** use 2PC/XA between the ledger and the engine. The coordinator, prepared locks and
  partition recovery add more failure modes than the intent/outbox saga, and the engine should stay
  balance-agnostic.

---

## 2. Current state and the gap

### 2.1 What exists

| Component | Current behaviour | Consequence |
|---|---|---|
| Matching engine | Matches, reports `MatchEvent`s with exact price, volume, notional, taker/maker fees and fee assets; dedupes `client_order_id`; no balances | Correct fills, but it cannot reject an order for insufficient funds |
| Order-system BFF | Stateless Actix process; forwards to one or more engine targets; estimates freeze and settlement legs from `SymbolConfig` and order fields; serves the demo UI | No enforcement, no durable balance state, no overspend protection |
| `freeze.rs` | Pure estimate of the §6.6 freeze and maker/taker settlement legs; supports `Received`, `Quote`, `Base` and a demo linear perpetual | The policy is already specified; the missing piece is an authoritative ledger that applies it |
| Event feed | `/write` response events, `POST /events` cursor pages, gRPC `StreamEvents`; `events_bridge` reference sidecar; bounded retention | A ledger can consume fills and lifecycle events, but must handle gaps and duplicates |
| Deployment | Stateless order-system Deployment/Ingress (one per `OrderSystem`; `spec.shards` is capacity/alias metadata); the process serves any user; gateway/state-tier work is deferred | The ledger cannot live in a BFF pod; it needs a shared authority with a stable identity |

### 2.2 Why the estimate is not enough

The estimate answers "what would this order freeze if an order system followed §6.6?" It does not:

- check that the user actually has the asset;
- reserve it atomically against concurrent orders, cancels or withdrawals;
- keep the reservation across partial fills;
- release it exactly once on cancel/expiry/reject;
- account for maker and taker fees on both sides of a trade;
- survive a process restart;
- provide an auditable balance history.

Any of those omissions allows a user to spend the same balance twice. The ledger is therefore not
an optimization; it is the missing correctness boundary.

### 2.3 Requirements

| ID | Requirement |
|---|---|
| R1 | A `Place` must be rejected before it reaches the engine if the user cannot cover the worst-case freeze. |
| R2 | A `Cancel`/expiry/reject must release the unused hold exactly once. |
| R3 | A fill must atomically consume both the maker's and the taker's holds and credit both sides plus fees. |
| R4 | No asset balance may go negative without an explicit credit/overdraft policy. |
| R5 | Every asset's postings must sum to zero at all times (double-entry). |
| R6 | The order path must not perform a database transaction or a database read. |
| R7 | A successful response must be durable across a process crash. |
| R8 | The database must receive every committed change, in order, with retry-safe idempotency. |
| R9 | A restart, failover or database outage must not double-settle or lose a fill. |
| R10 | The design must support multiple symbols/assets per user and both spot fee policies. |
| R11 | The ledger must expose available, held and total per asset plus an auditable journal. |
| R12 | Operations must be able to reconcile engine orders, ledger holds, database projections and custody. |
| R13 | Exact 18-decimal arithmetic; no floating point; deterministic rounding. |
| R14 | The design must scale beyond a single BFF pod and survive rolling restarts. |
| R15 | Withdrawals and admin adjustments need stronger controls than ordinary trading. |

### 2.4 Invariants

The ledger must enforce these on every command:

```text
For every asset A:
    Σ account_delta(A) = 0                         (double-entry)
    user_available(A) >= 0                         (no overspend)
    user_held(A) >= 0                              (no over-release)
    Σ user_held(A) = Σ active_hold.remaining(A)    (holds are explicit)
    total_user_liability(A) = Σ (available + held) (what the venue owes)
```

A fill may not consume more than a hold's remaining amount. A release may not exceed the remaining
amount. A refund/rebate may make the fee account negative only if the chart of accounts explicitly
allows a venue expense/rebate balance.

---

## 3. Domain model

### 3.1 Terms

| Term | Meaning |
|---|---|
| Asset | A base or quote asset identified by code, class and settlement decimals (`BTC`, `USDT`, `QQQ`, `USD`). Internally amounts use the engine's 18-scale `Fixed`/`i128` representation. |
| Account | A named bucket in the double-entry chart. Balances are sums of postings, never arbitrary updates. |
| Hold | A reservation created by a `Place`; it names the user, asset, principal, optional fee reserve and the order it belongs to. |
| Freeze | The act of moving value from `available` to `held` for a user. It is an internal transfer, not a new liability. |
| Release | The reverse transfer of an unused hold from `held` back to `available`. |
| Settle | Consume a hold and post the trade's asset legs and fees. |
| Projection | A derived, queryable copy of the ledger in a database. It is not the authority. |

### 3.2 Chart of accounts

Use one account per `(kind, user, asset)`:

| Account | Normal side | Purpose |
|---|---|---|
| `user:<id>:<asset>:available` | credit (liability) | Spendable balance |
| `user:<id>:<asset>:held` | credit (liability) | Funds reserved by open orders/withdrawals |
| `fee:<asset>` | credit (income/liability) | Positive trading fees collected |
| `rebate:<asset>` | debit (expense/contra) | Negative fees/rebates paid to users |
| `treasury:<asset>` | credit/equity | Venue capital, funding source for rebates and adjustments |
| `external:<asset>` | boundary | Deposits/withdrawals crossing the custody boundary |
| `suspense:<asset>` | boundary | Unknown counterparties, unmatched deposits, quarantined fills |

A user's **total** is `available + held`. A freeze does not change the total. A fill moves value
between users and fee/treasury accounts. A deposit moves value from `external` to a user's
`available`; a withdrawal moves it back.

If the chart uses signed deltas, the sum of all accounts for one asset is always zero. If it uses
debit/credit columns, `Σ debits = Σ credits` per asset and per journal entry. The implementation
should store signed deltas (`i128`) and expose debit/credit only in reports.

### 3.3 Amounts and rounding

- Use the engine's 18-scale `Fixed` (`i128`) for all internal arithmetic and the wire format.
- Store amounts in PostgreSQL as `NUMERIC(39,18)` [18] (38 digits would leave only 20 integer
  digits, while the engine's 18-scale `i128` can reach ~1.7e20 units), written and read as exact
  decimal strings; never `f64`, never a binary float.
- Holds round **up** to the freeze asset's settlement precision.
- Positive fees round **up** at settlement; rebates round **toward zero** (never more negative).
- A hold that would round to zero is rejected rather than submitted.
- Compute the worst-case freeze from the order's limit/protection price, not the last trade, unless
  the order is a quote-budget market order where the budget is explicit.

### 3.4 Freeze policy

The policy is already defined in [`FEE_DEDUCTION.md`](./FEE_DEDUCTION.md) §6.6 [23]. The ledger should
extract the existing `freeze.rs` logic into a pure `HoldPolicy` used by both preview and enforcement:

| Policy | Side | Frozen principal | Fee asset / funding |
|---|---|---|---|
| `Received` | Buy | Quote: `Q * P_max` | Base fee withheld from base delivery |
| `Received` | Sell | Base: `Q` | Quote fee withheld from proceeds |
| `Quote` | Buy | Quote: `Q * P_max + fee_quote_max` | Quote fee from the frozen quote |
| `Quote` | Sell | Base: `Q` | Quote fee withheld from proceeds |
| `Base` | Buy | Quote: `Q * P_max + fee_quote_reserve + buffer` | Base fee withheld from delivery; reserve released |
| `Base` | Sell | Quote: `Q * P_ref + fee_quote_reserve + buffer` | Base fee acquired/withheld against quote collateral |
| Linear perp | Either | Quote: `notional / leverage + fee_est + maintenance_buffer` | Quote fee from margin |

For market **buys**, do not send an unbounded base-volume market order. Either:

- use a quote-volume market order whose budget is the hold (the engine spends at most the budget), or
- convert to an IOC limit at a protection price `P_max = budget / Q` and reject if the book cannot
  fill within it.

For market **sells**, the base quantity is known, so a base hold is sufficient; the quote proceeds
are a credit after the fill.

For an iceberg, hold the **full** order volume including the hidden reserve, not just the visible
tranche. For a stop order, hold for the eventual child: a stop-limit uses its limit price, a
stop-market uses a protection price/budget. A stop that is cancelled before triggering releases the
hold like any other order.

**Caveat:** the engine has no `max_quote_spend`/protection field for a true market or stop-market
child. If the book moves beyond the protection price, the engine will still fill it. The order
system now sizes a base-volume market buy from the worst visible book level it can sweep plus a
10 bps protection buffer (and falls back to the last trade only when that side is empty), so the
hold covers the visible book rather than the last print. For a hard guarantee, submit a limit (or
stop-limit) at the protection price instead of a market order. If a fill still exceeds the hold, the
ledger funds the shortfall from the owner's `available` balance at settlement and rejects only when
that balance is also insufficient; an unfunded fill remains blocked for manual repair. This is the
same limitation §6.6 of `FEE_DEDUCTION.md` records; the ledger does not silently cap an engine fill
it cannot bound.

A hold may need two components:

```text
Hold {
    principal,       // expected notional/quantity, consumed by fills
    fee_reserve,     // optional quote reserve for a fee in another asset
    buffer,          // optional slippage/rounding reserve
    remaining,       // unspent portion of principal + reserve + buffer
}
```

The `Base` policy is the only common case that needs `fee_reserve`: the base fee is withheld from
the base delivery, while a quote-equivalent reserve is held and released at clearing. Keep the
components explicit so a settlement can release the reserve without treating it as spent notional.

---

## 4. What "in-memory" should mean

A ledger can be "in memory" in several different senses. The design must be explicit:

| Model | State lives in | Durability | Hot-path DB? | Verdict |
|---|---|---|---|---|
| Cache in front of a database | Database | Database transaction | Yes (on miss/write) | Rejected as the authority; acceptable as a read cache |
| In-memory state with write-behind | Process memory | Database (asynchronous) | No, but data loss window | Rejected for money |
| In-memory state + WAL/snapshot | Process memory + local journal | Journal fsync | No | **Recommended phase 1** |
| In-memory state + replicated log | Replicated state machine | Quorum-replicated journal | No | **Recommended target** |
| In-memory state + external ledger DB | External ledger | External ledger transaction | Yes (external call) | Viable build-vs-buy, not the default |
| Pure memory | Process memory | None | No | Demo only |

"Database synchronization" in this document means **projection**, not "the database is the only
durable copy". If the database were the only durable copy and writes were asynchronous, a crash
would lose an acknowledged asset change. The journal is the financial system of record; the database
is the query/reporting/audit projection. This distinction is the core of the design.

**Sizing anchor (2026-12-09):** the shared spot/perp #43 design recommends **~0.4 KiB live heap per
spot account row**, **0.8–1.0 KiB per spot user with one active asset and one hold**, and **~58 B
per user in the snapshot**. The measured 1M-user fixture was 786 MiB/55.2 MiB. See
[`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md#23-recommended-sizing-units) for the formulas
and the perp position/account values. The design is accepted; its implementation is deferred until
the cell-envelope trigger.

### 4.5 Cross-implementation findings

The survey in §5 is not just a list; several patterns recur across independent implementations:

| Pattern | Where it appears | What this design adopts |
|---|---|---|
| Single-threaded in-memory business logic + journal before processing | LMAX [1], exchange-core [3], practitioner matching-engine write-ups [21] | One ledger writer; WAL/fsync before response |
| Available vs reserved/held buckets | exchange-core `BalanceTable` [4], Binance `free`/`locked` [15], OKX `availBal`/`frozenBal` [16] | Two-bucket accounts plus explicit holds |
| Pending/authorize → post/void or capture | TigerBeetle two-phase [5], Minka reservations [11], card authorization | Hold → settle/release, with expiry/reconciliation |
| Immutable double-entry log; balances derived | Monzo `EntrySet` [8], Formance [9][10], TigerBeetle [6] | Append-only journal + postings; balances are projections |
| Idempotency keys on every mutating request | Stripe [14], TigerBeetle transfer `id` [7], the engine's `client_order_id` | Every ledger command has a key; duplicate payload mismatch is rejected |
| DB as a read model/projection, not the write path | LMAX CQRS description [1], Monzo balance definitions [8], high-volume ledger designs [22] | Async PostgreSQL projector; DB rebuildable |
| Cross-user atomicity forces a central authority | exchange-core's risk/accounting module [3], central balance service in exchange designs | One writer per cell; a cell owns a user range. Cross-cell fills use pre-trade holds plus per-cell clearing accounts, not per-fill 2PC (see §5.4.1) |
| Reconciliation is a first-class subsystem | Monzo [8], exchange custody practice, TigerBeetle audit model [6] | Internal + engine + DB + custody reconciliation, halt on critical breaks |

The key negative finding is equally consistent: systems that shard balances by user or symbol and
then rely on asynchronous events or compensation either accept temporary imbalance or add a
coordinator. That is why D1/D2 — one shard per user, with 2PC or a compensating saga — are rejected.
The narrower **user-range cell** (D7, §5.4.1) is different: pre-trade holds make each side's debit
self-funding, and the clearing account is an accounting position, not a spendable user balance.
Internal transfers between users are the remaining cross-cell operation and need an explicit
transfer workflow.

---

## 5. Solution catalogue

The catalogue is intentionally exhaustive. Many entries are strawmen; they are recorded so the
reasons for rejection are explicit. It contains 47 candidates: 6 database-centric, 7 in-memory,
4 external-ledger, 6 partitioned, 7 hold models, 6 database-sync models, 5 deployment shapes and
6 status-quo/strawman options. The evaluation criteria are:

- **Atomicity:** can a maker/taker fill and its fees be applied atomically?
- **Freeze:** how are available/held funds represented?
- **Latency:** does the order path touch a database or a network quorum?
- **Durability:** what is lost on a crash?
- **HA:** what happens when the writer dies?
- **Complexity:** how much new infrastructure and code?
- **Fit:** does it fit the current Rust/order-system/engine design?

The solutions fall into eight families:

| Family | Question it answers |
|---|---|
| A. Database-centric | Can the database itself be the authority? |
| B. In-memory with durable storage | How do we keep memory authoritative and survive a crash? |
| C. External ledger products | Should we buy the ledger instead of building it? |
| D. Partitioned in-memory ledgers | How do we scale beyond one writer? |
| E. Hold/freeze models | What exactly is a freeze? |
| F. Database synchronization | How does the database receive the changes? |
| G. Deployment shapes | Where does the ledger process live? |
| H. Status quo and strawmen | What happens if we do nothing, or pick a known-bad model? |

### 5.1 Database-centric solutions

| ID | Solution | How it works | Strengths | Weaknesses | Verdict |
|---|---|---|---|---|---|
| A1 | Synchronous ACID ledger per order | `BEGIN; SELECT ... FOR UPDATE; UPDATE balances; INSERT ledger; COMMIT` before calling the engine | Simple, familiar, strong consistency, one source of truth | DB round trip and row locks on every order; connection pool/DB is a hard dependency; poor burst behavior; contradicts the in-memory target | Reject for the hot path; good for back-office |
| A2 | Synchronous ACID with group commit | Batch many orders into one DB transaction/commit | Better throughput than A1 | Still a DB transaction and a commit wait; contention on hot accounts; complex failure handling | Reject for the hot path |
| A3 | DB + write-through cache | Cache balances; writes update cache and DB in one request | Fast reads | The write still waits for the DB; cache/DB coherence bugs | Reject as authority |
| A4 | DB + read cache + async write-behind | Cache is authoritative; DB updated later | Fast | Acknowledged changes can be lost; cache eviction/restart loses state | Reject for money |
| A5 | Globally distributed SQL (Spanner/CockroachDB) | Serializable transactions across regions | Global consistency, managed HA | Cross-region commit latency; cost; still a DB transaction on the order path | Reject for the hot path; possible for a multi-region back office |
| A6 | Two-phase commit / XA between ledger and engine | Coordinator prepares the reserve in the ledger and the order in the engine, then commits both | A single distributed commit | Coordinator/locks; engine becomes transaction-aware; blocking on failure; partition recovery; still needs idempotent client retries | Reject; use an intent/outbox saga instead |

**Why the obvious design is not the right one.** A database transaction is a correct and simple
ledger, and it is what most payment systems start with [22]. But the requirement is an in-memory
order path; a DB commit per order adds milliseconds and a new outage mode. The database should be a
projection, not the gatekeeper.

A1 itself has four common variants: pessimistic row locks (`SELECT ... FOR UPDATE`), optimistic
version/CAS with bounded retries, serializable isolation with retry, and a per-account command queue
in the application. All four still put a database commit on the order path and share the same
weaknesses at this workload; they are grouped as A1.

### 5.2 In-memory with local durability

| ID | Solution | How it works | Strengths | Weaknesses | Verdict |
|---|---|---|---|---|---|
| B1 | In-memory + local WAL + snapshot, single writer | Apply commands in memory; append to a local journal; fsync; snapshot periodically; replay on restart | No DB on the hot path; simple; fast; deterministic; easy to audit | Single node; restart downtime; disk is a single point of failure | **Development-only; not a production path** |
| B2 | In-memory + WAL + hot standby | Primary streams the journal to a standby; lease/fencing on failover | Sub-second failover; no quorum latency | Split-brain risk without fencing; standby must apply exactly; more ops | Not chosen; Raft is safer |
| B3 | In-memory + Raft-replicated log | A Raft group replicates the command log; each replica applies the same state machine | No split brain; quorum durability; leader failover; same pattern as the engine | Quorum latency on writes; more complex membership/transport; still need snapshots | **Primary design; one voter is the dev mode** |
| B4 | In-memory + Kafka/NATS JetStream log | Commands/fills are appended to a durable broker; ledger consumes and projects [20] | Durable, replayable, decoupled consumers | Broker in the critical path; exactly-once and ordering need care; another cluster; higher latency | Viable alternative, not the default |
| B5 | In-memory + periodic DB snapshot only | Dump balances to DB every N seconds | Simple | Loses every change since the last dump; unacceptable | Reject |
| B6 | Pure in-memory, no durability | Keep balances in a process | Fastest to demo | Any crash/restart loses money; no audit | Demo only |
| B7 | Redis/Valkey (AOF/RDB) as the authority | Use an in-memory data store with persistence as the balance store | Fast, familiar, simple commands | Persistence is not a ledger transaction; no double-entry or hold invariants; failover can lose the tail; Lua/transaction logic is application code; no native audit | Reject as authority; acceptable as a read cache |

### 5.3 External ledger products

| ID | Solution | How it works | Strengths | Weaknesses | Verdict |
|---|---|---|---|---|---|
| C1 | TigerBeetle two-phase transfers | Pending transfer reserves; post/void resolves; immutable transfers; `id` dedupe [5][7] | Purpose-built ledger, strong invariants, high throughput, idempotent | External database/network call on the order path; partial fills and multi-leg fees must be mapped; another HA dependency; less control | Strong build-vs-buy alternative; not the default |
| C2 | Formance / programmable ledger | Append-only double-entry postings; accounts/assets/transactions; idempotency [9][10] | Mature ledger semantics, audit, multi-asset | Same external dependency and latency; policy mapping; vendor/ops | Viable for a back office, not the hot path |
| C3 | Managed cloud ledger/DB | Use a managed serializable DB or ledger service | Less ops, HA | Vendor lock-in, cost, data residency, DB transaction latency | Reject for the hot path |
| C4 | On-chain/stablecoin settlement | The chain is the settlement authority | Public auditability | Irreversible, slow, fees, custody/regulatory complexity; not an internal order ledger | Out of scope |

**What to learn from TigerBeetle.** Its two-phase transfer is the cleanest existing expression of
"reserve, then post/void" [5]. We adopt the semantics (pending → post/void) but implement holds as
explicit accounts/hold records so a single order can settle many partial fills and multiple fee
legs. A full TigerBeetle adoption would put an external ledger call in the order path, which is
exactly what this design is trying to avoid.

| Property | TigerBeetle (C1) | Proposed ledger (B1/B3) |
|---|---|---|
| Authority | External financial database | In-process state machine |
| Order-path call | Network + ledger transaction | In-memory apply after local journal |
| Freeze | Pending transfer (`debits_pending`/`credits_pending`) | Available → held transfer + hold record |
| Partial fill | Post a smaller amount, remainder restored [5] | Consume hold per fill, release at terminal |
| Fees / rebates | Linked transfers / multiple transfers | Explicit fee/rebate postings in one settlement |
| Durability | TigerBeetle cluster | Raft log + snapshot |
| DB for reporting | TigerBeetle itself | PostgreSQL projection |
| Operational cost | A new HA ledger cluster + client | A ledger service, PVC and projector (plus optional Raft) |
| Best use | Build-vs-buy, back office, a separate ledger product | This order system's hot path |

The comparison is not "TigerBeetle is worse"; it is a different placement of the consistency
boundary. If the team prefers to buy correctness and accept the network hop, C1 is a legitimate
choice. The requirement to avoid a DB transaction on the order path favors the local design.

### 5.4 Partitioned in-memory ledgers

| ID | Solution | How it works | Strengths | Weaknesses | Verdict |
|---|---|---|---|---|---|
| D1 | Per-user in-memory shards + 2PC | Each user's balance is owned by a shard; a fill runs 2PC across maker/taker shards | Parallel writes per user | 2PC coordinator, locks, failure windows; a partial commit can create/destroy money; complex | Reject |
| D2 | Per-user shards + saga/outbox (no holds) | Each side applies independently; a saga compensates failures | No 2PC; scalable | Without pre-trade holds, temporary imbalance is spendable; compensation can fail; a user can withdraw before the counterparty debit lands | Reject |
| D3 | Per-asset shards + coordinator | One shard per asset; a trade spans base and quote shards | Asset parallelism | Every trade is cross-shard; coordinator/2PC; hot USDT shard | Reject for v1 |
| D4 | Per-symbol shards + global balance service | One ledger per symbol; a global service coordinates shared assets | Matches the engine's per-symbol topology | Shared quote balance is the hard part; global service is a bottleneck; cross-symbol holds | Reject as the primary model |
| D5 | Per-account actors + global sequencer | Actors own accounts; a sequencer orders transfers | Natural OO model | Cross-account transfer still needs a coordinator; actor persistence/replay; queue overhead | Viable implementation detail inside a single writer, not a topology |
| D6 | One ledger core per cell | One writer owns all users/assets in a cell; v1 is one cell; reads scale separately | Atomic maker/taker settlement; one balance per user; simple invariants; LMAX precedent [1] | Single writer throughput ceiling; one cell's failure domain; needs HA | **Recommended v1** |
| D7 | User-range cells + holds + clearing accounts | Split the user base into contiguous ranges; each range is a D6 cell. A cross-cell fill is two idempotent hold-consuming postings against per-cell clearing accounts | Spreads the hot quote asset and hot users; per-range failure isolation; no per-fill 2PC | Cross-cell fills are not one atomic entry; needs event routing, per-cell clearing accounts, reconciliation and more Raft groups/ops | **Recommended scale-out**, only after measuring one cell |

**Why one writer is not a bottleneck at this scale.** LMAX processes all trades for all customers on
one thread and reports 6M orders/s on commodity hardware [1]. Our ledger command is much simpler
than matching: a few map updates and 4–8 postings. A single Rust writer can comfortably handle the
order-system's volume; the journal fsync/group commit, not the in-memory apply, is the limit. When a
future cell exceeds it, the scale-out axis is a **user-range cell** (D7), not a ledger per asset or
symbol. Asset-domain cells are reserved for genuinely disjoint assets or regulatory boundaries, not
for throughput on a shared quote asset.

#### 5.4.1 Scale-out axis: user range, not asset or symbol

Here a **ledger cell** means one Raft group and one writer. It is narrower than a control-plane
`Cell`, which can contain several ledger cells (for example, one per user range).

The decision follows from the invariant that must be protected atomically. For a trading ledger it
is **per-user solvency across assets**, not per-asset conservation or per-symbol settlement:

| Axis | Atomic unit | Cross-shard on a fill | Hot spot | User portfolio | Fit with this system |
|---|---|---|---|---|---|
| **By user range (D7)** | one user's available/held balances | no atomic cross-shard entry — two local hold consumptions, each posted against a per-cell clearing account | a hot user, isolatable by moving that user to a dedicated cell | one cell | good: the control plane renders one stateless BFF per `OrderSystem`; `OrderSystem.spec.shards` records the intended user ranges for a future sharded state tier. The BFF serves any user, so the cell or a thin router enforces the range |
| By asset | one asset's total supply and postings | yes — every trade touches base and quote | the quote asset (USD/USDT) becomes a global shard | scattered | poor for the trading ledger; good for the custody/treasury ledger |
| By symbol | one symbol's fills and positions | yes — the shared quote balance must be funded or coordinated across symbols | the quote asset again | scattered | matches the engine topology, not the balance topology; good for derivative positions/margin, not spot balances |

**Why user range wins.** A user's quote balance funds every symbol, so the user is the natural unit
for admission and holds. A fill is economically a transfer between maker and taker, but mechanically
it is two independent postings: each side consumes a hold that was committed before the order was
submitted, and credits the received asset. Neither side needs the other side's account to be in the
same Raft group. The only shared account is a per-cell, per-asset **clearing account**; it can be
negative temporarily, but it is collateralized by the other side's hold and is reconciled by the
projector, not spent by a user.

**Why not asset.** A per-asset ledger makes every trade a base/quote cross-shard transaction and
puts the hottest account — the quote asset — in one shard. "Disjoint asset domains" do not fix this:
if the domain owns the quote asset, the domain is the bottleneck; if the quote asset is split, there
are two USD ledgers and a double-spend problem. Per-asset sharding belongs to the custody/treasury
ledger (chain integration, total supply, wallet operations), which can be a separate service
reconciled against the trading ledger.

**Why not symbol.** A per-symbol ledger lets a user pass several local balance checks and
collectively overspend the shared quote asset; a global balance service reintroduces the
cross-symbol coordination. The engine is already per-symbol — that is the matching shard, not the
balance shard. Per-symbol positions/margin for derivatives are a separate layer with a central
collateral account; spot balances stay account-sharded.

**The cross-cell fill contract.** User-range cells are safe only with the hold discipline this
design already has: (1) the hold is committed in `PlaceIntent` before the outbox submits the order
to the engine; (2) a hold is released only on a terminal engine event, never on a client cancel
request; (3) each posting is idempotent by `(engine_id, log_index, ordinal)`; (4) each cell books its
side against a per-cell clearing account and the projector checks `Σ user balances + clearing = 0`
per asset; (5) a cell that is down catches up from the engine log, and its users cannot spend the
held funds in the meantime. Internal transfers between users are the only true cross-cell transfer;
use a pending/confirm workflow or a treasury account, off the fill path.

**Operational prerequisites.** Each cell's ingestor consumes every engine target and filters by a
local `sequence -> order` index (a fill can name the local order in either `order_sequence` or
`counterparty_sequence`). At a few cells, direct gRPC `StreamEvents` is fine; at many cells, put a
durable bus (NATS JetStream/Kafka) in front of the engine, or add an engine event snapshot/replay
path, because the engine's event window is bounded and a cell that lags past it cannot catch up. Use
a stored `user_id -> cell` mapping, not a pure hash, so a hot user can be moved to a dedicated cell
and ranges can be split without rehashing everyone. §6.2 records the rejected per-user variants;
§11.5 gives the deployment sequence and the "what would change the answer" cases.

**Industry pattern.** Public exchange/broker designs consistently shard the matching engine by
symbol and the balance ledger by account or user ID, with every shard consuming the event stream and
filtering. Clearing houses shard by clearing member/account, with the symbol as a position
dimension. Custody/treasury is the layer that shards by asset. The exact internal choices are not
public, but the split — matching by symbol, ledger by account — is the common pattern.

### 5.5 Hold/freeze models (orthogonal to storage)

| ID | Model | Description | Strengths | Weaknesses | Fit |
|---|---|---|---|---|---|
| E1 | Two-bucket available/held | Freeze moves available → held; release moves back; settle consumes held | Simple, familiar (Binance `free`/`locked`, OKX `availBal`/`frozenBal` [15][16]); easy to query | A hold is implicit unless a separate hold record exists; need hold IDs for partial fills | **Recommended** (with explicit hold records) |
| E2 | Pending transfer (TigerBeetle) | A pending transfer reserves; a post/void resolves it [5] | Native ledger primitive; partial post supported | One pending transfer per hold; multi-leg fees need linked transfers; external ledger if used literally | Adopt semantics, not the external dependency |
| E3 | Reservation records | A separate `reservations` table/record reduces available; settlement consumes it [11] | Explicit lifecycle, easy audit; works with an account ledger | Another structure to keep consistent with balances; queries must subtract reservations | Recommended as the hold record alongside E1 |
| E4 | Authorize/capture | Card-style auth hold, capture later, expiry | Familiar payments model | Capture amounts can differ; partial capture/expiry; not a natural fit for order fills | Useful analogy only |
| E5 | UTXO/notes | Each deposit is a note; spends consume notes and create change | No double-spend by construction; good for privacy | Complex change management, fragmentation, poor UX for balances; matching engine uses accounts | Reject |
| E6 | Negative available/credit line | Allow a negative available balance up to a limit | Supports margin/credit | Risk/liquidation; not spot; easy to overspend by mistake | Only for explicit margin products |
| E7 | Net position/margin | Track positions and margin, not individual assets | Efficient for derivatives | Spot delivery and fees need a cash ledger anyway; complex PnL/funding/liquidation | Later for perpetual |

**Recommendation:** E1 + E3. Balances are available/held buckets; each freeze also creates an
explicit hold record keyed by `hold_id`. The hold record is what makes partial fills, cancel and
audit unambiguous. This is a superset of the TigerBeetle pending transfer semantics and is simpler
than a full UTXO model.

### 5.6 Database synchronization models

| ID | Model | How it works | Strengths | Weaknesses | Fit |
|---|---|---|---|---|---|
| F1 | Async WAL projector | A projector tails the ledger journal and writes batches to the DB; checkpoint per batch | No DB on hot path; rebuildable; ordered; simple | DB lag; projector must be idempotent; WAL retention | **Recommended** |
| F2 | Transactional outbox | The DB transaction writes business rows + outbox; a relay publishes | Exactly-once downstream; standard [12][13] | Requires the DB write to be in the same transaction as the state change; if the ledger is in memory, the "transaction" is the journal batch | Complementary to F1 |
| F3 | CDC from DB | DB changes are captured and published | No app relay | Only works if the DB is authoritative; not our model | Reject as primary |
| F4 | Dual write | Write memory and DB separately | Simple to code | One can succeed and the other fail; no atomicity; classic inconsistency | Reject |
| F5 | Periodic snapshot | Dump balances periodically | Simple | Loses changes; no audit trail | Reject |
| F6 | No DB | Only journal/snapshot | Fast | No SQL/reporting/BI; operator tooling poor | Reject for production |

**Recommendation:** F1, with an outbox table written in the same DB batch for downstream consumers.
The ledger journal is the source; the DB batch is a deterministic projection of it.

### 5.7 Deployment shapes

| ID | Shape | Description | Strengths | Weaknesses | Fit |
|---|---|---|---|---|---|
| G1 | In-process in the BFF | Ledger code runs in each order-system pod | No network hop | Each pod has a different balance; impossible with multiple replicas | Reject |
| G2 | Sidecar per BFF pod | A local ledger sidecar | Low latency | Still per-pod state; no single authority | Reject |
| G3 | Separate ledger service with HPA tiers | One stateful core per cell; stateless ledger API/clearing/projector tiers scale with HPA | Single authority; stateless tiers scale horizontally; independent HA; clear API | One more service/network hop; the writer itself does not scale horizontally; deployment work | **Recommended** |
| G4 | Shared library + shared log | Every pod applies the same log locally | No central service | Every pod needs the full log and state; coordination/failover is hard; write authority still needed | Reject for v1 |
| G5 | DB function/serverless | Ledger logic in the DB | No app server | DB transaction on hot path; vendor limits | Reject |

### 5.8 Status quo and other strawmen

| ID | Solution | Verdict |
|---|---|---|
| H1 | Keep estimates only (current) | Reject for production; keep the estimate for UI preview until enforcement ships |
| H2 | Put balances in the matching engine's Raft state machine | Reject: one engine per symbol, balances are cross-symbol; would make the engine a ledger and couple matching to accounts |
| H3 | Manual clearing/settlement after the fact | Reject: overspend and negative balances are possible before clearing |
| H4 | Eventual-consistency/CRDT balances | Reject: money requires a single authoritative order; CRDT merge cannot prevent double spend |
| H5 | Net settlement at end of day | Reject for order admission; may exist as a downstream clearing layer |
| H6 | Clearing-house/omnibus model only | Not sufficient: an omnibus custody account does not tell the order path what a user can spend |

### 5.9 Comparison matrix

Legend: **++** strong, **+** acceptable, **–** weak, **––** unacceptable.

| Solution | Atomic maker/taker | No DB on hot path | Durable before ack | HA | Audit/replay | Complexity | Fit |
|---|---:|---:|---:|---:|---:|---:|---:|
| A1 synchronous DB | ++ | –– | ++ | + | ++ | + | –– |
| A2 DB group commit | ++ | – | ++ | + | ++ | + | – |
| A6 2PC ledger + engine | ++ | – | ++ | + | ++ | –– | –– |
| B1 local WAL + snapshot | ++ | ++ | ++ | – | ++ | + | ++ |
| B2 WAL + standby | ++ | ++ | ++ | + | ++ | + | + |
| B3 Raft ledger | ++ | + | ++ | ++ | ++ | – | ++ |
| B4 Kafka/NATS log | ++ | + | ++ | ++ | ++ | – | + |
| B7 Redis/Valkey authority | ++ | ++ | – | + | – | + | – |
| C1 TigerBeetle | ++ | – | ++ | ++ | ++ | + | + |
| C2 Formance | ++ | – | ++ | ++ | ++ | + | – |
| D1 per-user + 2PC | – | + | ++ | + | + | –– | –– |
| D2 per-user + saga | – | + | + | + | + | – | –– |
| D6 single ledger core | ++ | ++ | ++ | + (B2/B3) | ++ | + | ++ |
| H1 estimates only | –– | ++ | –– | ++ | –– | ++ | –– |

The matrix makes the central trade-off clear: only a single-authority in-memory ledger gives
atomic maker/taker settlement, no DB on the hot path, durability and auditability at the same time.
The remaining choice is how to make that authority highly available (B2, B3 or B4).

### 5.10 Shortlist and recommendation

| Candidate | Why it is on the shortlist | Decision |
|---|---|---|
| B3 + D6 + E1/E3 + F1 + G3 | Raft from day one; no split brain; same command log and state machine; reuses MatchEngine | **Primary** |
| B1 + D6 + E1/E3 + F1 + G3 | Single-node Raft/local WAL for development and fast tests | **Development only** |
| B2 + D6 | Lower-complexity HA if Raft is unavailable | **Not chosen** |
| C1 TigerBeetle | Build-vs-buy benchmark; strong two-phase semantics | Evaluate in parallel; not the default |
| B4 Kafka/NATS | Durable bus already familiar from market data; could carry settlement events | Alternative if a durable event bus is required for other reasons |

**Recommendation:** implement **B3** (Raft) as the ledger's replication layer from the start, deployed
as **G3** (a separate 3/5-voter service). A one-node Raft group is the development mode. Use
**E1 + E3** holds, **F1** projection and **F2** outbox. The next section specifies the design; the
concrete MatchEngine reuse and code plan is in
[`LEDGER_RAFT_IMPLEMENTATION.md`](./LEDGER_RAFT_IMPLEMENTATION.md).

### 5.11 Completeness: the remaining design axes

The catalogue covers the major authority/durability families. The following axes are orthogonal and
are also decided in this document, so no plausible combination is left implicit:

| Axis | Options considered | Decision |
|---|---|---|
| Concurrency control | Pessimistic locks, optimistic CAS/retry, serializable DB, single writer, per-account actors | **Single writer**; per-account actors only as an in-process implementation detail |
| Freeze enforcement point | Engine, gateway/pretrade, order system, wallet/custody | **Order-system ledger**; the engine stays balance-agnostic, the gateway only forwards |
| Durability | None, periodic snapshot, WAL, WAL + standby, Raft, Kafka/NATS, external ledger | **Raft log + snapshot; one-node Raft for dev** |
| Hold model | Two-bucket, pending transfer, reservation record, authorize/capture, UTXO, negative balance, net position | **Two-bucket + explicit hold record** |
| DB synchronization | Async projector, transactional outbox, CDC, dual write, periodic snapshot, no DB | **Async projector + outbox** |
| Partitioning | Global, per-user, per-asset, per-symbol, per-cell, per-region | **Per cell**; v1 is one cell. Scale-out key is the **user range** (D7), not one ledger per user and not per asset/symbol. Asset-domain cells only for disjoint regulatory/custody boundaries |
| HA | Single node, active/passive standby, Raft, active/active, multi-region | **3/5-voter Raft; one-node Raft for dev; no active/active** |
| Deployment | In-process, sidecar, separate service, shared library, DB function | **Separate service** |
| Read consistency | Read through writer, per-user snapshot, DB read, stale cache | **Per-user snapshot with `seq`; DB for history only** |
| Settlement timing | Real-time per fill, batch/net settlement, end-of-day | **Real-time per fill**; net settlement only as a downstream report |
| Asset model | Account balance, UTXO/note, position | **Account balance** for spot; positions later for margin |
| Tenancy | One ledger per cell, one per tenant, shared ledger with tenant IDs | **Per cell**; a cell owns a user range; tenants are user IDs within it |

If a future requirement changes one of these axes (for example, a second region or a second asset
domain), the catalogue shows which alternatives become relevant instead of starting from a blank page.

### 5.12 Decision at a glance

| Decision | Choice | Why |
|---|---|---|
| Authority | **D6 single ledger core per cell, implemented as a Raft group; v1 is one cell** | Atomic maker/taker within a cell; shared balances; one audit log |
| Scale-out key | **D7 user-range cell** | Spreads the hot quote asset and hot users; matches the BFF user-range shards; holds make cross-cell fills safe |
| Durability | **B3 Raft log + state-machine snapshot** | Quorum durability, no split brain, leader failover |
| Reuse | **MatchEngine OpenRaft patterns** | Type config, log store, gRPC transport, read policy, client, cluster tests |
| Holds | **E1 available/held + E3 hold records** | Partial fills, cancel, audit; familiar exchange semantics |
| DB sync | **F1 async WAL projector + F2 outbox** | DB is rebuildable; no DB transaction on the order path |
| Deployment | **G3 separate ledger service** | Single authority; independent HA/scaling |
| Clearing | **Ledger client with a settlement/read API** | Clearing owns policy; the ledger owns balances/postings |
| Place transaction | **`PlaceIntent`: reserve + intent + outbox in one ledger command; engine submit is an idempotent saga step** | No distributed ACID; no lost hold, no duplicate order |
| K8s scaling | **HPA stateless tiers; fixed 3/5-voter core per cell; add cells by user range; partitioned projector** | Raft membership is not an HPA target; see §11.5 |
| Not now | C1 TigerBeetle, C2 Formance, B4 Kafka/NATS | Revisit if build-vs-buy or a durable bus becomes a requirement |
| Rejected | A1–A6, B5–B7, C3/C4, D1/D2 per-user shards with 2PC/saga, D3–D5, F3–F6, G1/G2/G4/G5, H1–H6 | DB on hot path, data loss, split brain, or per-fill cross-shard money |

The next section explains why the most tempting rejected alternatives are rejected.

---

## 6. Why not the tempting alternatives?

### 6.1 Why not "just use PostgreSQL with a transaction"?

Because the requirement is explicitly to keep the order path in memory. A DB transaction per order:

- adds a network round trip and a commit wait (typically 0.5–5 ms, more under contention);
- creates row-level contention on popular accounts (market makers, treasury);
- makes the database a hard dependency: DB down means no orders;
- duplicates the state machine logic in SQL and Rust;
- makes burst handling dependent on connection pools and vacuum/lock behavior.

A DB is an excellent **projection and reporting** store. It is a poor **matching-adjacent** store for
this workload.

### 6.2 Why not one ledger per user (and what is different about user-range cells)?

A fill is one event with a maker and a taker:

```text
MatchEvent {
    order_sequence: taker,
    counterparty_sequence: maker,
    taker_fee, maker_fee, taker_fee_asset, maker_fee_asset,
    price, volume, quote_volume
}
```

If **every user** (or a very small user group) had its own ledger, the two balance updates would
need 2PC or a compensating saga on every fill. That is D1/D2, and it is rejected: 2PC adds a
coordinator, locks and failure windows; a saga without pre-trade holds can leave a spendable
imbalance or let a user withdraw before the counterparty debit lands.

The **user-range cell** (D7) is a narrower design that avoids both problems:

- A cell owns a large contiguous user range, not one user. Fills between users in the same cell are
  still one atomic entry.
- Each side's obligation is held in its own cell before the order is submitted (`PlaceIntent` +
  outbox). At fill time the taker's cell consumes the taker's hold and the maker's cell consumes the
  maker's hold. Each posting is self-funding; there is no cross-cell debit/credit pair to commit
  atomically.
- Each cell books its side against a per-cell, per-asset **clearing account**. The clearing account
  is the counterparty; it can be negative temporarily, but it is collateralized by the other side's
  hold. The projector sums the per-cell clearing sub-accounts and reconciles `Σ user balances +
  clearing = 0` per asset. It is not a spendable user balance.
- The only true cross-cell transfer is an internal transfer between two users (or a treasury move).
  That needs a pending/confirm workflow or a treasury account; it is rare and off the fill path.

The remaining conditions are operational, not a reason to reject the model: a cell needs a local
`sequence -> order` index to filter the engine event stream, a durable event bus or sufficient
retention so a lagging cell can catch up, and a stored user→cell mapping so a hot user can be moved
without rehashing everyone. §5.4.1 and §11.5 give the full contract.

### 6.3 Why not per-asset or per-symbol ledgers?

A user's quote balance is shared across symbols, and a trade touches both the base and the quote
asset. A per-symbol ledger lets a user pass five local balance checks and collectively overspend the
shared quote asset; a per-asset ledger makes every trade a cross-shard base/quote transaction and
puts the hot quote asset (USD/USDT) in one global shard. A global balance service reintroduces the
cross-symbol coordination problem. One ledger cell owns all symbols and assets for its user range,
so the balance check is local and global for those users.

The engine is already per-symbol; that is the matching shard, not the balance shard. Per-symbol
positions/margin for derivatives are a separate layer with a central collateral account; spot
balances stay account-sharded. Per-asset ledgers are appropriate for the custody/treasury ledger
(chain integration, total supply, wallet operations), not for the trading ledger; the two can be
separate services reconciled against each other.

### 6.4 Why not put balances in the engine?

The engine is per-symbol by design (`docs/ORDER_TYPES_V11.md`: one process/cluster trades one
symbol). Balances are cross-symbol and cross-user. Adding balances to the engine would require a
cross-engine ledger anyway, and it would couple matching determinism to account state. Keep the
engine balance-agnostic; the ledger consumes its events.

### 6.5 Why not asynchronous DB writes as the only durability?

Because an acknowledged order could be lost on a crash. The response must wait for a durable journal
record. The journal is small, append-only and fast; it is not a database transaction. This is the
same trade-off LMAX makes: journal and replicate the input event before the business logic processes
it [1].

### 6.6 Why not an external ledger such as TigerBeetle?

It is a legitimate build-vs-buy option, and its two-phase transfer model is the best reference for
hold semantics [5]. But using it literally means an external network call and transaction on the
order path, another HA dependency, and a mapping layer for partial fills, fee legs and exact
rounding. The local design can borrow the semantics without the external hop. Revisit if the team
does not want to own ledger correctness.

---

## 7. Recommended architecture

### 7.1 Topology

```text
                    ┌──────────────────────────────┐
  browser / API ───►│ order-system BFF (Deployment)│──┐
                    │ stateless · HPA              │  │
                    └──────────────────────────────┘  │
                    ┌──────────────────────────────┐  │  internal mTLS
  engine events ───►│ clearing service (Deployment)│──┤
  /events/Stream    │ stateless · HPA · per-target │  │
                    │ lease                        │  │
                    └──────────────────────────────┘  │
                    ┌──────────────────────────────┐  │
  admin/custody ───►│ admin/withdrawal (Deployment)│──┤
                    └──────────────────────────────┘  │
                                                      ▼
                    ┌──────────────────────────────────────────────┐
                    │ ledger API (Deployment, stateless, HPA)      │
                    │ authn/z · idempotency · query · route         │
                    └───────────────────┬──────────────────────────┘
                                        │  single writer / Raft leader
                                        ▼
                    ┌──────────────────────────────────────────────┐
                    │ ledger core (StatefulSet, fixed 3/5 voters)  │
                    │ command queue ──► writer ──► WAL             │
                    │                    │       └──► snapshot     │
                    │                    └──► read views           │
                    │                    └──► projector ───────────┼──► PostgreSQL
                    │ outbox ──► dispatcher ──► engine /write      │      └──► outbox
                    │ settlement ingestor ◄── engine events         │
                    └───────────────────┬──────────────────────────┘
                                        │
                    ┌───────────────────┴───────────────────┐
                    ▼                                       ▼
        engine target A (symbol 1)              engine target B (symbol 2)
        /write, /events, StreamEvents            /write, /events, StreamEvents
```

The **HPA** labels are deliberate: the BFF, clearing, admin and ledger API are stateless and can
scale horizontally. The **ledger core is not HPA-scaled**; it is a single writer (or a fixed Raft
quorum) by design. §11.5 defines the HPA contract and the scale-out options.

### 7.2 Components

| Component | Responsibility |
|---|---|
| **Order-system BFF** | Authn/authz, request validation, symbol/target selection, UI/API. Never owns balances. Calls the ledger for `PlaceIntent`/`CancelIntent`/`AmendIntent` and reads; the dispatcher (inline or worker) calls the engine with the same client key. Stateless and HPA-scalable. |
| **Clearing service** | Optional settlement-policy tier. Consumes engine fills, computes settlement instructions, fees, netting, corrections and future margin/perp settlement; submits idempotent commands to the ledger and reads its accounts/holds. Never writes balances directly. Stateless and HPA-scalable with per-target leases. |
| **Ledger API** | Internal command/query API. Validates command shape, idempotency key, actor and target; forwards to the single writer; serves reads from a consistent snapshot. Caches each target's `SymbolConfig`/fee policy; no per-order database or control-plane read. Stateless and HPA-scalable. |
| **Ledger core** | The Raft state machine. The leader is the single writer; followers apply the same log. Updates accounts/holds/orders, produces journal records and read views. No I/O in the apply function. Fixed 3/5 voters; **not HPA-scaled**. |
| **WAL** | Append-only journal of every command and its postings. Fsync/group commit before acknowledgement. Segmented, CRC-protected, truncated torn tail on recovery. |
| **Snapshot** | Periodic full state checkpoint (accounts, holds, orders, engine cursors, seq, epoch, state hash). Temp file → fsync → rename → dir fsync. |
| **Projector** | Tails the WAL after `applied_seq`; batches entries; writes PostgreSQL in one transaction per batch with a checkpoint. Idempotent on replay. Runs in-process in the ledger pod initially; if extracted, it consumes a ledger stream and uses partitioned seq ranges. One active projector per stream/partition. |
| **Settlement ingestor** | Consumes engine events from a durable cursor; orders by `(log_index, ordinal)`; applies fills/lifecycle events to the ledger; dedupes by `event_id`. Runs on the ledger leader, or is provided by the clearing service; both submit the same idempotent commands. |
| **Order dispatcher** | Claims durable outbox records, calls the engine `/write` with the original idempotency key, appends `BindOrder`/`RejectOrder`, and retries unknown outcomes. Stateless; may run inline in the BFF plus a recovery worker; per-intent lease, HPA-safe. |
| **Reconciler** | Periodic and startup checks: internal invariants, engine open orders, engine cursor, DB projection, custody. Emits breaks; can halt trading. Singleton per cell. |
| **Admin/withdrawal service** | Deposits, withdrawals, adjustments, freezes, dual control and approval. Appends ledger commands; never updates balances directly. Stateless API tier, HPA-scalable; custody signing remains separate. |

### 7.3 One ledger per cell

A control-plane **cell** is the deployment unit that already groups symbols, engines and market data
(`k8s_control_plane` `Cell`). Put one ledger authority in each such cell by default. That ledger
authority is itself one **ledger cell** (one Raft group); in v1 it owns the whole user base. When one
writer saturates, split the user base into several **user-range ledger cells** (D7) rather than
creating a ledger per user, asset or symbol.

Why one writer per cell:

- fills between users in the same cell are atomic by construction;
- the shared quote balance across symbols is checked in one place;
- one place for fees/treasury/reconciliation;
- one journal to back up;
- one leader election/failover domain.

A cross-cell fill is not one atomic entry. It is two idempotent postings, each consuming a
pre-trade hold, with a per-cell clearing account absorbing the counterparty; §5.4.1 defines the
safety contract. A cell's ledger **is** a Raft group (3 or 5 voters) and is scaled for reads with
stateless BFF replicas and ledger API replicas; followers apply the log, and leader-consistent
reads use the read policy described in §13.3.

### 7.4 Why a separate service, not a library in the BFF

The order-system BFF is already stateless and horizontally scaled (`docs/GATEWAY_ROUTING.md` option
G/F). A ledger in each BFF pod would give each pod a different balance. A sidecar has the same
problem. The ledger must be a single authority with a stable identity, its own storage and its own
failover. The BFF becomes a client.

This also preserves the current deployment model: the BFF can be rolled/scaled freely; the ledger
is a small stateful service with a PVC and a leader.

### 7.5 Non-bypass invariant

A ledger only protects the users whose orders go through it. The design must make the ledger the
**only** order-entry path:

- The BFF submits `PlaceIntent` (reserve + intent + outbox) before any engine submission; it must not
  call the engine's `/write` directly after the ledger is enabled. The dispatcher uses the outbox and
  the same `client_order_id`.
- The engine's write API must be network-restricted to the BFF/ledger service identities. The
  engine is still reachable for reads, metrics and operational actions, but a direct order write
  bypasses the freeze and is unsupported.
- The settlement ingestor must treat a fill for an unknown engine sequence as a critical
  reconciliation break, not as a reason to guess an owner or create a negative balance.
- A target/cell is not "ledger-enforced" until every order path for it is cut over; use a per-target
  feature flag and report it in `/ready`.

This is an operational/security invariant as much as a code one. A single bypassing client can
recreate the overspend the ledger is meant to prevent.

Today the engine's HTTP API is plaintext and unauthenticated; a NetworkPolicy can restrict which
pods reach it, but it cannot distinguish `/write` from `/read` or `/console`. Path-level
non-bypass therefore depends on the P1 gateway/auth work (or an engine-side auth layer). Until that
exists, a target should be marked "ledger-enforced" only when the network policy admits the
order-system/ledger identities and no other order-entry client, and this limitation must be stated
in the runbook.

### 7.6 Where the code would live

The design is intentionally implementable in this repository without changing the engine:

| Piece | Proposed location | Notes |
|---|---|---|
| Ledger state machine, postings, holds | New crate `ledger/` (or `order_system/src/ledger/` first) | Pure library, no I/O; property tests and replay tests |
| WAL/snapshot | `ledger/src/journal.rs` / `snapshot.rs` | Same durability discipline as `match_engine/src/store/log_store.rs`; do not reuse the Raft-specific types |
| Ledger binary/API | `ledger/src/bin/match-ledger.rs` | `POST /v1/commands`, `GET /v1/accounts/{user}`, `GET /v1/holds`, health/metrics |
| BFF integration | `order_system/src/state.rs` | Implemented for spot with `ledgerAddr`: `PlaceIntent`/bind and cancel/amend intents plus an inline dispatcher over gRPC `MatchEngineApi`; the ledger ingestor applies ordered events, and a `dispatcher` worker recovers committed intents. The `202` unknown-outcome response and `GET /demo/api/orders/{intent_id}` status polling are implemented; a durable dispatcher claim/lease remains |
| Hold policy | Extract from `order_system/src/freeze.rs` into a pure `HoldPolicy` | Preview and enforcement must share one function |
| Event ingestor | `ledger/src/ingest.rs` | `StreamEvents`/bridge cursor, ordered apply, dedupe |
| Order intent/outbox | `ledger/src/intent.rs` | Atomic reserve + intent + outbox; state machine |
| Order dispatcher | `ledger/src/dispatch.rs` (or `order_system/src/dispatch.rs`) | Claims outbox, calls engine with client key, binds result, retries |
| Clearing service | New crate `clearing/` (or `order_system/src/clearing/` first) | Stateless workers, per-target lease, settlement API client, own reporting read model |
| Projector | `ledger/src/project.rs` | WAL tail → PostgreSQL batches + outbox |
| Control plane | Render a `Ledger` Deployment/Service/PVC (new CRD or config) | One per cell; PDB, NetworkPolicy, metrics |
| Admin/withdrawals | Separate service or `ledger` admin routes | Stronger auth/approval; not in the BFF |

A new crate keeps the ledger usable from tests and from a future separate binary without coupling
it to Actix or the demo UI. If a full crate is too much for the first slice, put the same modules
under `order_system/src/ledger/` and extract later; the state machine must not depend on Actix or
the engine client.

### 7.7 Clearing service as a ledger client

**Yes. The clearing service should be a first-class internal client of the ledger, not a second
ledger.** The ledger owns balances, holds and postings; clearing owns settlement policy, fee
adjustments, netting, corrections and product-specific rules. The boundary is:

| Clearing does | Ledger does |
|---|---|
| Consume fills/lifecycle events; decide settlement instructions | Validate and apply instructions atomically |
| Compute fees, rebates, netting, corrections, corporate actions | Enforce double-entry, hold limits and idempotency |
| Decide when a fill is quarantined/manual-review | Hold the asset, post the entries, expose the journal |
| Read balances/holds/journal for its own reports | Serve authoritative balances and hold state |
| Emit its own reports/outbox | Project entries/balances to PostgreSQL |
| Never writes ledger tables directly | Never computes product-specific fees on its own |

There are two supported integration modes:

| Mode | Flow | Use when | Cost |
|---|---|---|---|
| **CL1 — ledger fast path** | Ledger's ingestor applies standard spot fills directly; clearing submits only exceptions, corrections, fee adjustments and future products | Default spot v1; simplest and lowest latency | Clearing is not on every fill |
| **CL2 — clearing settlement** | Clearing consumes every fill and submits a `SettleFill` command; ledger validates and applies | Clearing is the regulatory/business owner of settlement; fees/netting are complex; a separate audit of instructions is required | One extra hop per fill; clearing must be HA/HPA |

Both modes use the same command API and idempotency keys, so the choice can change per target or
product without changing the ledger. When a target uses CL2, disable the ledger-side ingestor for
that target (the ledger would dedupe anyway, but duplicate work and two competing cursors are
undesirable). The recommended starting point is **CL1**: the ledger's
ingestor applies the engine's already-computed fees; clearing handles exceptions and future
products. If the clearing team must own every settlement decision, switch that target to CL2; the
ledger remains the authority either way.

#### API surface for clearing

| Endpoint | Scope | Purpose |
|---|---|---|
| `POST /v1/settlements/fill` | `ledger:settle` | Apply one engine fill (`event_id` idempotency) |
| `POST /v1/settlements/batch` | `ledger:settle` | Apply several fills atomically under one `settlement_id` |
| `POST /v1/settlements/adjust` | `ledger:settle` | Fee/rebate/correction postings with a reason and approval |
| `POST /v1/holds/{id}/release` | `ledger:clearing` | Release a terminal remainder with an engine terminal-event reference; the ledger validates the event and is idempotent. No arbitrary release. |
| `GET /v1/accounts/{user}` | `ledger:read` | Available/held/total and `seq` |
| `GET /v1/holds/{id}` | `ledger:read` | Hold state, remaining, order/engine refs |
| `GET /v1/journal/{seq}` | `ledger:audit` | Immutable postings for reconciliation |
| `GET /v1/settlements/{id}` | `ledger:read` | Whether a fill/batch was applied (retry-safe; id is event_id or settlement_id) |

Clearing does **not** get a "set balance" endpoint. It can only append instructions; the ledger
recomputes the postings and validates them against the fill, symbol config and hold. Clearing also
does not get a withdrawal scope; deposits/withdrawals belong to the admin/custody service, which has
its own approval and signing controls.

#### Ordering, idempotency and HPA

- A clearing worker claims an **engine target** (not a user) with a Kubernetes Lease or a work
  queue partition. Fills for one target are ordered by `(log_index, ordinal)`; one active worker
  per target preserves that order.
- Every fill command's idempotency key is `(engine_id, log_index, ordinal)`. If a worker crashes,
  a replacement retries; the ledger returns the original result instead of settling twice.
- Clearing workers are stateless and **HPA-scalable**: scale on CPU or on per-target event lag.
  New replicas claim unassigned targets; scale-down releases the lease after the in-flight command
  completes. Duplicate delivery is safe because the ledger dedupes, but the lease avoids wasted work
  and out-of-order attempts.
- A clearing command may contain multiple postings (e.g. fee + rebate + user credit) and is applied
  atomically. It must not split one fill across multiple non-atomic commands. If a netting cycle
  spans fills, submit one `SettleBatch` with a `settlement_id`; the ledger applies every fill in the
  batch or none of them.
- Clearing reads its own reporting store from the ledger `outbox`/journal, never by writing the
  ledger's PostgreSQL tables. Its DB is a read model; it can be rebuilt.

This keeps the ledger's single-writer invariant intact while letting clearing scale horizontally
for event processing, fee logic and reporting.

---

## 8. Ledger state and data model

### 8.1 In-memory state

```rust
struct LedgerState {
    epoch: u64,
    seq: u64,
    accounts: HashMap<AccountKey, Amount>,       // signed deltas, sum per asset = 0
    holds: HashMap<HoldId, Hold>,
    orders: HashMap<OrderRef, LedgerOrder>,
    engine_cursors: HashMap<EngineId, EventCursor>,
    seen_events: LruSet<EventId>,                 // bounded dedupe window
    intents: HashMap<IntentId, OrderIntent>,      // durable place/cancel/amend intent
    outbox: BTreeMap<OutboxSeq, OutboxRecord>,     // pending external dispatches
    applied_seq: u64,
    state_hash: [u8; 32],
}

struct OrderIntent {
    id: IntentId,                  // generated ULID; returned to the client
    client_key: String,            // client_order_id/client_request_id
    user: UserId,
    target: TargetId,
    kind: IntentKind,              // Place, Cancel, Amend, Withdraw
    state: IntentState,            // PendingSubmit, PendingCancel, PendingAmend,
                                   // Bound, Rejected, Unknown, Released
    hold_id: Option<HoldId>,
    engine_sequence: Option<u64>,
    attempts: u32,
    last_error: Option<String>,
    created_seq: u64,
    updated_seq: u64,
}

struct OutboxRecord {
    seq: OutboxSeq,
    intent_id: IntentId,
    kind: OutboxKind,              // SubmitOrder, CancelOrder, AmendOrder, Withdraw
    payload: Vec<u8>,
    state: OutboxState,            // Pending, Claimed, Done, Dead
    attempts: u32,
}

struct Hold {
    id: HoldId,
    user: UserId,
    asset: AssetId,
    principal: Amount,
    fee_reserve: Amount,
    buffer: Amount,
    remaining: Amount,
    order_ref: OrderRef,
    engine_id: EngineId,
    engine_sequence: Option<u64>,
    state: HoldState,          // Reserved, Bound, PartiallyFilled, Released, Settled, Quarantined
    policy: FeePolicy,
    created_seq: u64,
    updated_seq: u64,
}

struct LedgerOrder {
    order_ref: OrderRef,       // client_order_id scoped by (user, target)
    user: UserId,
    target: TargetId,
    side: Side,
    order_type: OrderType,
    price: Fixed,
    volume: Fixed,
    hold_id: HoldId,
    engine_sequence: Option<u64>,
    state: OrderState,         // PendingSubmit, Open, PartiallyFilled, Filled, Cancelled, Rejected, Expired, Unknown
    last_event: Option<EventId>,
}
```

Use a single-writer `HashMap` with a fast hasher (`FxHashMap`/`hashbrown`) for apply. For reads,
publish an immutable per-user view:

```text
index: DashMap<UserId, ArcSwap<UserView>>     // or RwLock<HashMap<..., ArcSwap<...>>>
UserView { seq, assets: SmallMap<AssetId, AssetBalance> }
```

After each committed batch the writer clones the affected user's small asset map, stores the new
`Arc<UserView>` with `ArcSwap`, and updates the index. A reader loads the `Arc` without a global lock
and gets a consistent per-user balance. A multi-user read can include the `ledger_seq` and retry if a
newer seq is required. Do not swap the entire user index on every command; that would turn a cheap
write into an O(users) copy.

### 8.2 Command envelope

```rust
struct LedgerCommand {
    idempotency_key: String,     // client_order_id / client_request_id / event id / admin id
    actor: Actor,                // user, service, admin, reconciler
    source: Source,              // api, engine, projector, admin
    epoch: u64,                  // fencing epoch of the writer
    seq: u64,                    // assigned by the sequencer
    timestamp_ms: u64,           // event/request time, not apply time
    payload: CommandPayload,
}

enum CommandPayload {
    OpenAccount { user, asset },
    /// Atomic reserve + order intent + submit-outbox record. This is the
    /// transactional entry point for a new order.
    PlaceIntent { intent_id, user, target, order, hold: HoldSpec },
    /// Atomic delta reserve + amend intent. The delta is released if the
    /// engine rejects or the amend is abandoned.
    AmendIntent { intent_id, order_ref, new_price, new_volume, delta_hold: HoldSpec },
    /// Record a cancel request and its outbox record; the hold is released
    /// only when the engine publishes a terminal event.
    CancelIntent { intent_id, order_ref, client_request_id },
    /// Internal/low-level reservation, used by withdrawals and by tests.
    Reserve { hold: HoldSpec },
    Release { hold_id, amount, reason },
    AdjustHold { hold_id, new_principal, new_fee_reserve, new_buffer },
    BindOrder { hold_id, engine_id, engine_sequence },
    SettleFill { event: MatchEvent, target: TargetId, symbol: SymbolConfig },
    /// Apply several fill instructions atomically under one settlement id.
    SettleBatch { settlement_id, fills: Vec<FillInstruction> },
    Deposit { user, asset, amount, external_ref },
    WithdrawIntent { intent_id, user, asset, amount, external_ref, hold: HoldSpec },
    Withdraw { user, asset, amount, external_ref },   // settle a confirmed withdrawal
    AdminAdjust { user, asset, amount, reason, approval },
    FreezeAccount { user, reason },
    CloseAccount { user },
}
```

Every command is validated **before** it enters the journal. The apply function is pure with respect
to the command and the current state: no clocks, no random, no network, no DB. Time comes from the
command/event; order matters.

The apply function also emits zero or more **outbox records** (`SubmitOrder`, `CancelOrder`,
`AmendOrder`, `SettleInstruction`) in the same journal record as the state/postings. A separate
dispatcher reads them and performs the external engine call; the ledger never calls the engine from
inside `apply`.

### 8.3 Journal record

```text
magic "MRLG" | version u32 | length u32 | crc32 u32 | postcard(LedgerCommand + postings)
```

Each record contains the command and the exact postings it produced, so recovery and the projector
never have to re-run policy logic. The postings are the authoritative accounting result. The record
also carries `seq`, `epoch`, `idempotency_key` and `state_hash_after` (optional, for verification).

### 8.4 PostgreSQL projection schema

```sql
-- One schema per ledger/cell. A shared database can instead add a `ledger_id`
-- column to every table and every primary key.
CREATE TABLE ledger_journal (
    seq              BIGINT PRIMARY KEY,
    epoch            BIGINT NOT NULL,
    kind             TEXT NOT NULL,
    actor            TEXT NOT NULL,
    idempotency_key  TEXT NOT NULL,
    payload          JSONB NOT NULL,
    created_at       TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE ledger_entries (
    seq        BIGINT NOT NULL,
    entry_no   INT NOT NULL,
    account    TEXT NOT NULL,
    asset      TEXT NOT NULL,
    delta      NUMERIC(39,18) NOT NULL,
    PRIMARY KEY (seq, entry_no)
);

CREATE TABLE account_balances (
    user_id    BIGINT NOT NULL,
    asset      TEXT NOT NULL,
    available  NUMERIC(39,18) NOT NULL,
    held       NUMERIC(39,18) NOT NULL,
    last_seq   BIGINT NOT NULL,
    PRIMARY KEY (user_id, asset)
);

CREATE TABLE holds (
    hold_id        TEXT PRIMARY KEY,
    user_id        BIGINT NOT NULL,
    asset          TEXT NOT NULL,
    principal      NUMERIC(39,18) NOT NULL,
    fee_reserve    NUMERIC(39,18) NOT NULL,
    buffer         NUMERIC(39,18) NOT NULL,
    remaining      NUMERIC(39,18) NOT NULL,
    state          TEXT NOT NULL,
    order_ref      TEXT NOT NULL,
    engine_id      TEXT,
    engine_sequence BIGINT,
    last_seq       BIGINT NOT NULL
);

CREATE TABLE ledger_orders (
    order_ref      TEXT PRIMARY KEY,
    user_id        BIGINT NOT NULL,
    target         TEXT NOT NULL,
    state          TEXT NOT NULL,
    engine_sequence BIGINT,
    hold_id        TEXT NOT NULL,
    last_seq       BIGINT NOT NULL
);

CREATE TABLE order_intents (
    intent_id      TEXT PRIMARY KEY,
    client_key     TEXT NOT NULL,
    user_id        BIGINT NOT NULL,
    target         TEXT NOT NULL,
    kind           TEXT NOT NULL,
    state          TEXT NOT NULL,
    hold_id        TEXT,
    engine_sequence BIGINT,
    attempts       INT NOT NULL DEFAULT 0,
    last_error     TEXT,
    last_seq       BIGINT NOT NULL,
    UNIQUE (user_id, target, client_key)
);

CREATE TABLE dispatch_outbox (
    seq            BIGINT PRIMARY KEY,
    intent_id      TEXT NOT NULL,
    kind           TEXT NOT NULL,
    state          TEXT NOT NULL,   -- Pending, Claimed, Done, Dead
    attempts       INT NOT NULL DEFAULT 0,
    last_seq       BIGINT NOT NULL
);

CREATE TABLE projector_checkpoint (
    shard_id    TEXT PRIMARY KEY,
    applied_seq BIGINT NOT NULL
);

CREATE TABLE outbox (
    id          BIGSERIAL PRIMARY KEY,
    aggregate   TEXT NOT NULL,
    aggregate_id TEXT NOT NULL,
    kind        TEXT NOT NULL,
    payload     JSONB NOT NULL,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now(),
    published_at TIMESTAMPTZ
);

CREATE TABLE reconciliation_breaks (
    id          BIGSERIAL PRIMARY KEY,
    detected_at TIMESTAMPTZ NOT NULL,
    kind        TEXT NOT NULL,
    severity    TEXT NOT NULL,
    detail      JSONB NOT NULL,
    resolved_at TIMESTAMPTZ
);
```

Notes:

- `ledger_journal` and `ledger_entries` are append-only. No `UPDATE`/`DELETE` in application code;
  corrections are new commands with compensating postings.
- `account_balances` is a materialized cache with `last_seq`; it can be rebuilt by folding
  `ledger_entries`.
- `holds` is a materialized view of the in-memory holds, also rebuildable.
- Partition `ledger_entries`/`ledger_journal` by seq range or by month for retention; do not delete
  the current year's audit data.
- Use `NUMERIC(39,18)` and write decimal strings. Do not use `DOUBLE PRECISION`.

### 8.5 Idempotency keys

| Operation | Key | Owner of dedupe |
|---|---|---|
| Place/Reserve | `(user, target, client_order_id)` in the ledger; `client_order_id` in the engine | Engine and ledger both dedupe; the ledger returns the existing `intent_id` |
| Cancel/Release | `(user, target, client_request_id)` or the engine terminal event id | Ledger dedupes by request/event |
| Fill/Settle | `(engine_id, log_index, ordinal)` | Ledger dedupes by event id |
| Deposit | external txid | Ledger and custody |
| Withdrawal | `(user, target, withdrawal_request_id)` + txid | Ledger and custody |
| Admin adjustment | approval id | Ledger |

The ledger's `intent_id` is generated (for example a ULID) and returned to the client; the client
polls by `intent_id`. The client's own `client_order_id` is the idempotency key and is scoped by
`(user, target)` so the same key can be reused on another symbol without colliding. The engine sees
the raw `client_order_id` and dedupes within its own process/keyspace.

A duplicate key with the same payload returns the original result. A duplicate key with a different
payload is a `409`/rejection; never silently apply the new payload. This mirrors Stripe's
idempotency-key behavior [14] and TigerBeetle's `id` uniqueness [7].

### 8.6 Order intent and the in-ledger outbox

The ledger and the engine are two independent state machines. There is no distributed ACID
transaction between them. The bridge is an **order intent** plus an **outbox record** written in the
same ledger command as the reserve:

```text
PlaceIntent {
    intent_id = generate_ulid(),          // returned to the client
    client_key = client_order_id,         // idempotency, scoped by (user, target)
    user, target, order,
    hold = HoldPolicy(order, symbol_config)
}

apply(PlaceIntent):
    1. validate order/user/symbol and recompute the hold       (no I/O)
    2. reserve: user available -> user held                     (postings)
    3. create OrderIntent { state: PendingSubmit, hold_id, ... } (state)
    4. append outbox { kind: SubmitOrder, intent_id, ... }       (outbox)
    5. append all of the above as ONE journal record             (atomic)
```

The reserve, the intent and the outbox are one local transaction. If the command is committed, the
funds are held **and** the submission intent is durable; a crash cannot leave only one of them. If
the command fails validation or the Raft log append fails, neither the hold nor the intent exists.

In the Raft design, `PlaceIntent` is one Raft log entry: the transaction boundary is the quorum
commit, not a local fsync. A leader failure after commit preserves the hold, intent and outbox on
the new leader; a leader failure before commit leaves no intent. The dispatcher reads committed
state only, so it can never dispatch an uncommitted intent.

The dispatcher is a separate worker (it may run inline in the BFF for latency and as a background
worker for recovery). It:

1. claims a pending outbox record (lease/partition; duplicates are safe);
2. calls the engine `/write` with the **same `client_order_id`**;
3. appends `BindOrder` on success, or `RejectOrder`/`Release` on a definite rejection;
4. on an unknown result, retries the same intent with backoff; it never releases on an unknown
   outcome.

Because the intent and outbox are durable before the engine call, the client-visible operation can
be completed after a BFF/dispatcher crash. Because the engine dedupes `client_order_id`, a retry
cannot create a second order. Because the hold is only released by a terminal engine event (or a
reconciler decision), a retry cannot create a second spend.

```text
OrderIntent states:

  PendingSubmit ──engine accepted──► Bound ──fill──► PartiallyFilled/Filled
       │                              │
       │ engine rejected              └──cancel/expiry──► Cancelled/Expired/Released
       └──release──► Rejected/Released

  Unknown ──reconcile──► Bound | Rejected | Released
```

The same pattern covers the other mutating APIs:

| API | Ledger transaction | External step | Terminal handling |
|---|---|---|---|
| Place | `PlaceIntent` (reserve + intent + outbox) | Engine `Place` | Bind, fill, reject, release |
| Amend | `AmendIntent` (delta reserve + intent + outbox) | Engine `Amend` | Adjust hold, release delta on failure |
| Cancel | `CancelIntent` (intent + outbox; no new reserve) | Engine `Cancel` | Release only on terminal `cancelled`/`expired` event |
| Withdraw | `WithdrawIntent` (hold + intent + outbox) | Custody/bank transfer | Settle or release; txid idempotency |
| Deposit | `Deposit` (external ref + credit) | Custody confirmation | Idempotent external ref |
| Clearing fill | `SettleFill`/`SettleBatch` (postings) | None; clearing calls ledger | Event-id idempotency; batch all-or-none |

The outbox is **in the ledger**, not only in the PostgreSQL projection. The projector may also
project intents/outbox rows for operators, but the dispatcher reads the ledger's authoritative state
(or a ledger stream), never the lagging database.

---

## 9. Order lifecycle

### 9.1 Place

```text
Client               BFF/API                 Ledger                     Engine
  │ POST /orders        │                       │                          │
  │ client_order_id     │                       │                          │
  │────────────────────►│ PlaceIntent           │                          │
  │                     │──────────────────────►│ reserve + intent + outbox│
  │                     │                       │ WAL fsync                │
  │                     │◄──────────────────────│ intent_id, PendingSubmit │
  │◄────────────────────│ 202 {intent_id}       │                          │
  │                     │   dispatcher (inline or worker)                 │
  │                     │                       │─────────────────────────►│ /write same key
  │                     │                       │                          │ Raft commit
  │                     │                       │◄─────────────────────────│ response
  │                     │                       │ BindOrder/RejectOrder    │
  │                     │                       │ apply response events    │
  │ GET /orders/{id}    │                       │                          │
  │────────────────────►│──────────────────────►│ Bound/Rejected           │
  │◄────────────────────│ 200 state             │                          │
```

**Precondition: the ledger recomputes the hold.** The `PlaceIntent` command carries the order terms
and symbol/target reference; the ledger recomputes the worst-case hold from its own cached
`SymbolConfig` and `HoldPolicy`. It does not trust a caller-supplied amount. A mismatch between the
BFF preview and the ledger calculation is a bug/attack and is rejected.

Rules:

1. **`PlaceIntent` is atomic.** Reserve, order intent and submit-outbox record are one journal
   record. `422 InsufficientFunds` means no hold and no engine call. A committed intent is durable
   even if the BFF or dispatcher dies immediately.
2. **Reserve amount is worst-case** per §3.4. A buy at a limit price holds the limit notional plus the
   maximum fee; a market buy uses a budget/protection limit; a sell holds the base quantity.
3. **Dispatch with the same `client_order_id`.** The engine dedupes; the dispatcher binds the
   engine sequence and applies any fill events from the write response before marking the order
   `Bound`.
4. **Rejected order:** apply the `rejected` event and release the full hold. The client gets the
   rejection; the balance is unchanged except for the temporary hold.
5. **Rested order:** keep the hold; the order is open.
6. **Partially filled:** consume the filled part; keep the rest of the hold.
7. **Unknown submission outcome:** keep the hold, leave the intent `PendingSubmit`, retry with the
   same `client_order_id`, and return `202 Pending` rather than a hard failure. Never release on an
   unknown outcome; that is how a double-spend starts.
8. **Response contract:** `201/200` only after `Bound`; `202` for a durable but unconfirmed intent;
   `422` for insufficient funds; `409` for a key/payload mismatch; `503` only when no durable
   intent was written.

### 9.2 Cancel

```text
Client            BFF/API                 Ledger                     Engine
  │ DELETE /orders   │                       │                          │
  │ client_request_id│ CancelIntent          │                          │
  │─────────────────►│──────────────────────►│ intent + outbox (no new  │
  │                  │                       │ reserve)                 │
  │                  │◄──────────────────────│ PendingCancel            │
  │◄─────────────────│ 202                   │                          │
  │                  │  dispatcher           │─────────────────────────►│ Cancel same key
  │                  │                       │◄─────────────────────────│ response/events
  │                  │                       │ on terminal cancelled:   │
  │                  │                       │ release remaining        │
```

**Do not release on the client request.** The `CancelIntent` is durable, but the hold is released
only when the engine confirms a terminal `cancelled`/`expired` event. If the cancel response is
lost, the intent remains and the dispatcher retries the same `client_request_id`; the engine
dedupes. A cancel that races a fill is ordered by the engine's log: the fill event precedes the
cancel event, so the fill consumes the hold first and the cancel releases only the actual remainder.

If the cancel is rejected because the order is unknown, the order may have filled or already been
cancelled. Reconcile from the event stream; do not blindly release.

### 9.3 Amend

```text
new_requirement = hold_policy(amended_order)   # remaining open volume, new price
AmendIntent:
    if new_requirement > current: reserve delta (same ledger command)
    create amend intent + outbox
    WAL fsync
dispatcher -> engine.Amend(order, client_request_id)
on success:
    ledger.AdjustHold(new terms)    # release any decrease
    if sequence changed: rebind
on failure/unknown:
    ledger.ReleaseDelta(...) on a definite failure
    keep the delta + retry/reconcile on unknown
```

- A same-price reduction can release the difference after the engine confirms.
- A price/size increase must reserve the difference **before** the amend; otherwise the engine could
  fill the larger order without a hold. `AmendIntent` does the delta reserve atomically with the
  intent/outbox, so a crash cannot reserve without an amend intent or vice versa.
- An amend that changes price/quantity may assign a new sequence; update the `engine_sequence →
  hold` map. Fills before the amend are settled against the old sequence; the `Amended` event's
  `previous_sequence`/`order_sequence` tells the ledger how to move the mapping.
- An unknown amend result returns `202 Pending`; the delta stays reserved until the engine outcome is
  resolved. It is never released on a timeout alone.

### 9.4 Fill settlement

The engine emits one `Fill` event per taker sweep with both sides:

- `order_sequence` = taker
- `counterparty_sequence` = maker
- `taker_fee`/`maker_fee` and their assets
- `quote_volume`, `price`, `volume`
- `error` codes for overflowed fields

Settlement is a single atomic ledger command:

1. Resolve the taker and maker hold/order from the sequences.
2. Validate that both are known and open; if not, park/quarantine.
3. Compute the postings:
   - buyer's held quote → seller's available quote (minus the seller's fee, if quote);
   - seller's held base → buyer's available base (minus the buyer's fee, if base);
   - fees → `fee:<asset>` (or `rebate:<asset>` for negative fees);
   - release any unused hold component attributable to this fill.
4. Check `error`:
   - `notional_overflow` means `quote_volume` is unavailable; do not treat it as zero.
     Recompute `price * volume` with 256-bit arithmetic or quarantine the fill.
   - `taker_fee_overflow`/`maker_fee_overflow` means that fee is unavailable; quarantine or use the
     documented fallback, never silently zero. The engine's `exact_quote_volume`/`exact_taker_fee`/
     `exact_maker_fee` accessors return `None` for an unavailable field; use them instead of
     inspecting the raw zero.
5. Append the postings and the `SettleFill` record; advance the hold.
6. If the order is terminal (fully filled), release the remainder.

One event settles both users. This is the strongest argument for the single ledger core.

### 9.5 Rejections, expiry, stop children

- `Rejected`: release the full hold; no asset moved.
- `Expired`: release the remaining hold.
- `Cancelled`: release the remaining hold; may be a partial fill's remainder.
- `Triggered`: no balance change; the stop child's fills follow as `Fill` events.
- A stop child never rests; its unfilled remainder is `Cancelled`; release the hold then.
- If a stop is parked and later cancelled before triggering, release on the `cancelled` event.

### 9.6 Deposits, withdrawals and adjustments

- **Deposit:** record `external_ref` (txid/statement id), credit `external:<asset>` and the user's
  available after the required confirmations. Idempotent on `external_ref`.
- **Withdrawal:** reserve a hold, run approval/limits, send the external transaction, then settle
  (debit held, credit `external`) or release on failure. The hold prevents a double withdrawal while
  the external outcome is unknown; the withdrawal intent/outbox is the durable bridge.
- **Admin adjustment:** dual control, reason code, external reference, append-only; it posts a
  compensating entry between `treasury` and the user. No direct balance update.

### 9.7 Transactional guarantees and lost-scenario matrix

#### What is atomic, and what is not

| Boundary | Atomic? | Mechanism |
|---|---|---|
| One ledger command (reserve + intent + outbox + postings) | **Yes** | One Raft log entry; quorum commit before response |
| One engine write (place/cancel/amend) | **Yes** | One Raft log entry in the engine |
| Ledger + engine as one distributed transaction | **No** | Durable intent/outbox + idempotent retries; no 2PC |
| Clearing fill settlement | **Yes** per `SettleFill`/`SettleBatch` | One ledger command; event-id idempotency |
| Clearing decision + ledger settlement | **No** | Clearing retries; ledger dedupes; `GET /settlements/{event_id}` |
| Database projection | **No** (eventual) | WAL projector; DB is rebuildable |

**"Place order and reserve funds in the same transaction?"** They are in the same **ledger**
transaction: `PlaceIntent` atomically reserves the funds, creates the order intent and appends the
submit-outbox record in one Raft log entry. They are **not** in one ACID transaction with the
engine's Raft commit; no such cross-service transaction exists. The bridge is the durable intent +
idempotent dispatch:

```text
client             BFF                  ledger                    engine
  │ POST /orders     │                     │                         │
  │ client_order_id  │                     │                         │
  │─────────────────►│ PlaceIntent         │                         │
  │                  │────────────────────►│ reserve + intent + outbox
  │                  │                     │ WAL fsync               │
  │                  │◄────────────────────│ intent_id, PendingSubmit│
  │◄─────────────────│ 202 {intent_id}     │                         │
  │                  │                     │   dispatcher            │
  │                  │                     │────────────────────────►│ /write same client_id
  │                  │                     │                         │ Raft commit
  │                  │                     │◄────────────────────────│ response
  │                  │                     │ BindOrder/RejectOrder   │
  │ GET /orders/{id} │                     │                         │
  │─────────────────►│────────────────────►│ Bound/Rejected          │
  │◄─────────────────│ 200 state           │                         │
```

The API is therefore **transactionally consistent from the client's perspective**: one logical
operation has one durable outcome, retries are safe, and a crash cannot leave a hold without an
intent or an intent without a hold. It is not a distributed ACID transaction and does not claim to
be.

#### API response contract

| Result | HTTP | Meaning | Client action |
|---|---|---|---|
| `Accepted` | `201`/`200` | Engine bound the order | None |
| `Pending` | `202` | Reserve + intent committed; engine not yet confirmed | Poll `GET /orders/{intent_id}`; retry with same key |
| `InsufficientFunds` | `422` | Ledger rejected before any intent | Fix balance/quantity; new key only if the request changed |
| `IdempotencyConflict` | `409` | Same key, different payload | Use a new key for a different request |
| `LedgerUnavailable` | `503` | No durable reserve was written | Retry with the same key |
| `Unknown` | `202`/`409` | Durable intent exists; outcome not known | Poll/retry with same key; never create a new key |

The critical rule: **after a durable reserve, the API must not return a plain failure that invites
the client to retry with a new key.** It returns `Pending`/`Unknown` with the intent id. A new key
is a new order and a second hold.

#### Lost-scenario matrix

| # | Crash/partition window | Durable state | Recovery | Client result |
|---|---|---|---|---|
| 1 | Before ledger WAL fsync | Nothing | No hold, no intent | Retry same key; may succeed |
| 2 | After ledger commit, before HTTP response | Hold + intent + outbox | Retry same key returns the intent; dispatcher proceeds | `Pending`/`Accepted` |
| 3 | After `PlaceIntent`, before dispatcher calls engine | Hold + intent + outbox | Dispatcher claims the outbox and submits | `Pending` then `Accepted`/`Rejected` |
| 4 | Engine commits, response lost to dispatcher | Hold + intent; engine order exists | Retry same `client_order_id`; engine returns original; bind | `Accepted` |
| 5 | Engine commits, dispatcher crashes before `BindOrder` | Hold + intent; engine order exists | Recovery re-submits with same key; engine dedupes; bind | `Accepted` |
| 6 | Engine rejects, dispatcher crashes before release | Hold + intent | Outbox/reject recovery releases; reconciliation confirms | `Rejected`, funds released |
| 7 | Maker fill arrives before `BindOrder` | Hold + intent; fill parked by sequence | Bind arrives; parked fill settles | Fill applied once |
| 8 | Cancel accepted, response lost | Hold + open order | Event stream delivers `cancelled`; release; retry same `client_request_id` dedupes | `Cancelled`, funds released |
| 9 | Amend delta reserved, engine rejects/unknown | Hold + delta + intent | Release delta on reject; reconcile unknown; never release the base hold | `Rejected`/`Pending` |
| 10 | Clearing submits `SettleFill`, response lost | Ledger may have settled | Retry same event id; ledger returns original; or `GET /settlements/{event_id}` | One settlement |
| 11 | Clearing worker HPA/lease handoff, duplicate submit | Ledger settlement exists | Ledger dedupes by event id; late duplicate is a no-op | One settlement |
| 12 | Ledger settles, clearing crashes before recording | Ledger settlement exists | Clearing queries `GET /settlements/{event_id}` and repairs its read model | One settlement |
| 13 | Ledger leader fails after WAL/Raft commit | Committed journal/intent | New leader has the committed log; dispatcher resumes; engine dedupes | Same intent outcome |
| 14 | DB projector down/lagging | Journal is complete | Projector catches up; no trading impact | Balances correct; DB lag |
| 15 | Client retries with a new key after `Pending` | Original hold + intent | New key is a new order and a second hold; the client may over-reserve | Documented API misuse |
| 16 | Intent remains unresolved beyond the engine's `client_order_id` dedupe window | Hold + intent; engine may or may not have the order | Increase/durable engine dedupe, look up by a ledger order id/open orders, or quarantine; do not blindly retry after eviction | Manual/reconciled |

The last row is why the API contract is explicit: the server cannot distinguish "retry with a new
key" from "place another order". Clients must persist and reuse the key.

**Engine dedupe window caveat.** The engine keeps a bounded `client_order_id` dedupe map
(`MAX_SUBMISSIONS`, 262,144 records) independent of `/events` retention. At high throughput that
window can be short. A dispatcher that retries an intent after the key has been evicted could place a
second order. The order-system design must therefore:

- resolve/bind/reject an intent promptly (normally milliseconds);
- alert on intents pending longer than a safe fraction of the dedupe window;
- prefer a durable/time-based engine dedupe or an engine lookup by a stable ledger order id before
  retrying an old intent;
- quarantine rather than blindly retry when the outcome cannot be proven.

This is an engine-side follow-up in §19, not something the ledger can solve alone.

#### Why not 2PC?

A two-phase commit between the ledger and the engine would require a coordinator, prepared locks in
both systems, a durable coordinator log, and a recovery protocol for every partition. The engine is
deliberately balance-agnostic and per-symbol; the ledger is cross-symbol. Coupling their commit
protocols would also make matching latency depend on ledger availability. The outbox/intent saga is
the standard reliable-messaging pattern [12][13][24] and gives the same client-visible guarantee:
durable intent, at-least-once delivery, exactly-once effect via idempotency.

#### Clearing settlement transaction

`SettleFill` (or `SettleBatch`) is one ledger command: all postings, hold consumption and idempotency
record commit together. Clearing can safely retry the entire instruction; the ledger returns the
original result. If clearing needs several fills to settle as one unit, it sends one `SettleBatch`
with a `settlement_id`; partial batches are not applied. Clearing's own database is a read model and
can be repaired from the ledger, so a clearing crash after a successful settlement does not lose
money.

---

## 10. Event ingestion and ordering

### 10.1 Cursor

Each engine target has a durable cursor `(engine_id, log_index, ordinal)`. The ledger stores it in
the snapshot and the WAL. The ingestor reads from this cursor and never skips.

Only the current writer (phase 1/2) or Raft leader (phase 3) ingests engine events and proposes the
resulting `SettleFill` commands. Followers apply those commands through the journal; they do not
independently ingest and propose, or a fill would be applied twice. The cursor advances in the same
applied command as the settlement, so a crash resumes exactly after the last settled event; any
re-delivered event is rejected by the event-id dedupe.

### 10.2 Transport

Options:

1. **Direct gRPC `StreamEvents`** from each engine. Lowest latency; bounded by the engine's retention
   window and connection lifetime.
2. **`events_bridge` → durable bus (NATS JetStream/Kafka)**. The bridge already checkpoints and
   fsyncs a JSONL cursor; a bus makes the event history independent of engine retention and allows
   replay. This is the safer production option.
3. **Direct `/events` long-poll**. Simple; used by the current demo; higher latency and page handling.

Recommendation: start with direct `StreamEvents` for the lab; use the bridge/bus for production if
the ledger can be down longer than the engine's event retention. Record the chosen transport in the
deployment contract.

### 10.3 Gap handling

If the cursor is older than `oldest_event_id`:

- stop accepting new orders for the affected target (fail closed);
- page from the oldest retained event and apply what is available;
- if the gap cannot be closed, enter `reconciling`; compare open orders, holds and the engine book;
- do **not** silently skip the gap. A missed fill is a missing balance change.

A durable bus or a longer retention window is the real fix. The ledger's own WAL does not contain
engine events it never received.

### 10.4 Duplicates and write-response events

The engine may deliver the same event through the write response and the stream. Dedupe by
`(engine_id, log_index, ordinal)`. Keep a bounded dedupe set plus the last applied event per engine;
older duplicates are rejected by the monotonic cursor.

A settlement whose `(log_index, ordinal)` is ahead of the cursor is **parked** in a bounded
per-target buffer (or rejected with a retryable `409 expected_event`). The ledger never applies a
later fill before an earlier one for the same target. This matters when clearing workers are
HPA-scaled or a lease handoff leaves an old worker in flight: the ledger's monotonic cursor is the
final arbiter, not the worker's local order. A gap that cannot be filled remains a reconciliation
break.

### 10.5 Unknown sequences

A fill may arrive before `BindOrder` (a maker fill racing the response). Park the event in
`pending_settlements` keyed by `(engine_id, sequence)`; apply it when the bind arrives. If it is
still unknown after a timeout, quarantine and alert; do not guess a user or asset.

This race is small but real; the alternative is to add the client order id/hold id to the engine's
event payload, which would be an engine change. The ledger should be designed to tolerate it either
way.

---

## 11. Concurrency, throughput and reads

### 11.1 Single writer

- One writer thread applies commands in `seq` order, following the single-writer discipline behind
  the Disruptor/LMAX design [2].
- No locks in the apply path; no I/O; no database; no external calls.
- Commands are validated at the edge and again cheaply in the writer.
- A validation failure never consumes a `seq` or writes a journal record.

### 11.2 Group commit

```text
collect validated commands
  -> append batch to WAL
  -> fsync (or group fsync)
  -> apply batch to memory
  -> publish read views
  -> respond to waiters
```

The response is sent after the fsync and apply. If the process crashes before fsync, the command is
lost and the client gets a timeout; retrying with the same idempotency key is safe. If it crashes
after fsync but before the response, the retry returns the committed result. If apply panics after
fsync, fail-stop and recover from the journal; never continue with partial memory state.

Suggested knobs:

| Knob | Default | Meaning |
|---|---|---|
| `--ledger-group-commit-ms` | 1–2 ms | Maximum delay to batch commands before fsync |
| `--ledger-fsync` | `always` | `always` (per batch), `interval` (N ms), `none` (lab only) |
| `--ledger-snapshot-every` | 100k commands or 5 min | Snapshot cadence |
| `--ledger-wal-segment-bytes` | 64–256 MiB | Segment size |
| `--ledger-max-pending` | 10k commands | Backpressure before rejecting |

For money, `always` should be the production default; the lab may use a relaxed mode with a loud
warning. The engine uses a similar fsync policy knob (`RAFT_WAL_FSYNC_MS`), but the ledger's default
should be stricter.

### 11.3 Reads

- **Per-user read:** load the `Arc<UserView>`; return `seq`, available, held, total.
- **Read-your-writes:** the BFF passes the `min_seq` returned by the command; the ledger waits until
  its applied seq reaches it (or returns `409 retry`).
- **History:** query the DB projection (`ledger_entries`/`holds`) by time/seq; the DB may lag, so it
  is not used for admission.
- **Strict multi-account read:** route through the writer or use a snapshot at a specific seq. Do not
  read multiple per-user views without a seq if the caller needs a consistent cross-user view.
- **BFF cache:** a short TTL cache is fine for the demo UI (show `seq`), but it must never be used to
  admit an order. Admission always calls the ledger's `Reserve`, which checks the authoritative
  sequence. A cached "available" that is 200 ms stale can otherwise approve an overspend.

### 11.4 Capacity estimate

These are design targets, not measured numbers:

| Metric | Target |
|---|---|
| In-memory apply per simple command | 100–500 ns |
| Apply per fill (4–8 postings) | 0.5–2 µs |
| Group commit batch | 50–500 commands |
| Fsync latency (NVMe) | 0.1–1 ms |
| Commands/s with 1 ms group commit | 50k–500k depending on batch |
| Accounts in memory | 10M (≈ hundreds of MB with compact maps) |
| Open holds | 1M |
| DB projection lag | < 1 s at 10k commands/s; alert above 5 s |

The exact numbers must be measured. The engine's existing WAL/e2e benchmarks provide a starting
methodology (`docs/PERFORMANCE.md`).

### 11.5 Kubernetes HPA and the scale-out contract

**HPA applies to the stateless tiers, not to the single writer.** This is a deliberate property, not
a gap: horizontally replicating the writer would create two balance authorities. The deployment is
therefore tiered, and each tier has an explicit scaling mechanism.

| Tier | Workload | HPA | Primary signal | Notes |
|---|---|---|---|---|
| Order-system BFF | Deployment | **Yes** (min 2, max 20–50) | CPU / RPS / p99 | Stateless; no balance state |
| Clearing service | Deployment | **Yes** (min 2, max = active targets + spare) | CPU / per-target event lag | Per-target lease; duplicates safe via ledger idempotency |
| Order dispatcher | Inline + Deployment | **Yes** | Pending-outbox lag | Per-intent lease; duplicates safe via client id |
| Ledger API / query | Deployment | **Yes** (min 2, max 10–20) | CPU / RPS / p99 | Stateless; forwards commands/reads to the core |
| Ledger core | StatefulSet | **No** | CPU, fsync latency, queue depth (alert only) | Single writer or fixed Raft 3/5; vertical scale; add a user-range cell (D7) when saturated |
| Projector | In-process task (phase 1) or Deployment | **No in-process; limited when extracted** | Projection lag | One active consumer per stream/partition; HPA only across disjoint seq partitions |
| Reconciler | CronJob / singleton | **No** | schedule | One per cell; idempotent |
| PostgreSQL | Operator / StatefulSet | **No** | storage/CPU | Vertical scale, read replicas, managed service |
| Admin/withdrawal API | Deployment | **Yes** (min 2) | CPU / RPS | Stateless; custody signing is separate |

#### Rules

1. **Never HPA the ledger core's replica count as a throughput lever.** A Deployment with
   `replicas: 1` and HPA max 1 is not autoscaling; a Raft group's membership is a consensus
   configuration change, not a CPU response. Use a bigger node, faster NVMe, group-commit tuning, or
   a separate user-range cell (D7) when one writer saturates.
2. **HPA the API tier, not the state tier.** The ledger API replicas are stateless; adding one adds
   read/command-ingress capacity but not write serialization capacity.
3. **Projector HPA is partition-scoped.** Multiple projector replicas must consume **disjoint**
   seq ranges/shards. Two replicas tailing the same stream duplicate work and fight the checkpoint.
   In phase 1 the projector is an in-process task in the ledger pod, so HPA does not apply. If it is
   extracted, run one active replica per partition; for a single stream, run one active + standby
   and scale the DB/partition instead.
4. **Clearing HPA is target-scoped.** A worker claims an engine target; HPA adds workers for
   unclaimed targets. If there are fewer targets than replicas, extra pods idle. Duplicate delivery
   is safe because the ledger dedupes by event id, but the lease keeps order and avoids waste.
5. **Dispatcher HPA is intent-scoped.** Workers claim pending outbox records with a short lease and
   call the engine with the original client key. Duplicate dispatch is safe (engine dedupe), but the
   lease avoids two workers dispatching the same intent concurrently.
6. **Scale-down must drain.** Use `preStop` (stop accepting new commands, finish in-flight, release
   the target lease), `terminationGracePeriodSeconds`, and a `PodDisruptionBudget`. The ledger must
   never acknowledge a command whose connection is torn mid-commit; the client retries with the same
   idempotency key.
7. **Use custom metrics where CPU is a poor proxy.** For clearing/projector/dispatcher, expose event
   lag, queue depth and projection lag through the Prometheus adapter/KEDA. CPU HPA on a lagging
   consumer scales the wrong thing.
8. **Do not scale to zero for a live trading cell.** BFF/clearing/API may have a min of 2 for HA;
   clearing can scale to 1 if target count is one, but not to 0 while orders are accepted.
9. **The ledger core gets a PDB, not an HPA.** For Raft, `minAvailable: 2` of 3 (or 3 of 5); use
   anti-affinity/topology spread so a node loss cannot take the quorum.

#### Manifest sketch

```yaml
# Production Raft shape. Dev mode uses one voter; production uses 3 or 5.
apiVersion: apps/v1
kind: StatefulSet
metadata: { name: match-ledger-core }
spec:
  serviceName: match-ledger-core-headless
  replicas: 3
  template:
    spec:
      affinity:
        podAntiAffinity:
          requiredDuringSchedulingIgnoredDuringExecution:
            - topologyKey: kubernetes.io/hostname
              labelSelector: { matchLabels: { app: match-ledger-core } }
      containers:
        - name: ledger
          image: matchengine-ledger:...
          args: ["--raft", "--data-dir=/var/lib/ledger"]
          volumeMounts: [{ name: data, mountPath: /var/lib/ledger }]
  volumeClaimTemplates:
    - metadata: { name: data }
      spec: { accessModes: [ReadWriteOnce], resources: { requests: { storage: 50Gi } } }
---
apiVersion: apps/v1
kind: Deployment
metadata: { name: match-ledger-api }
spec:
  replicas: 2
  template:
    spec:
      containers:
        - name: api
          image: matchengine-ledger:...
          args: ["--api", "--core=match-ledger-core:7000"]
---
apiVersion: autoscaling/v2
kind: HorizontalPodAutoscaler
metadata: { name: match-ledger-api }
spec:
  scaleTargetRef: { apiVersion: apps/v1, kind: Deployment, name: match-ledger-api }
  minReplicas: 2
  maxReplicas: 12
  metrics:
    - type: Resource
      resource: { name: cpu, target: { type: Utilization, averageUtilization: 70 } }
---
apiVersion: policy/v1
kind: PodDisruptionBudget
metadata: { name: match-ledger-core }
spec:
  minAvailable: 2
  selector: { matchLabels: { app: match-ledger-core } }
```

The same pattern applies to clearing (`Deployment` + HPA + per-target lease) and to the BFF
(`Deployment` + HPA). The control-plane renderer can emit these objects per cell; a `Ledger` CRD (or
config) should carry the image, replicas/HA mode, storage class/size and HPA bounds.

#### If one writer is not enough

HPA will not fix a saturated writer. The supported scale-out order is:

1. **Batch more:** increase group-commit batch size/window; the apply is cheap, the fsync dominates.
2. **Vertical:** more CPU per writer, faster NVMe, isolate the writer core.
3. **Read scale:** add ledger API replicas; follower/lease reads if the Raft mode supports them.
4. **Split by user range (D7):** create a new cell for a contiguous user range. Each cell is a
   normal 3/5-voter Raft group with its own writer, journal and projector. A fill between two cells
   is two idempotent postings, each consuming a pre-trade hold, with a per-cell clearing account;
   the projector reconciles the clearing sub-accounts to zero per asset. This spreads the hot quote
   asset because each user's quote balance is independent.
5. **Do not** split by asset or symbol for throughput. A per-asset ledger makes every trade a
   base/quote cross-shard transaction and puts the hot quote asset in one shard; a per-symbol ledger
   fragments the shared quote balance and needs funding transfers or a global balance service.
   Asset-domain cells are reserved for genuinely disjoint assets or regulatory boundaries, with
   explicit treasury transfers.

**Cell key and routing.** Use a stored `user_id -> cell` mapping, not a pure hash, so a hot user can
be moved to a dedicated cell and ranges can be split without rehashing everyone. Pair each cell with
the order-system BFF shard that owns the same user range; the control plane already renders one BFF
Deployment per range (`OrderSystem.spec.shards`), and the ledger adds the matching range config and
one Raft group per cell. The BFF is stateless and can serve any user, so the ledger cell (or a thin
router in front of it) is the component that enforces the range. The common path needs no global
router: the BFF knows the user and sends `PlaceIntent` to that user's cell.

**Cross-cell fill contract.** (1) The hold is committed in `PlaceIntent` before the outbox submits
the order to the engine. (2) A hold is released only on a terminal engine event, never on a client
cancel request. (3) Each posting is idempotent by `(engine_id, log_index, ordinal)`. (4) Each cell
books its side against a per-cell clearing account; the projector checks `Σ user balances + clearing
= 0` per asset. (5) A cell that is down catches up from the engine log, and its users cannot spend
the held funds in the meantime. Internal transfers between users are the only true cross-cell
transfer; use a pending/confirm workflow or a treasury account, off the fill path.

**Event routing and retention.** Each cell's ingestor consumes every engine target and filters by a
local `sequence -> order` index (a fill can name the local order in either `order_sequence` or
`counterparty_sequence`). At a few cells, direct gRPC `StreamEvents` is fine. At many cells, put a
durable bus (NATS JetStream/Kafka) in front of the engine, or add an engine event snapshot/replay
path: the engine's event window is bounded, and a cell that lags past it cannot catch up. This is
the main operational prerequisite for running many cells.

**What would change the answer.** A single-asset custody/stablecoin ledger is naturally per asset.
A derivatives venue may shard positions/margin per symbol with a central collateral account, while
keeping spot balances account-sharded. A regulatory requirement for separate books per asset domain
is a legal boundary, not a throughput shard. A requirement that maker and taker see a fill
atomically in the same instant favors a single writer per cell and vertical scaling.

### 11.6 High-performance internal RPC and serialization

The ledger is an internal service, so the hot path is binary end to end:

- gRPC/HTTP2 with `bytes` payloads (no JSON at the internal edge);
- one versioned `postcard` payload for commands/responses, shared with the Raft log/snapshot;
- fixed-width `AssetId`/`HoldId`/`ExternalRef` and compact error codes, so the success path has no
  `String` allocation;
- `FxHashMap` for apply, canonical sorted vectors only for snapshots/state hash;
- buffer reuse (`postcard::to_extend` into a caller-owned `Vec`) and batched commands per Raft entry.

`ledger/src/wire.rs`, the gRPC `Submit`/`GetAccount` handlers and the Raft payloads use this path. On an optimized local run,
postcard encoded the `Reserve` command in 33 bytes / 17.2 ns and decoded it in 16.5 ns, versus JSON
at 98 bytes / 110.6 ns encode and 243.2 ns decode (2.97× smaller, ~6×/~15× faster). The response
was 27 bytes / ~15 ns versus JSON 72 bytes / ~124–146 ns. This is serialization only, not end-to-end
gRPC/Raft latency. The full table and hot-path rules are in
[`LEDGER_RAFT_IMPLEMENTATION.md`](./LEDGER_RAFT_IMPLEMENTATION.md) §8.4.

---

## 12. Durability and recovery

### 12.1 Raft log and snapshot contract

The ledger does not have a separate local WAL. Its durable log is the OpenRaft log, stored by the
reusable `LogStore<LedgerTypeConfig>` (segmented WAL, length+CRC+postcard records, torn-tail
truncation) from the MatchEngine crate:

- `ledger/log/NNNNNNNNNN.wal` with the same `MRFT`-style header/record discipline.
- OpenRaft owns vote, committed, membership and purge metadata; the ledger must not write its own
  log.
- `fsync` policy: default `always` (`0` ms) for money; a periodic mode is a lab-only trade-off.
  A command is acknowledged after the Raft quorum commit, which includes the leader's durable log
  append (subject to the configured fsync policy on each voter).
- Snapshot: the state machine writes `ledger/snapshot/current.snap` (magic + version + postcard
  state + CRC) via temp → fsync → rename → directory fsync, and implements OpenRaft's
  `RaftStateMachine` snapshot builder/install. The snapshot includes accounts, holds, orders,
  intents, dispatch outbox, engine cursors, last applied log id, membership and a state hash.
- Keep log segments until they are covered by a snapshot **and** the DB projector/backup has
  consumed them. Do not purge ahead of the projector's checkpoint.
- The state hash is computed over **sorted** accounts/holds/orders/intents, not `HashMap` iteration
  order. Use BLAKE3/SHA-256 so replicas can compare state without transferring it. Full replay and
  snapshot + tail replay must produce the same hash.

### 12.2 Recovery sequence

1. Open `LogStore<LedgerTypeConfig>` and `LedgerStateMachine` from the node's data directory;
   `Raft::new`/`Raft::build` recovers the log, vote, committed index and latest snapshot.
2. OpenRaft replays committed entries after the snapshot into the state machine.
3. Wait for recovery/commit to cover the durable log tail; verify the state hash and internal
   invariants (sum zero, no negative, holds match).
4. Catch up engine events from the replicated cursor; if a gap, enter `reconciling`.
5. Compare the DB projection checkpoint; if behind, let the projector catch up; if ahead/mismatched,
   rebuild the projection from the log.
6. Reconcile open orders and holds with the engine; only then become `/ready` and accept orders.

### 12.3 Failure matrix

| Failure | Behaviour |
|---|---|
| Crash before Raft commit | Command not committed; client retries with the same key |
| Crash after commit, before response | Retry returns the committed result; no duplicate |
| Leader crashes after commit | New leader has the log/intent; dispatcher resumes; engine dedupes |
| Quorum loss | No new commits; fail writes closed; reads that require a quorum fail; alert |
| Follower lag | Follower catches up from the leader/snapshot; no client impact |
| Log reversion on a peer | Same one-shot reversion recovery as the engine, or snapshot catch-up; never accept a reverted tail as committed |
| Crash after commit, before engine submit | Hold + intent + outbox are replicated; dispatcher retries with `client_order_id`; never release on unknown |
| Engine accepted, response lost | Retry with the same `client_order_id`; engine dedupes; bind the original sequence |
| Fill event lost | Cursor gap/reconciliation; halt new orders for the target; never silently continue |
| Engine unavailable | Stop new orders for that target; holds remain; do not release without an engine-confirmed terminal event; reconcile on recovery |
| DB projector down | Trading continues; log grows; alert; stop accepting at disk watermark |
| DB batch partially applied | One transaction per batch; rollback; idempotent replay |
| Snapshot torn | Ignore, replay from previous snapshot + log |
| Disk full | Reject new commands before the log cannot be appended; do not acknowledge |
| Split brain | Raft prevents two leaders; the old leader cannot commit |
| Fee/notional overflow | Quarantine the fill; hold remains; reconcile; never use zero as a real value |
| Actual fee exceeds the hold | Quarantine; do not overdraft available; reconcile/top-up policy |

---

## 13. High availability: Raft

### 13.1 Topology

- One Raft group per cell, 3 voters in production (5 for a larger failure domain); a one-voter group
  is the development mode. The group owns all users, assets and intents in the cell.
- The leader is the single writer. Every command is a log entry; it commits after a quorum and is
  applied to the in-memory state machine on every replica [17][25].
- Followers apply the same log. Snapshots bound replay and let a late joiner catch up.
- A leader change is transparent to the client API: the new leader has the committed log; the
  dispatcher resumes from the replicated outbox.
- The DB projector runs on the leader initially, or on a dedicated learner; it is fenced by the Raft
  term/leader and resumes from `projected_seq`.
- There is no separate standby/fencing path in production. A Kubernetes Lease is only used for
  auxiliary singleton workers (clearing target claims, dispatcher partitions), not for ledger
  leadership.

### 13.2 Reuse from MatchEngine

The ledger should reuse the proven MatchEngine Raft pieces rather than invent a new consensus stack.
The code-level layout, slices and test matrix are in
[`LEDGER_RAFT_IMPLEMENTATION.md`](./LEDGER_RAFT_IMPLEMENTATION.md).

| MatchEngine component | Reuse | Ledger change |
|---|---|---|
| `openraft` 0.10 type config (`declare_raft_types!`) | Direct pattern | `LedgerTypeConfig` with `D = LedgerCommand`, `R = LedgerResponse`, `Node = BasicNode` |
| `store::LogStore<C>` | **Directly reusable** if `C::Entry` meets its bounds | Open with a ledger data dir, fsync policy and segment size |
| `store::StateMachineStore` | Pattern only; tied to `MatchEngineRequest/Response` | New `LedgerStateMachine` with `RaftStateMachine<LedgerTypeConfig>` |
| `network::grpc::*` transport | Adapt/copy first; extract later | Same `AppendEntries`/`Vote`/`PreVote`/`InstallSnapshot`/`AppendStream`/`TransferLeader`; payload is postcard `LedgerCommand` |
| `network::read_policy.rs` | Pattern only; tied to engine type | `LedgerReadPolicy` with `local_lease`/`lease`/`read_index` |
| `client.rs` leader discovery | Pattern only | `LedgerClient` with typed no-leader/forward/retry errors |
| `/init`, `/add-learner`, `/change-membership` | Pattern | Ledger bootstrap/membership endpoints |
| `/metrics`, `/health`, `/ready` | Pattern | Raft metrics + ledger seq/holds/projector lag |
| `tests/cluster/test_*` | Pattern | Ledger cluster tests: leader kill, late join, snapshot, restart, read policy |

The first implementation should **copy/adapt** the gRPC transport and state-machine snapshot
discipline rather than block on a shared-crate refactor. Once the ledger is stable, extract a
`raft-kit` crate (log store, gRPC transport, read policy, client) and migrate the engine if desired.
This is the practical way to reuse experience without destabilizing the matching engine.

### 13.3 Reads and leader discovery

- **Writes/commands:** always go to the leader. A follower ledger API returns a typed redirect
  (`leader_id`, `leader_addr`); the BFF/clearing client retries the same idempotency key.
- **Financial reads:** use `read_index` or a bounded `local_lease` (the MatchEngine default) for
  read-your-writes; a lease read requires bounded clock drift. `GET /accounts` can accept a
  `min_seq` and wait/redirect if the replica is behind.
- **Non-financial reads:** may be served from a follower with an explicit `seq` and staleness flag;
  never use them for admission.
- **Client:** reuse the MatchEngine `with_members` discovery pattern—on a transport failure, query
  `/metrics` on the known members, find the leader and retry. Writes carry an idempotency key.

### 13.4 Membership, snapshots and late join

- Bootstrap with `Raft::initialize` (`/init`) only on a fresh cluster; `/add-learner` then
  `/change-membership` for expansion, matching the engine workflow.
- A learner installs the ledger snapshot over the gRPC stream, then catches up from the log before
  promotion.
- Snapshot install must be validated (length, CRC, postcard, state hash) before replacing the durable
  copy; the same staged-file discipline as the engine.
- A node with a stale/reverted log is repaired by snapshot or the one-shot reversion recovery;
  never accept it as committed state.

### 13.5 Projector and leader changes

- Initial: the projector is a task in each ledger pod, but only the leader writes to PostgreSQL.
- Later: run it on a learner, or on a dedicated projector Deployment that consumes a committed
  ledger stream. The DB checkpoint (`projected_seq`) is independent of leadership; a new projector
  resumes from it.
- Duplicate projection is idempotent by `(seq, entry_no)`; a leader change cannot double-post.
- The projector must never write ledger state back; it is one-way.

### 13.6 Why not active-active

Two active ledgers for the same asset would both admit spends. Last-writer-wins, CRDT merge or
compensation cannot make money safe. Raft active-passive is the correct model. If a cell must span
regions, use one leader region and async DR; do not accept writes in both.

---

## 14. Database projection details

### 14.1 Projector loop

```text
loop:
  read up to N records / B bytes from the committed ledger log after applied_seq
  begin DB transaction
    insert ledger_journal rows
    insert ledger_entries rows
    upsert account_balances / holds / ledger_orders with last_seq guard
    insert outbox rows
    update projector_checkpoint (only if seq > current)
  commit
  applied_seq = last seq
```

- One transaction per batch; the checkpoint is in the same transaction, so a crash cannot advance the
  checkpoint without the rows.
- `(seq, entry_no)` is unique; replay is `ON CONFLICT DO NOTHING`/idempotent upsert.
- If a batch is too large, split it; keep the checkpoint at the last fully committed seq.
- The projector never writes back to the ledger. It is one-way.

### 14.2 Lag and backpressure

- Expose `ledger_seq`, `projected_seq`, `lag_seconds`, `log_bytes`, `db_errors`.
- Alert when lag > 5 s or the Raft log > 70% of the PVC.
- At 85%, stop accepting new orders (fail closed) so the journal cannot fill the disk.
- The DB being down is not a trading outage until the disk watermark; this is the point of the
  journal.

### 14.3 Rebuild

- Drop/truncate the projection tables (not the journal) and replay from seq 0, or from a snapshot
  checkpoint.
- Compare `Σ ledger_entries` to `account_balances`; compare `holds` to the in-memory snapshot.
- Rebuild is an operational tool, not a hot path.

### 14.4 Outbox

If other services need balance events (notifications, risk, analytics), write an `outbox` row in the
same DB batch and let a relay publish it to NATS/Kafka. Consumers dedupe by ledger seq. The ledger
can also publish a best-effort live event for the UI; a client that misses it reads the current
balance and seq.

---

## 15. Reconciliation and controls

### 15.1 Internal checks (every N seconds)

| Check | Action on failure |
|---|---|
| Σ postings per asset = 0 | Critical; halt trading |
| available/held >= 0 | Critical; halt that user/asset |
| Σ holds.remaining = user held | Critical; rebuild holds from journal |
| Order state vs hold state | Warning/critical; reconcile |
| `account_balances` = fold(entries) | Rebuild projection |
| `projected_seq` <= `ledger_seq` | Lag alert |
| Engine cursor monotonic | Gap alert |

### 15.2 External checks

| Source | Check |
|---|---|
| Engine | Open orders (`/read orderbook_orders`, `/read orderbook_stops`) ↔ active holds; last event id ↔ cursor |
| Engine events | Fill totals per symbol vs ledger settlements; no unknown sequence |
| Custody/wallet/bank | Omnibus balance vs Σ user liabilities + fee/treasury - in-flight withdrawals |
| DB | Projection vs journal; checkpoint vs ledger seq |
| Fee/treasury | Fees collected vs fee account; rebates vs rebate account |

### 15.3 Break policy

| Severity | Example | Action |
|---|---|---|
| Info | DB lag 2 s | Dashboard |
| Warning | Unknown sequence parked > 30 s; projection lag > 5 s | Alert; retry |
| Critical | Asset sum nonzero; negative available; missing fill; custody mismatch | Halt new orders/withdrawals for the affected asset; page; reconcile manually |

Never auto-correct a balance by editing rows. Corrections are new compensating commands with an
approval and a reason.

### 15.4 Admin and withdrawal controls

- RBAC: trader, support, finance, admin; no single role can both initiate and approve a withdrawal.
- Two-person approval for withdrawals/adjustments; hardware key/HSM for custody signing.
- Velocity limits, allowlists, per-asset caps, cool-off after credential changes.
- Every command stores actor, request id, source IP, approval ids and reason.
- Freeze a user/asset immediately on a critical break; only cancels/withdrawals release holds.

---

## 16. Security

- **Identity:** the BFF authenticates the user (OIDC/mTLS) and passes a verified `user_id`; the ledger
  never trusts a `user_id` from a request body alone.
- **Internal trust:** ledger API is mTLS-only, NetworkPolicy-restricted to the BFF and admin/withdrawal
  services; no public ingress.
- **Idempotency:** keys are bounded and charset-checked; a duplicate key with a different payload is
  rejected (Stripe-style [14]).
- **Least privilege:** the projector's DB role can only insert/upsert in the ledger schema; the BFF
  cannot write ledger tables directly.
- **Audit:** append-only journal; optional hash chain (Formance-style [9]) or signed checkpoints;
  export to immutable storage.
- **Withdrawals:** separate service/keys; HSM/multisig; no ledger command can move external funds by
  itself.
- **DoS:** command size/rate limits, bounded queues, backpressure, per-user quotas.
- **Secrets:** DB/custody credentials via Secrets/CSI; no secrets in the journal or logs.

---

## 17. Testing strategy

### 17.1 Correctness

- **Property/model tests:** random deposits, places, cancels, amends and fills against a reference
  double-entry model; assert all invariants after every command.
- **Policy tests:** every fee policy/side/rounding combination; `Received`, `Quote`, `Base`, rebates,
  partial fills, price improvement, market budget.
- **Determinism:** replay the same journal on a fresh state; compare state hash; snapshot + WAL vs
  full replay.
- **Event tests:** duplicate events, out-of-order, unknown sequence, overflow codes, maker/taker,
  stop cascade, expiry.
- **Idempotency:** duplicate place/cancel/deposit/withdraw; same key different payload.

### 17.2 Failure injection

- Crash before/after WAL append and fsync, after apply before response, during snapshot.
- Torn WAL tail, corrupted record, missing segment, disk full.
- Engine submit timeout before/after acceptance; lost response; retry.
- Event stream gap/lag/duplicate; engine failover.
- DB down, slow, transaction failure, checkpoint mismatch.
- Standby failover, stale writer, fencing epoch, Raft partition.

### 17.3 Load and soak

- 1M users / 10M accounts / 1M open holds; place/cancel/fill mixes.
- Measure p50/p99/p99.9 for reserve, release, settle, read; group-commit sizes; fsync modes.
- DB projector throughput and lag; WAL growth; snapshot pause.
- Long soak with continuous orders and periodic failover/reconciliation.

### 17.4 Acceptance scenarios

1. Two concurrent buys with the same balance: one succeeds, one gets insufficient funds.
2. Place, partial fill, cancel: hold is consumed and the remainder released exactly once.
3. Maker/taker fill with fees in base/quote: both users and fee account balance.
4. Engine rejects after reserve: hold released; no balance change.
5. Crash after `PlaceIntent` (reserve + intent + outbox) before dispatch: the outbox recovers and
   submits with the same client id; the hold is never lost or silently released.
6. Lost fill event: cursor gap stops new orders; reconciliation recovers or pages.
7. DB outage: trading continues; projection catches up; no lost journal record.
8. Leader kill: Raft elects a new leader; no double settlement; clients retry with keys.
9. Withdrawal race with an order: the hold prevents double spend.
10. Cross-symbol overspend: one global balance check rejects the second order.
11. Clearing submits the same fill twice (retry/duplicate worker): one settlement, same result.
12. HPA scales clearing from 2 to 6 workers: each target is claimed once; scale-down drains the
    in-flight command and releases the lease; no double settlement.
13. HPA scales the ledger API only: command/read throughput rises, the writer remains the serialization
    point, and no second writer appears.
14. Projector HPA across two disjoint seq shards: both checkpoints advance; no duplicate/lost entries.
15. Crash after the engine accepted but before `BindOrder`: retry with the same `client_order_id`;
    the engine returns the original sequence; exactly one order exists.
16. Same idempotency key with a different payload: `409`; no second hold or order.
17. `SettleBatch` with one invalid fill: the whole batch is rejected; no partial postings.
18. Clearing crashes after a successful ledger settlement: `GET /v1/settlements/{id}` shows applied;
    the clearing read model is repaired without a second settlement.
19. An intent stays unresolved until the engine's `client_order_id` dedupe window could have evicted
    it: the dispatcher quarantines/uses a lookup instead of blindly retrying and creating a second
    order.

---

## 18. Migration and rollout

### Milestone 0 — decisions and single-node Raft prototype

- Agree on the chart of accounts, fee/rebate treatment, cell scope, DB choice and Raft group size.
- Create the `ledger` crate with `LedgerTypeConfig`, reuse `LogStore<LedgerTypeConfig>`, implement a
  minimal `LedgerStateMachine` and a one-voter OpenRaft node; benchmark apply and commit.
- Reuse the MatchEngine log/snapshot discipline; no production behaviour change.

### Milestone 1 — three-voter Raft shadow ledger

- Add the gRPC Raft transport (adapt/copy from MatchEngine) and cluster bootstrap/membership.
- Run 3 voters; consume engine events and build balances in memory for one target.
- No enforcement; show shadow available/held/total next to the current estimate.
- Compare shadow balances with `freeze.rs` estimates and the engine's open orders; log differences.
- Prove leader kill, late join, snapshot install and restart without risking orders.

### Milestone 2 — enforce spot freezes on Raft

- Add `PlaceIntent`/`CancelIntent`/`AmendIntent` + outbox; release on terminal events.
- Response only after a Raft quorum commit; single-node Raft is dev only.
- Feature flag per cell/target; fail closed if the ledger has no quorum (or allow cancels only).
- Add `/ledger/status`, projection lag, read-policy and reconciliation metrics.

### Milestone 3 — DB projection, clearing and operations

- Deploy PostgreSQL; run the projector; add the outbox.
- Deploy the clearing service in CL1 mode with per-target leases; add its reporting read model.
- Add reconciliation jobs, dashboards, backup/restore drills.
- Add deposits/withdrawals/admin controls.
- Add the HPA/PDB manifests for BFF, clearing and ledger API; keep the Raft core fixed.

### Milestone 4 — Raft chaos and HA evidence

- Reuse the MatchEngine cluster-test patterns: leader kill, partition, late join, snapshot install,
  log reversion, read-policy fallback, quorum loss, rolling restart.
- Test clearing HPA scale-up/scale-down and target-lease handoff.
- Test DB failover and projector replay from a checkpoint.
- Only then call the ledger production-ready.

### Milestone 5 — margin/perpetual

- Add positions, mark price, PnL, funding, liquidation and cross/isolated margin.
- The spot ledger remains the cash/settlement layer; margin is a separate product policy.

### Rollback

- Disable the enforcement flag; the ledger can continue in shadow mode.
- The engine remains the order authority; no engine data migration is needed.
- If the ledger is corrupt, stop new orders, restore the journal/snapshot, reconcile, then re-enable.

---

## 19. Open questions and decisions needed

1. **Cell vs global ledger:** one ledger per cell, or one global ledger for all cells? Cross-cell
   assets (USDT) and user movement need an explicit treasury transfer model. Recommendation: per cell
   for v1; a user-range cell (D7) keeps a user's assets in one ledger. A control-plane cell boundary
   is a separate decision; use a global ledger only if a user must trade the same asset in multiple
   cells.
2. **DB choice:** PostgreSQL is the default for the projection. Is there an existing managed
   Postgres, or should the control plane render one? ClickHouse can be added later for analytics;
   TDengine is not suitable for balances.
3. **Raft group size/placement:** 3 voters per cell, or 5 for a larger failure domain? Recommendation:
   3 per cell for the lab/production baseline; 5 only when the availability target justifies the
   extra write latency.
4. **Clearing ownership:** is clearing the fast-path ingestor for every fill (CL2), or does the ledger
   apply standard spot fills and clearing handles exceptions (CL1)? Recommendation: CL1 for spot v1;
   make it a per-target switch.
5. **HPA contract:** which components get HPA, what min/max and metrics? Recommendation: BFF,
   clearing and ledger API only; ledger core fixed; projector one-per-shard. Use custom event-lag
   metrics, not CPU alone, for clearing/projector.
6. **Event transport:** direct `StreamEvents`, `events_bridge` + NATS JetStream, or Kafka. The choice
   determines the gap/retention contract.
7. **Fee/rebate accounting:** is `fee` allowed to go negative, or is there a treasury-funded
   `rebate` account? Recommendation: separate `rebate` expense account funded by treasury; fee
   account never negative.
8. **Withdrawals/custody:** who owns the wallet/bank integration and approvals? The ledger provides
   holds; custody provides the external transfer.
9. **Perpetual scope:** is the demo perpetual overlay in scope for the first ledger release? It needs
   positions/mark/PnL; recommend spot first.
10. **Engine protection limit:** should the engine add `max_quote_spend`/`protection_price` so a true
    market or stop-market order cannot fill beyond its hold? Without it, those order types are
    estimate-and-reconcile, not hard-guaranteed. This is an engine change; decide before enforcing
    them.
11. **Auth:** the current BFF has no production auth. The ledger must not ship before the user identity
    is trustworthy.
12. **Retention:** journal/DB retention, backup RPO/RTO, audit/legal requirements.
13. **Synchronous vs asynchronous API:** should `POST /orders` wait for `Bound`/`Rejected` up to a
    timeout and then return `202`, or always return `202` for the durable intent? Recommendation:
    short wait (e.g. 50–200 ms) then `202`; the client polls.
14. **Dispatcher placement:** inline in the BFF plus a recovery worker, or a standalone HPA
    Deployment? Recommendation: inline for latency plus a standalone recovery worker; both use the
    ledger outbox and a per-intent lease.
15. **Outbox retention/dead-letter:** how long to keep completed intents, how to retry a dead intent,
    and when to page. Recommendation: retain per audit policy, dead-letter after a bounded retry
    budget, keep the hold until manual resolution.
16. **Clearing batch/netting:** does clearing need one atomic `SettleBatch` per netting cycle, or
    per-fill commands? Recommendation: per-fill for real-time spot; `SettleBatch` for netting and
    corrections.
17. **Engine dedupe retention:** the engine's fixed 262,144-record `client_order_id` map can evict a
    stuck intent. Add a durable/time-based dedupe or a lookup by a stable ledger order id before
    retrying an old intent; until then, quarantine rather than blind-retry after the window.
18. **Build vs buy:** should the team evaluate TigerBeetle/Formance with a spike before committing to
    an in-house ledger? Recommendation: a short spike is worthwhile, but the hot-path requirement
    favors the in-house core.
19. **Raft transport reuse:** copy/adapt the MatchEngine gRPC transport first, or extract a shared
    `raft-kit` immediately? Recommendation: adapt first to ship the ledger; extract once stable.
20. **Projector placement:** leader task, dedicated learner, or a separate stream consumer?
    Recommendation: leader task in phase 1, dedicated learner/projector later.
21. **Raft fsync/reversion policy:** production `always` vs a lab no-fsync mode, and whether to port
    the MatchEngine log-reversion watcher. Recommendation: `always` for money; port the watcher only
    if a no-fsync mode is offered.

---

## 20. References

Primary specifications and first-party engineering sources were preferred. References 20–22 are
practitioner write-ups used for comparison, not as proof of a specific company's production design.
All sources were reviewed on 2026-12-01.

1. Martin Fowler, *The LMAX Architecture*, 2011. <https://martinfowler.com/articles/lmax.html>
2. LMAX Exchange, *Disruptor User Guide*. <https://lmax-exchange.github.io/disruptor/user-guide/index.html>
3. exchange-core, *Open source market exchange core* (README: risk/accounting, journaling, snapshots, performance). <https://github.com/exchange-core/exchange-core>
4. exchange-core collections, *Balances* (`BalanceTable`: available/reserved, atomic batches, no negatives). <https://github.com/exchange-core/collections/blob/master/docs/ledger.md>
5. TigerBeetle, *Two-Phase Transfers* (pending/post/void/expire). <https://docs.tigerbeetle.com/coding/two-phase-transfers/>
6. TigerBeetle, *Debit/Credit: The Schema for OLTP*. <https://docs.tigerbeetle.com/concepts/debit-credit/>
7. TigerBeetle, *Transfer reference* (immutability, `id` uniqueness, pending resolves once). <https://docs.tigerbeetle.com/reference/transfer/>
8. Monzo, *How we calculate balances* (double-entry `EntrySet`, balance definitions, committed/reporting time). <https://monzo.com/blog/2022/02/18/how-we-calculate-balances>
9. Formance, *Ledger Design Primitives* (double-entry, atomicity, idempotency, immutability, derived balances). <https://www.formance.com/platform/primitives>
10. Formance, *Core Concepts* (postings, transactions, accounts, assets). <https://docs.formance.com/getting-started/concepts>
11. Minka, *About Balance Reservations* (available = balance - active reservations; 2PC prepare/commit/abort). <https://docs.minka.io/ledger/moving-money/balance-reservations/index.html>
12. Chris Richardson, *Pattern: Transactional outbox*. <https://microservices.io/patterns/data/transactional-outbox.html>
13. Debezium, *Outbox Event Router*. <https://debezium.io/documentation/reference/stable/transformations/outbox-event-router.html>
14. Stripe, *Idempotent requests*. <https://docs.stripe.com/api/idempotent_requests>
15. Binance, *Spot Account* (`free`/`locked` balances). <https://developers.binance.com/en/docs/catalog/core-trading-spot-trading/api/rest-api/account>
16. OKX, *Get balance* (`availBal`/`frozenBal`/`ordFrozen`). <https://www.okx.com/docs-v5/en>
17. Raft consensus / replicated state machines. <https://raft.github.io/>
18. PostgreSQL, *Numeric Types* (`NUMERIC` exact decimal). <https://www.postgresql.org/docs/current/datatype-numeric.html>
19. Kubernetes, *Leases* (leader election/fencing primitive). <https://kubernetes.io/docs/concepts/architecture/leases/>
20. Valensas, *Matching Engine Design for High Throughput, Consistency and Availability* (Kafka-based event processor for balances). <https://blog.valensas.com/matching-engine-design-for-high-throughput-consistency-and-availability-3b1134613d35>
21. Basis Points, *Matching engine architecture* (single-writer symbol actor, WAL, snapshots, state hash). <https://basispoints.net/blog/matching-engine-architecture-explained>
22. TRAGenX, *Designing a Double-Entry Ledger Core for High-Volume Payments* (append-only entries, projection, outbox). <https://tragenx.com/engineering/designing-a-double-entry-ledger-core-for-high-volume-payments>
23. This repository: [`FEE_DEDUCTION.md`](./FEE_DEDUCTION.md) §6.6 (freeze policy), [`MATCH_RESULTS.md`](../MATCH_RESULTS.md) (event cursor/retention), [`STORAGE.md`](../STORAGE.md) (WAL/snapshot contract), [`GATEWAY_ROUTING.md`](../GATEWAY_ROUTING.md) (stateless order tier, sharded state).
24. Chris Richardson, *Pattern: Saga*. <https://microservices.io/patterns/data/saga.html>
25. OpenRaft, *Rust Raft implementation* (the engine uses 0.10). <https://openraft.io/>

> The external sources are used for architectural patterns and public API shapes. They are not a
> claim that the referenced companies run this exact design. The repository documents
> (`FEE_DEDUCTION`, `MATCH_RESULTS`, `STORAGE`, `GATEWAY_ROUTING`) remain authoritative for this
> codebase.

---

## Appendix A — Freeze examples

| Scenario | Policy | Hold | Fill postings (excluding fees not shown) |
|---|---|---|---|
| Buy 1 BTC @ 50,000 | `Received` | 50,000 USD available → held | Buyer held USD −50,000; seller available USD +50,000; seller held BTC −1; buyer available BTC +1 |
| Sell 1 BTC @ 50,000 | `Received` | 1 BTC available → held | Seller held BTC −1; buyer available BTC +1; buyer held USD −50,000; seller available USD +50,000 |
| Buy 1 BTC @ 50,000, 0.1% quote fee | `Quote` | 50,050 USD → held | Buyer held USD −50,050; seller +50,000; fee USD +50; seller held BTC −1; buyer +1 |
| Buy 10 QQQ @ 400, 0.1% base fee | `Base` | 4,000 USD + 4 USD reserve → held | Buyer held USD −4,000 (reserve released); seller +4,000; seller held QQQ −10; buyer QQQ +9.99; fee QQQ +0.01 |
| Cancel a 50% filled buy | `Received` | Remaining 25,000 USD held | Release 25,000 USD held → available |

The exact fee legs depend on the side and policy; the ledger applies the event's `taker_fee`/
`maker_fee` and fee assets, not a recomputation from the order. The examples ignore rounding and
price improvement for readability.

## Appendix B — Command → postings

| Command | Postings |
|---|---|
| `Reserve` | user available −X, user held +X |
| `Release` | user held −X, user available +X |
| `Deposit` | external −X, user available +X |
| `Withdraw` | user available −X, external +X |
| `SettleFill` | hold/available/fee/rebate accounts per §9.4; net zero per asset |
| `AdminAdjust` | treasury ±X, user available ∓X |
| `FreezeAccount` | no balance change; reject new reserves |
| `CloseAccount` | require zero available/held and no open orders |

## Appendix C — Glossary

| Term | Meaning |
|---|---|
| Available | Spendable balance; decreases on freeze/withdraw, increases on release/deposit/fill credit |
| Held | Reserved balance; increases on freeze, decreases on settle/release |
| Total | Available + held |
| Hold | A reservation record for one order/withdrawal |
| Projection | The PostgreSQL copy derived from the journal |
| Journal/WAL | The durable append-only command/postings log |
| Epoch | Fencing generation of the writer |
| Projection lag | `ledger_seq - projected_seq` |
| Reconciliation break | A detected mismatch between ledger, engine, DB or custody |
