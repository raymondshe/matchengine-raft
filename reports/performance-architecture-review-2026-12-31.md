# Performance and Architecture Review

- **Date:** 2026-12-31
- **Review target:** Current checkout, including grid and PostgreSQL projection work
- **Scope:** `match_engine`, the four ledgers, `order_system`, `market_data_system`, `k8s_control_plane`, `trading_terminal`, and the shared service crates
- **Method:** Static code review against the repository's contracts, crate READMEs, architecture documents, and checked-in benchmark results. No new load or benchmark runs were performed.
- **Working-tree impact:** Review only; no source files were changed for this report.

## Executive summary

The core matching and ledger design is disciplined: matching is deterministic and clock-free, the ledger outbox gives the dispatcher a single-writer contract, market-data egress is bounded and fails via explicit gaps, and WebSocket paths use bounded queues and close slow consumers.

The recurring weakness is **unbounded derived work under shared locks**. Several paths whose input size is controlled by configuration or by an API cap still do work proportional to the whole cell, whole order book, whole retained-order map, entire account history, or entire strategy population. At current lab sizes this work is cheap; at the documented cell envelopes it becomes tail latency, memory pressure, or an availability failure downstream.

The most urgent findings are:

1. Projection recovery can exceed the 64 MiB gRPC limit and builds its full snapshot while holding the ledger apply lock.
2. Grid fill application scans the complete retained order map once per grid level.
3. Private WebSocket fanout resolves owners with sequential per-event RPCs before sending a page.
4. BFF book/grid reads and dispatcher amend recovery still fetch the complete order book despite bounded engine read APIs.
5. Trade-history reads load every lifetime fill and serialize all queries through one PostgreSQL connection.

These turn ordinary data growth or one busy account/page into consensus stalls, permanently stale projectors, or delayed private streams.

## Priority summary

| # | Severity | Area | Finding |
|---:|---|---|---|
| 1 | High | Projection / availability | Full-state projection resync is unbounded, can exceed the 64 MiB RPC cap, and copies/sorts the full state under the apply lock |
| 2 | High | Grid / hot path | Every child fill rebuilds grid state with one full order-map scan per grid level |
| 3 | High | BFF private streams | Event fanout performs sequential per-event owner lookups and may fall back to a full-book read per event |
| 4 | High | Engine read path | BFF and dispatcher still request the complete order book despite bounded engine read APIs |
| 5 | High | History API | Trade history fetches all lifetime fills and shares one serialized PostgreSQL connection per BFF pod |
| 6 | High | Engine hot path | Idempotency-record trimming becomes an O(book + submission window) scan at the configured threshold |
| 7 | High | Engine replication | Snapshot size is enforced only by receivers; an oversized leader snapshot can strand followers |
| 8 | High | Grid correctness / state growth | Transfer idempotency is lost at the audit-ring cap, while terminal grids are never pruned |
| 9 | High | Control-plane safety | Losing the operator Lease does not stop an in-flight reconcile |
| 10 | High | Discovery scaling | Kubernetes registration discovery silently truncates at 500 objects |

## Resolution status (2026-12-31)

The findings were addressed:

- **Fixed:** 1, 3, 4, 5, 6, 7, 8, 9, 10, 12, 13, 14, 15, 16, 17, 18, 19, and 20.
  - Projection resync now uses a resumable chunked RPC with a cached encoded snapshot; snapshot capture uses the ledger's copy-on-write state so sorting and encoding happen off the apply lock.
  - Grid child counts are derived once per fill instead of once per level; grid candidates use an ordered range scan and observer decisions are sent in bounded Raft batches.
  - Grid transfer idempotency receipts are durable and independent of the bounded audit ring; empty terminal grids are pruned per user.
  - Spot, perp, and delivery snapshots use copy-on-write capture; projector row writes are pipelined in bounded chunks.
  - Engine findings 6, 7, and 18 were implemented with focused tests, including a 300k-live-order submission-trim benchmark mode and sender-side snapshot limits.
- **Partially fixed:** 2. The per-level `O(levels × retained_orders)` scan is removed, and admission counts derive from maintained strategy counters, but `grid_core_state` still needs one scan of the retained order map per shape; a persistent per-level index is a remaining follow-up.
- **Not addressed in this pass:** 11. Projection command/response payload serialization and delta capture still run inside ledger `apply`; removing them requires moving the projection feed to an external log/WAL tailer or a deferred payload path in the replicated state machine.

**Deployment verification:** the eight changed service images were built as `0.5.0-perfarch1` and rolled to the OrbStack `match-quickstart` lab. The control-plane manager/operator and static spot/perp projectors/routers were upgraded directly (no manager endpoint exists for those bootstrap/static workloads); engine shards, spot/perp/delivery ledgers, order BFF, market-data services and trading terminal were upgraded through the manager public API. All product CRs and pods reached Ready, the manager reported 17/17 CRD watches and a live operator Lease, BFF health/book/grids/perp positions/events returned HTTP 200, and all four spot/perp projector checkpoints advanced after the rollout.

## High-priority findings

### 1. Projection recovery can exceed the RPC limit and stalls apply while copying state

**Severity:** High — availability and tail latency

**Evidence**

- The in-memory projection journal is bounded to 4,096 entries / 16 MiB, and its floor is initialized to the current ledger sequence on startup ([state_machine.rs:86–87](../ledger/src/store/state_machine.rs#L86-L87), [state_machine.rs:264–279](../ledger/src/store/state_machine.rs#L264-L279)).
- When a projector checkpoint is behind that floor, `projection_feed` returns a full snapshot ([state_machine.rs:352–363](../ledger/src/store/state_machine.rs#L352-L363)).
- The snapshot is collected and sorted from all accounts, holds, orders, and outbox rows while holding the same state-machine lock used by `apply` ([state.rs:1061–1096](../ledger/src/state.rs#L1061-L1096)).
- Normal entry pages have a 32 MiB soft budget, but the snapshot branch has no byte budget ([state_machine.rs:92](../ledger/src/store/state_machine.rs#L92), [state_machine.rs:352–369](../ledger/src/store/state_machine.rs#L352-L369)).
- The ledger gRPC transport caps a message at 64 MiB ([raft_grpc.rs:106](../shared/ledger-kit/src/raft_grpc.rs#L106)). The documented 1M-user fixture already produces a 55.2 MiB ledger snapshot before adding the projection-specific representation ([LEDGER_SCALE_DESIGN.md:102–108](../docs/LEDGER_SCALE_DESIGN.md#L102-L108)), so the cap is crossed at a small fraction of the published 8M-row cell envelope.

**Impact**

A ledger restart, leader change with ongoing traffic, projector restart during churn, or mispointed projector normally puts the checkpoint below the new journal floor. The projector then asks for a full snapshot. If the encoded response is larger than 64 MiB, every retry fails with a gRPC resource-exhaustion error and the projector never catches up. Before failing, each retry performs an O(state) clone and sort while command application is blocked on the ledger mutex. This can destabilize a newly elected leader.

**Recommendation**

- Make resync a bounded, resumable transfer: chunked pages, snapshot ID plus offset or separate streaming RPC.
- Capture the projection snapshot from a copy-on-write view or background snapshot, keyed by ledger sequence, outside the apply lock.
- Bound the encoded response before returning it and return an explicit cursor/protocol error rather than an unframeable message.
- Add a test with a state larger than the transport cap and a restart/failover projector checkpoint below the journal floor.

### 2. Grid fill application scans the complete order map once per grid level

**Severity:** High — ledger apply throughput and tail latency

**Evidence**

- `grid_core_state` builds one core level for every grid level and calls `grid_level_working_children` for each ([state/grid.rs:247–285](../ledger/src/state/grid.rs#L247-L285)).
- `grid_level_working_children` scans every entry in `self.orders` and filters by hold, strategy, terminal state, and decoded order ID ([state/grid.rs:324–333](../ledger/src/state/grid.rs#L324-L333)).
- This rebuild is used by a child-fill application path ([state/grid.rs:1146–1170](../ledger/src/state/grid.rs#L1146-L1170)).
- The order map retains up to 100,000 terminal orders ([state.rs:5348](../ledger/src/state.rs#L5348)). Placement and replenishment admission paths also perform whole-map child-count scans.

**Impact**

A 200-level grid with the full terminal-order window performs roughly 20 million order checks per fill before considering other work. That runs under the ledger's exclusive apply lock and is repeated by every replica and during replay. Fill throughput falls and every command/read on that cell waits behind the rebuild.

**Recommendation**

- Maintain per-strategy/per-level working-child counts and per-user/per-target child indexes, updating them on bind, terminal transition, and rollback.
- Use direct indexes for admission, replenishment, and close decisions rather than scanning `orders`.
- Add a benchmark with a full terminal-order window and hundreds of levels; assert apply time is independent of terminal-order retention size.

### 3. Private WebSocket fanout performs sequential per-event owner lookups

**Severity:** High — private-stream latency and fanout throughput

**Evidence**

- One shared watcher per target fetches up to 1,000 events and normalizes the entire page before broadcasting it ([event_hub.rs:45](../order_system/src/event_hub.rs#L45), [event_hub.rs:535–548](../order_system/src/event_hub.rs#L535-L548)).
- For each fill event, `normalize_events` awaits owner resolution for the taker order and then for the maker order ([event_hub.rs:1001–1068](../order_system/src/event_hub.rs#L1001-L1068)). Other event kinds also await their order context.
- `order_context` calls `stream_order`, which for a ledger-backed target performs up to eight attempts, trying both sequence identities, with sleeps before falling back to a fresh full-book read ([event_hub.rs:701–711](../order_system/src/event_hub.rs#L701-L711), [state.rs:2722–2747](../order_system/src/state.rs#L2722-L2747)).

**Impact**

A page of 1,000 fills can require 2,000 sequential order lookups before any user receives an update. The watcher's latency grows with page size and upstream RPC latency. One stale binding or slow ledger delays every private socket on that target and prevents the watcher from advancing to the next page. A fallback path can turn a single event into a fresh full-book read.

**Recommendation**

- Carry the owner/user and enough order metadata in the match-event wire payload, or add a batch order-context RPC.
- Resolve unique sequences concurrently with a small bound and a whole-page deadline.
- Decouple raw event delivery from best-effort enrichment; do not make every subscriber wait for all owner resolutions.

### 4. BFF and dispatcher still fetch the complete order book

**Severity:** High — read-path cost, RPC payload size, engine lock hold time

**Evidence**

- `DemoApp::book` clips the response to a bounded page size but obtains its input from `full_book()`, which reads the complete `orderbook_orders` and `orderbook_stops` lists ([state.rs:2917–2942](../order_system/src/state.rs#L2917-L2942), [state.rs:3183–3207](../order_system/src/state.rs#L3183-L3207)).
- The route comment says the backend reads bounded side/stop pages, while the implementation reads the full book and filters/sorts in the BFF ([api.rs:282–288](../order_system/src/api.rs#L282-L288)).
- Grid price discovery and the private-feed fallback also call `full_book()` ([state/grid.rs:124–132](../order_system/src/state/grid.rs#L124-L132), [state/grid.rs:184–192](../order_system/src/state/grid.rs#L184-L192), [state.rs:2677–2690](../order_system/src/state.rs#L2677-L2690)).
- The ledger dispatcher scans the full book and all stops to locate a pending amended order when its bound sequence no longer resolves ([dispatch.rs:517–546](../ledger/src/dispatch.rs#L517-L546)).
- On the engine, the full-book read copies all bids and asks into a new vector while holding the state-machine mutex ([state_machine.rs:738–745](../match_engine/src/store/state_machine.rs#L738-L745), [api.rs:585–589](../match_engine/src/network/api.rs#L585-L589)).
- The BFF's full-book cache is invalidated after every accepted local write ([state.rs:2294–2304](../order_system/src/state.rs#L2294-L2304)), so an active market keeps forcing full refreshes.

**Impact**

A request for a small visible book scans, serializes, transfers, deserializes, and sorts the entire book. The engine holds its apply/read mutex longer, responses can approach the 64 MiB gRPC cap, and all users of the shared cache benefit from a cache entry that is cleared by unrelated writes. Amend recovery has the same full-book amplification on a failure path.

**Recommendation**

- Use the existing bounded `orderbook_bids` / `orderbook_asks` and owner/indexed page reads for BFF `/book`, grid BBO, and private fallback.
- Add a direct engine lookup by order sequence or owner/strategy for dispatcher recovery rather than reconstructing from all orders.
- Replace global cache invalidation with a generation/sequence check or per-user/per-target invalidation.
- Test with a book large enough that a full response would approach or exceed the RPC limit; assert bounded page bytes and engine lock hold time.

### 5. Trade-history reads fetch all lifetime fills and serialize through one database connection

**Severity:** High — history endpoint throughput and head-of-line blocking

**Evidence**

- `ProjectionHistoryStore` owns one `tokio_postgres::Client` behind one async mutex. The mutex is held across connection establishment and the full query; only connection establishment has a timeout ([history_projection.rs:88–97](../order_system/src/history_projection.rs#L88-L97), [history_projection.rs:144–195](../order_system/src/history_projection.rs#L144-L195)).
- `fills_for_user` selects all fills for the user and target with no time, cursor, or row limit ([history_projection.rs:311–335](../order_system/src/history_projection.rs#L311-L335)).
- The trade endpoint converts the entire result, replays PnL if needed, applies filters and cursor, sorts all rows, and only then truncates to `limit` ([history_projection.rs:247–277](../order_system/src/history_projection.rs#L247-L277), [exchange_api.rs:3343–3366](../order_system/src/exchange_api.rs#L3343-L3366)).

**Impact**

History latency and memory grow with a user's lifetime trade count, not with the requested page. One long-lived account can allocate a very large result and hold the single database connection, blocking every order, trade, and income-history request on that pod. Queued handlers consume BFF admission slots while waiting.

**Recommendation**

- Replace the single connection with a bounded pool and add query deadlines plus PostgreSQL `statement_timeout`.
- Apply keyset pagination and time/order filters in SQL.
- Compute cumulative fill notional and perp realized PnL incrementally, or with a SQL window function, rather than replaying all fills on every page.
- Add a test with significantly more fills than one page and verify work is proportional to the page, not the account history.

### 6. Engine idempotency cleanup becomes an O(book + submission window) scan

**Severity:** High — engine apply tail latency at high live-order counts

**Evidence**

- `record_submission` calls `trim_submissions` after every new client-order-ID placement ([state_machine.rs:555–575](../match_engine/src/store/state_machine.rs#L555-L575), [apply.rs:408–410](../match_engine/src/store/state_machine/apply.rs#L408-L410)).
- Trimming starts only above `max_submissions + max_submissions / 8`; with the default 262,144 submissions that is 294,912 records ([state_machine.rs:235–244](../match_engine/src/store/state_machine.rs#L235-L244), [state_machine.rs:577–586](../match_engine/src/store/state_machine.rs#L577-L586)).
- Once triggered, it builds a `HashSet` of every live bid, ask, and stop sequence, then walks the entire submission queue ([state_machine.rs:588–624](../match_engine/src/store/state_machine.rs#L588-L624)).
- Records for live orders and orders still represented in the retained event window cannot be evicted.

**Impact**

If the book plus retained window keeps the submission queue above the threshold, the full scan finds no removable records and runs again on every new idempotent placement. That converts BTree insertion work into an O(book + submissions) allocation-and-scan tax under the state-machine lock. Sweeps, reads, and replication progress wait behind it.

**Recommendation**

- Maintain the live-order sequence/client-ID index incrementally.
- Evict expired records lazily in bounded batches and test liveness by direct lookup rather than materializing all live orders.
- Add a benchmark with more than 300k live idempotent orders and assert bounded per-placement work.

### 7. Oversized engine snapshots are rejected only by receivers, stranding peers

**Severity:** High — consensus redundancy and membership changes

**Evidence**

- A receiver enforces a 256 MiB snapshot cap while accumulating chunks ([server.rs:108–119](../match_engine/src/network/grpc/server.rs#L108-L119), [mod.rs:20](../match_engine/src/network/mod.rs#L20)).
- Snapshot creation encodes and stores the complete state without comparing the result to that cap ([state_machine.rs:1398–1423](../match_engine/src/store/state_machine.rs#L1398-L1423)).
- The sender streams the complete snapshot body without a size check ([client.rs:443–467](../match_engine/src/network/grpc/client.rs#L443-L467)).

**Impact**

A leader can build and install an oversized local snapshot, continue committing, and eventually purge logs covered by it. Every follower or learner that needs the full snapshot rejects it. The node cannot catch up, replacement voters cannot be added, and quorum redundancy silently shrinks while the leader itself appears healthy. Retries repeatedly transmit up to the receiver cap.

**Recommendation**

- Enforce the same configurable size bound at snapshot build time and before shipping it.
- Do not install or purge logs for an oversized snapshot; surface size and rejection metrics.
- For books expected to approach the cap, use segmented, compressed, or otherwise externally chunked snapshot transfer rather than one receiver-capped body.

### 8. Grid retention breaks transfer idempotency and leaves terminal state unbounded

**Severity:** High — replicated accounting correctness and state growth

**Evidence**

- Transfer idempotency is checked by scanning `grid_transfers` for the transfer hash ([state/grid.rs:1916–1925](../ledger/src/state/grid.rs#L1916-L1925)).
- `grid_transfers` is a global 10,000-entry audit vector; an accepted transfer removes the oldest entry with `remove(0)` ([state/grid.rs:82](../ledger/src/state/grid.rs#L82), [state/grid.rs:1945–1960](../ledger/src/state/grid.rs#L1945-L1960)).
- A terminal grid remains in `grid_strategies` and `grid_by_user`; user listing iterates every recorded ID and builds every view ([state/grid.rs:378–441](../ledger/src/state/grid.rs#L378-L441)). No pruning path for terminal strategies was found.
- The grid architecture document requires bounded terminal retention, and explicitly forbids reads/pages/candidates that scan the whole cell ([GRID_TRADING_ARCHITECTURE.md:508–512](../docs/grid/GRID_TRADING_ARCHITECTURE.md#L508-L512), [GRID_TRADING_ARCHITECTURE.md:791](../docs/grid/GRID_TRADING_ARCHITECTURE.md#L791)).

**Impact**

Once unrelated transfers push an old transfer ID out of the audit ring, retrying that ID is treated as a new transfer and posts a second debit/credit pair. This violates the stated idempotency contract. Separately, terminal grids never leave the replicated state, so snapshots, startup replay, state hashing, strategy listings, and observer scans grow forever even at a fixed active-grid count. `remove(0)` also shifts up to 10,000 entries per accepted transfer.

**Recommendation**

- Persist idempotency keys or a durable per-strategy transfer watermark independently of audit-row retention.
- Implement bounded terminal-grid retention with tombstones/watermarks, never pruning grids with live children, holds, or pending actions.
- Paginate user grid listings and serve older grid audit history from the off-state projector.
- Use an index rather than linear scans for transfer deduplication and candidate selection.

### 9. Operator leadership loss is not a fence for an in-flight reconcile

**Severity:** High — control-plane safety and rollout isolation

**Evidence**

- The main loop checks `keeper.lost()` only when selecting the next reconcile ([operator.rs:136–148](../k8s_control_plane/src/operator.rs#L136-L148)).
- The renewal task signals loss when renewal fails or another holder appears, but no cancellation signal or leadership check is passed into `reconcile_once` ([operator.rs:247–271](../k8s_control_plane/src/operator.rs#L247-L271), [operator.rs:3782–3788](../k8s_control_plane/src/operator.rs#L3782-L3788)).

**Impact**

A process that loses its Lease during a long reconcile continues applying, deleting, probing, and rolling workloads. If the Lease expires and another operator acquires it, both operators can act on overlapping observations. The one-at-a-time rollout, readiness, quorum, and capacity gates assume a single active writer and can be violated.

**Recommendation**

- Run each reconcile under a cancellation token signalled on leadership loss.
- Check leadership or a monotonically advancing ownership epoch immediately before every mutating API call.
- Bound observation and probe latency so a reconcile cannot hold write intent for an unbounded period.
- Add a failpoint test that loses the Lease during a reconcile and verifies no subsequent mutations occur.

### 10. Kubernetes discovery silently truncates at 500 registrations

**Severity:** High — discovery correctness at option-chain scale

**Evidence**

- The registration list request sets `limit=500` and never follows `metadata.continue` ([discovery_k8s.rs:112–139](../market_data_system/src/discovery_k8s.rs#L112-L139)).
- The parser reads only `items`; there is no completeness check.
- Reconciliation computes removals from the complete set of previously persistent IDs versus the current document set, so anything absent from the partial page is treated as removed ([discovery.rs:2148–2153](../market_data_system/src/discovery.rs#L2148-L2153)).

**Impact**

Above 500 `MarketDataRegistration` objects, later contracts are never materialized. If Kubernetes returns different page orderings, feeds and history writers for objects on the previous page can be repeatedly removed and re-added. This directly defeats restart-free discovery expansion and can produce gaps in market-data/history coverage.

**Recommendation**

- Follow `continue` until it is absent, and reconcile only after a complete list.
- Abort the reconcile without removals if any page fails.
- Add a multi-page test proving removals happen only after the complete snapshot is assembled.

## Additional material concerns

### 11. Projection capture adds work to every consensus apply

**Severity:** Medium — architecture and hot-path overhead

Every command with projection capture enabled serializes both command and response into new buffers and materializes a projection delta while the ledger state is locked ([state.rs:1956–2000](../ledger/src/state.rs#L1956-L2000), [state.rs:1205–1214](../ledger/src/state.rs#L1205-L1214)). The state machine enables this unconditionally when opening a ledger ([state_machine.rs:264–279](../ledger/src/store/state_machine.rs#L264-L279)), and retains the last 4,096 entries / 16 MiB per replica. This puts read-model bookkeeping on the consensus latency path even if no projector is connected. Prefer an external consumer of the replicated log/WAL, or make capture optional/off-lock and measure the apply-path delta.

### 12. Projector applies a page with row-at-a-time SQL

**Severity:** Medium — DB throughput and lag amplification

Within one advisory-locked transaction, the spot projector loops over every entry and awaits journal/entry inserts, then loops over every dirty account, hold, order, outbox row, and fill with separate statements ([projector.rs:322–437](../ledger/src/projector.rs#L322-L437), [projector.rs:643–908](../ledger/src/projector.rs#L643-L908)). The perp projector repeats the pattern ([perp projector.rs:267–273](../perp_ledger/src/projector.rs#L267-L273), [perp projector.rs:387–403](../perp_ledger/src/projector.rs#L387-L403)). A default 512-entry page can require over a thousand serial round trips, so projector lag grows with database latency and eventually triggers the unbounded snapshot path above. Use multi-row `UNNEST`, `COPY`, or bounded pipelining while preserving the single transaction/checkpoint contract.

### 13. `/bars` seconds ranges can materialize the full retained history

**Severity:** Medium — history read memory and latency

The microsecond path and `/klines` bound the query range from `limit`, but the seconds-based pair of timestamps is passed directly to storage without the same clamp ([server.rs:2727–2730](../market_data_system/src/server.rs#L2727-L2730)). The TDengine `bars` query has no SQL limit and returns every row in the range before the in-memory renderer caps the response ([tdengine.rs:1023–1038](../market_data_system/src/history/tdengine.rs#L1023-L1038)). Apply the same page-width bound before querying and push a conservative limit into SQL.

### 14. Per-symbol Lease renewal is serial

**Severity:** Medium — ownership staleness

`LeaseManager` renews each symbol by awaiting `client.acquire()` in a single loop ([lease.rs:520–557](../shared/service/src/lease.rs#L520-L557)). Each client has a 10-second HTTP timeout ([lease.rs:246](../shared/service/src/lease.rs#L246)); one slow API-server call delays all later symbols. With a 5-second renewal interval, a couple of slow calls already break nominal cadence. Symbols later in the loop can remain marked owned after their Lease has expired and another holder may legitimately take over. Renew with bounded concurrency and independent per-symbol deadlines, and revoke ownership based on each symbol's own last successful refresh.

### 15. Grid observation performs whole-cell scans and serial commits

**Severity:** Medium — observer tick latency and ledger load

`grid_candidates_page` filters every strategy, clones all matching records, sorts the full result, and only then truncates to the page size, regardless of the cursor ([state/grid.rs:1347–1393](../ledger/src/state/grid.rs#L1347-L1393)). The observer drains all pages on every poll and submits each actionable decision as its own synchronous Raft proposal ([grid_observer.rs:319–359](../ledger/src/grid_observer.rs#L319-L359)). With S strategies and page size P, one tick can do repeated O(S log S) scans; one market move triggering N grids costs N sequential commits and later decisions may become stale. Maintain ordered indexes by target/status/cursor, skip unchanged observation epochs, and add a bounded batched observation command with ordered per-item results.

### 16. Spot, perp, and delivery snapshots deep-clone state under the apply lock

**Severity:** Medium — periodic apply stalls

Snapshot encoding and disk I/O run off-lock, but the capture step clones the full in-memory ledger state while holding the state-machine mutex ([ledger state_machine.rs:547–562](../ledger/src/store/state_machine.rs#L547-L562), [perp state_machine.rs:656–666](../perp_ledger/src/store/state_machine.rs#L656-L666), [delivery state_machine.rs:535–547](../delivery_ledger/src/store/state_machine.rs#L535-L547)). The options ledger already uses copy-on-write; the other ledgers still pay a snapshot-sized allocation and copy on the apply path. Use copy-on-write or incremental capture, and benchmark worst-case snapshot concurrent with writes.

### 17. Operator probes deployments serially and rebuilds HTTP clients

**Severity:** Medium — reconciliation latency and connection churn

`observe_catalog` iterates deployments sequentially; `buffer_unordered(16)` parallelizes only the replicas within one deployment ([operator.rs:4612–4652](../k8s_control_plane/src/operator.rs#L4612-L4652)). A partially black-holed endpoint can therefore delay status updates and rollout decisions for unrelated workloads. In addition, several observers and retirement paths still create a new `reqwest::Client` inside the per-reconcile function ([operator.rs:9092–9098](../k8s_control_plane/src/operator.rs#L9092-L9098)), losing the connection pool the top-level client was introduced to provide. Observe deployments with bounded catalog-wide concurrency, apply a total observation budget, and pass one shared client through all observers.

### 18. Engine trailing-stop and peg maintenance grows with unrelated order traffic

**Severity:** Medium — matching apply tail latency

Every print walks all trailing stops and rewrites each stop's index entry, even when the print cannot improve the relevant high/low ([book.rs:48–89](../match_engine/src/order_book/book.rs#L48-L89)). Every mutating request also visits every pegged order and can scan the book again for each peg to find the non-pegged BBO, producing a potential O(P²) pattern when pegs occupy the top of book ([book.rs:131–205](../match_engine/src/order_book/book.rs#L131-L205)). Compute the non-pegged BBO once per pass, skip repricing when the relevant reference did not change, and update only trailing stops whose threshold is actually crossed.

### 19. Inactive WebSocket targets retain their event rings indefinitely

**Severity:** Medium — long-lived BFF memory

`unsubscribe` removes only the subscriber; when the watcher exits because there are no subscribers, the target entry remains in the hub map ([event_hub.rs:202–207](../order_system/src/event_hub.rs#L202-L207), [event_hub.rs:421–428](../order_system/src/event_hub.rs#L421-L428)). Each retained target can pin up to 4,096 `RecentEvent` values and their owner lists ([event_hub.rs:46](../order_system/src/event_hub.rs#L46)). The per-target bound does not bound the number of retired targets, so option-chain turnover can grow process memory indefinitely. Evict empty targets after a short reconnect grace period or apply a target-count/TTL bound.

### 20. Terminal chart and grid detail refresh avoidably redraw and refetch

**Severity:** Medium — client CPU and BFF read load

The market feed flushes every 100 ms and invokes every chart handler even when no bar changed; chart callbacks recompute indicators and call `setData` for candles, volume, and every enabled overlay ([useMarketFeed.tsx:478–500](../trading_terminal/src/hooks/useMarketFeed.tsx#L478-L500), [Chart.tsx:260–296](../trading_terminal/src/components/Chart.tsx#L260-L296)). The grid workspace also converts many private-stream frames into list refreshes and the selected detail issues five parallel GETs per refresh wave ([grid.ts:756–765](../trading_terminal/src/lib/grid.ts#L756-L765), [GridDetailPanel.tsx:82–110](../trading_terminal/src/components/grid/GridDetailPanel.tsx#L82-L110)). Add dirty-version checks and incremental chart updates; on the grid page, scope refreshes to affected targets/strategies and keep one in-flight request.

## Cross-cutting architectural ceiling

Order placement is intentionally split across independently replicated owners: a ledger Raft group reserves the intent/hold and outbox record, the dispatcher claims it and writes to the engine, and the ingestor later settles fills. The single-writer outbox is a sound correctness decision, but the synchronous waited path therefore includes multiple consensus groups and crosses service boundaries. The published waited-order, durable-write, and batch latency gates remain unmet ([PERFORMANCE.md:69–80](../docs/PERFORMANCE.md#L69-L80)). This should be treated as a design constraint when setting product latency targets, not only as a micro-optimization gap: improving one component cannot remove the sequential stages.

If synchronous end-to-end acknowledgement is a requirement, the architectural options are to reduce the number of serialized durable stages, batch/coalesce more aggressively across intents, or colocate more of the durable order lifecycle without giving up the single-writer invariant. Otherwise, keep the default `202` placement path and define product SLOs around asynchronous execution completion.

## Intentional tradeoffs not counted as defects

- One symbol per engine process/Raft group, and per-contract option engine groups, as explicit isolation and rollout boundaries.
- Bounded market-data `try_send` with explicit `GAP` on overflow, rather than blocking matching.
- Bounded WebSocket queues with slow-consumer disconnect behavior.
- No-fsync or periodic-fsync WAL profiles when configured as documented.
- The default `202` intent-acceptance path; waiting for engine bind is opt-in.

## Suggested order of work

1. **Projection path:** bound and chunk resync, capture outside the apply lock, then move projection enrichment off the apply path. This removes a routine-failover availability failure and the largest apply-lock copy.
2. **Grid path:** replace per-fill and candidate whole-map scans with persistent indexes, and separate idempotency retention from bounded audit retention.
3. **BFF/read path:** switch book/grid/amend lookups to bounded engine APIs, replace the single history connection and all-fill replay, and add owner context or batch resolution to private fanout.
4. **Engine bounds:** add sender-side snapshot limits, fix the idempotency trim trigger, and address peg/trailing-stop maintenance work.
5. **Control-plane safety:** make Lease ownership a write fence, then parallelize catalog probes and renewals.
6. **Market-data and UI:** paginate discovery, bound `/bars` ranges, and remove avoidable terminal repaint/refetch work.

## Source references

Primary evidence is linked inline. Additional context:

- [Project structure](../docs/PROJECT_STRUCTURE.md)
- [Ledger scale envelope and benchmarks](../docs/LEDGER_SCALE_DESIGN.md)
- [Engine write-ownership contract](../docs/ENGINE_WRITE_OWNERSHIP.md)
- [Grid trading architecture](../docs/grid/GRID_TRADING_ARCHITECTURE.md)
- [Performance baselines and HFT gates](../docs/PERFORMANCE.md)
- [Current roadmap](../TODO.md)
