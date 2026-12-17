# AGENTS.md

Single-crate Rust project (edition 2024): a Raft-replicated order-book matching engine built on OpenRaft.

## Working rules

- **Do not commit unless the user explicitly asks.** Leave completed changes in the working tree and summarize them; never create a commit on your own initiative.
- **Before any commit, run the full GitHub CI matrix locally and fix every failure.** That means
  `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` in the
  engine (`match_engine/`), `order_system/`, `k8s_control_plane/` and `perp_ledger/`, the `--locked`
  variants where CI uses them (`order_system`, `k8s_control_plane`, the Rust 1.89 MSRV check), and
  `cargo bench --bench apply_path -- --check` from `match_engine/`. When the change touches the
  storage/WAL or the fuzz crate, also run the engine `fuzz/` fmt check and the `async-wal` feature
  Clippy/test job (`cargo test --features async-wal --test cluster async_wal`). `market_data_system/`
  is a standalone CI-checked crate too; run its fmt, Clippy and test suite for changes there.
  The shared library workspace is `shared/` (`shared/Cargo.toml`; run its fmt, Clippy and `--locked`
  tests there for changes under `shared/` or to any consumer's shared dependency wiring).

## Commands

The engine project lives in `match_engine/`; standalone projects live in `k8s_control_plane/`,
`market_data_system/`, `order_system/`, `ledger/`, `perp_ledger/`, `options_ledger/` and
`trading_terminal/`, each with its own `Cargo.toml`/build. The two lightweight shared Rust library
crates (`matchengine-service` and `matchengine-ledger-kit`) live in the `shared/` Cargo workspace
(`shared/service/`, `shared/ledger-kit/`); services consume them by path. Run engine
cargo commands from `match_engine/` or pass `--manifest-path match_engine/Cargo.toml` from the
repository root. Paths such as `src/`, `tests/`, `benches/`, `examples/`, `proto/`, `web/` and
`fuzz/` below are relative to `match_engine/`; repository-level scripts stay under `scripts/`.
OrbStack's `docker` and `kubectl` tools are in
`/Applications/OrbStack.app/Contents/MacOS/xbin/` (`orb`/`orbctl` are in the sibling `bin/`); add
that directory to `PATH` or invoke the absolute paths when they are not already on `PATH`.

- The ledger service is `ledger/` (OpenRaft 0.10; one-node recovery, three-voter failover and
  snapshot-install tests, the order-intent/outbox lifecycle, and engine event ingestion/settlement):
  `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --all -- --check`,
  `cargo bench --bench wire`, `cargo bench --bench apply_batch`,
  `cargo bench --features bench-support --bench accounts` and
  `cargo bench --features bench-support --bench grpc_accounts` run from that directory.
  `SettleBatch`/`ApplyEngineEvents` apply in place with an undo journal of touched entries
  (accounts, holds, orders, outbox records/leases, sequence bindings, terminal keys and seen
  fills); terminal/outbox pruning is deferred to commit, so `apply_batch` at 445k orders reports
  ~0.8 ms and 12-15 allocations per fill instead of a full-state clone. It pins
  `openraft`/`openraft-rt`/`openraft-rt-tokio`/`openraft-legacy` to `=0.10.2`. The wire envelope
  is 6 and snapshots are 7 (v6/v5/v4 snapshots still load); the new
  `QuarantineOutbox`/`SetTargetStatus`/`ClaimOutbox`/`Batch` commands and the `OutboxClaimed`
  response are appended variants, so roll workers off, upgrade every voter, then start workers.
  `Batch` is the API submit coalescer and WAL group commit: `Submit` enqueues into a bounded
  channel, a writer task drains up to 128 already-queued commands into each `Batch` entry, and up
  to `LEDGER_SUBMIT_ENTRIES_PER_WRITE` (default 8, env-tunable 1..=64) entries ride one
  `client_write_many` call, so one WAL append/fsync covers many placements while FIFO submission
  order is preserved. Apply recurses so every sub-command keeps its own sequence and the server
  returns the per-command response (`ledger_submit_batches`/`ledger_submit_commands`/
  `ledger_submit_writes`/`ledger_submit_max_entries`/`ledger_submit_max_write_commands` on
  `/metrics`). `SubmitBatch` accepts 1..=128 commands as one `Batch` entry (empty/oversized/nested/
  over-weight batches are rejected before Raft) and returns one response per command in order; the
  BFF's batch placement and cancel routes use it. Only a new leader writes a `Batch`, so a
  followers-first roll is safe.
  `ApplyEngineEvents`/`SettleBatch` carry the ingestion and clearing batches; `GetOrder`,
  `GetOrders`, `GetOrderBySequence`, `GetCursor`, `PendingOutbox` and `AwaitPending` are local queries (the last
  waits on the applied-sequence watch for a claimable page), while `ClaimOutbox` is a
  replicated write whose lease is stored in snapshot v7. Terminal intents are retained at most
  100,000; older terminal orders are pruned with their client-key/sequence/outbox bindings and
  snapshot v7 records the `terminal_watermark` (`ledger_terminal_orders` and
  `ledger_terminal_watermark` on `/metrics`). The standalone `ingestor`
  binary is the stateless clearing/settlement worker and reads gRPC `StreamEvents` by default (JSON
  `/events` is a fallback); `--start-at-tail` reads `EventsStatus` over the selected transport, so
  the default gRPC worker only needs the engine's gRPC port. The initial `EventsStatus` lookup
  retries with 100 ms → 2 s backoff for `--events-status-timeout-ms` (default 10000), so an
  ingestor started during an election or roll does not exit. The default mode opens a one-page
  stream per page (re-anchoring each time); `--persistent-event-stream true` keeps one long-lived
  stream, bounded by a 10 s re-anchor, for high event rates. A fatal page error (expired cursor,
  overflow, invalid event or unexpected ledger response) stops the page and writes the replicated
  close-only target gate (`SetTargetStatus`); new places/amends then fail with `target_closed`
  while cancels continue. An unknown fill sequence gets a 5 s bind grace first, because the
  dispatcher (or a migration-era inline BFF) binds just after the engine write; only a
  still-unbound fill after the grace is fatal. A fill racing a pending amend (`amend_pending`)
  gets the same grace and is retried after `ConfirmAmend`, so the normal amend/fill race does not
  close the target. The first retry backs off 10 ms (exponential thereafter), so neither race adds
  a 100 ms tail. The ledger exposes the replicated gate through the read-only
  `LedgerApi.GetTargetStatus` RPC; the BFF overlays it onto `phase` (500 ms cache): closed →
  `close_only`, unreadable → `unavailable`, otherwise the configured phase. `/api/v1/backends`,
  `/api/v1/state` and `/api/v3/exchangeInfo` (`status: BREAK`) agree,
  and the terminal disables new spot risk with a banner and humanized `target_closed` error.
  Unbound lifecycle events are ignored; a fill for an unbound sequence blocks. `ConfirmAmend` is
  idempotent and an `Amended` event confirms only a matching `pending_amend`; a superseded event is
  treated as already applied while the cursor advances (#45g). `dispatcher` is the outbox recovery
  worker and shares deterministic engine cancel/amend keys with the inline BFF dispatcher, so a
  duplicate recovery attempt is deduped; a Pending record 100k ledger sequences behind is
  quarantined (`QuarantineOutbox`) only after an earlier claim (the replicated `attempts` count),
  with the order `Unknown` and the hold retained — a record merely queued behind a placement burst
  is dispatched normally instead of destroyed. An unbound Submit quarantine can be bulk-rejected
  from the leader console (`prune-quarantined`, requires `engineAbsent: true`) after the engine is
  reconciled; each rejection releases the hold and the terminal cap prunes the rejected intent,
  while bound Submit/Cancel/Amend quarantines still need per-order rebind/cancel. `/metrics` exposes
  `ledger_outbox_quarantined_unbound` and `_bound`; the action uses existing `RejectOrder` commands,
  so the wire and snapshot versions do not change. An idle dispatcher waits up to
  `--await-pending-ms` (default 1000, 0 = off) on the ledger's applied-sequence watch
  (`AwaitPending`) for a claimable page; an older ledger without the RPC, or a failed wait, falls
  back to the `--poll-ms` idle sleep. The dispatcher
  also compares each ledger cursor with the engine's retained window every
  `--retention-interval-ms` and closes a stale target even when the ingestor is stopped. The
  ingestor ignores a stale rejection for a terminal order
  and keeps a live order open when the engine rejects a cancel/amend. A replica that does not own
  the per-target Lease sleeps for `--idle-wait-ms` before rechecking instead of busy-looping.
  `ledger-cli` is the boundary/admin CLI (`deposit`, `seed`, `account`, `cursor`, `reconcile`,
  `close-target`, `open-target`, `resync`, `init`, `add-learner`, `change-membership`,
  `transfer-leader`, and `account --min-seq`). `ledger-probe` is the live integrity probe: it places
  a tiny order through the BFF with `wait_ms: 0` for the immediate 202 handoff, cancels it, and
  sums every user plus internal/clearing account row to assert `Σ user + clearing = 0`; it exposes
  `ledger_probe_handoff_ok`/`ledger_probe_zero_sum_ok`/`ledger_probe_asset_imbalance` on
  `--listen` (default 9100). `deploy/ledger-probe.yaml` is the lab Deployment and
  `LedgerProbeDown`/`LedgerHandoffProbeFailed`/`LedgerClearingImbalance`/`LedgerProbeStale` are the Prometheus alerts.
  `reconcile` compares engine open orders/stops with
  non-terminal ledger intents/holds and exits non-zero on an orphan, stale intent, term/owner or
  hold mismatch; `--engine` accepts `host:port` or an `http://` URI and derives the gRPC port by
  adding 1000. `resync --archive <events_bridge.jsonl>` replays the durable archive from
  the replicated cursor (or `--after log_index:ordinal`), dedupes lines and validates every event
  through the live-ingestor conversion. The archive sidecar image is
  `match_engine/docker/events_bridge.Dockerfile`; `k8s_control_plane/deploy/event-archives.yaml`
  is the per-target PVC/Deployment/NetworkPolicy reference. Ledger addresses are `host:port` or
  `http://` URIs, so Service DNS names work. The ledger WAL fsyncs every append by default;
  `--wal-fsync-ms N` (rendered from `LedgerService.spec.walFsyncMs`) fsyncs every N ms instead,
  trading a bounded crash window for throughput, and `--wal-sync false` disables fsync entirely.
  The ledger binary can run CL1
  ingestion with `--engine-addr`. The spot ingestor worker `--status-addr` (rendered as
  `<apiPort+3>`, 7103 in the lab) serves `/health`, `/ready` and `ledger_ingest_*` Prometheus
  metrics (retry/grace/close-only/stall-warning/standby/cursor-lag/lease); repeated
  `ledger ingest stalled` WARNs are deduplicated per error class to `--stall-log-interval-ms`
  (default 30 s) with a suppressed count. The dispatcher binds each coalesced engine Batch chunk
  before sending the next, and a late bind never auto-clears a latched close-only gate; see
  `ledger/README.md` and `docs/OBSERVABILITY.md`. The Raft transport uses a bidirectional `AppendStream` with
  role-specific replication/heartbeat/snapshot channels, HTTP/2 windows/keepalive and a bounded
  gRPC drain on shutdown; the optional `--status-addr` serves `/health`, `/ready`, `/metrics` and an
  embedded `/console/` WebUI (node/cluster, accounts, orders, holds, outbox, cursors, targets;
  guarded transfer-leader/snapshot/purge-log/rebind/release/target-status actions forwarded to the
  leader), and a
  leader-aware `LedgerClient` follows a follower's `ForwardToLeader`
  redirect for writes and supports `LedgerReadMode::PreferFollower` for local queries with a
  `min_seq` read-your-writes barrier, and `k8s_control_plane/deploy/ledger-ha.yaml` is the
  three-voter StatefulSet (per-voter PVCs, PDB 2, anti-affinity/topology spread, NetworkPolicy,
  `--status-addr` serving `/health`/`/ready`/`/metrics` for probes and scrapes).
  `k8s_control_plane/deploy/ledger-ha5.yaml` is the optional five-voter two-failure profile (ports
  7200/7201/7202, PDB 3); it is not deployed in the OrbStack lab. The admin RPCs (`Init`/`AddLearner`/`ChangeMembership`/`TransferLeader`),
  the `min_seq` read barrier, quorum-loss fail-closed and uncommitted-tail reversion tests, the
  rolling-restart test and the isolated-leader partition test are implemented; the 5-voter profile
  boots and serves leader transfer. A follower's leader redirect derives the leader API port as
  `raft_port - --api-port-offset`; the offset defaults to the local `raft_port - api_port` (1 for
  Kubernetes Raft 7101/API 7100, 100 for same-host Raft 7200/API 7100; explicit 0 keeps the
  uniform API-port fallback). The console derives the leader status port as
  `raft_port + --status-port-offset`, defaulting to the local status/Raft difference (1
  Kubernetes, 100 same-host). The uniform-port Kubernetes layout needs no flags. The clearing-tier
  HPA drill is complete (#39b); remaining #39 is the DB-failover drill (blocked on the #38
  projector). The base NetworkPolicy is lab-CIDR-free; `ledger-ha-lab.yaml`
  adds the OrbStack node/pod CIDR. The order BFF defaults to ledger-only entry for targets with
  `ledgerAddr`; the standalone dispatcher is the sole engine writer and uses a replicated
  claim/lease (`ClaimOutbox`, persisted in snapshot v7) so replicas can share recovery work across
  a leader change, and the ingestor follows a failed-over leader through `NodeStatus` before
  retrying. Perpetual targets use `perpLedgerAddr`/`perpInstrument`/`perpTarget`; one BFF can carry
  spot and perp targets at the same time. Perp placement reserves `PlacePerpIntent`, performs the
  engine write inline, then binds/rejects the intent (the standalone perp dispatcher and ingestor
  are the next slice). `/api/v1/state` carries a `perp` block and `/api/v1/assets` returns the
  perp USDT collateral account for a perp target. `--batch-max N` (rendered from `workers.dispatcherBatchMax`, default 1 = off, max 128)
  coalesces a claimed page per target into one engine `MatchEngineRequest::Batch` and one
  `LedgerCommand::Batch` of binds/finishes/rejects; the engine dedupe keys make a retry safe.
  A claimed page is read with one `GetOrders` RPC (up to 256 ids, one state lock), and target
  groups run through `--target-concurrency` (default 8); chunks for one target stay ordered.
  Each ingestor target is guarded by a Kubernetes `coordination.k8s.io/v1` Lease
  (`<cell>-ingestor-<target>`, operator-rendered ServiceAccount/Role/RoleBinding) and an HPA
  (min 1, max `ingestorMaxReplicas` default 3, CPU `ingestorCpuPercent` default 70) that owns the
  Deployment scale; only the Lease holder reads pages. `scripts/ledger-hpa-drill.sh` proves the
  live CPU-driven scale keeps one holder, starts lease-less standbys and preserves zero-sum
  settlement. `docs/ENGINE_WRITE_OWNERSHIP.md` records the handoff contract (BFF waits or returns `202`); `--order-entry inline` is the migration-only
  fallback.
  Crash/eviction coverage is mapped in `docs/spot/LEDGER_RECOVERY_MATRIX.md` (submission/event eviction,
  restart during close-only/quarantine, dispatcher crash before bind, archive resync). A separate clearing
  policy service and the PostgreSQL projector are not implemented yet. Spot amends follow the same
  ordered-event rule as the perp ledger: an accepted engine amend only appends the appended
  `LedgerCommand::AckAmendDispatch` variant (closing the outbox record; wire envelope remains 6 and
  snapshot 7), and the ingestor's ordered `Amended` event confirms the pending terms and binds the new
  engine sequence, so a fill ordered earlier on the old sequence settles against the old terms and
  `ConfirmAmend` reconciles the hold and adds the new open volume to the updated filled volume. Fills
  are accepted while `pending_amend`; a cancel rejects only an undispatched amend and otherwise waits
  (dispatcher and ingestor) for the `Amended` event before cancelling the new identity. Roll workers
  off, upgrade every voter, then start workers across the appended variant (or stop a single-voter
  group).
  `ledger/docker/k8s.Dockerfile` builds the four binaries for Linux from the repository root,
  and `k8s_control_plane/deploy/ledger-ha.yaml` is the OrbStack cell (3 voters + ingestor with
  `--start-at-tail` + dispatcher; the base policy has no broad node CIDR, and
  `ledger-ha-lab.yaml` adds the OrbStack CIDR); the former single-voter `ledger.yaml` has been removed. See
  `ledger/README.md` and
  `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md`.

- **Options V1 is implemented; the perpetual V1 slice is landed.** `#46b` (spot
  escrow + collateral bridge), `#46d` (position/margin core), `#46e` (dispatcher + ingestor),
  `#46c` (index/mark + live trigger worker), `#46f` (liquidation/ADL, funding) and the D21
  sequence→cell router are landed; `#46g`'s P2 read-budget residual is landed (user-range routing,
  D19 and compliance remain deferred/postponed). `#47` dynamic market-data
  discovery (D0–D3), `#48` the off-ledger pricer/risk service, `#49` the options BFF
  (native `/options/v1` plus the signed Binance-compatible `/eapi/v1` REST subset) and `#50` the
  expiry/risk-close workers, `#51a`–`#51c` the options control plane/family/listing lifecycle and
  `#52a`–`#52c` the chain-first terminal are complete; the options V1 surface is complete. The
  private user-data WebSocket (49c-1/49c-2) is implemented through the options-ledger
  `StreamUserEvents`/`GetUserOverview` feed and the BFF `/private/stream`; market-data serves the
  public option `optionMarkPrice`/`!index@arr`/`!optionSymbol`/`optionTicker`/`optionOpenInterest`
  streams and the private `GREEK_UPDATE`/`RISK_LEVEL_CHANGE`; listen keys use the NATS JetStream KV
  bucket with a process-local fallback. The
  supervisor family shard (reusing the spot supervisor mode) is tracked as `#54`; multi-book is
  deferred.
  The options architecture and
  V1 design is `docs/options/OPTIONS_SYSTEM_DESIGN.md`; the V1 reference example is **QQQ/USD**
  (100 shares per contract, USD quote), with crypto/USDT using the same model. The market
  survey summary (condensed market/feature survey, design principles, reuse map and decisions
  O1–O12) is `docs/options/OPTIONS_SYSTEM_SURVEY.md`.
  New contract engines are advertised to the market-data service instead of requiring a
  market-data rollout: `docs/MARKET_DATA_DISCOVERY.md` specifies the register/heartbeat/retire
  protocol, the Kubernetes `MarketDataRegistration` CR (etcd via the API server), dynamic symbol
  runtime, TDengine child tables and the supervisor `ready` gate. The operator renders one
  registration per active spot/perp engine deployment (applied before the engine StatefulSet) and
  one per option contract; a discovery-enabled `MarketDataService` renders no static
  `--symbol`/feed args, and the registration, the engine publisher args and `LiveContract.feed`
  share one derivation (`k8s_control_plane/src/feed.rs`).
  Option writing uses stress-based initial/maintenance margin and policy leverage caps (5× standard
  / 8× market maker) in `docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md`; long options are
  paid in full and premium is not the margin base. The API surface is
  `docs/options/OPTIONS_BINANCE_API.md`: public/private `/eapi/v1` REST, `/market`/`/public`/
  `/private` WebSocket streams, Binance auth/error/rate-limit conventions and native
  `/options/v1` chain/margin extensions. The terminal UI is `docs/options/OPTIONS_TRADING_UI.md`:
  Binance-referenced chain-first layout with expiry/strike filters, a two-sided call/put chain, a
  margin/leverage ticket, payoff and positions/orders/exercise history.
- The options ledger foundation is `options_ledger/` (separate crate, OpenRaft 0.10.2, own wire v3
  and snapshot v5; the snapshot magic is `MROPTSNP`). v2 added `LiquidateOptionPosition` and the
  frozen liquidation-decision log; v3 adds the frozen `penalty` field (paid to the insurance pool)
  and loads v2 snapshots with a zero default; v1 snapshots are rejected. State is copy-on-write
  (`Arc<OptionState>`): a snapshot takes an O(1) Arc under the lock and encodes off-lock, and
  `/metrics` exposes `options_snapshot_*` plus `options_apply_cow_*` (100k positions: 2 µs clone,
  130 ms encode, 38 ms write, ~8 ms overlapping-write copy). History reads (`orders_page`,
  `pending_outbox`, `liquidations:<user>`, `settlements:<user>`, `accounts_page`) iterate derived
  indexes instead of collecting/sorting the whole map; derived per-contract and per-user open-order
  indexes back `orders_by_contract`/`orders_for_user(open_only)`, and `GetOrders` batches the
  dispatcher's claimed-page order reads (with a bounded-concurrency fallback for older voters) and
  contract prefetch uses bounded concurrency. `AmendOptionIntent` uses the same entry/quote risk
  gates as placement and short notional uses `max(S,K)`; bridge stats/liability use incremental
  terminal counters and an asset liability accumulator. It is an options-native schema, not a perp
  schema: `OptionContractSpec` carries target/symbol/underlying/quote/settlement/premium assets, the
  contract multiplier (100 for the QQQ/USD reference), strike, call/put right, European exercise,
  cash settlement, expiry/last-trade/settlement timestamps, tick/lot/min/max/position/exercise caps,
  price band, max leverage, fee rates and insurance pool; V1 enforces one contract per engine
  target. Per-underlying `OptionRiskPolicy` sets standard/market-maker leverage caps, IM/MM floor
  rates and buffers, optional short-notional/short-contract/open-interest caps and close-only
  health thresholds; `OptionRiskCheckpoint` carries the underlying price, epoch and one mark per
  contract with `mark`, `iv`, `stress_im_per_contract` and `stress_mm_per_contract`. Longs pay
  premium in full; shorts hold stress IM (`IM = ceil(im_buffer × max(stress_im × q, im_floor × N,
  N / L_max))`, `N = max(S, K) × multiplier × contracts`, premium is never the margin base).
  `PlaceOptionIntent`/`CancelOptionIntent`/`AmendOptionIntent` reserve collateral and append the
  outbox record in the same replicated entry; a buy holds `price × multiplier × volume` premium plus
  fee, a sell holds IM plus fee, sells require a fresh risk policy/checkpoint/mark
  (`expected_risk_epoch`, `max_initial_margin`), and `now_ms >= last_trade_ts` blocks new risk.
  Reduce-only is ledger-side only (the engine `Order` has no such field) and cannot flip a position.
  `CreditCollateral`/`DebitCollateral` and the replicated bridge transfer table
  (`BeginBridgeTransfer`/`AdvanceBridgeTransfer`/`FailBridgeTransfer`/`SetBridgeBacking`) move USD
  from the spot escrow; missing backing data is treated as healthy, an explicit under-backed
  observation rejects new place/amend risk with `bridge_not_backed`. `options-dispatcher` is the
  sole engine writer (replicated `ClaimOutbox` leases, per-target engine `Batch` via
  `submit_batch`), `options-ingestor` applies ordered `ApplyOptionEvents` (one engine fill event per
  taker updates both sides, fees scale by the contract multiplier, dedupe is
  `(target, log_index, ordinal)`; a `Rejected` engine event is skipped because rejected
  amend/cancel events reference a resting order that stays live, and the dispatcher settles the
  intent with `RejectAmend`/`CancelOptionOrder`/`RejectOptionOrder` from the same response). An
  accepted amend appends `AckAmendDispatch`/the additive `AckAmendDispatchAt { order_id,
  engine_sequence }` (from the engine's `Amended` response event; appended last so wire v3 variant
  indices stay stable); the ordered `Amended` event confirms the new open volume (`volume =
  filled_volume + new_volume`), reconciles the hold and retires the old sequence binding, so the
  old sequence stays resolvable across snapshot rebuilds until then. Fills apply while an amend is
  pending; a cancel waits for the `Amended` event, or after the dispatcher's `AckAmendDispatchAt`
  addresses the amended sequence/pending terms directly so a lost event cannot wedge the cancel
  outbox (rejecting only an undispatched amend); late fills after an early cancel settlement keep
  the order terminal and fall back to available collateral for short margin, with no snapshot
  schema change. The expiry worker force-expires working orders after a bounded cancel grace
  (30 s) when the target/engine is gone, finalizing their holds and outboxes before settlement.
  An expired contract settles through
  paged
  `SettleExpiryBatch` (`max_positions`): the contract must have no non-terminal orders, the
  settlement is recorded immutably per epoch, longs receive intrinsic value, shorts release margin
  and pay from available collateral with an insurance draw and a recorded non-negative shortfall,
  and the contract becomes `settled`. `OptionCommand::Batch` applies nested sub-batches recursively;
  `SubmitBatch` accepts 1..=128 non-nested commands. Wire v3 / snapshot v5 is not interchangeable
  with the spot or perpetual trains, so upgrade every options voter and worker together (or stop
  the group). The
  bootstrap ConfigMap is the camelCase `BootstrapContract` JSON rendered by the control plane.
  `options-cli cancel-engine-order --engine <http-addr> --order -` cancels one resting engine
  order through gRPC (recovery for `httpWrites: false` shards). Reads include
  `contract:<id>`, `account:<user>:<asset>`, `position:<user>:<contract>`,
  `positions:<user>`, `positions_page:<after_user>:<after_contract>:<limit>`,
  `positions_by_contract:<contract>:<start_user>:<limit>` (both pages return
  `OptionPositionPage` with page-level `contracts`/`marks` maps and flat `positions` rows),
  `risk:<user>:<contract>`, `contract_risk:<contract>`, `mark:<contract>`,
  `risk_checkpoint:<underlying>`; per-contract open interest/counts are maintained incrementally,
  so `contract_risk`/`contract_risks` do not scan positions,
  `margin_quote:<user>:<contract>:<side>:<price>:<volume>:<reduce_only>:<margin_mode>:<leverage>:<now_ms>`,
  `settlement:<contract>`, `settlement:<contract>:<user>`, `settlements:<user>`, `order:<order_id>`,
  `order_by_sequence:<target>:<sequence>`, `outbox:<limit>`, `target:<target>`, `insurance:<pool>`,
  the bridge keys, `stats`, `cluster` and `state_hash`/`state_digest`. Run `cargo test`,
  `cargo clippy --all-targets -- -D warnings` and `cargo fmt --all -- --check` from
  `options_ledger/`; `tests/options_e2e.rs`, `options_pipeline.rs`, `options_ha.rs`,
  `options_bridge.rs` and `workers.rs` cover the ledger lifecycle, the real engine slice, leader
  failover, the spot bridge, the expiry phase restart and the risk-close waterfall,
  `tests/status.rs` covers the status/metrics and SIGTERM paths, and `tests/pricer.rs` covers the
  pricer checkpoint → ledger margin-quote parity and the stale-short block. The ledger watches the
  mounted `--bootstrap-contracts`/`--bootstrap-risk-policy` files (5 s content hash) and submits
  missing contracts in 128-command batches plus a changed policy without a restart; it never
  deletes a contract that leaves the file. The dispatcher/ingestor accept a reloadable
  `--targets /etc/options/targets.json` (`{target, contract, engine, engineId}`) and reconcile it
  on a content hash; the BFF merges a dynamic `--options-targets` file with its static targets
  atomically. Both dynamic files carry a root `catalogRevision`, a `groups` array and per-target
  `group`/`phase`/`chainRevision`/`liveRevision` from the operator's `LiveContract` projection
  (`#54-S3`, #53c); the reload log prints the revision and the target set still swaps only on a
  content change, so a new strike hot-adds without a rollout. The dispatcher skips a reload when
  only the phase/revision annotation changed. The BFF, dispatcher and ingestor reject a reverted
  `catalogRevision` (monotonic applied catalog), so a stale ConfigMap cannot move the live target
  set backwards after a watch re-list (#53d). The BFF options file also carries
  `optionsExpiryTs`/`optionsStrike`/`optionsRight`, so a Binance option symbol resolves from the
  target catalog without a per-backend contract probe (#57d); older targets keep the fallback.
  `LiveContract.status.chain_revision` mirrors the cell
  `OptionLedgerService.status.chain.revision`; `status.group` carries the per-family phase,
  close-only flag, `OptionChainExpiry.revision` and contract/ready counts (#53c), and
  `status.family_shard` carries the supervisor shard name/phase/readiness/replicas/children.
  `status.settlement` is the immutable options-ledger `ExpirySettlement` (price/timestamp/epoch,
  parsed sources/quorum, evidence and ledger sequence); a conflicting replay keeps the first
  record. `status.tombstone` carries the delisting retention window, and an orphaned read model is
  tombstoned then deleted without touching ledger history (#53d). The
  market-data registration carries the mutable `phase`/`chain_revision`; a re-announcement within
  the same generation updates the live discovery document instead of requiring a retire, so
  close-only/settling reaches `!optionSymbol`, `/discovery/status` and `/info`. Discovery ignores
  a lower family chain revision or a phase regression at the same revision. The options ledger
  rejects new-risk placements and risk-increasing amends after close-only/settling or the
  last-trade cutoff; the BFF also rejects a non-reduce-only placement from a close-only target.
  Retention is bounded by deterministic caps (`options_ledger/src/state.rs`):
  `TERMINAL_CONTRACT_LIMIT = 10_000`, `SETTLEMENT_RECORD_LIMIT = 500_000`,
  `MARGIN_DECISION_LIMIT`/`LIQUIDATION_DECISION_LIMIT` = 100_000, `TRANSFER_RECORD_LIMIT` =
  100_000 and `INSURANCE_POOL_LIMIT = 1_024`; pruned rows are appended to
  `<archive-dir>/terminal.jsonl` by a bounded background writer when `--archive-dir` is set
  (coalesced batches, `sync_data` per drained batch, explicit overflow warning, drain/join on drop).
  `SetRiskCheckpoint` ignores marks
  for unknown/terminal contracts (counted as `options_ignored_marks`), and a fill-side reduce-only
  guard drops the excess instead of opening the opposite side. The off-ledger pricer/risk service is `options-pricer` in the same crate: `pricing.rs`
  (Black-Scholes/IV/Greeks), `risk.rs` (stress IM/MM, chain/surface and source quorum/staleness/move
  guards), and the binary publishes `SetRiskCheckpoint`, a NATS `<prefix>.mark.<underlying>` view
  and `GET /v1/chain`/`/v1/surface`/`/v1/mark/{underlying}`. Market data consumes that view and
  projects `<underlying>@optionMarkPrice` and `!index@arr` over its WS (`options_mark.rs`),
  publishing every pricer mark (a lagging discovery runtime only omits the BBO, not the frame);
  the options terminal header/chart subscribe to that stream. The BFF `/options/v1/mark` is a fallback:
  it caches the pricer mark for 750 ms and reads the replicated ledger mark only when the pricer
  has no entry for the contract. The order BFF is the `order_system/`
  options target (`optionsLedgerAddr`/`optionsContract`/`optionsPricerAddr`/`marketDataAddr`):
  `options_flow.rs` reserves premium/IM through the options ledger, `options_api.rs` serves native
  `/options/v1` contract/chain/mark/order/state/account/position/margin/quote/settlement reads, and
  `eapi.rs` serves the signed `/eapi/v1` REST subset (`exchangeInfo`, depth/trades/klines/ticker/
  mark/index/openInterest/exerciseHistory, marginAccount/position/order/openOrders/historyOrders/
  userTrades/batchOrders/allOpenOrders/commission/exerciseRecord/bill/listenKey) with HMAC auth and
  request-weight limits; `options_order_entry_test` drives the full ledger→dispatcher→engine→
  ingestor round trip. `OptionLedgerService` (#51a), the family supervisor/listing lifecycle
  (#51b/#51c) and the chain-first terminal (#52a/#52b) are implemented; the remaining product
  slices are #52c chart/strategy/virtualization
  polish. The phase and risk workers are `options-expiry` (`expiry.rs`) and `options-risk`
  (`risk_close.rs`): the expiry worker advances Trading→CloseOnly→ExpiryHalt→Settling→Settled from
  replicated status, cancels working orders, settles from a source quorum with evidence and can
  optionally delist; the risk worker pages `positions_by_contract` (a derived `(contract,user)` index), uses mark-to-market account health
  from the latest checkpoint (strict stale skip), blocks new short risk while an account is
  close-only and submits deterministic `LiquidateOptionPosition` decisions. A supervisor hosts one
  batched expiry child per cell (per-contract terms from the rendered `expiry-N.json`) and one
  batched risk child (a repeated `--contract` list), so each contract keeps the replicated spec
  cached for 30 s (invalidated on every status write), returns immediately once settled, and logs
  only phase changes/cancels/settles rather than every poll; the idle cadence therefore does not
  become one ledger read per contract per tick. On the 146-contract quickstart this measured
  ~115m → ~34m for the expiry supervisor and ~131m → ~36m for the options ledger over 60 s. The ledger's
  `LiquidateOptionPosition` validates epoch/sequence/band/health, releases margin, pays cost, draws
  the insurance pool and records a frozen `OptionLiquidation` with any shortfall; new reads are
  `positions_page`, `positions_by_contract:<contract>:<start_user>:<limit>`, `open_orders_by_contract`, `liquidation:<id>` and `liquidations:<user>:<limit>`. The `Read` RPC is JSON by default and postcard for hot internal reads (`ReadRequest.binary`); the client tries the member set first and follows a stale follower's leader hint, with a JSON fallback for a mixed-version voter.
  `tests/workers.rs` covers the phase restart and risk-close paths; `options_e2e` covers the exact
  waterfall and snapshot persistence. The options control plane is implemented for #51a: the
  sixteen control-plane CRDs (plus the auxiliary `MarketDataRegistration` CRD) include
  `OptionUnderlying`, `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy`, `OptionLedgerService`
  and the operator-written `LiveContract` read model; the current `k8s_control_plane` resolves a
  contract family to a dedicated `TradingSymbol`/`SymbolShard` per series, validates unique
  contract/target/series, renders the options-ledger StatefulSet/Services/PDB/NetworkPolicy,
  `contracts.json`/`risk-policy.json`, and dispatcher/ingestor/bridge plus per-contract
  expiry/risk workers. The revised design (`docs/options/OPTIONS_SYSTEM_DESIGN.md` §2.2) reuses
  the existing spot **supervisor mode** in a 3-pod family shard: one `packing: supervisor` shard
  per underlying/capacity bucket, hosting one single-symbol engine process per contract per pod;
  every contract group has one voter on each pod. Slots, ports and `raftIdOffset` ranges are unique
  per contract; the conservative production cap is 20, the lab full-chain profile is 100
  (validator ceiling 128). The BFF/options-dispatcher/options-ingestor use per-contract member
  sets and follow the leader. The live QQQ `qqq-261225` chain runs 82 contracts in one 3-pod
  shard; S1/S2, the dynamic target catalog (S3) and the S4 readiness/add/remove/one-pod roll
  drills are landed (`scripts/options-supervisor-drills.sh`); the S5 rotation/failure/rollback
  drills are landed too (`scripts/options-expiry-rotation-drills.sh`). The risk/expiry workers and the dispatcher/ingestor/bridge are also supervisor-managed:
  one pod per cell runs one batched expiry and one batched risk child plus the three singleton
  workers from a single `workers.json` (`options-worker-supervisor`), so a 146-contract chain has
  5 children instead of 295. `options-risk` accepts a repeated `--contract` list and shares one
  `riskMaxDecisions` write budget per tick with a rotating contract cursor; `options-expiry`
  reads per-contract terms from a rendered `expiry-N.json` (one entry per contract with its own
  `openTs`/cutoff/settlement window/source quorum) and takes `--contracts-file`; its child name
  carries the file fingerprint so a listing rotation replaces that child. `spec.workers.contractsPerWorker`
  (default `0` = one child per worker type per cell) optionally shards a huge chain, and the
  supervisor stops/starts changed children in `workers.rolloutBatch` (default 8) per reconcile
  tick instead of restarting the whole cell at once. `supervisor` is the default worker mode; the
  per-contract Deployment mode remains for isolation/diagnostics. Idle defaults are
  `workers.pollMs: 1000` (engine event long-poll re-issue; events still return immediately) and
  `workers.riskIntervalMs: 2000`; expiry and risk children cache the contract spec for 30 s, so the
  batched 146-contract pod idles far below the old 295-child ~50m CPU (it was ~117m at 250 ms/1 s)
  and the options ledger near 30m. The multi-book alternative is deferred
  (`docs/options/OPTIONS_ENGINE_GROUPING.md`). `options-ledger` accepts
  `--bootstrap-risk-policy`; the manager exposes option-service CRUD/scale/upgrade/rollback/
  manifests and a read-only `GET /api/v1/option-ledger-services/{name}/plan` daily-chain preview
  (`nowMs`/`anchor`/`underlying` overrides; no writes), and the GUI has an **options** view. `deploy/options-qqq.yaml` is the QQQ/USD reference
  and `backup --kind option-ledger` selects the cell. #51b derives one `MarketDataRegistration` per
  contract (and #53b one per active spot/perp deployment), keeps a discovery-only market-data
  service at one replica and gates cell `Ready` on
  `DiscoveryRegistered`/`DiscoveryReady` (the operator observes the service's live `/ready` symbol
  map when it has no static symbols); #51c writes the `Trading → CloseOnly → Expired → Settling →
  Settled → Delisted` listing phases, exposes contract-state metrics and adds
  `OptionsContractCloseOnly`/`OptionsContractUnsettled` alerts. The live OrbStack cell is validated
  by `scripts/options-orbstack-smoke.sh` (3/3 voters, 1/1 contract registered, discovery-only
  market data `Ready`). The etcd-backed registration map and the normalized
  `LiveContract` billboard (terms, engine, feed, ledger, grouping, phase, group revision,
  immutable settlement/tombstone; one writer, watch/revision-recovery gates, no direct etcd
  clients) are in `docs/ETCD_STORAGE.md` and `docs/CONTRACT_BILLBOARD.md`.
- The perpetual ledger foundation is `perp_ledger/` (separate crate, OpenRaft 0.10.2, own wire v8
  and snapshot v8). Snapshot v7 added terminal-order/conditional/bridge retention and the
  persisted watermark; v8 adds the engine-order ADL/backstop auction semantics, the body shape is
  unchanged and v7 snapshots still load. v6 snapshots load and prune terminal history on open.
  **The full-close v13 fix:** a full close releases the entire margin
  claim; the old proportional `margin * close_qty / old_abs` release could truncate and leave
  unclaimed dust in the user's `held` bucket (the snapshot invariant catches it on restart). Do not
  roll a multi-voter perp-ledger group one voter at a time across v12/v13: stop the group or upgrade
  every voter together, because replaying the same full-close entry produces a different state.
  It implements instruments, perp USDT collateral accounts/holds, idempotent
  `CreditCollateral`/`DebitCollateral` bridge commands, perp order intents plus a submit/cancel/amend
  outbox, ordered `ApplyPerpEvents`, the #46d position/margin core (isolated margin moved from
  order holds, entry/realized/unrealized PnL, partial close/flip, liquidation price, separate
  long/short per-instrument liquidation index, incremental open interest, insurance-pool
  registration), price-weighted funding with bounded `BeginFundingSweep`/`SettleFundingChunk`/
  `EndFundingSweep` sweeps, perp amend (`AmendPerpIntent`/`ConfirmAmend`/`RejectAmend`), mark
  checkpoints, mark-based TP/SL conditional orders (`PlacePerpConditional`/`CancelPerpConditional`,
  a per-instrument trigger index, bounded idempotent `TriggerPerpConditional` decisions with
  `mark_epoch`/`mark`/`position_seq`, target close-only gates, the JSON-safe
  `conditional`/`conditionals`/`triggerable`/`decision` reads), position reservations against concurrent reduce-only
  orders through a derived `(user, instrument, side)` open-volume index (placement/amend do not scan
  the order map; a fill-side flip guard), mark-checkpoint band sweeps that
  enqueue cancels for out-of-band risk-increasing resting orders but never reduce-only orders,
  and an O(1) runtime active-liquidation index, the #46b collateral bridge
  (durable `BridgeTransfer` table, `perp-bridge` worker/CLI, reserved spot escrow user, namespaced
  spot external refs, reconciliation and the `bridge_not_backed` risk gate), snapshots/restart (one
  state clone per snapshot; `--snapshot-logs` plus `--snapshot-interval-ms`, default 30 min/0 off,
  and `--max-snapshot-bytes`, default 256 MiB), a
  gRPC API/binary (`perp-ledger`), the `perp-dispatcher` sole engine writer, the `perp-ingestor`
  ordered fill ingestor, and `perp-mark` (the #46c index/mark publisher and live mark-trigger
  worker). Event ingestion resolves a current or superseded engine sequence through the retained
  replicated binding log (`sequence_orders` first, then `RouterBinding`), so a fill ordered before
  an amend or an early cancel response still applies after the dispatcher binds the new sequence or
  settles the order; late fills on terminal orders settle volume/position without reopening them,
  duplicate rebinds are not logged, and `CancelPerpIntent` after a dispatched amend keeps the
  pending terms (the dispatcher cancel uses `pending_amend.new_price` with the bound sequence)
  until the ingestor's `Amended` event confirms. This keeps fast amend/fill/cancel races from
  latching `UnknownSequence` → `target_closed`. `perp-mark` aggregates live Binance/OKX/Bybit/Gate.io quotes (or a normalized
  file/mock), selected with `--venues`; `--proxy` sends Binance/OKX/Bybit through an HTTP proxy
  while Gate.io is fetched directly. It computes the three-reference mark (`median(P1, P2, P3)`
  with basis EMA, funding-time basis and the contract reference), applies
  source quorum/outlier/staleness/deviation guards, publishes the latest view on
  `<prefix>.mark.<instrument>` over Core NATS (`--nats-url` + `--nats-subject-prefix`) and
  `GET /v1/mark/{instrument}`, and can write the optional coarse `SetMarkCheckpoint` plus
  mark-trigger decisions (`--trigger`); `--probe` prints one normalized sample without a ledger.
  The 1 s publisher runs separately from the trigger/checkpoint worker and the `--risk-ms`
  snapshot task, so a slow ledger RPC or a conditional burst cannot delay the next published mark.
  A trigger pass batches up to 128 `TriggerPerpConditional` commands per ledger entry, reuses one
  position read per user and pages the triggerable sweep (up to eight pages per pass).
  The OrbStack perp manifest runs live Binance+Gate and reaches Binance through the QuickQ
  host-proxy relay at `host.docker.internal:11003`.
  The published view also carries additive `openInterest`, `insuranceBalance` and `fundingEpoch`
  refreshed every `--risk-ms` (default 5000, 0 disables) from `instrument_risk`, so the public
  `markPrice` stream exposes funding/risk state without the private BFF.
  `market_data_system` subscribes with `--mark-nats` (HTTP `--mark-url` stays the fallback after
  three quiet intervals), keeps the Binance `markPriceUpdate` `p`/`i` shape, records healthy
  ticks in the TDengine `price_ticks` super table, and serves `/fapi/v1/premiumIndex`,
  `/fapi/v1/indexPriceKlines` and `/fapi/v1/markPriceKlines`. The terminal keeps reading
  `markPrice.i` from the market-data WebSocket, never the private mark API.
  The mark stays off-ledger: normal placements/fills carry no mark. A perp `OrderSystem` target
  with `perpMarkAddr` rejects risk-increasing placements on a stale/unhealthy mark (503
  `perp_mark_stale`/`perp_mark_unhealthy`/`perp_mark_unavailable`) or an out-of-band limit price
  (400 `perp_price_band`) before the ledger reservation or engine write; reduce-only orders skip
  the gate. `docs/perp/MARK_PRICE.md` has the formula, worked example, live-probe evidence and
  acceptance mapping. The #46f workflow is also landed: `perp-funding` computes
  `clamp(venue_rate + interest, ±cap) * interval / 8h`, the next cumulative price-weighted index
  and drives `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep` (resume from
  `last_chunk+1`; a margin-capped payer shortfall is covered at End); the funding worker defaults
  to a 10k-position chunk (1M positions = 100 entries per epoch). `perp-liquidator` pages
  `GetLiquidatable`, sizes a partial-first close and submits `StartLiquidationAuction` with a
  deterministic `decision_id`/`mark_epoch`/`position_seq`, under per-instrument (`--budget`),
  per-cell (`--cell-budget`) and quote-notional (`--notional-budget`) caps. It coalesces up to 128
  decisions into one `PerpCommand::Batch` entry, reserving each decision's notional before the
  write and refunding it when the ledger rejects the decision, so the caps stay exact. The ledger validates the decision,
  caps the IOC to the position size minus the user's working reduce-only volume, computes the
  bankruptcy price and creates the order at the mark band edge plus its outbox record. The
  auction path also creates engine-order ADL counterparties at the bankruptcy price from a
  derived `(instrument, side)` rank index, then an insurance-vault backstop order owned by
  `BACKSTOP_USER` for any residual, in outbox order before the liquidation IOC. The counterparty
  foregone profit absorbs the deficit, so a matched auction settles at current equity without an
  insurance draw; `perp-liquidator` sweeps unfilled auction orders after `--risk-order-ttl-ms`
  (default 60 s) using the `risk_orders` read and `CancelPerpIntent`. `perp-cli` exposes
  `liquidate --auction`, `risk-orders`, `backstop`, `pending-outbox`, `order`, `cancel`,
  `add-learner`, `change-membership`, `transfer-leader` and `cluster`. The simple `StartLiquidation` remains the
  compatibility/test path. A fill still settles at the position's current equity (the decision
  bankruptcy adjusted for any funding or margin change before the fill); an unfilled auction falls
  back to the grouped insurance pool → ADL margin clawback (users without an active ADL order) →
  pro-rata socialized-loss waterfall. `FundInsurance` seeds a pool. Wire is **v8**, snapshot is
  **v8** (v7/v6 snapshots load and prune terminal history); upgrade every perp voter together or
  stop the group for the consensus-affecting auction change; the dispatcher/ingestor/bridge/mark/
  funding/liquidator workers and the BFF client also move to wire v8. `PerpLedgerClient` is
  leader-aware: it follows and caches `leader-addr`, falls back across a member set
  (`connect_lazy_uris`), and sends the last applied sequence as `min_seq`; `tests/perp_ha.rs`
  kills the elected leader of a three-voter cluster and proves reads, writes, `ClaimOutbox` and
  `SubmitBatch` continue through the new leader; `tests/perp_router_ha.rs` kills a three-voter
  taker cell's leader after a cross-cell bind and proves the D21 router applies both clearing
  postings and a second fill through the new leader. The OrbStack lab now runs three perp-ledger
  voters with `walSync: true` (plus the three-voter engine shard); `perp-cli add-learner`,
  `change-membership`, `transfer-leader` and `cluster` operate the membership, and a graceful
  leader delete elects a new leader and the replacement rejoins. Use a graceful delete for a perp
  voter: a force delete on the same local-path PVC can start the replacement before the PID-1
  process exits, and two writers corrupt the WAL. The BFF and dispatcher/ingestor remain
  the sole write path. The demo starts both workers and the smoke settles a funding epoch;
  `liquidation_pipeline_closes_at_the_bankruptcy_waterfall` and
  `liquidation_auction_pairs_engine_adl_before_the_book` cover the fallback and the engine ADL
  path on the real dispatcher/ingestor. `cargo bench --bench positions` is the 100k-position
  mass-crash drill; `PERP_SLO_CHECK=1 cargo bench --bench positions -- --check` enforces the
  published per-decision p99 ≤ 50 µs and 100k drain ≤ 2 s SLO. See
  `docs/perp/LIQUIDATION_AND_FUNDING.md` and `TODO.md` #46f. The dispatcher claims
  replicated per-outbox leases (`ClaimOutbox`), groups
  a page by engine target, coalesces each target into one engine `Batch` and one ledger `Batch`,
  records its owner `cell` on every bind, and renews/reclaims leases; an accepted amend is confirmed
  by the ingestor's replicated `Amended` event, so a preceding fill keeps old terms. A full fill
  retires any pending cancel/amend outbox record, a terminal cancel is idempotent, and a cancel the
  engine reports as `Rejected(OrderNotFound)` is settled as terminal so the dispatcher cannot spin
  on a stale record. `CancelPerpIntent` supersedes a pending amend (confirming already-dispatched
  terms or retiring an undispatched amend and its delta), so a cancel cannot dead-end on
  `amend_pending`; the spot ledger does the same by rejecting the unconfirmed amend before queueing
  the cancel. Perp terminal orders remain resolvable through the retained router binding `binding:<target>:<sequence>` read key; the Read JSON keys `binding`/`bindings`/`bindings_page` carry `order_id` as a decimal string through `RouterBindingView`/`BindingPageView` (and `outbox` through `OutboxRecordView`) because `serde_json` cannot hold full-width u128 numbers, and `PerpLedgerClient` decodes them back to `u128`. The order-system event hub resolves perp fill/event owners with this retained-binding fallback (with a short lookup retry for a freshly bound sequence), keeping Fills & events populated for both maker and taker users across amends and terminal orders.
  `PerpIngestorSet` (repeated `--ingest target=addr=engine_id=instrument`) polls many targets in
  one process; repeated `--cell id=ledger_addr` runs the D21 sequence→cell router, which consumes
  each engine stream once, keeps same-cell fills atomic (`ApplyPerpEvents`) and splits cross-cell
  fills into one idempotent `ApplyPerpPostings` per cell with a page-aligned cursor. Both sets run
  one tick loop per target behind a shared `--max-inflight` semaphore (default 256) so a target in
  its unbound grace cannot stall the chunk; router pages honor `--page-limit` up to 1,000, cells
  apply with bounded `--cell-concurrency` (default 16), and
  `bindings_page:<after>:<limit>` carries the replicated binding watermark for local-map pruning.
  `ApplyPerpEvents` stores `Arc<Vec<PerpEvent>>` (same postcard sequence shape).
  The perp-ledger binary can bootstrap instruments from the mounted `--bootstrap-instruments` JSON on the elected leader, and the Kubernetes `PerpLedgerService` CRD renders that ConfigMap plus the perp workers. `perp-ledger --status-addr` (env `PERP_STATUS_ADDR`) serves read-only `/health`, `/ready` and `/metrics` (Raft/state/submit/await counters, pending outbox/leases, funding/insurance/liquidation/bridge gauges, and `perp_read_budget_*`); every perp read RPC admits through a per-cell weighted read budget (`--max-inflight-reads` default 256, `--max-inflight-read-units` default 4096, `--read-units-per-sec` default 100000, rendered from `PerpLedgerService.spec.readBudget`) returning `RESOURCE_EXHAUSTED` + `retry-after-ms` over limit (the BFF maps it to `429 perp_read_budget`); read pages use derived indexes (`bindings_page` seeks, triggerable mass-crossing falls back to a lazy bounded page, bridge complete/failed/all merge creation-ordered indexes, console order/position pages use derived indexes). The renderer adds the status container port, HTTP probes, scrape annotations and the observability NetworkPolicy rule, and every perp binary drains on SIGTERM as well as SIGINT. Metrics are scraped by the `match-perp-ledger` job and shown on the lab Grafana dashboard. The V1 MVP launcher is `scripts/demo-perp-mvp.sh`: it starts the spot ledger, perp
  ledger, BTC/USDT engine, dispatcher, ingestor, bridge and demo BFF, seeds users 1/2,
  and exposes wallet deposit/withdraw + perp positions in the order desk; the mark worker runs
  on `127.0.0.1:27700`, the funding/liquidator workers run alongside it and the target carries
  `perpMarkAddr`; `MVP_SMOKE=1`
  runs the full spot→bridge→order→position→withdraw flow and exits. `perp-cli` configures
  the demo instrument, reads accounts/positions and administers the Raft membership
  (`add-learner`/`change-membership`/`transfer-leader`). See `docs/perp/PERPETUAL_MVP.md`.
  `scripts/demo-local-mvp.sh` is the no-Kubernetes single-node spot+perp stack: one spot
  symbol and one perp symbol, single-voter ledgers and engines, optional market data and
  terminal; `--smoke` runs `scripts/local-stack-smoke.py`. Ports and the walkthrough are in
  `docs/RUNBOOK.md#bare-metal-single-node-demo-no-orbstack`.
  `scripts/spot-sim.py` is the spot order-flow simulator: a post-only ladder at a
  fixed `--price` reference plus alternating market buys/sells (spot cannot go
  short); `scripts/perp-sim.py` is the perpetual counterpart: it keeps a
  two-sided maker ladder around the live mark (`--levels`/`--step`) and sends
  market orders from a taker user to create positions; `scripts/options-sim.py`
  is the options counterpart: it quotes a jittered, drifting post-only ladder
  around the pricer `/options/v1/mark`, cycles the taker's inventory up to
  `--max-position` and back down with IOC buys and reduce-only sells, and tops
  up options collateral from spot. `--target` accepts a BFF target id, the
  contract symbol or a strike alias; `--maker-only` quotes without trades.
  `--dry-run --once` previews any of them; all three are documented in the
  RUNBOOK bare-metal demo.
  `target_scale.rs` covers 1,000 targets and `tests/perp_router.rs` covers a two-cell split,
  duplicate-posting skip, amend re-binding and unbound/expired-cursor close-only; `perp_bridge.rs`
  proves the spot escrow round trip, crash recovery after each spot leg, duplicate-safe completion
  and the under-backed risk gate. Perp intents accept matching base-quantity limit and market engine
  orders (market intents carry a reference price for the hold); base volume is enforced, reduce-only
  closes/reduces without new initial margin and refuses a flip, stop/quote-volume/iceberg shapes are
  rejected with clear API errors before the dispatcher, and a price/volume outside the instrument
  `price_tick`/`qty_step` is refused with `400` before a hold or intent (the ticket applies the same
  check, so the engine's `invalid_order` rejection is not the first feedback). The BFF wallet
  transfer and positions panel are part of the V1 MVP; conditional entry is landed. `GetUserState` returns
  account, positions, conditionals, transfers, mark and risk under one state lock; the conditional
  and bridge-transfer indexes are per-user and newest-first, and the BFF caches one view per user
  for its 1 s poll. `/state` carries the same conditionals/transfers, so the terminal polls only
  state plus assets instead of duplicating the perp endpoints. The `Read` JSON surface also exposes
  `hold:<hold_id>` (the live remaining order hold, used by the BFF's `amended_hold` so a partial
  fill cannot inflate a requote hold) and adds `risk`, `instrument_risk`, `liquidations`,
  `funding`, `funding_sweep`, `insurance`, `conditional`, `decision`, `triggerable`, `target`,
  `bindings`, `bindings_page`, `posting`, `bridge`, `bridges:user:<user>:<limit>`, `bridge_stats`,
  `bridge_liability`, `bridge_backing` and lease
  stats. It deliberately does not yet run the live mark-trigger worker (waits for `#46c`), execute
  liquidation/ADL or render the control-plane CRD. The spot ledger image/wire/snapshot is
  untouched; the bridge uses only its existing `Deposit`/`Withdraw` commands. Run `cargo test`, `cargo clippy --all-targets
  -- -D warnings`, `cargo fmt --all -- --check` and `cargo bench --bench positions` from
  `perp_ledger/`; the crate is outside the root workspace and is CI-checked. The API keeps the
  `LedgerApi` service name for now (package `matchengine.perp.v1`); reads are JSON and writes are
  versioned postcard.
- Build and run one node: `cargo run --bin matchengine-raft -- --id 1 --http-addr 127.0.0.1:21001`
  - The HTTP API stays on `--http-addr`; Raft peer RPCs are gRPC on the same host at `port + 1000`. There is no `--transport` switch. The binary installs SIGTERM/SIGINT handlers and drains through `MatchEngineNode::run_until`; this matters in containers-mode pods, where the engine is PID 1 and would otherwise ignore SIGTERM until the grace period expires.
  - `--data-dir` (env `RAFT_DATA_DIR`, default `/tmp/matchengine-raft`) and `--instance-prefix` (env `RAFT_INSTANCE_PREFIX`, default `matchengine`) place durable state in `<data-dir>/<prefix>-<id>/{log,snapshot}`. `--id-offset` (env `RAFT_ID_OFFSET`, default 0) adds to `--id` for both the Raft node ID and the data-directory suffix; migration shadows use a non-overlapping range.
  - `--match-event-log <file>` (env `MATCH_EVENT_LOG`) appends every applied fill/rest/cancel to a JSONL file. Debug aid only: node-local, not replicated, duplicates lines when the log is replayed after a restart. The durable feed is the replicated event log served by `/events`; `--max-events` (env `MAX_EVENTS`, default 262144) bounds it.
  - `--market-data-log <file>` (env `MARKET_DATA_LOG`) enables the deterministic market-data feed (`src/market_data/`) and appends its messages as JSONL. Leader-only by default; `--market-data-depth`, `--market-data-status-every`, `--market-data-bar-intervals-ms` and `--market-data-leader-only` tune it.
  - `--market-data-nats-url` (env `MARKET_DATA_NATS_URL`) plus `--market-data-nats-subject-prefix` (env `MARKET_DATA_NATS_SUBJECT_PREFIX`) select the direct NATS sink (`market-data-nats` feature); `--market-data-nats-stream-base` defaults to `2001`. Frames go to `<prefix>.<stream_id>` and snapshot requests use `<prefix>.snapshot.request`. NATS and Aeron are mutually exclusive; the process publishes only while it is the leader. The k8s renderer and `k8s_control_plane/deploy/nats.yaml` (three routed NATS pods with JetStream) are the reference deployment.
  - `RAFT_CORE_WORKERS` >0 runs OpenRaft on a dedicated multi-threaded runtime (`raft-worker`) with that many workers; unset or 0 keeps Raft on the shared runtime. HTTP, gRPC and the market-data feed stay on the main runtime.
  - `RAFT_WAL_FSYNC_MS` controls WAL fsync: unset = no fsync (default), `0` = fsync every append, `N > 0` = periodic fsync every N ms on a Tokio `wal-fsync` task (the blocking `sync_data` runs on `spawn_blocking`). Unset also sets `min_voters = 4` in the binary: `/init` and `/change-membership` reject fewer voters and writes return `503` until four voters exist. Demo scripts default `RAFT_WAL_FSYNC_MS=0` so their three-node/single-node setups remain valid.
  - `--max-wal-append-bytes` (env `MATCHENGINE_MAX_WAL_APPEND_BYTES`, default 8 MiB, `0` disables chunking) splits one OpenRaft apply batch into byte-bounded WAL writes under one disk lock and one fsync. Entries are never split; a failed chunk rolls the batch back and removes segments it created.
  - `--read-policy <local_lease|lease|read_index>` (env `MATCHENGINE_READ_POLICY`, default `local_lease`) controls leader-consistent reads. `local_lease` uses OpenRaft's caller-side lease cache (`enable_local_lease_read`/`get_local_read_linearizer`) before the core lease path; `lease` keeps the core path; both fall back to `ReadIndex` when the lease is stale and require bounded clock drift; `read_index` forces a fresh quorum round. `/read` stays local.
  - `--max-inflight-writes <N>` (env `MATCHENGINE_MAX_INFLIGHT_WRITES`, default 1024) caps concurrent JSON and gRPC writes per node; excess requests get `429`/`RESOURCE_EXHAUSTED`, and `0` disables rejection. `512` is the tighter-tail setting. `GET /admission/status` reports limit, in-flight, peak, admitted and rejected counters. `--max-inflight-event-waits <N>` (env `MATCHENGINE_MAX_INFLIGHT_EVENT_WAITS`, default 1024, `0` disables) separately bounds concurrent `/events` long-polls; excess waiters get `429`, while a non-waiting page (`wait_ms=0`) never takes the slot and keeps flowing. `GET /events/admission` reports the long-poll counters.
  - Production profile: no fsync plus at least four voters for maximum throughput, or `RAFT_WAL_FSYNC_MS=0` for durable writes; keep the OpenRaft `300/1/0` defaults, shared runtime and default build profile; use `/write_batch` at 32-128 orders; the server enforces 1,024 in-flight `/write`/`/write_batch` requests by default (`512` for a tighter tail, `0` disables); local-lease reads are the default, so set `read_index` when clocks are not bounded. See `docs/PERFORMANCE.md#production-configuration-decisions-2026-11-08`.
  - `--async-wal` (env `MATCHENGINE_ASYNC_WAL`) enables the prototype async WAL. It requires `--features async-wal` and `RAFT_WAL_FSYNC_MS=0`; off by default.
CI (`.github/workflows/ci.yml`) runs `cargo fmt --all -- --check` (and the `match_engine/fuzz/` crate's fmt check), `cargo fmt --manifest-path shared/Cargo.toml --all -- --check`, `cargo clippy --manifest-path shared/Cargo.toml --workspace --all-targets --locked -- -D warnings`, `cargo test --manifest-path shared/Cargo.toml --workspace --locked`, `cargo clippy --all-targets -- -D warnings` and `cargo test` on push/PR, plus an `async-wal` job (feature Clippy and crash-recovery tests), a `profiling` job (feature Clippy and the `/metrics` runtime-stats test), a `bench-regression` job (`apply_path --check`, `book_replay --check`, `replay_mix --check`), the standalone `order_system/` crate's fmt, Clippy and `--locked` test run, perp/options/market-data fmt, Clippy and `--locked` tests, a dedicated `k8s-control-plane` job for `k8s_control_plane/` (fmt, Clippy and `--locked` tests), and an `msrv` job that runs `cargo check --all-targets --locked` on Rust 1.89 for the shared workspace, the engine and control-plane crates to enforce `rust-version`. The `check` job also runs `python3 scripts/check-pins.py`, which fails an unpinned `uses:` or Dockerfile `FROM` and requires top-level `contents: read`; every action is a 40-hex SHA and every base image is a manifest digest. It also runs `python3 scripts/check-docs.py`, which derives the CRD totals, wire/snapshot versions and BFF route list from `deploy/crds.yaml`, the crate constants and the Actix route attributes, then fails when the English/Chinese READMEs, `AGENTS.md`, the control-plane docs, the version badges or `docs/API_REFERENCE.md` drift from them. `.github/workflows/security.yml` runs `cargo audit` over all nine lockfiles (including `match_engine/fuzz` and `shared/Cargo.lock`) nightly/on lockfile changes and uploads one SPDX 2.3 SBOM per lockfile from `cargo sbom` as a 90-day artifact. `actix-web` disables its default `http2`/`cookies` features so h2 0.3 and cookie 0.16 leave the lockfiles (gRPC keeps h2 0.4), and `kube` is rustls-only; RUSTSEC-2026-0600 remains a documented ignore in `k8s_control_plane/.cargo/audit.toml` until kube 5.2+ can be used above the Rust 1.89 MSRV. `.github/workflows/bench-linux.yml` is a manual `Linux benchmark` workflow for the pinned-core short and sustained `e2e` pass. `Cargo.lock` is tracked (do not add it back to `.gitignore`).
- `cargo test` runs everything (a single integration target, `cluster`, ~10s once built). Focus it with `cargo test --test cluster`. The feature-gated async WAL tests run with `cargo test --features async-wal --test cluster async_wal`.
  - `cargo +nightly fuzz build` builds the separate `match_engine/fuzz/` cargo-fuzz crate (`order_book`, `wal_decode`, `snapshot_decode`, `wire_decode`); `.github/workflows/fuzz.yml` builds it nightly and runs a short smoke pass. The fuzz crate is outside the engine workspace so stable `cargo test` and clippy do not compile libFuzzer.
  - `cargo bench --bench matchengine` runs the order-book micro-benchmarks (no framework, prints best-of-5 per-round times).
  - `cargo bench --bench book_replay` exercises `OrderBook` directly with deep sweeps, deep cancels and BBO-advance/query cases; no HTTP, Raft, WAL or feed. `benches/bench_support` clones before the timer and drops after it, and every case reports best-of-5 plus warm p50/p99 and an interleaved cold pass (64 MiB eviction sweep). `--check` enforces the loose warm p50/p99 CI bounds from `docs/PERFORMANCE.md`; cold passes stay informational. Results live in `docs/PERFORMANCE.md`.
  - `cargo bench --bench replay_mix` replays a deterministic 100,000-operation add/cancel/amend/stop/iceberg/taker fixture with maker/taker fees through `OrderBook` directly; it reports whole-replay warm/cold p50/p99 and per-operation p50/p99/max by kind. `--check` enforces the loose whole-replay warm p50/p99 CI bounds. Results live in `docs/PERFORMANCE.md`.
  - `cargo bench --bench e2e` starts a single node (127.0.0.1:24002 on the default multi-thread runtime) and measures HTTP submit → Raft commit → apply → response, including a `/write_batch` sweep at 1/8/32/64/128 orders per entry plus concurrent batches; pass `-- current` or `-- both` to compare the main runtime flavor (OpenRaft stays on whichever runtime `RAFT_CORE_WORKERS` selects), `RAFT_WAL_FSYNC_MS` to select the WAL fsync mode for the benchmark, `MATCHENGINE_ASYNC_WAL=1` with `--features async-wal` and `RAFT_WAL_FSYNC_MS=0` to select the prototype async WAL, and `--pin <cpu>` to pin the process on Linux (`sched_setaffinity`; macOS fails loudly because it has no core-pinning API). `--duration <seconds> --clients <n>` replaces the short suite with a sustained closed-loop write load (`--clients` defaults to 64 and requires `--duration`) and reports process CPU from `getrusage` plus one-second interval samples; add `--rate <requests/s>` for a fixed-rate open-loop schedule that reports scheduled-send, dispatch-lag and service percentiles. The node is in-process, so monitor the bench process, not a separately started binary. Results live in `docs/PERFORMANCE.md`.
  - `cargo bench --bench cluster_e2e -- --rounds 3` starts four in-process loopback voters (HTTP 25101-25104, gRPC 26101-26104), initializes all four, disables WAL fsync and measures leader-direct writes and batches over a fresh cluster each round. The client runs on a separate runtime. `--concurrency-only --clients 1,8,64,256,1024,4096` runs the concurrency sweep; `--preconnect` establishes one keep-alive connection per client before the timed burst; `--max-inflight-writes N` sets the admission gate for the run (0, the benchmark default, measures the unbounded path); `--max-payload-entries`, `--purge-batch-size`, `--api-batch-linger-ms` and `--snapshot-logs` expose one-factor OpenRaft sweeps. `RAFT_CORE_WORKERS` and `CARGO_PROFILE_BENCH_LTO`/`CARGO_PROFILE_BENCH_CODEGEN_UNITS` select the runtime and build-profile A/Bs. `--help` prints the flags plus flamegraph/tokio-console guidance. `--features profiling` enables OpenRaft runtime histograms and makes the leader's `/metrics` include `runtime_stats`. Each round also prints the leader's `transport_metrics` (heartbeat/replication `AppendStream` counts and snapshot transfer time). Results live in `docs/PERFORMANCE.md`.
  - `cargo bench --bench read_e2e -- --policy read_index|lease|local_lease|both` starts the same four-node no-fsync cluster on a server runtime and runs local `/read`, `/linearizable_read`, follower `/follower_read` and `/events` from a separate client runtime at 1/64 readers (200 reads/reader for the follower hop), read-only and mixed with paced writes. The follower read uses one shared process-wide HTTP client for the per-read leader linearizer hop. Results live in `docs/PERFORMANCE.md`.
  - `cargo bench --bench storage` measures WAL append/read/reopen with real order payloads; `RAFT_WAL_FSYNC_MS` selects the fsync mode (unset = none, `0` = every append, `N` = periodic). `MATCHENGINE_ASYNC_WAL=1` with `--features async-wal` and `RAFT_WAL_FSYNC_MS=0` runs the prototype async path. Results live in `docs/PERFORMANCE.md`.
  - `cargo bench --bench p0_bench -- duplicate|read|snapshot` measures the P0 state-machine optimizations: duplicate retry scan, large reads under write load, and snapshot under write load.
  - `cargo bench --bench apply_path` drives `StateMachineStore::apply` directly with a counting global allocator and reports heap allocations/bytes per applied entry for blank, rest, cancel, fill and 128-request batch workloads. `--check` enforces exact allocation-count ceilings (fewer passes, more fails) plus a small requested-bytes allowance; the `bench-regression` CI job runs it. After the 2026-11-10 inline response change the single-event rows are 3.17/3.00/4.00 allocs/entry (rest/cancel/fill) and batch rest is 3.19. Results live in `docs/PERFORMANCE.md`.
  - `tests/cluster/test_snapshot.rs` forces a snapshot, purges the log, and checks that a joining learner installs the snapshot over gRPC, including the retained event window; a second case disables the log-count policy and proves the 30-minute timer path writes `snapshot/current.snap`.
  - `tests/cluster/test_storage.rs` covers the WAL and snapshot formats directly, including byte-capped chunked appends with mid-batch rotation and failure rollback, staged snapshot validation/cleanup, and a 20k-record multi-segment reopen; `tests/cluster/test_restart.rs` boots a node, stops it, and proves recovery via log replay and via snapshot + newer WAL tail (including events and dedupe), plus 2k-order large-log replay and a multi-chunk (~120 KB) snapshot boot. `tests/cluster/test_membership.rs` kills the elected leader and proves a remaining voter keeps the committed book and accepts writes, and adds a learner after writes to prove it catches up from the live log before promotion. `tests/cluster/test_late_join.rs` gives a node a stale snapshot/WAL, removes it, advances the cluster while the leader purges the log, then re-adds it as a learner and verifies it catches up from live members; a second case keeps the node in the three-voter membership while it is down (so the leader retains progress for that id), reads the stopped node's persisted WAL to observe the index lag against the leader's commit, then restarts the same id on the same snapshot/WAL and proves it closes the lag and still commits writes when a third voter is stopped.
  - `tests/cluster/test_match_results.rs` boots a node with the file sink and checks rest/fill/cancel events in log order (port 21301, gRPC 22301); a second test on 21302 exercises a stop trigger, GTD expiry and the new `/read` keys.
  - `tests/cluster/test_exactness.rs` proves 18-fractional-digit prices/quantities survive `/write`, `/read`, `/events`, the JSONL market-data feed, snapshot v11 and a restart (port 21701, gRPC 22701).
  - `tests/cluster/test_symbols.rs` runs the leader-side gateway guard (wrong-symbol `Place`/`Cancel`/`Amend` and batches return `400` before Raft with no sequence/book change, while a configure-and-place batch still works), configures the process symbol/precision, rejects over-precision orders, locks the configuration once trading starts, proves it survives snapshot restart, and covers the `provision_symbol`/`wait_for_pretrade_ready` helpers plus `/pretrade/status` (ports 21801-21803, gRPC 22801-22803).
  - `tests/cluster/test_feature_matrix.rs` sends one order of every advertised type through `/write` and asserts the event kinds, follows rest → amend → partial fill → cancel plus expiry/stop lifecycles, checks parked-stop and iceberg amendments, checks malformed bodies/unknown read keys, and covers the schema-v11 market-to-limit/trailing/peg/STP paths (ports 21909-21911, 21936 and 21937, gRPC 22909-22911/22936/22937).
  - `tests/cluster/test_client.rs` covers typed no-leader/HTTP edge errors, retry/backoff after a dropped connection, forwarding to the new leader after failover, and an idempotent write retried through the new leader without duplication (ports 21912-21917, gRPC 22912-22917).
  - `tests/cluster/test_failure.rs` covers fail-stop when the Raft core stops, injected WAL `ENOSPC`/`EIO`, SIGKILL during a write stream, SIGKILL during a learner snapshot install, and a four-voter no-fsync leader kill with a truncated unsynced WAL tail (ports 21918-21923 and 21926-21929, gRPC 22918-22923/22926-22929). The WAL cases use the debug-only one-shot `LogStore::inject_append_error` hook; the snapshot case uses a debug-only chunk delay in the gRPC server; the SIGKILL and four-voter cases spawn the real binary.
  - `tests/cluster/test_fees.rs` proves maker/taker fee rates produce exact fill fees in `/write`, `/events`, the file sink and the market-data feed, and survive snapshot restart (port 21901, gRPC 22901).
  - `tests/cluster/test_fee_assets.rs` configures ETF/fiat QQQ/USD and crypto/stablecoin BTC/USDT symbols, enforces tick/lot increments, quotes limit orders in quote volume and proves quote-asset and received-asset fee deduction in `/write` and `/events` (ports 21902 and 21924, gRPC 22902 and 22924).
  - `tests/cluster/test_batch_write.rs` applies two requests in one Raft entry and checks per-item sequences, continuous event ordinals and empty/nested/oversized/duplicate-id rejection (port 21904, gRPC 22904).
  - `tests/cluster/test_request_limits.rs` sends oversized bodies, malformed JSON, invalid/oversized `client_order_id`s, oversized `/read` keys and out-of-range `/events` pages and proves they fail with `400`/`413` before Raft changes the book (port 21903, gRPC 22903).
  - `tests/cluster/test_health.rs` proves `/health` reports the gRPC listener, leadership and WAL/state-machine state, that `/ready` is `503` before initialization and `200` after a leader is elected, that `/pretrade/status` reports symbol/lock/book readiness reasons, and that `/metrics` exposes the flattened Raft metrics plus `data_metrics`/`server_metrics`/`transport_metrics` (port 21905 and 21935, gRPC 22905/22935; `runtime_stats` is non-null only with `--features profiling`).
  - `tests/cluster/test_admission.rs` proves the per-node write admission limit rejects excess `/write` requests with `429`, `/admission/status` counts admitted, rejected, in-flight and peak, and every admitted request is applied (port 21933, gRPC 22933). `test_events.rs` holds the `/events` long-poll admission test (port 21308): with a limit of one, a second long-poll gets `429`, a non-waiting page still returns `200`, and the admitted wait finishes normally.
  - `tests/cluster/test_read_policy.rs` proves default local-lease reads and explicit `local_lease`/`read_index` reads serve `/linearizable_read` and `/events`, local `/read` bypasses the policy, a follower read fetches a leader linearizer through the shared client, and `GET /read-policy/status` reports lease/ReadIndex counters (ports 21930, 21932, 21938 and 21939, gRPC 22930/22932/22938/22939).
  - `tests/cluster/test_async_wal.rs` (feature `async-wal`) proves a node commits and reopens with the async WAL path; `test_storage::async_wal_defers_io_flushed_and_recovers_a_lost_tail` proves the callback gate and lost-tail recovery. The test uses port 21931 (gRPC 22931).
  - `tests/cluster/test_console.rs` starts a three-node cluster, checks the embedded console assets and stable node/cluster APIs, rejects unsafe actions, exercises the purge-log snapshot boundary and leader-only runtime-config guard, and transfers leadership through the console action (ports 21906-21908, gRPC 22906-22908).
  - Every integration test allocates a unique temp data dir (`tests/cluster/common.rs`); never point tests at the default `/tmp/matchengine-raft` or a second run will inherit the first run's membership.
- First build is a normal crates.io download + compile; `openraft` 0.10.2 is a regular version dependency (it used to be a git pin, which cost ~7 min of checkout/build). The build script vendors `protoc` via `protoc-bin-vendored`, so no system protobuf compiler is needed.
- Cluster walkthrough over HTTP: `./scripts/test-cluster.sh` (builds, starts a 4-node cluster by default, initialises it, adds learners, changes membership, places resting orders and reads the book back from every node). `--nodes N`, `--base-port`, `--data-dir`, `--log-dir`, `--binary`, `--release`, `--build`/`--no-build`, `--fresh`, `--keep`, `--orders`, `--wait` and `--fsync`/`--no-fsync` control it; `stop` and `status` manage a kept cluster. It uses `/tmp/matchengine-raft-test-cluster` and clears it on start unless `RAFT_DATA_DIR`/`--data-dir` is set. `./scripts/open-cluster.sh` delegates to it with `--keep` in `/tmp/matchengine-raft-open-cluster`.
- Linux container lab: `./scripts/orbstack-cluster.sh` runs four fixed-IP containers on OrbStack Free (personal/non-commercial) from `match_engine/docker/linux.Dockerfile`; `start`, `stop`, `status`, `partition`, `heal`, `cargo` and `linux-check` mirror the local cluster workflow, with `172.30.0.11-14:21001` defaults and iptables-based partitions. `linux-check` runs the full Linux `cargo test`, async-WAL cluster tests, `apply_path --check` and pinned e2e in both fsync modes. The containers share OrbStack's kernel and are not four independent kernels; use `docs/ORBSTACK_LAB.md` for the multi-host/Aeron caveats.
- Linux Aeron validation: `./scripts/aeron-linux-lab.sh [all|ipc|multicast]` runs the external-driver IPC and three-driver loopback-multicast checks in an OrbStack x86_64 builder container; `market_data_system/src/bin/aeron_driver.rs` is the supervised `aeronmd`-style driver. The rusteron 0.2.13 precompiled Linux libs are x86_64-only. The checked-in Dockerfiles now support a native Linux **arm64** source build (CMake 3.31 via pip, `rustup component add rustfmt`, no `aeron-precompiled`); the `aeron-precompiled` Cargo feature keeps the fast prebuilt path for macOS and Linux x86_64. Results and the multi-host-fabric caveat are in `market_data_system/README.md`.
- `./scripts/test.sh <cmd> [node]` is the manual harness: `start-node`, `build-cluster`, `change-membership`, `metrics`, `place-order`, `get-seq`, `kill-node`, `kill`, `clean`. Node arguments default to 1 where it makes sense.
- No rustfmt/clippy config and no Makefile; CI gates push/PR with `cargo fmt --all -- --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`.

## Where things are wired

- The shared Rust libraries live in `shared/` (own Cargo workspace and `Cargo.lock`):
  `matchengine-service` (`shared/service/`) owns the Kubernetes `Lease` client/manager (shared by the
  ledger ingestor and market-data history writer), `now_ms`, SIGINT/SIGTERM `shutdown_signal`,
  `shutdown_signal_io` and the Origin/action-header guard; `matchengine-ledger-kit`
  (`shared/ledger-kit/`) owns versioned postcard wire framing, the three unchanged Raft proto
  packages and generic Raft gRPC transport/network/channel profiles, the submit coalescer and group
  commit, redirect helpers, the generic collateral-bridge worker state machine/CLI helpers and the snapshot
  timer helper. Ledger/product command/response types, wire versions and snapshots stay local;
  each ledger implements the small product hooks (`SubmitCommand`/`SubmitResponse`,
  `BridgeProductClient`), and `ledger` implements `SpotBridgeClient` once for both risk ledgers.
  Service images build from the repository root and copy `shared/` alongside `match_engine/` and
  the service directories (`scripts/publish-images.sh` and the Dockerfiles). The quickstart images
  all build from `docker/orbstack.Dockerfile` with per-image targets and one shared `rust_builder`
  stage in one `docker buildx bake --load` solve (BuildKit cache mounts, preloaded pinned base
  images), so all Linux binaries compile once and the remaining image targets only add runtime
  layers; product-specific Dockerfiles remain for alternate profiles. `dispatch.rs`,
  `client.rs`, `api.rs`, `status.rs`, console assets, snapshot framing and test harnesses remain
  product-local; the generic client/dispatch/console/testkit/root-workspace follow-ups are listed in
  `docs/SHARED_COMPONENTS.md` and `docs/CODEBASE_CONSOLIDATION_AUDIT.md`.
- `build_match_engine_node()` in `src/lib.rs` is the only composition point: it opens `LogStore`/`StateMachineStore` from a `StorageConfig`, creates the Raft config, `GrpcNetworkFactory`, binds the gRPC listener, starts the tonic server and registers every actix route. When `RAFT_CORE_WORKERS` is positive it builds Raft with `Raft::build` and runs it on a dedicated multi-threaded runtime (`RaftThread`, that many workers); otherwise it uses `Raft::new` on the shared runtime. It returns a `MatchEngineNode` whose `run()` waits for shutdown and whose `shutdown()` stops HTTP, gRPC, Raft and the dedicated runtime cleanly (needed before reopening the same storage).
- The binary runs on a multi-threaded Tokio runtime (`#[tokio::main(flavor = "multi_thread")]` in `src/main.rs`); Actix HTTP workers are separate threads. With `RAFT_CORE_WORKERS` >0, OpenRaft's RaftCore and state-machine worker run on the dedicated `raft-worker` runtime, so `apply` no longer competes with HTTP/gRPC/feed tasks, though it can still migrate between the dedicated workers; unset or 0 keeps the shared-runtime behavior. `spawn_blocking` is reserved for WAL/snapshot/file-sink I/O and startup recovery: `LogStore::open` and `StateMachineStore::open` run there, `FileLogSink` opts into `spawn_blocking` via `MatchResultSink::is_blocking`, and `JsonlSink` uses a Tokio writer task over `tokio::fs`. See the thread/task audit in `docs/PERFORMANCE.md`.
- Match-result processing is pluggable: `src/match_result/mod.rs` defines `MatchEvent`/`EventId` and the `MatchResultSink` trait (`NoopSink`, `MemorySink`, `FileLogSink`). `build_match_engine_node` installs `NoopSink`, or a `FileLogSink` when `StorageConfig::match_event_log` is set, via `StateMachineStore::open_with_sinks_and_retention`. `apply` derives events from the entry alone, appends them to the replicated event window, returns the first 512 in `/write`, and collects sink/tap work in `PendingPublish`; the state-machine lock is acquired per entry and the sink/tap publishing runs after it is released. The per-entry event buffer, publish list and one response event are inline `SmallVec`s for the common small case (a large sweep or multi-event response spills to the heap), and fills/rests are written directly into that buffer. Sink errors are logged and never fail the apply. `POST /events` serves the window with an `(log_index, ordinal)` cursor; `GET /events/status` reports retention. `Place { client_order_id }` dedupes retries through a fixed 262144-record map (`MAX_SUBMISSIONS`), kept independent of `--max-events` so retry resolution cannot diverge across nodes. A `Cancel`/`Amend` key that does not match a resting order consumes one sequence and publishes `Rejected` with `order_not_found`; `Order.id` is client metadata, the book key is `(side, price, sequence)` (parked stop `(side, sequence)`), and `Place.client_order_id` and `Cancel`/`Amend.client_request_id` are bounded keys in one shared dedupe namespace; an unkeyed retry is not deduped.
- `MatchEngineRequest::Batch { requests }` applies 1–128 non-nested requests in one entry (one WAL append/fsync): sub-requests run in order, each keeps its own sequence/response under `MatchEngineResponse.batch`, and event ordinals continue across the whole entry. `/write_batch` takes a bare JSON array; empty, nested, oversized and duplicate-`client_order_id` batches are rejected at the edge.
- `start_match_engine_node_with_config()` and `start_match_engine_node_with_storage()` are thin build+run wrappers for the binary, tests and benchmarks.
- Actual HTTP routes: `/init`, `/add-learner`, `/change-membership`, `GET /metrics`, `/get_linearizer`, `GET /read-policy/status`, `/write`, `/write_batch`, `/read`, `/linearizable_read`, `/follower_read`, `POST /events`, `GET /events/status`, `GET /admission/status`, `GET /health`, `GET /ready`, `GET /pretrade/status`, `/console`, `/console/`, `/console/api/node`, `/console/api/cluster`, `/console/api/actions`, `/console/api/actions/transfer-leader`, `/console/api/actions/elect`, `/console/api/actions/snapshot`, `/console/api/actions/purge-log`, `/console/api/actions/runtime-config`. Raft RPCs and the trusted-service `MatchEngineApi` (`Write`, `Read`, `ReadLinearizable`, `GetLinearizer`, `Events`, `EventsStatus`, `NodeStatus`) and `EventService.StreamEvents` are gRPC-only; there are no HTTP `/append`, `/vote` or `/snapshot` routes. Set `MATCHENGINE_HTTP_WRITES=0` to refuse order mutations on JSON `/write` and `/write_batch` (ConfigureSymbol remains for the operator); the order-system and clearing workers use the gRPC API. The control plane renders the same guard from `SymbolShard.spec.httpWrites: false`, and `tests/cluster/test_http_writes.rs` spawns the binary with the env guard to prove HTTP Place returns `403` while gRPC Place still commits.
- `/write` and `/write_batch` run a leader-side symbol guard before `client_write`: a `Place`/`Cancel`/`Amend` whose `symbol_id` differs from the applied `symbol_config` is rejected with `400`, so it costs no log entry, sequence or `rejected` event. Followers skip the guard so forwarding still works; requests after a `ConfigureSymbol` in the same batch are left to the state machine, which still re-checks the symbol.
- Leader-consistent reads default to `LocalLease` (`src/network/read_policy.rs`). `/linearizable_read`, `/events`, gRPC `StreamEvents`, gRPC `ReadLinearizable` and `/get_linearizer` use OpenRaft's caller-side lease cache before the core `ReadPolicy::LeaseRead` path and fall back to `ReadIndex` when the lease is stale; `--read-policy read_index` (env `MATCHENGINE_READ_POLICY=read_index`) forces a fresh quorum round. `local_lease` measured 11-36% higher read throughput and ~40% lower 64-reader p50/p99 on the 4-node benchmark; the core `lease` mode remains available for comparison. A follower `ReadLinearizable`/`StreamEvents` call fetches a fresh leader linearizer over gRPC (`src/network/grpc/linearizer.rs`) and waits for local apply; `/follower_read` keeps its per-read HTTP hop and shared client. Neither caches linearizers. `GET /read-policy/status` reports per-path lease/fallback counters. Lease reads require bounded clock drift; `/read` and gRPC `Read` remain local, with `min_applied_index` as an optional apply barrier. The order BFF prefers a non-leader member for periodic reads and passes its last write log index; post-write reads fall back to the leader on a barrier timeout.
- `src/client.rs` is the leader-aware HTTP client. `ClientConfig` sets the request timeout, transient retries and forward retries with exponential backoff; `ClientError` distinguishes HTTP edge rejections (`Api`), no known leader, timeouts, decode failures and Raft transport errors. `provision_symbol` validates and applies `ConfigureSymbol`, refuses a locked/non-empty engine, and verifies the applied config; `wait_for_pretrade_ready` polls `GET /pretrade/status` until healthy/recovered/unlocked/empty or the timeout. Transient retries are at-least-once; set `client_order_id` on writes that must not duplicate. `tests/cluster/test_client.rs` covers typed no-leader/API errors, retry after a dropped connection and forwarding after leader failover.
- `src/network/health.rs` serves `GET /health` (liveness: gRPC listener flag, Raft running state, WAL and state-machine frontier), `GET /ready` (healthy plus a known cluster leader), and `GET /pretrade/status` (the same health view plus the applied symbol config, lock/empty-book state and readiness reasons). `MatchEngineApp` carries the `LogStore` and a shared `GrpcListenerHealth` flag; the gRPC task clears the flag when its server future exits.
- `GET /metrics` (in `src/network/management.rs`) keeps the `RaftMetrics` fields flattened at the top level for existing clients and adds `data_metrics`, `server_metrics`, `transport_metrics` and `runtime_stats`. `src/network/grpc/metrics.rs` owns the process-local `TransportMetrics`: heartbeat/replication `AppendStream` sessions and requests plus snapshot send/receive count, bytes, average and max time. OpenRaft runtime histograms are compiled only with `--features profiling`; without it `runtime_stats` is `null`. The profiling feature is CI-checked and the histogram string is the compact `RuntimeStats { ... }` display.
- `src/network/console.rs` serves the embedded `/console/` WebUI and `/console/api/*`: a stable node snapshot (including `transport`), a server-side cluster aggregate (membership addresses only), and guarded transfer-leader/election/snapshot/purge-log/runtime-config actions. Actions require `X-Console-Action`, are serialized by one lock, and are logged with an optional detail. Graceful transfer uses the gRPC `TransferLeader` RPC. `purge-log` defaults to the current snapshot index, rejects indices above it and only affects the serving node; `runtime-config` toggles `tick`/`heartbeat`/`elect`/`pre_vote`, requires at least one field, and is refused on the leader.
- gRPC Raft service (`proto/raft.proto`, `src/network/grpc/`): `AppendEntries`, `Vote`, `PreVote`, `InstallSnapshot` (client-streaming chunks), `AppendStream` (bidirectional, used by `stream_append`) and `TransferLeader` (leadership handoff). Envelopes are protobuf; Raft payloads are `postcard`-encoded openraft types. On openraft 0.10.2 `Raft::append_entries` returns `AppendResult` and the stream yields `AppendResult`; both are not serde, so the server converts to `openraft_legacy::network_v1::AppendEntriesResponse` (unary) or `StreamAppendResult` (stream) and the leader converts back, reconstructing the acknowledged log id from the request. `InstallSnapshot` streams chunks into a `snapshot-staging-*` file under the snapshot directory with a running CRC and the `MAX_SNAPSHOT_BYTES` cap; `StateMachineStore::install_snapshot` verifies the staging file before the atomic durable write. The same listener serves `EventService.StreamEvents` for match-event streaming; its page payloads are **postcard**-encoded. Because `MatchEvent` uses `skip_serializing_if` for JSON, the stream encodes through an explicit positional wire mirror (`WireEventPage`, with `encode_event_page`/`decode_event_page` in `src/network/grpc/events.rs`) so every field is present on the wire. This is a breaking change from the former JSON pages; `POST /events` stays JSON.
- Pre-Vote is enabled (`default_raft_config` sets `enable_pre_vote: Some(true)`) and carried by the dedicated `PreVote` RPC: `src/network/grpc/server.rs` calls `Raft::pre_vote`, and the client implements `RaftNetworkV2::pre_vote`. openraft's default `pre_vote` grants unconditionally, so the RPC is required for the flag to have an effect. Mixed-version rolling upgrades are not supported: the Raft payloads and the follower-read linearizer payload are version-coupled, so upgrade every voter together and restart the cluster.
- Raft port convention: `BasicNode.addr` stays the HTTP API address, and the gRPC Raft transport lives at `raft_addr_from_http(addr)` = same host, port + `RAFT_PORT_OFFSET` (1000). `src/network/mod.rs` owns the derivation.
- `/init` takes a JSON array, so a single-node cluster must be initialised with `-d '[]'`. A bare POST or `-d '{}'` fails deserialization ("invalid type: map, expected a sequence"); all scripts now send `'[]'`.
- `examples/sled.rs` is a playground example (creates a local `my_db` sled dir, gitignored); `sled` is a dev-dependency, so it is not linked into the node binary.
- `cargo run --example dump_wal -- <node-dir|log-dir|segment.wal>` and `cargo run --example dump_snapshot -- <node-dir|snapshot-dir|current.snap>` print read-only, CRC-validated JSONL dumps of durable state. `read_wal_file` and `read_snapshot_file` are the public helpers behind them; `read_wal_bytes` and `read_snapshot_bytes` are the pure byte decoders the fuzz targets use.
- `cargo run --release --example replay_orders -- --orders orders.jsonl [--expected expected.jsonl]` starts an in-process node, replays orders in `/write_batch` batches, and compares the generated match-event JSONL (ignoring `node_id`/`log_index` unless `--strict-log-index`). `cargo run --release --example replay_orders_events -- ...` replays the same input and compares events read from the replicated `POST /events` API instead of the local sink; `--events-limit` controls paging.
- `./tests/replay/run-all.sh` runs the checked-in replay matrix. Each `tests/replay/<case>/` directory has `orders.jsonl`, `expected-events.jsonl`, `run.sh` and a scenario `README.md`; cases cover GTC, IOC, FOK, GTD, Day, market, post-only, iceberg, stop-market, stop-limit, amend, cancel, default-policy maker/taker fees, quote-asset fees, fee overflow and an overflow that leaves a base fee exact. Default HTTP ports are `24211`–`24226` (gRPC port +1000), one per case. `./tests/replay/run-all.sh events` runs the same cases through `replay_orders_events` and `POST /events` on one sequential address (`EVENTS_REPLAY_ADDR`, default 24202); `EVENTS_LIMIT` exercises pagination. Replay cases are manual and not part of `cargo test`.
- `./scripts/market-data-system.sh` builds the engine with `--features market-data-aeron` and the standalone market-data system at `market_data_system` with `--features aeron`, starts two engines with separate embedded Aeron media drivers (IPC): EUR/USD on `127.0.0.1:24801` and BTC/USDT on `127.0.0.1:24802`. One service on `127.0.0.1:24800` consumes both; `http://127.0.0.1:24800/` is a test page whose symbol dropdown switches topics with live `UNSUBSCRIBE`/`SUBSCRIBE` over a single WebSocket (no reconnect). The engine emits an idle STATUS heartbeat (`--market-data-aeron-heartbeat-ms`, default 1000) and subscribes to the stream-2010 snapshot-request path; the service sends a request when a depth subscriber joins with an empty/stale cache. For the driverless fallback, start each engine with `--market-data-log <file>` and run `cargo run --manifest-path market_data_system/Cargo.toml -- --market-data-log <file> --symbol eurusd:0:EUR:USD` (repeat the flag per symbol). The service also runs against multicast channels (`--aeron-channel 'aeron:udp?endpoint=...'`, repeat per symbol) with one instance per host, and against direct NATS (`--nats-url`, `--nats-subject-prefix` per symbol) with no media driver. `cargo bench --manifest-path market_data_system/Cargo.toml --bench ws_fanout -- --clients 64 --updates 5000 --rate 5000` reports WebSocket fan-out. `ws_soak` local mode seeds a depth snapshot and emits all four public stream kinds (`--payload mixed|bookTicker|trade|kline|depth-update|depth-snapshot|combined`, `--snapshot-levels`, `--slow-pause-ms`, `--read-deadline-ms`), counts/reconnects slow-consumer `1013` closes and exits cleanly at `--duration`; `scripts/market-data-soak.sh` exposes `PAYLOAD`, `SNAPSHOT_LEVELS`, `SLOW_PAUSE_MS`, `MAX_QUEUE_BYTES` and `EXPECT_SLOW_1013`. The 2026-12-15 local soak and B7/B8 evidence is in `docs/PERFORMANCE.md#local-soak-and-18b-large-frameslow-consumer-follow-ups-18a-2026-12-15`. rusteron is pinned to `=0.2.13` because `0.2.14+` uses an unstable `cold_path` API. Linux external-driver/multicast validation remains blocked on this macOS host; the runbook is in `market_data_system/README.md`.
- `trading_terminal/` is the Binance-style React trading terminal (Vite + TypeScript, arm64 image `matchengine-trading-terminal:arm64-v60`) rendered on OrbStack by the operator from a `TradingTerminal` CR at `http://terminal.match-eu-1.example/` (`k8s_control_plane/deploy/terminal.yaml` is a legacy fallback and is no longer in the production overlay). It is a pure frontend project — no Rust, never embedded in a crate — and a third client of the existing services. On first load it shows a mandatory GitHub star gate; the confirmation is a local `localStorage` acknowledgement because GitHub cannot verify a star without OAuth. It is a third client of the existing services: market data over the global service's Binance-style WS (`bookTicker`, `trade`, `depthSnapshot`+contiguous `depthUpdate`, `kline_1s/1m`, `status`) and order entry through the order-system BFF (`/api/v1/*` with `X-Demo-Action: submit`; legacy `/demo/api/*` alias). The client logic is ported from the two services' WebUIs (`feed.ts`/`book.ts` from the market-data page, `desk.ts` from the order desk); nginx (`nginx/default.conf.template`) is deployment plumbing only, proxying `/md/*` (market-data WS/history), the optional `/mdopt/*` options-cell feed, `/api/v1/*` (native BFF API; `/demo/api/*` legacy alias) and `/options/v1/*` same-origin with runtime-resolved upstreams (`DNS_UPSTREAM` = cluster DNS ClusterIP; variable `proxy_pass` does not read `/etc/resolv.conf`). The manifest adds a supplementary additive NetworkPolicy admitting terminal pods to the global marketdata pods (the rendered policy only admits gateway/observability/control-plane namespaces). The `TradingTerminal` CRD is integrated: the manager exposes `GET/POST /api/v1/trading-terminals`, a detail endpoint, `GET .../manifests`, `POST .../upgrade` and `GET /api/v1/images?tradingTerminal={name}`; the GUI has a fourth **trading terminal** view linking to the WebUI. The book ladder is two halves anchored on the spread (asks bottom-aligned above it, bids top-aligned below, equal flex shares) so the mid row stays centred on any panel height and a thin side leaves blank space instead of shifting it. The ladder, BBO, last-trade print and book sequence all come from the market-data WebSocket (`depthSnapshot`/`depthUpdate`/`bookTicker`/`trade`/`status`); the order-system BFF state is event-driven for the desk (native clean `/api/v1/*` routes; legacy `/demo/api/*` remains an alias; one initial read, one after each write or socket reconnect; open-order/account/position/risk updates arrive on `/api/v1/private/stream` and balances on the same socket, with no periodic `/api/v1/state` read and no per-event refresh; public book/trades stay on `/md/ws`), never a 1 Hz poll for book display. The perp Trade page mirrors Binance's contract header with mark/index, funding countdown, 24h change/high/low/USDT volume and replicated open interest, a dashed chart mark line that is included in the chart autoscale, and 1s/1m/5m/15m/1H/4H/1D chart intervals; the Positions tab adds ROE, a reduce-only **Close** and a TP/SL editor that places full-size mark conditionals, the ticket has a conditional (mark-trigger) mode plus margin balance/maintenance margin/margin ratio, the order book has a tick-based precision selector, the wallet adds funding/insurance/open-interest/margin-ratio/ADL-rank cards, and the conditional-orders tab lists and cancels TP/SL records. The header's **Trade / Wallet** switch opens a full Wallet page (account cards, spot ↔ perp **transfers** with `Max` and validation, durable transfer history with states/reasons, open positions and a shared asset-level balance table (deduped per account type so a shared ledger is not counted per symbol)); the selected perp account rides the desk stream when it is the active market, otherwise `/api/v1/private/assets`; the remaining spot/options accounts plus `/api/v1/wallet/transfers` and `/api/v1/perp/positions` poll every 3 s. The wallet strip and ticket `Avbl`/`Max` use `GET /api/v1/assets` (Binance-style `asset`/`free`/`locked`; the selected spot/perp target is pushed over `/api/v1/private/assets`, and REST is the fallback); a target without ledger enforcement reads its base/quote through the first ledger-enabled target's client and merges that target's pair into the response while the ticket still shows `ledger off` for that symbol. Perp targets (`product: "perpetual"`) switch the header to `PERP`/isolated, add 1–20x leverage, base-volume limit/market orders, a reduce-only toggle and a ledger-backed **Collateral bridge** (deposit/withdraw via `/api/v1/wallet/transfer`); a **Positions** tab reads `/api/v1/perp/positions` and shows side/size/entry/mark/uPnL/ROE/margin/liq; `/api/v1/state` also carries the replicated instrument risk (open interest) from `instrument_risk`. The shared terminal lists all three products from the global feed and the shared `orders` BFF: a **Spots / Perpetuals / Options / Wallet** page switch (with a product-filtered market menu) keeps one entry point at `terminal.match-eu-1.example`; the user id is selected once in the header. The **Options** page is chain-first: underlying/ATM-IV strip, expiry tabs, Around-ATM/strike filters, a windowed two-sided call/put chain (tradeable BFF targets only; 500 strikes with ~31 mounted rows and ATM auto-scroll), a mark/Greeks strip, Buy and Sell/Write limit ticket with TIF/post-only/reduce-only, margin mode/leverage, debounced `margin_quote`, account health, expiry payoff and durable 202 intent polling; the bottom panel merges per-contract positions and lists open orders, order history, exercise/settlement and collateral transfers. Close pre-fills the reduce-only opposite side and cancel writes a replicated intent. A **Chain / Chart & book** switch shows the selected contract's candles or a live underlying-price line sampled from the pricer mark, plus the contract book/tape and the `<underlying>@optionMarkPrice` stream over the terminal's single market-data WebSocket (`/md/ws`; `/mdopt/ws` remains only a fallback when the global feed does not cover options) or the public BFF `/eapi/v1/depth|trades` fallback; the selected chain row is patched from the live BBO. The ticket's **Add margin** panel deposits/withdraws USD through the options-ledger bridge (`POST /api/v1/wallet/transfer` options branch), and Positions computes per-position leverage plus the same Add margin action. Below 768 px a floating **Trade** button opens a bottom-sheet ticket. The page is deep-linkable (`?view=options&underlying=…&expiry=…&contract=…&tab=chart`); `/options/v1/overview` (first-paint/disconnected fallback for the ledger-wide account/position/order snapshot; the private stream pushes a full `SNAPSHOT` on connect/resync and then only changed sections as `OVERVIEW_PATCH` frames, which the page applies directly), `/options/v1/chain` only as a one-shot page-load seed for last/OI/volume (the static chain comes from the catalog; last/volume then arrive in `@optionMarkPrice`, OI on `@optionOpenInterest@<expiry>`; no poll), `/contract`, `/mark` and `/margin/quote` are the BFF reads; the page does not poll `/options/v1/state` or `/options/v1/orders` per contract, and the spot/perp desk poll is paused while the options view is active; `useDesk` refreshes target `phase`/`chain_revision`/`group` from the shared Binance-style exchangeInfo catalog on tab visibility and after a `target_closed` rejection (no dedicated phase endpoint or periodic poll), and the BFF/terminal share the risk-phase set (`""`, `trading`, `listed`, `ready`, `feed_pending`). The shared `/md/ws` also suspends the spot/perp base streams while options is active; option OI follows the displayed expiry, a contract switch swaps only the selected contract streams, and leaving options unsubscribes the option-mark/OI/contract streams and closes `/private/stream`, then resubscribes the active spot/perp symbol. A cross-tab `LiveTabProvider` is a 2 s localStorage **lease** (write `{id, at}`, read back, refresh, 6 s stale takeover; ordered by timestamp/tab id, plus visibility/focus/pointer/key claiming) so only one visible/interacted terminal tab is live even if a BroadcastChannel/storage message is missed. Background tabs release and disconnect both the public feed and the private socket, and a non-live options tab renders an inert placeholder. `MarketFeed` ignores a superseded socket's close/reconnect, the public feed debounces its live-tab disconnect by 250 ms so handover does not churn the socket, and `src/lib/socket.ts` defers `close()` on a CONNECTING socket until `open` (Chrome otherwise leaves it in CLOSING and holds the server connection). The options market fallback never opens a second global `/md/ws` (it uses REST until discovery catches up; only `/mdopt/ws` is a separate feed), and the options private hook cancels a stale listen-key connect after cleanup. `src/lib/socket.ts` also enforces one private socket per page: registering the desk/wallet/options socket closes the previous one, a superseded socket does not reconnect, and `pagehide`/hidden closes it (`data-private-sockets="1"` while open); `Chart`/`OptionsChart` guard every post-dispose series/time-scale call so a view switch cannot throw lightweight-charts' `Object is disposed`. The options header/chart consume the published `<underlying>@optionMarkPrice` stream from market data (`useOptionUnderlyingMark`); the BFF `/options/v1/mark` poll is only a fallback while that stream is unavailable. `src/components/options/` holds the page/chain/chart/ticket/payoff/bottom-tab components, `src/lib/options.ts`/`optionsMarket.ts` the API clients and `src/hooks/useOption*.ts` the chain/market/account/orders/portfolio/mark polls. Pending trade intents are polled through `/api/v1/orders/{id}` (spot/perp) or `/options/v1/orders/{id}` (options). `vite.config.ts` accepts `TERMINAL_MD_UPSTREAM`/`TERMINAL_MD_OPTIONS_UPSTREAM`/`TERMINAL_DESK_UPSTREAM` for the local stacks. The chart does **not** depend on `kline_*` frames: the engine only publishes a bar when a later fill lands in the same/newer window, so the terminal derives 1s/1m bars from the trade stream (`src/lib/bars.ts`) and lets a service bar overwrite the window it covers; `setData` on the merged series per flush avoids out-of-order updates. The market-data service replays its retained bars (up to 1000 per interval) on subscribe, so a cold load has history.
- `cargo run --manifest-path order_system/Cargo.toml -- --addr 127.0.0.1:24300 --engine 127.0.0.1:24301 --engine-id 1 [--ledger-addr 127.0.0.1:27000]` starts the standalone demo order desk. It is a separate crate/process under `order_system/`, talks to an already-running engine and (optionally) ledger over gRPC, and never modifies the engine binary. Without a ledger it keeps the legacy gRPC-engine path; with `--ledger-addr`/`ledgerAddr` the default is ledger-only entry: the BFF writes `PlaceIntent`/`CancelIntent`/`AmendIntent` and returns `202` with the intent status URL (`--order-wait-ms 0`, the default), the dispatcher performs the only engine write and binds/confirms, and ordered event application stays with the ledger ingestor; a positive `--order-wait-ms` opts into waiting for the bind; a rejected amend releases its delta, while a cancel stays pending until a terminal event. A base-volume spot order whose price/volume is not an exact multiple of the engine symbol's `price_tick`/`base_lot` is rejected with `400` before the ledger hold (single, batch and amend); the ticket applies the same check. `--order-entry inline` (or per-target `orderEntry`) is the migration fallback. It also estimates the order-system freeze and maker/taker settlement from the replicated symbol config and fee rates (`order_system/src/freeze.rs`); those figures are labelled demo estimates, not engine balances. `/api/v1/state` caches one bounded per-user snapshot (at most 200 orders and 200 stops) per depth for one second: the terminal sends `user_id`, the BFF reads `orderbook_orders_by_owner`/`orderbook_stops_by_owner` and recomputes that user's freeze, so one instance shields every engine from per-client polling without cloning the book. The cache holds at most 256 user/depth views; a write invalidates it. `/api/v1/private/assets?target=…&user_id=…` is the same-origin asset push socket: it sends the `AssetsState` snapshot on connect and then only on change, and one shared `AssetHub` poll per `(target,user)` fans the same changed frame out to every socket (the perp target uses the user-state cache), so N idle tabs cost one server-side read per adaptive interval rather than N; idle cadence backs off 1 s → 2 s → 4 s → 5 s and wakes immediately on a match event, with `/metrics` gauges for `order_private_asset_*` (polls/s, changed-frame ratio, subscribers), `order_private_event_*` and `order_private_socket_*`. `/api/v1/private/events?target=…` and `/api/v1/private/stream?target=…&user_id=…` share `EventHub` (one watcher per target): fresh connections start at the retained tail (a `resync` frame, not a replay), burst pages advance by `next_after`, and a reconnect cursor outside retention resyncs to the tail; `/api/v1/events` accepts `wait_ms` (≤1000) and remains the snapshot/fallback read. All desk and options private sockets share one `PrivateSocketLimiter` (`--private-ws-max-connections` default 8192, `--private-ws-max-connections-per-user` default 16; `429` per-user, `503` global, explicit `1013` slow-consumer close). For the socket's `user_id`, `EventHub` emits normalized Binance `executionReport` (spot) or `ORDER_TRADE_UPDATE` + `ACCOUNT_UPDATE` (perp) frames before the raw page; the terminal patches open orders/account/positions and the pushed mark/instrument/account risk fields from them and reads `/api/v1/state` only on session start, writes and reconnects. Perp terminal orders remain resolvable for projection through the retained router binding `Read` key `binding:<target>:<sequence>` (JSON-safe `RouterBindingView` with a string `order_id`; `PerpLedgerClient` decodes it back and `order_for_sequence` retries briefly for a just-bound sequence so Fills & events resolves both maker and taker sides). The options listen-key `/private/stream` is the only private socket on the options view (mutually exclusive with the desk stream); its connect `SNAPSHOT` carries a 50-order recent window (older history loads from `/options/v1/orders` on demand), its `OVERVIEW_PATCH` has a 4,096-byte single-order regression ceiling, and normal dispatch updates use per-contract `GetUserState` + batched `GetOrders` with a full `user_overview_after` fallback only on a gap/reconnect. The legacy all-user view uses the all-user page. A target with `perpLedgerAddr` is a real isolated-margin perp target: the BFF reserves `PlacePerpIntent`/cancel/amend on the perp ledger, the dispatcher is the sole engine writer, the ingestor applies fills, and the ticket exposes leverage, base-volume limit/market orders, reduce-only closes, the collateral bridge and a positions panel; the ledger-only path is the default and the legacy inline/demo overlay remains only for a perp target without a perp ledger. The ticket also still models leverage/notional/fee for the spot-freeze preview. The implemented contract is in [`perp_ledger/README.md`](perp_ledger/README.md) and [`docs/perp/PERPETUAL_MVP.md`](docs/perp/PERPETUAL_MVP.md); the design record and open decision log (mark/funding, liquidation/insurance/ADL, bridge, D1–D21) is [`docs/perp/PERPETUAL_DESIGN.md`](docs/perp/PERPETUAL_DESIGN.md). `--targets <json>` lists one target per engine/symbol so every instance can trade all engine shards; `ledgerAddr`/`ledgerTarget` enable per-target enforcement. The BFF itself is stateless and serves any user; the control plane's `OrderSystem` CRD renders one Deployment/Service/PDB/HPA for the whole system, passes the same target list to it, and adds per-shard alias Ingresses from `spec.shards` (capacity metadata, not one workload per range). See `order_system/README.md`. An options target (`product: "options"`, `optionsLedgerAddr`, `optionsContract`, optional `optionsPricerAddr`/`marketDataAddr`/`marketDataSymbol`/`optionsUnderlying`, plus catalog `optionsExpiryTs`/`optionsStrike`/`optionsRight`) reserves premium/stress IM through `PlaceOptionIntent` and returns the durable `202` handoff; the options dispatcher is the sole engine writer. The BFF's public target id for an option contract is its Binance symbol (`QQQ-261225-600-C`), and the native `/options/v1` reads/order routes accept `symbol=` as well as the internal `target=` for operator scripts; responses and status URLs carry the symbol, never the lowercase target id. An options target omits `marketDataSymbol` from the legacy `BackendInfo`; the Binance-shaped `/eapi/v1/exchangeInfo` adds the public feed name (and `targetId`/`contractId`/`phase`/`chainRevision`) so terminal discovery does not need a second probe, and the internal `TradingSymbol` name stays out of the legacy catalog payload. `options_api.rs` serves native `/options/v1` contract/chain/mark/order/state/account/position/margin/quote/settlement reads and `eapi.rs` serves the signed Binance-compatible `/eapi/v1` REST subset (HMAC keys via repeatable `--options-api-key user=secret[:mm]`, `recvWindow`, typed errors, per-minute request weight); `klines` delegates to `marketDataAddr`, `mark`/`index` use the pricer, and depth/trades/ticker are projected from the engine. `options_order_entry_test` proves the ledger→dispatcher→engine→ingestor round trip, premium/IM conservation and rejected-amend hold retention. `POST /api/v1/wallet/transfer` also accepts an options target: the BFF writes `BeginBridgeTransfer` (deterministic per-user/client id) and the options bridge worker performs the spot/options legs; the user-state `transfers` list is the read path. The terminal's Add margin panel and the Positions tab use it. The private user-data WS (#49c) is implemented (see `docs/options/OPTIONS_WEBSOCKETS.md`). It also exposes a borrowed Binance-style unsigned `/api/v3/*` subset (`order`, `openOrders`, `account`, `exchangeInfo`, `time`) mapped onto the same ledger-only path; it does not call Binance or use Binance credentials. A public `/fapi/v1/exchangeInfo` is the perp discovery sibling, and the spot/perp/options exchangeInfo documents carry `targetId`/`phase`/`chainRevision` plus the options `contractId`/`marketDataSymbol`/`pricer` extensions. The React terminal builds its market list from those three documents (falling back to `/api/v1/backends` on an older BFF) and sends `include_backends=false` on its bounded state reads, so a 146-contract chain does not repeat the ~100 KB catalog per read.
- `k8s_control_plane` is the separate reference Kubernetes control plane (manager API/GUI, CRD store, renderer and `match-operator`). Desired state lives in the fifteen desired-state catalog `matching.io/v1` CRDs (including `LedgerService`, `PerpLedgerService`, `OptionUnderlying`, `OptionExpiry`, `OptionSeries`, `OptionsRiskPolicy`, `OptionLedgerService` and `TradingTerminal`) through the Kubernetes API server, plus the operator-written `LiveContract` read model (#53a/#53c/#53d: one object per spot/perp/option contract with terms, engine/feed/ledger references, grouping, phase, a monotonic per-contract revision, the per-family `status.group` chain revision and the immutable settlement/tombstone block; unchanged reconciles are not written) and an auxiliary `MarketDataRegistration` CRD read by market data; never connect to etcd directly and never put engine WAL/snapshot/order-book/events/market data in etcd. The Lease-elected operator applies/prunes workloads, writes status/route conditions, bootstraps Raft (`/init`, `/add-learner`, `/change-membership`), applies `ConfigureSymbol`, renders `MATCHENGINE_HTTP_WRITES=0` when `spec.httpWrites` is false, rolls containers and supervisor shards one pod at a time with a per-process quorum gate; a symbol newly added to an existing shard is exempt from the Ready/quorum gate until every pod carries its container (a new Raft group cannot elect from one replica), while a crash-looping new container still blocks the roll; it waits for an in-flight pod to terminate and its replacement to become Ready before the next deletion, and transfers leadership when needed, blocks an image roll that would mix incompatible wire/snapshot releases (pods carry `matching.io/release-*` annotations; `SymbolShard.status.releaseBlock`/`ReleaseCompatible=False` records the block), blocks a StatefulSet apply when rendered per-pod/aggregate requests do not fit node allocatable (`SymbolShard.status.capacityBlock`/`CapacityAvailable=False`), falls back to a StatefulSet merge patch when adopted client-side list ownership blocks a container removal, labels shard PVCs after StatefulSet creation (so an existing fleet can be adopted without an immutable `volumeClaimTemplates` update), expires orphaned shard PVCs after a retention window, performs cross-shard cutover/rollback using a shadow deployment's non-overlapping `raftIdOffset`, and renders each `MarketDataService` (Profile A direct Aeron multicast by default) as a Deployment/Service/PDB/NetworkPolicy/ConfigMap, an optional Ingress from `websocket.ingress`, and an HPA with a minimum of one replica, with a `maxUnavailable: 0` one-surge rollout, preStop drain, wire-version gate and per-symbol readiness/last-frame/subscriber/`GAP` status. A symbol stopped through the manager leaves every service that declares it (rendered args, ConfigMap and status); starting it re-adds it, and a service whose symbols are all stopped scales to zero without an HPA. Feed groups may carry their own `channel`, so one global service can consume every shard group and serve a terminal socket across all symbols; shard-local services set `websocket.fastOnly` and serve only `/ws/<symbol>@<stream>`. Engine publishers keep `interface={pod_ip}`; the renderer strips it from market-data subscriber args so multiple pods on one node can subscribe to the same group. Profile N direct NATS is also rendered: `transport.mode: nats` + `transport.natsUrl`, `--market-data-nats-*` engine args, a canonical `md.<cell>.<feed-group>` prefix shared by every service that covers a symbol, and a TCP 4222 NetworkPolicy. `k8s_control_plane/deploy/nats.yaml` is the three-pod lab cluster (Core routing plus JetStream on per-pod PVCs); `scripts/nats-ha-drill.sh` proves pod-loss Core failover and R3 stream retention. The per-pod Aeron bridge remains design-level. The manager exposes `GET/POST /api/v1/ledger-services`, detail/manifests/scale/upgrade endpoints and `GET /api/v1/images?ledgerService={name}`, with a **ledger** GUI view; `LedgerService` renders the voter StatefulSet, Services, PDB, NetworkPolicy and optional ingestor/dispatcher workers, and the operator rolls stale voters one at a time (followers first). It also exposes `GET/POST /api/v1/perp-ledger-services`, detail/manifests/upgrade endpoints and `GET /api/v1/images?perpLedgerService={name}`, with a **perpetual** GUI view; `PerpLedgerService` resolves the referenced `TradingSymbol`/dedicated engine shard and spot `LedgerService` escrow, renders the perp StatefulSet/Services/PDB/NetworkPolicy, an instrument bootstrap ConfigMap and dispatcher/ingestor/bridge Deployments, and rolls stale voters one at a time. It also exposes `GET/POST /api/v1/option-ledger-services`, detail/edit/delete/scale/upgrade/rollback/manifests, `GET /api/v1/images?optionLedgerService={name}` and an **options** GUI view; `OptionLedgerService` resolves `OptionSeries`/`OptionExpiry`/`OptionUnderlying` and a dedicated engine shard (the revised #54 design reuses the existing supervisor mode in a 3-pod family shard that packs one single-symbol engine process per contract per pod; multi-book is deferred; current code is dedicated-only), writes `contracts.json`/`risk-policy.json`, renders the options-ledger cell and per-contract expiry/risk workers, and `deploy/options-qqq.yaml` is the QQQ/USD reference. The manager exposes `GET/POST /api/v1/market-data-services`, a detail endpoint, `GET /api/v1/market-data-services/{name}/manifests`, `GET /api/v1/market-data-services/{name}/symbols` (live `/discovery/status` + `/ready`), `POST /api/v1/market-data-services/{name}/upgrade` for a stateless image/release update (source-shard wire-version checked; the operator rolls `maxUnavailable: 0` one surge pod) and `GET /api/v1/images?marketDataService={name}` for its picker, with a **market data** GUI view split into **terminal**, **fast**, **live symbols** and **preview plan** sub-tabs and create/edit/scale/rollback controls (`PUT /api/v1/market-data-services/{name}`, `POST .../scale`, `POST .../rollback`, read-only `GET,POST .../plan`; `status.previousImage`/`previousRelease` make rollback reversible), an **order systems** GUI view, and `GET/POST /api/v1/order-systems` for stateless order-entry Deployments (one workload serves every user; `spec.shards` is capacity/alias metadata, and `spec.targets` can address every engine/symbol and may carry `ledgerAddr`/`ledgerTarget` to enable spot ledger enforcement — `spec.requireLedger` requires the pair on every target, and the renderer copies both into `targets.json` and rejects a half-set pair, a duplicate target id, a non-spot product or a target whose `SymbolDeployment` is disabled; the system renders one Deployment/Service/PDB/HPA with a base-host Ingress plus per-shard alias Ingresses, a one-replica floor, `maxUnavailable: 0` + one surge pod and `spec.autoscaling` min/max/CPU; `POST /api/v1/order-systems/{name}/start|pause` resumes or scales the stateless order shards, `POST /api/v1/order-systems/{name}/upgrade` rolls a new stateless image, `GET /api/v1/images?orderSystem={name}` backs its image picker, and the GUI links each shard to its order-system WebUI at `http://<shard>.<spec.ingress>/demo/` instead of proxying order entry). The manager exposes `POST /api/v1/shards/{name}/upgrade` (and a GUI **Upgrade** button on the **upgrade** tab) to write `spec.image`/`spec.release`; it rejects incompatible releases, per-deployment image overrides and paused shards. A separate read-only **preview plan** tab simulates the operator's reconcile steps from a synthetic observation. The **upgrade** tab's **Target image** picker is backed by read-only `GET /api/v1/images?shard={name}`, which merges `Node.status.images` and running engine pods with catalog references (tags, short digests, `current`/`runningHere` flags) and degrades to catalog references with a warning when the cluster listing fails. `deploy/rbac.yaml` therefore grants pod delete, PVC patch/delete, Ingress create/update/delete, CR `patch`/`update` and `nodes`/`pods` `get,list`; it also defines the `match-backup` ServiceAccount/RBAC. The `k8s-control-plane backup <shard>` command creates a VolumeGroupSnapshot or per-PVC VolumeSnapshots plus a checksummed catalog/etcd bundle, verifies snapshots by restoring and hashing them, and `restore --drill` repeats that check; `backup-verify` checks the bundle and `restore --apply-crds/--restore-volumes` performs selective CRD merge or prefixed PVC restore (`src/backup.rs`). `deploy/backup.yaml` adds the scheduled path: a daily CronJob creates/verifies/drills/signs/uploads a bundle through `rclone`, prunes objects older than `BACKUP_RETENTION`, and fails when the newest bundle or drill is stale; an hourly status CronJob downloads the newest bundle and signed drill and repeats the check. Both publish the verified result to the `match-backup-status` ConfigMap (`data[<shard>]`), which the manager serves at `GET /api/v1/backup-status?shard={name}` and renders in the shard **backup** tab (newest bundle/age/checksum, signed drill kind/age/signer, limits, stale reasons; earlier `lastBackupAt` in the upgrade gate uses the same record in CRD mode). `restore --drill --attest-key/--attest-out` writes an HMAC-SHA256 `<bundle-id>.drill.json` + `.drill.sig`, and `backup-status` verifies the signature, shard/namespace, checksums and age limits. `deploy/backup-alerts.yaml` defines the failed/stale alerts. The manifest defaults to `BACKUP_MODE: crd-only` until a CSI snapshot driver is available; the control-plane runtime image includes `rclone`; `scripts/backup-local-lab.sh` points `RCLONE_REMOTE` at a shared PVC for object-storage-free labs. The local OrbStack demo has no cloud provider: `k8s_control_plane/deploy/ingress-nginx.yaml` installs one class-less ingress-nginx controller for the rendered Ingresses, and `scripts/ingress-frontdoor.sh start` publishes its ClusterIP on the Mac's port 80 through an `nginx:alpine` Docker front door (macOS needs root to bind 80 and NodePorts are not host-reachable). The manager GUI serves a per-request script nonce with a strict CSP and refuses cross-origin browser mutations (`Origin` vs `Host`, `Sec-Fetch-Site`) with `403`; non-browser clients and read pages are unaffected. Manager requests accept or generate `X-Request-ID`, echo it on every response (including errors), log it with method/path/status/latency, store it on audit entries and error bodies, and forward it through the engine/ledger console proxies; audit entries written outside a request use `system`. `deploy/web-ingress.yaml` publishes the manager console at `console.match-eu-1.example`, the engine-console proxy at `engine.match-eu-1.example` and the order-system selector at `orders.match-eu-1.example`; the order shards keep their `users-<n>.orders.match-eu-1.example` hosts. This is demo plumbing for plaintext HTTP, not a production gateway; TLS/auth/rate limits remain a P1 item. The Raft group is per symbol process and its voter count is `SymbolShard.spec.replicas` (4 in the production profile; the OrbStack lab runs 3 with `walFsync: every` to save resources); one `SymbolShard` is that many pods. `scripts/operator-acceptance.sh run` is the live acceptance matrix (containers/leader/roll/stopstart/supervisor/reserved/migration/adoption/nats; the `nats` phase requires the three-pod NATS StatefulSet, creates an acceptance-only NATS `MarketDataService`, proves sink=`nats` and feed readiness, restarts its pod, then fails every original NATS pod once and checks re-subscribe/snapshot; `render` and `cleanup` are read-only and teardown modes). The rollout candidate is the pure `decide_shard_rollout`, with terminating-pod/replacement-ready/ordering/unsafe-skip/release-block tests; cleanup prunes the acceptance feed groups added to every market-data service and the NATS probe uses a Service port-forward, so history images need no `curl`. The full nine-phase matrix passed in 705s on `operator-v141`/engine `k8s-nats-arm64-v12`; `.github/workflows/operator-acceptance.yml` runs `render` + the matrix nightly on a self-hosted OrbStack runner. `cargo test`, `cargo clippy --all-targets -- -D warnings` and `cargo fmt --all -- --check` run in that crate; it is outside the root workspace. The lab observability stack is `k8s_control_plane/deploy/metrics-server.yaml` (HPA CPU via `metrics.k8s.io`, required for the five market-data and one order-system HPAs to scale) plus `k8s_control_plane/deploy/prometheus/{bridge,prometheus,grafana,loki}.yaml`: a JSON→text bridge for engine/market-data `/metrics` with no engine rebuild, dependency-free operator reconcile/rollout counters at `--metrics-port 9091`, Prometheus alerts for the bridge, market data, operator, spot/perp/options ledgers and archive, a provisioned Grafana dashboard and Promtail→single-node Loki log shipping. Install/verify details and lab-vs-production caveats are in `docs/OBSERVABILITY.md`. The packaged install is `k8s_control_plane/deploy/kustomization.yaml` plus `k8s_control_plane/overlays/{lab,production}` (`scripts/install-control-plane.sh`); the manager now has a checked-in Deployment/Service/NetworkPolicy with Pod Security, and `scripts/publish-images.sh` provides `docker save`/`load` or registry push with digest-pinned production patches. `deploy/tdengine-ha.yaml` is the three-dnode/REPLICA 3 production profile; backup Secrets are templated as `*.yaml.example` and wired by the install script. See `docs/KUBERNETES_CONTROL_PLANE.md`, `docs/ETCD_STORAGE.md`, `docs/CONTRACT_BILLBOARD.md`, `docs/RUNBOOK.md` (including "Adopt an existing fleet", "Operator acceptance harness" and "Upgrade a shard image") and `k8s_control_plane/README.md`. `k8s_control_plane/deploy/perp-btcusdt.yaml` is the standalone OrbStack perp market example (dedicated `me-perp-btcusdt` shard, `PerpLedgerService`, NATS market data; the shared `orders` BFF and shared terminal carry the perp target); its namespace hosts are `terminal.match-eu-1.example` (the shared terminal with Spots/Perpetuals tabs), `orders.match-eu-1.example` (the shared BFF carrying the perp target), `console.match-eu-1.example` (manager/API) and `ws-perp-btcusdt.match-eu-1.example` (perp market data), and `scripts/perp-mvp-k8s-smoke.sh` drives its BFF through deposit, limit/market fills, reduce-only close and withdrawal.

## Branch state — read before changing storage or network code

- **Breaking wire/disk change (2026-10-29):** `Order.price`/`volume`, stop/iceberg fields,
  `OrderBook.last_trade_price`, `MatchEvent.price/volume`, depth/BBO records and the market-data
  wire format now use 18-scale `Fixed` integers. Orders carry `volume_unit`, `SymbolConfig` carries
  base/quote `AssetId`/`AssetClass`, tick/lot and `FeeAssetPolicy`, and fills carry
  `taker_fee`/`maker_fee` plus the fee asset from the order-level user tier. ETF/equity bases
  force `FeeAssetPolicy::Quote`; crypto/spot and fiat-to-fiat pairs default to `Received`.
  Snapshot **v11** and
  wire **v7** are incompatible with older builds; v11 rejects v10. Wipe the node's `--data-dir`
  when moving an existing example deployment across this change; there is no log-entry migration.
- `openraft` is on the stable `0.10.2` release from crates.io (upgraded from `0.10.0-alpha.37` to
  `0.10.0` on 2026-11-10, then to `0.10.2` on 2026-12-03). The network API returns `AppendResult`
  rather than `AppendEntriesResponse`; the gRPC transport converts on the wire with the serde
  `openraft_legacy::network_v1::AppendEntriesResponse` (unary, at its 0.9/0.10 encoding) and
  `StreamAppendError`/`StreamAppendResult` (stream), so the append payload shapes stay stable. The
  follower-read `LinearizerData` payload now carries the separate no-op and committed log IDs that
  0.10.2's `Linearizer::new` requires; it is not interchangeable with a 0.10.0 follower. There is no
  mixed-version rolling upgrade: upgrade every voter together and restart the cluster.
- The node runs **gRPC (tonic) only** for peer-to-peer Raft RPCs; the HTTP/JSON transport was removed.
  - `src/network/grpc/client.rs`: `RaftNetworkV2` implementation with unary append/vote, a custom `stream_append` over `AppendStream`, and chunked `full_snapshot` that honours the `cancel` future.
  - `src/network/grpc/server.rs`: tonic service calling the `Raft` APIs. Its `AppendStream` handler feeds `Raft::stream_append`, so the follower pipelines into RaftCore.
  - `src/network/grpc/client.rs`: also owns `GrpcNetworkFactory`, the only `RaftNetworkFactory` used by `Raft::new`.
- Transport failure mapping: tonic `Unavailable` -> `RPCError::Unreachable` (backoff), `DeadlineExceeded` / elapsed `soft_ttl` -> `RPCError::Timeout`, other statuses -> `RPCError::Network`. Raft-level rejections travel as encoded `RaftError` payloads.
- Message limits: both directions of the gRPC service are capped at 64 MiB (`MAX_MESSAGE_SIZE`); snapshot chunks follow `RPCOption::snapshot_chunk_size()` (OpenRaft default 3 MiB, capped at 8 MiB).
- Public edge: the HTTP API and gRPC listener are plaintext and unauthenticated **by design**; this is an internal matching engine behind a gateway that owns TLS and client authentication. The supported deployment contract is loopback or a trusted private network. Application JSON bodies are capped at 1 MiB, `client_order_id` at 128 bytes from `[A-Za-z0-9._:-]`, `/read` keys at 128 bytes, `/events` pages at 1–1000, gRPC messages at 64 MiB, and snapshot streams at 256 MiB (`src/network/api.rs`, `src/network/mod.rs`, `src/network/grpc/server.rs`).
- Deadlines: unary vote/append and each `stream_append` request in flight get `RPCOption::soft_ttl()`. `stream_append` only times a wait while a request is in flight (the heartbeat worker polls for a response before the feeder necessarily sends), and `full_snapshot` has no per-RPC deadline — it is bounded by the `cancel` future and HTTP/2 keep-alive, because a legitimate snapshot can outlive one heartbeat interval.
- Each peer gets three explicit gRPC channels: replication, heartbeat and snapshot. `GrpcNetworkFactory` overrides `new_heartbeat_client`/`new_snapshot_client` and each `GrpcNetwork` owns its own lazy channel with a role-specific profile, so a snapshot cannot head-of-line-block a vote. Heartbeat uses 256 KiB stream / 1 MiB connection windows; replication uses 1 MiB / 4 MiB; snapshot uses 1 MiB / 4 MiB with 5 s connect and 10 s / 5 s keepalive.
- The gRPC server uses 1 MiB HTTP/2 stream windows, 4 MiB connection windows and 5 s / 3 s keepalive; `full_snapshot` uses OpenRaft's configured chunk size rather than a fixed constant.
- The async WAL prototype (`async-wal` feature) writes the batch and updates the visible log, defers `sync_data` to a Tokio worker and fires `IOFlushed` only after the fsync. Pending entries are served from an in-memory cache; `truncate_after`/`purge` flush pending appends first. It is off by default, requires `--async-wal` plus `RAFT_WAL_FSYNC_MS=0`, and is covered by `test_storage::async_wal_defers_io_flushed_and_recovers_a_lost_tail` and `test_async_wal`.
- **Backup/verify/restore drill (#45d).** The engine, spot ledger and perp ledger share one
  node-data contract: `<data-dir>/<prefix>-<id>/{log,snapshot}` plus a canonical logical
  `StateDigest` JSON `{hash,seq,counts}`. `match_engine::store::backup` (bin
  `raft-backup create|verify|restore`) captures a stopped node into a SHA-256-checksummed bundle
  (`backup.json`, `SHA256SUMS`, `data/`), requires `SHA256SUMS` to cover exactly the manifest and
  data tree, rejects unlisted/extra files, and restores only into a missing/empty scratch
  directory. Digests: engine `POST /read` body `"state_hash"` (Blake3 over postcard
  `StateMachineData`), spot `ledger-cli state-digest` (gRPC `GetStateDigest`;
  `LedgerClient::state_digest`), perp `perp-cli state-digest` (JSON read `state_hash`). Drill
  tests stop a populated node, back it up, restore into a scratch root and boot a new node:
  `backup_and_restore_preserve_the_engine_state_digest`,
  `..._the_ledger_state_digest` and `..._the_perp_state_digest` assert full digest equality
  (accounts/orders/outbox/cursors included). The control-plane `backup` accepts
  `--kind shard|ledger|perp-ledger`, selects PVCs by `matching.io/shard` or
  `app.kubernetes.io/name=match-ledger|match-perp-ledger` +
  `app.kubernetes.io/instance=<name>`, records `--state-digest @source.json`, and
  `backup-verify --state-digest @restored.json` compares after a scratch boot; the shard bundle
  and signed-drill format stay compatible. The lab's `local-path` has no CSI snapshot driver, so
  the executable evidence is the file-level drill. See `docs/RAFT_BACKUP_RESTORE.md`.
- Storage uses a hand-written segmented WAL in `src/store/log_store.rs`: `log/NNNNNNNNNN.wal` with an 8-byte `MRFT`+version header, `[len u32 LE][crc32 u32 LE][postcard payload]` records, byte-bounded `write_all` chunks per openraft append batch (one disk lock and one fsync) plus a configurable fsync policy, `pread` reads, and blocking IO on `spawn_blocking`. Recovery walks segments, rejects index gaps and truncates a torn tail. Vote + `last_purged` live in an atomically rewritten `log/state`; `committed` is a WAL record that becomes durable with the next append (no second fsync). `RAFT_WAL_FSYNC_MS` selects the WAL fsync mode: unset = no fsync (default), `0` = every append, `N > 0` = periodic every N ms. `StorageConfig::wal_fsync` / `with_wal_fsync(...)` carries the same setting for library callers; `StorageConfig::max_wal_append_bytes` / `with_max_wal_append_bytes(...)` and `--max-wal-append-bytes` carry the byte cap; `StorageConfig::min_voters` / `with_min_voters(...)` carries the voter floor (default 1 for library callers). Non-every-append modes are not fully durable and use best-effort WAL truncation (first corrupt segment/record/index gap, later segments deleted) so Raft can catch up from peers. See `docs/STORAGE.md` for the recovery contract.
- Default snapshots are `LogsSinceLast(100_000)` plus a 30-minute timer; `StorageConfig::snapshot_interval` / `--snapshot-interval-ms` tunes it and `0` disables only the timer. `default_raft_config` sets `replication_lag_threshold = 150_000` (above the snapshot policy) and `heartbeat_min_interval = Some(500)` to suppress redundant heartbeats under sustained replication.
- Storage hot paths: WAL append uses a borrowed encoder, splits writes at `max_wal_append_bytes` under one disk lock/fsync, recovery scans segments sequentially, contiguous reads share one `pread`, snapshot encode/write happens outside the state-machine lock, and snapshot bodies stream through an incremental CRC writer. `docs/PERFORMANCE.md` records the baseline.
- A failed or dropped gRPC server task is fail-fast: `MatchEngineNode::run()` stops HTTP and background tasks, shuts Raft down, and returns the error. HTTP requests use one `Logger` middleware.
- Leader-side log-reversion recovery (`src/log_reversion.rs`, opt out with `MATCHENGINE_AUTO_RECOVER_REVERSION=0`): every 5 s the leader compares each peer's reported log tail from `/console/api/node` with its replication match index. The matched index is re-read *after* the probe and leadership/membership are re-checked before acting; two consecutive identical observations are required so a peer that is merely catching up is not mistaken for one that lost entries. That arms OpenRaft's one-shot `Raft::trigger().allow_next_revert(peer, true)` plus a probe heartbeat; OpenRaft resets that peer's progress on the next real conflict and uses its normal snapshot replication. The action is a speculative, self-correcting hint — a false arm is a no-op until a genuine conflict, and no data or membership is changed by the engine itself. The engine never pulls or installs a snapshot itself. Test-only overrides `MATCHENGINE_REVERSION_SAMPLE_MS` (10 ms–60 s) and `MATCHENGINE_REVERSION_REQUIRED_SAMPLES` (1–10) are read when the watcher spawns and default to 5 s / 2, so production behavior is unchanged; `tests/cluster/test_log_reversion.rs` uses 50 ms / 1 to arm the reset before a conflicting append. Three further debug-only test hooks: `MATCHENGINE_TEST_LEASE_SKEW_MS` in `src/network/read_policy.rs` models an expired caller-side lease so `local_lease` takes the real `ReadIndex` fallback; `LogStore::inject_fsync_error()` fails the next `sync_data` that makes a commit marker durable; `MATCHENGINE_TEST_SNAPSHOT_CANCEL_AFTER_CHUNKS` (+ optional `_TARGET` address substring) drops the snapshot stream mid-transfer, and `MATCHENGINE_TEST_GRPC_STATUS_CODE`/`_TARGET` injects a tonic status into unary and stream append for one peer. All are inert by default and compiled out of release builds. The lease-skew and reversion hooks additionally take a `_TARGET` HTTP-address filter so parallel tests cannot affect each other's nodes. `MATCHENGINE_TEST_TIMEOUT_SCALE` (used by CI with value 2) multiplies only cluster-test wait deadlines via `common::wait_secs`; sleeps and Raft election/heartbeat settings stay fixed so longer waits do not lengthen node lifetimes or increase contention.
- `/ready` requires `Raft::wait_for_recovery` to confirm the state machine applied the cluster commit covering the durable log tail; `/health` exposes the `recovered` flag. This covers the deliberately non-fsynced `save_committed` WAL marker without adding a second fsync per commit.
- `src/store/state_machine.rs` keeps the order book + sequence + event window in memory and persists `snapshot/current.snap` (magic `MRFSNAP` + version + postcard meta + postcard content) via temp file → fsync → rename → dir fsync. Snapshot version is 11 (v11 adds owner identity, market-to-limit, trailing-stop state, peg state and the symbol STP policy; v10 replaced the boolean fee-overflow flag with `MatchErrors`; v3 added the extended `Order`, parked stops and last trade price; v4 added the retained `MatchEvent` window and client-order-id dedupe map; v5 stored prices/quantities as 18-scale `Fixed` integers; v6 stored the last trade price and match events as `Fixed`; v7 added the replicated single-symbol precision configuration; v8 added maker/taker fee rates to orders and fee fields to match events; v9 added base/quote asset metadata, tick/lot rules, volume units and fee assets). Older files are rejected on open. `install_snapshot` validates before replacing the durable copy. Built/cached snapshot data is `Arc<[u8]>` (`StoredSnapshot::data`, `SnapshotData::Memory`); a snapshot received over gRPC is staged in `snapshot-staging-*` and validated (length, CRC, postcard) before install. Stale staging files are removed on open. Restart = open snapshot, then openraft replays the retained log tail.
- `src/store/config.rs` owns `StorageConfig` (`data_dir`, `instance_prefix`, `node_dir`/`log_dir`/`snapshot_dir`). The old sled-backed `src/store/store.rs` and the `walkdir` dependency are gone; `sled` remains only for the `examples/sled.rs` playground.

## Test gotchas

- `src/order_book/property_tests.rs` runs randomized place/cancel/amend traces against a reference model, plus mixed GTC/IOC/FOK/GTD/Day/market/post-only/iceberg/stop orders with positive, zero and rebate fee rates under every fee-asset policy. Failures include the seed and step; reproduce one seed by narrowing the loop while debugging.
- `src/order_book/conformance_tests.rs` holds the explicit edge cases the randomized suite should not have to rediscover: market FOK, rejected-FOK atomicity, empty-book market, hidden iceberg cancel/expiry plus partial-fill conservation and refill priority, parked-stop GTD/Day expiry, stop-cascade conservation, post-only amendment, parked-stop/iceberg amendment and the modify-priority matrix, and fee fields for market, IOC and stop-child fills.
- `tests/cluster/test_cluster.rs` boots 3 nodes in the test runtime on the centralized base ports 127.0.0.1:21001-21003 (gRPC 22001-22003), owns them, and shuts them down on success or panic. `test_snapshot.rs` uses 21101-21103 (gRPC 22101-22103); `test_restart.rs` uses 21201-21207 (gRPC 22201-22207); `test_match_results.rs` uses 21301 and 21302 (gRPC 22301/22302), `test_market_data.rs` uses 21303 (gRPC 22303), `test_events.rs` uses 21304-21307 (gRPC 22304-22307), `test_membership.rs` uses 21401-21403 (gRPC 22401-22403) for leader failover and 21501-21502 (gRPC 22501-22502) for learner catch-up, `test_late_join.rs` uses 21601-21603 (gRPC 22601-22603) for a stale node rejoining and 21611-21613 (gRPC 22611-22613) for a late-started voter with a persistent WAL lag, `test_quorum.rs` uses 21711-21713 (gRPC 22711-22713), `test_partition.rs` uses 21714-21717 (gRPC 22714-22717), `test_membership.rs` additionally uses 21721-21724 (gRPC 22721-22724) for the interrupted change, `test_log_reversion.rs` uses 21731-21734 (gRPC 22731-22734), `test_leadership.rs` uses 21741-21744 (gRPC 22741-22744), `test_concurrent.rs` uses 21745-21748 (gRPC 22745-22748), `test_min_voters.rs` additionally uses 21751-21754 (gRPC 22751-22754) for the live voter-floor case, `test_quorum.rs` additionally uses 21761-21769 (gRPC 22761-22769) for five voters and whole-cluster restart, `test_determinism.rs` uses 21771-21780 (gRPC 22771-22780), `test_transport.rs` uses 21781-21783 (gRPC 22781-22783), `test_client.rs` and `test_membership.rs` extend into 21785-21793 for exhausted discovery and concurrent learners, `test_exactness.rs` uses 21701 (gRPC 22701), `test_symbols.rs` uses 21801-21803 (gRPC 22801-22803), `test_fees.rs` uses 21901 (gRPC 22901), `test_fee_assets.rs` uses 21902 and 21924 (gRPC 22902/22924), `test_request_limits.rs` uses 21903 (gRPC 22903), `test_batch_write.rs` uses 21904 (gRPC 22904), `test_health.rs` uses 21905 and 21935 (gRPC 22905/22935), `test_console.rs` uses 21906-21908 (gRPC 22906-22908), `test_feature_matrix.rs` uses 21909-21911, 21934, 21936 and 21937 (gRPC 22909-22911/22934/22936/22937), `test_client.rs` uses 21912-21917 (gRPC 22912-22917), `test_failure.rs` uses 21918-21923 and 21926-21929 (gRPC 22918-22923/22926-22929); `test_min_voters.rs` uses 21925 (gRPC 22925); `test_read_policy.rs` uses 21930, 21932, 21938 and 21939 (gRPC 22930/22932/22938/22939); `test_async_wal.rs` uses 21931 (gRPC 22931); `test_admission.rs` uses 21933 (gRPC 22933); `test_shutdown.rs` uses 21940 and 21941 (gRPC 22940/22941); `test_http_writes.rs` uses 21943 (gRPC 22943). All addresses come from `tests/cluster/common.rs`; `MATCHENGINE_TEST_PORT_OFFSET=N` shifts every HTTP and derived gRPC port by N so a second `cargo test` process can run concurrently. These tests shut their nodes down. Kill leftovers (`./scripts/test.sh kill`, i.e. `pkill -f matchengine-raft`) before rerunning or the bind fails.
- `tests/cluster/test_supervisor.rs` proves supervisor-mode add/remove keeps existing PIDs, `--max-processes` rejects excess desired children, a killed child restarts with a cumulative restart count, a new supervisor stops an orphan left by a SIGKILLed supervisor (PID-file plus command-line check), and the cgroup/log-rotation helpers write the expected files. `tests/cluster/test_shutdown.rs` starts the real engine binary, waits for `/health`, sends SIGTERM and requires exit code 0 within 10s; a second case checks `--id-offset` changes both the Raft node ID and the data-directory suffix. This is the containers-mode PID-1 and migration-ID contract.
- `test_snapshot.rs` polls `metrics().current_leader` after `init`; without that wait the first write can race the election and fail with `NotLeader`.
- The cluster test asserts an exact `LinearizableReadError` message string naming node 1; changing error formatting breaks it.
- The snapshot test depends on `snapshot_policy = LogsSinceLast(10)` and `max_in_snapshot_log_to_keep = 0`: the learner must join after the covered log has been purged, otherwise it catches up by log replication and the test proves nothing.

## Matching-engine quirks

- `OrderBook::execute_order` is the full lifecycle `apply` runs (validate, park a stop, sweep, rest
  or cancel the remainder, run the stop cascade) and returns an `Outcome`; `place_order` is the
  compatibility wrapper that returns only the fills. `OrderBook::place_order` stops matching as soon
  as the taker's remaining volume reaches zero, and a partially filled maker is updated in place so
  its `id`, `side`, `live` and `sequence` survive. `Order::new` still hardcodes `id: 0`, so do not
  use it to rebuild a resting order. Regression tests: `exact_fill_*`,
  `partial_fill_preserves_maker_identity` in `src/order_book/mod.rs`.
- Order types live as flat fields on `Order` (`tif`, `post_only`, `stop_price`, `display_volume`,
  `hidden_volume`, `timestamp`), all with serde defaults. `stop_price`/`display_volume` use `Fixed::ZERO`
  (JSON `0`) as "none" so the record stays cheap to copy in the matching loop. `apply` never reads a clock:
  every admissible mutating request purges due GTD orders at its intake timestamp; `Day` still needs
  the explicit `PurgeExpired { now_ms, day_close_ms }`. Stops are elected by
  `OrderBook::last_trade_price`, which is replicated state. Parked stops live in
  `orderbook.stops` (admission order, off the book, invisible to depth) and are cancelled by side +
  sequence. A stop child never rests: whatever it cannot execute is cancelled. A stop the last
  trade already crosses is refused (`stop_would_trigger`) rather than firing on entry.
- Rejections (FOK unfillable, post-only crossing, stop already crossed, invalid shape) do not enter
  the book; `apply` publishes a `rejected` event with a `reason` and the write still returns the
  assigned sequence. Event kinds are `fill`, `rested`, `cancelled`, `triggered`, `expired`,
  `rejected`, `amended`; a stop cascade keeps increasing ordinals inside the same log entry.
- The market-data tap does not run on the matching path: book mutations append `DepthChange`
  entries to a transient `OrderBook::depth_journal` (`enable_depth_journal`, `#[serde(skip)]`) and
  `apply` hands the journal plus the entry's `MatchEvent`s to a bounded tokio `mpsc` sender
  (`try_send`). A separate tokio task owns the shadow book, OHLC bars, encoding and the sink. A full
  queue drops frames and emits `GAP`; matching is never blocked. The feed is leader-gated by
  default through a `raft.metrics()` watcher, which pushes a reset snapshot on every leadership
  gain (`--market-data-leader-only=false` publishes from every replica).
- The receiving HTTP node stamps `Order.timestamp` at intake (overwriting client values) before
  proposing; it travels in the log and labels events and market data. `MatchEvent.side` is the side
  of the order the event is about. Every trade/bar/depth timestamp is that taker stamp — a trade's
  `E`/`T`, a bar's `window_start_ms` and `last_ts_ms` and its kline `E`, and a depth delta's `E` —
  never a publish-time clock. Three frames have no taker and carry something else: the idle STATUS
  heartbeat and the reset depth snapshot use the engine's clock, and a `PurgeExpired` frame uses the
  caller-supplied `now_ms` (request-driven so expiry stays deterministic in tests). None of them may
  overwrite a trade-derived stamp (the service labels a replayed kline from `bar.last_ts_ms`, not
  from `state.last_ts_ms`).
  `tests/cluster/test_market_data.rs` bounds the trade and bar timestamps inside the taker's intake
  window and `market_data_system/tests/ws.rs` pins a replayed kline's `E` to the bar's last trade
  time.
- Market-data keys are `(symbol_id, stream_id, market_seq, sub_seq)`. `market_seq` is the replicated
  mutation sequence: `Place` uses the taker order sequence, `Cancel`/`Amend`/`PurgeExpired` each
  consume one, and stop cascades anchor to the electing taker. Boundaries are entry-driven (one
  TRADE per taker with every fill, one depth/BBO per changed entry, status every `status_every`
  sequences), so the key is identical across replicas, failover and restart. `GAP` is diagnostic.
  A takeover snapshot's boundary is the **next** sequence.
- `OrderBook::amend` handles plain resting limits, icebergs and parked stops. A book order is keyed
  like `cancel` (side + current price + sequence); a stop by side + sequence. For a plain limit or
  iceberg, a same-price open-volume reduction keeps the sequence (time priority) and updates in
  place; a new price or a larger open volume re-inserts under a NEW sequence, which the `/write`
  response returns. An iceberg's amended `volume` is its new total open volume: the display tranche
  is preserved, `min(display, volume)` stays visible and the rest becomes hidden. For a parked stop,
  `order.stop_price > 0` is the new trigger (`0` keeps it), `price` updates a stop-limit's limit
  (refused for a stop-market) and the stop keeps its sequence; a trigger the last trade already
  crosses is refused (`StopWouldTrigger`). Crossing book amendments are refused
  (`amend_would_cross`); market orders are cancel + re-place. `OrderBook::spread`/`mid_price`/`depth`
  are read-only views (depth aggregates visible volume only, hidden iceberg reserve excluded).
- `Order` deserializes `sequence` with a default of `0`; the scripts still send it, and
  `place_order()` overwrites it. `Order` equality compares `id`, `side`, `symbol_id`, `sequence`,
  `price` and `volume`. Schema-v11 adds `owner_id`, `market_to_limit`, `trail_offset`/
  `trail_reference` and `peg`/`peg_offset`; `SymbolConfig.stp` selects STP. Market-to-limit rests
  its residual at the last fill price and clears the flag; trailing triggers update on every print
  without an event; pegs reference non-pegged liquidity and `reprice_pegged` runs after every
  mutating request; STP modes cancel the maker, the taker or both and publish `self_trade_prevented`.
  See `docs/ORDER_TYPES_V11.md`.
- Fills compute maker/taker fees from the two orders' user-level `maker_fee_rate`/`taker_fee_rate` (signed fractions of notional). `MatchResult` carries `notional`, both fees and `error` (an ordered `MatchErrors` set); `MatchEvent` carries the fees and error set, and market-data `TRADE`/fill `LIFECYCLE` mirror them. Snapshot v11/wire v7 keep zero as the unavailable sentinel; a zero is authoritative only when its code is absent. Use `exact_notional`/`exact_taker_fee`/`exact_maker_fee` on `MatchResult`, `exact_quote_volume`/`exact_taker_fee`/`exact_maker_fee` on `MatchEvent`, and the same accessors on market-data `TradeRecord`/`LifecycleRecord`. Quote iceberg/FOK stay rejected, and third-asset fee tokens remain outside the engine. The engine records fees but does not maintain balances: the order system freezes the trading asset and clearing deducts fees from that freeze (`docs/spot/FEE_DEDUCTION.md` §6.6).
- Match results leave `apply` as `MatchEvent`s through a `MatchResultSink`. `EventId` is
  `(log_index, ordinal)`, so no event counter is stored in snapshots; `OrderBook::resting_volume`
  is the authoritative source for a `Rested` event's volume (do not derive it by subtraction).
- A process/cluster trades exactly one symbol. Replicated `StateMachineData.symbol_config` + `symbol_locked` (snapshot v11) hold its precision; `MatchEngineRequest::ConfigureSymbol` updates it through Raft before trading, locks it after the first accepted order, and queues a market-data reset snapshot when the node is publishing. `apply` rejects `Place`/`Amend` values with more decimals than configured and rejects orders with a different `symbol_id`; on the leader, `/write` and `/write_batch` reject a wrong-symbol request earlier, with `400` before the Raft proposal. `/read symbol_config` and `/read symbol_id` expose it. Multi-symbol means one process/cluster per symbol, not multiple books in one process.
- `/read` keys are resolved by `read_state` in `src/network/api.rs`: legacy full reads
  `orderbook_orders`/`orderbook_stops`, bounded reads
  `orderbook_orders_page:<before>:<limit>` and
  `orderbook_orders_by_owner:<owner>:<before>:<limit>` (newest-first, 200-row hard cap),
  `orderbook_stops_page:<before>:<limit>`, `orderbook_stops_by_owner:<owner>:<before>:<limit>`,
  `orderbook_bids:<limit>`, `orderbook_asks:<limit>`, `orderbook_order:<sequence>`,
  `orderbook_counts`, `orderbook_last_trade_price`, `orderbook_depth` (`orderbook_depth:N` for N
  levels, capped at 200), `orderbook_spread`, `marketdata_status`, `orderbook_sequence`
  (misspelled variant `orderbook_sequance` also accepted), `state_hash`/`state_digest`,
  `symbol_config`, `symbol_id` and `submission:<client_order_id>` (retained submission record or
  `null`; live-order records are pinned). Any other key returns an empty string; there is no KV
  store.

## Docs vs code

- Documentation is organized by product: `docs/spot/`, `docs/perp/` and `docs/options/` contain the
  product-specific documents (each has a `README.md` index); platform-wide documents stay in
  `docs/`. Keep new links relative to the document that owns them.
- `docs/API_REFERENCE.md` is the product-facing API map (Spot, Perpetual and Options BFF REST,
  public market-data WebSocket streams and the options private user-data stream); `docs/API.md`
  remains the engine-internal Actix/gRPC API.
- Trust `match_engine/src/` over prose. `match_engine/README.md`, `match_engine/README_CN.md`, the
  root `README.md` and `TODO.md` now match the WAL + snapshot + gRPC design; the engine README
  requires Rust ≥ 1.89 (edition 2024).
- `docs/PERFORMANCE.md` records the measured order-book, end-to-end, feed-load and storage baselines and how to reproduce them, the warm/cold p50/p99 measurement discipline (`benches/bench_support`, `--pin`), the open-loop `e2e --rate` caveat, the current-HEAD book-only re-pin, the measured non-adopted per-level/sorted-vector prototype results (bench files removed), and a 2026-11-04 review of AsthaMishra's `optimization_notes.md` stating which of their optimizations transfer here, which are already covered and which are measured traps (arena allocator).
- `docs/OPERATIONAL_CONSOLE.md` documents the Actix-served operational console: embedded `/console/` UI, node/cluster APIs, guarded leadership transfer, election, snapshot, purge-log and runtime-config actions.
- `docs/DEMO_ORDER_SYSTEM.md` is the condensed historical design record for the standalone `order_system/` order desk (a separate crate and process, not an engine route): BFF rationale, demo-only perpetual/leverage overlay limits, full-book/event-tape decisions and labelled freeze/settlement/margin estimates (`POST /demo/api/freeze`, `order_system/src/freeze.rs`, policy in `docs/spot/FEE_DEDUCTION.md` §6.6). The current implementation reference is `order_system/README.md`; run it with `cargo run --manifest-path order_system/Cargo.toml -- --addr 127.0.0.1:24300 --engine 127.0.0.1:24301 --engine-id 1`.
- `docs/perp/PERPETUAL_DESIGN.md` is the design record for the perpetual/position layer: linear
  isolated USDT-margined v1, separate perp ledger plus collateral bridge, mark price, funding, liquidation,
  insurance/ADL; D1, D2, D4, D6, D8, D11, D18 and D21 are decided, with V1 slices (margin core, dispatcher/ingestor,
  bridge, mark/trigger, funding, liquidation/ADL, perp UI/CRD) landed in `perp_ledger/` (current contract:
  `perp_ledger/README.md`). The open decision log D1–D21 keeps #46a policy sign-offs, D19 cross/portfolio margin
  (the main competitive gap), deferred user-range implementation and compliance/user-management work. The scale
  audit for thousands of symbols and ~1M positions is `docs/perp/PERPETUAL_SCALE_AUDIT.md`; the competitive review
  (Binance/OKX/Bybit/Hyperliquid/dYdX/Deribit) is `docs/perp/PERPETUAL_INDUSTRY_NOTES.md`. Mark is an off-ledger
  risk input: normal placements/fills carry no mark, only risk/trigger decisions carry the mark/sequence they used,
  plus an optional coarse checkpoint (D20). Event routing is one cell with a multi-target ingestor and a
  sequence→cell router when sharded (D21). Do not treat the demo perpetual overlay as this design.
- `docs/THIRD_PARTY_INVESTIGATION.md` is the condensed survey of AsthaMishra/matching-engine, wasif-exe/wire, llc-993/matching-core, flash1-dev/matching-engine-benchmark, ronitgupta138/Apex-Matching-Engine, zzxscodes/pitlane and the Binance Spot market-data API; performance conclusions live in `docs/PERFORMANCE.md`, book opportunities in `docs/ORDER_BOOK_PERFORMANCE_REVIEW.md`, and open follow-ups/guardrails in `TODO.md`.
- `docs/MATCHING_ENGINE_TEST_SUITES.md` inventories public matching-engine test suites, maps their order-type coverage, records licences and tracks the conformance backlog. The first batch lives in `src/order_book/conformance_tests.rs` (FOK atomicity, iceberg conservation/refill priority, stop-cascade conservation) and `tests/cluster/test_feature_matrix.rs` (event-stream reconstruction of the visible book); the second adds event-cursor survival across snapshot/restart and retention eviction (`test_restart.rs`), GTD purge idempotence, post-only/amend interactions, fee conservation, the modify-priority matrix and the reference-model coverage guard. It also records why parked stops and iceberg reserves cannot be reconstructed from `MatchEvent` alone.
- [`docs/ORDER_TYPES_V11.md`](./docs/ORDER_TYPES_V11.md) documents the **implemented** schema-v11 batch for market-to-limit, trailing stops, pegged orders and self-trade prevention. It fixes the `Order`/`SymbolConfig` fields, STP owner identity and modes, the deterministic apply order, snapshot v10 -> v11, wire v6 -> v7 and the conformance/replay matrix. The four features share one migration and must not be split.
- `docs/AERON_SOLUTION.md` is the condensed historical investigation/design record: Aeron is not adopted for Raft transport (`docs/TRANSPORTS.md` records the gRPC/tonic-only decision; the HTTP/JSON fallback and its comparison were removed on 2026-10-30), while the market-data egress design it proposed is implemented (`match_engine/src/market_data/aeron.rs`, `market_data_system/src/aeron_source.rs`, Linux lab; see `docs/MARKET_DATA_PLAN.md`, `docs/AERON_K8S_MESSAGE_BUS.md`, `market_data_system/README.md`). Open Aeron follow-ups are TODO `#33` (leadership-scoped publication lifecycle), `#10` (multi-host fabric) and `#13a` (image-registration race).
- `docs/MARKET_DATA_PLAN.md` tracks the market-data egress implementation (tap, shadow book,
  deterministic `market_seq`/`sub_seq` sequencing, binary wire format v6 (scale-18 `i128`
  prices/quantities/fees plus fee assets) with a strict reference decoder and golden round-trip
  tests, JSONL sink, leader gating); the feature-gated Aeron adapter (one exclusive publication
  per stream, blocking publisher task, periodic reset snapshot) is in place.
  `docs/MARKET_DATA_WEBSOCKET.md` designs the **separate market-data system** that consumes the
  Aeron multicast feed and serves Binance-style WebSocket streams (Rust/Tokio, horizontally
  scalable instances, multi-symbol per instance with one shared WS hub);
  `market_data_system` is the reference implementation (Aeron via rusteron `=0.2.13` plus
  the JSONL fallback). `docs/MARKET_DATA_DISCOVERY.md` is the U16 runtime-discovery design;
  D0–D3 are implemented for file, NATS and Kubernetes `MarketDataRegistration` transports (the CRs
  live in etcd and are read through the API server), with a mutable symbol runtime, live WebSocket
  serving, dynamic TDengine history, the `market-data-register` ready gate and a manager-console
  live-symbol view. #53b extends the same registration to spot/perp and makes a discovery-enabled
  service registration-only; the durable/HA registry (D4) is complete and the gate is wired into the
  options supervisor (`#51`).
- `docs/HISTORICAL_BARS.md` designs the **historical bar generation and query system** as an
  extension of the existing `market_data_system` (same process, no new crate): a bar builder derives
  sparse traded `1s` bars from the deterministic trade stream, materializes `1m` and `5m` rollups,
  and derives every coarser interval at read time with TDengine `INTERVAL`/`FIRST`/`LAST`; `30m`
  prefers `5m` children and falls back to `1m` (measured `1s`→`1m` is exact at 1,440/1,440 against
  the Binance archive; dense children break 29 opens). **TDengine is the system of record** — no
  custom segments, catalog or reader cache: `bars_1s`/`bars_1m`/`bars_5m` super tables tagged by
  `symbol`, with `DECIMAL(38,18)` prices and volumes, `PRECISION 'us'`, `CACHEMODEL 'last_row'`,
  `KEEP 3650`, `REPLICA 3` in production, plus
  `bar_state`/`bar_gaps`/`bar_revisions`/`bar_imports`. Exact decimals end to end: canonical
  18-decimal text on write, `CAST(col AS VARCHAR)` on read (the `taos` connector's `rust_decimal`
  path silently loses 18 digits on a 38-digit value), never `f64`. One Lease-guarded writer with a
  local trade spool (TDengine cannot key multiple fills at one microsecond); readers are stateless
  and query TDengine directly. In the current lab Deployment the **per-symbol fast services own the
  writer** (one series each, no duplicate) and the global terminal service is read-only
  (`--history-read-only`); the per-symbol Lease failover contract is now implemented (opt-in). Serves a
  Binance-compatible `GET /klines` plus a native `GET /bars`
  and a WS snapshot/live cursor with `seq` (engine `market_seq`) and `rev` gap repair. **Phase P0 is
  implemented** in `market_data_system/` (`--history`, `src/history/`, `GET /klines`); the trade
  The P1 storage foundation is also implemented: a rolling trade spool with cursor replay,
  `bar_state`/`bar_gaps`/`bar_revisions`/`bar_imports` tables, late-window revision audit and the
  native `GET /bars` with `since=<seq>` repair. Per-symbol Lease coordination is implemented with
  `--history-lease-prefix` (`<prefix>-<symbol>`): a multi-symbol writer gates flushes, cursor writes
  and REST backfill per symbol, and the renderer mounts a service-account token only on Lease-guarded
  writers. The REST tail (`--history-rest-tail`) backfills missing closed windows from a
  Binance-compatible endpoint with a request-weight budget and `bar_gaps` brackets. `bar_gaps`
  notices carry an interval (`1s`/`1m`/`5m`, NULL = all), reason and detail, so a 1s hole does not
  block a 1m read. Native `/bars` returns `409` with `X-Bar-Open-Gaps` for a range that overlaps an
  open gap; `/klines` keeps the dense Binance array and adds the same header. `/bars?since=` returns
  `410` with `X-Bar-Oldest-Seq` at or below the persisted repair floor. Live and replayed kline
  frames carry additive `k.seq`/`k.rev`. `auto_create=false` verifies the operator-managed database
  (precision/KEEP/replica/vgroups/cache), stables, child tables and `schema_version` without DDL;
  `MarketDataHistory` renders `replica`/`vgroups`/`keepDays`/`autoCreate`/`leaseApiCidr`/`leaseApiPorts`.
  History pods carry `matching.io/role: market-data` for the TDengine HA policy; UTC `1d`/`3d`
  rollups use fixed `INTERVAL(24h)`/`INTERVAL(72h)` and open gap notices refresh daily.
  Startup rejects duplicate symbol ids, duplicate/mismatched
  sources and unsafe NATS subject prefixes; each frame's `symbol_id`/stream/body are validated,
  frames for another configured symbol on a shared transport are ignored, and an unconfigured id or
  stream/body mismatch quarantines the symbol (`/ready` fails, sticky `semantic_error`). Source
  continuity is generation-gated: a transport loss/restart, `GAP` or newer engine epoch increments
  `source_generation` and holds every non-snapshot frame (trades, BBO, bars, heartbeats) until a
  snapshot covers the observed frontier; older-epoch frames are discarded and `source_ready` gates
  `/ready`/`/discovery/status`. A registration's option `phase`/`chain_revision` may change within
  one generation (a ledger close-only/settling transition), so the live discovery document and
  `!optionSymbol` update without a feed restart. The Aeron source runs a 15 s idle watchdog: one restart attempt per
  stall episode, a single "still stalled" warning if it does not recover, and no restart storm;
  `source_watchdog_trips` exposes the count. Feed,
  history writer/spool/REST and HTTP tasks have drop guards: a critical task exit makes `/health`
  return `503` and the binary exits for a k8s restart; `/ready` also reports task health. A
  discovered symbol removed/rotated by runtime discovery disarms its per-feed `TaskGuard`, so the
  controlled per-symbol stop is a drain and does not fail the whole process; an unexpected source
  end still fails closed.
  WebSocket admission is a CAS permit (`--max-connections`), the registry enforces a process-wide
  receiver budget (`--max-subscriptions`, default 16,384), one multiplexed `StreamMap` forward task
  serves every subscription on a connection, kline subscriptions are limited to configured
  intervals, and outbound frames/control/snapshots reserve per-connection
  (`--max-queue-bytes`, 1 MiB) and process (`--max-total-queue-bytes`, 256 MiB) byte budgets.
  Writes/pings/pongs/closes have `--write-timeout-secs`; queue overflow closes with `1013`; all
  inbound frames count toward the 5/s limiter and client Ping gets Pong. `/klines` and `/bars` admit
  at most `--max-history-queries` concurrent TDengine queries, and history flushes are chunked at
  `--tdengine-batch-rows`. The TDengine client has a per-query timeout and shared exponential
  circuit breaker (`--tdengine-query-timeout-ms`, `--tdengine-failure-threshold`,
  `--tdengine-retry-ms`/`--tdengine-retry-max-ms`); `bar_state` only writes on change and compacts
  to one current row per symbol, `bar_gaps` reads are paginated and bounded per tick, closed gap
  rows have `--history-gap-retention-days` retention, and `/health`/`/ready`/`/metrics` carry a
  `history` breaker/writer-lag/dropped-counter block (`/health` stays 200 with `status: degraded`
  during a store outage while `/ready` is 503). Dropped advisory watermarks are counted separately
  from lost trades and never create input gaps.
  Leases and REST tail are opt-in. The archive importer, reconciler, reader HPAs, time-zone anchors
  and three-dnode HA remain design/work items.
  The OrbStack lab wires it up with `k8s_control_plane/deploy/tdengine.yaml` (single dnode plus an
  IPv4 bridge for `taosadapter`, data on an 8 Gi `local-path` PVC so an eviction does not wipe the
  bar history), `MarketDataService.spec.history`, market-data image
  `history-arm64-v24` and terminal image `arm64-v8`, so the terminal chart seeds from TDengine.
  Measured ingest/query/precision numbers are §12. The reference-API measurements it builds on are
  in `docs/THIRD_PARTY_INVESTIGATION.md` Part VII.
- [`docs/LEDGER_SCALE_DESIGN.md`](./docs/LEDGER_SCALE_DESIGN.md) is the decision-oriented #43 design,
  **shared by the spot and perpetual ledgers**: local RocksDB/LSM `LedgerStore` under the existing
  OpenRaft group, product-scoped contiguous user-range cells, pre-trade holds plus per-cell
  clearing-account postings for cross-cell fills, and the shadow-cell migration/epoch protocol. The
  two ledgers keep separate Raft groups and wire/snapshot release trains. It includes the
  interactive/static Archify diagram. The design is accepted; implementation is deferred until the
  cell envelope/trigger is reached.
  [`docs/LEDGER_SCALING.md`](./docs/LEDGER_SCALING.md) remains the detailed TiKV/MVCC/Region and
  option analysis; the #43d 1M-account restart/soak is complete.
- [`docs/QUEUE_OF_QUEUES.md`](./docs/QUEUE_OF_QUEUES.md) designs bounded per-target lane queues
  plus a batched writer for the ledger dispatcher and ingestor: the dispatcher coalesces a claimed
  page into one engine `Batch` and one `BindOrders` entry, and the ingestor coalesces event pages
  into one `ApplyEngineEvents` entry. It covers backpressure, fairness, flush bounds, crash
  windows and the rollout (the `FinishOrders` batch variant is a work item).
- `docs/spot/FEE_DEDUCTION.md` documents the implemented base/quote volume semantics,
  fiat/stablecoin/equity/ETF asset metadata, tick/lot rules and fee-asset policies. Fee tokens and
  mixed-unit iceberg/FOK are settled as out of scope; derivatives remain a documented extension.
  Sessions, settlement, corporate actions and fixed/regulatory/minimum/tax fees are owned by the
  external order system.
- `docs/DECIMAL.md` compares integer ticks, `rust_decimal`, `fastnum`, `bigdecimal`, `decimal`
  and `fixed`, with microbenchmarks, an 18-decimal BTC range analysis and a migration plan. `Order`
  now uses 18-scale `Fixed` integers end-to-end (`last_trade_price`, events, depth/BBO, market data,
  wire v7, snapshot v11). `SymbolConfig` is replicated and enforced for the one symbol a
  process/cluster trades; multi-symbol isolation is deployment-level (one process per symbol).
- `market_data_system` is the reference market-data service: a separate crate/process that ingests the engine feed over Aeron (feature `aeron`, rusteron `=0.2.13`), direct NATS (`--nats-url` + repeatable `--nats-subject-prefix`, no feature gate) or the `--market-data-log` JSONL fallback and serves `/ws`, `/ws/<stream>`, `/stream`, `/health`, `/ready`, `/metrics` and the test page (`/`, `/app.js`, `/app.css`, `/info`). It is multi-symbol: `--symbol name:id:base:quote` and `--aeron-channel`/`--aeron-dir` are repeatable, each symbol gets its own feed and shadow state, and one shared hub serves every symbol. `--mark-url symbol:instrument:base-url` (repeatable) polls `perp-mark` and serves `<symbol>@markPrice`/`@markPrice@1s` with mark/index/funding, a cached subscribe snapshot and source health. `--archive-dir` records each consumed message to `<dir>/<symbol>.jsonl` and `--replay-dir` replays it through the same assembler without a media driver; `tests/archive.rs` covers record-then-replay. The connection owns the subscription set (Binance-style `<symbol>@<stream>` keys, 1024-stream cap); switching symbols is live `UNSUBSCRIBE`/`SUBSCRIBE` on the same socket, and payloads carry `s`/`S` so several symbols can share a connection. It assembles depth/BBO/bars, conflates diff depth at 100/1000 ms and follows `docs/MARKET_DATA_WEBSOCKET.md`. The terminal profile replays the last 50 cached trades on a `trade` subscribe (`snapshot:true`, oldest first; dedupe by `t`), while the fast profile stays live-only; latest-value streams hold the newest denied frame and flush it at the conflation deadline or frame-budget refill; held payloads reserve queue bytes and unsubscribe drops them before its ack; raw frames are written as `ByteString` over the shared `Bytes`, and subscribe-time snapshots encode after releasing the shared-state lock. `/klines` pipelines independent TDengine probes and reuses a short-lived `HistoryCatalog` (newest bar 500 ms for source selection, empty miss 50 ms, verified retention 60 s, cold KEEP probe single-flight); default-range `last_ts` stays a fresh point lookup. `/ready` also requires a frame/heartbeat within `--heartbeat-timeout-secs` (default 30); depth/bookTicker subscribers with an empty or stale cache send a stream-2010 snapshot request. The engine side is `src/market_data/aeron.rs` behind the `market-data-aeron` feature (one exclusive publication per stream, blocking publisher task, idle STATUS heartbeat, stream-2010 request subscription) plus the periodic reset snapshot in the leader watcher (`--market-data-aeron-snapshot-every-ms`). Runtime discovery (`docs/MARKET_DATA_DISCOVERY.md`) is implemented for file, NATS and Kubernetes `MarketDataRegistration` CRs (stored in etcd, listed read-only through the API server): `--discovery-*` adds a feed/WS entry without a restart, with `GET /discovery/status`, stale/retire handling and per-symbol cancellation; a writer deployment also materializes dynamic TDengine bars with a per-symbol Lease add/release, and the `market-data-register` binary gates target activation on a per-replica `--quorum` ready count plus at least one `history_ready` writer. Static `--symbol` remains the compatibility path; a discovery-enabled Kubernetes service is registration-only (#53b) and a configured mark source waits for its discovered symbol runtime. D4 is complete: per-replica `readyQuorum`, writer-only history ack, atomic `--discovery-state` snapshot, the JetStream KV registry (`--discovery-nats-kv-*`), the generic per-pod feed gate, the 1,000-symbol soak and the multi-replica restart/lease-failover tests are landed. `tests/parity.rs` proves two instances emit identical trade/BBO/depth/kline payloads and stable per-symbol metrics; the replica `/metrics` runbook is in `market_data_system/README.md`.
- `docs/MATCH_RESULTS.md` describes match-result delivery. Phases 1a–4 are implemented: events in
  `/write`, a replicated bounded event log in snapshots (v11), `POST /events` (with long-poll
  `wait_ms` ≤ 1000) + `GET /events/status`, `client_order_id` submission dedupe, gRPC
  `StreamEvents` (postcard-encoded pages over the gRPC listener), and a reference MQ bridge sidecar
  (`cargo run --bin events_bridge -- --engine <addr> --out <jsonl> --cursor <file>`).
  `--match-event-log` remains a node-local debugging sink. Event time is log order only
  (`(log_index, ordinal)`, no wall clock in `apply`); cursors are per deployment, which is already
  per instrument (see `docs/MATCH_RESULTS.md` §4.8).
