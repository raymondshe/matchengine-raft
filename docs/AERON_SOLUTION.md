# Aeron in matchengine-raft — Raft transport assessment and market-data egress design

> **Status (2026-12-16): historical investigation + design record; the market-data egress it
> proposed is implemented and in production use.** This document was written 2026-10-30 against
> `openraft` 0.10.0-alpha.37 (now stable 0.10.2). The original status ("no Aeron code exists",
> "adapter pending") is superseded: the engine has `match_engine/src/market_data/aeron.rs`
> (`market-data-aeron`, streams 2001–2007 plus stream-2010 snapshot requests), the consumer has
> `market_data_system/src/aeron_source.rs`, and the Linux IPC/multicast harness is
> `scripts/aeron-linux-lab.sh`. **Aeron is still not adopted for Raft transport** (Part I); the
> gRPC/tonic transport remains the only Raft transport. Current implementation status lives in
> [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md) (U10/U15 partial), the
> [market-data README](../market_data_system/README.md) and
> [`AERON_K8S_MESSAGE_BUS.md`](./AERON_K8S_MESSAGE_BUS.md); open follow-ups are TODO `#33`
> (leadership-scoped publication lifecycle), `#10` (real multi-host fabric) and `#13a`
> (image-registration race).

Date: 2026-10-30 · Reviewed 2026-11-04 · Condensed 2026-12-16; original section numbers are kept
for references from other documents and code comments (`§16` wire format).

## Part I — Raft transport assessment (§1–10)

### 1. Recommendation

**Do not move the Raft transport to Aeron.** The cheap wins originally recommended here — a binary
codec, pipelined appends, snapshot chunking and persistence — have since landed over gRPC
(`stream_append`, chunked `InstallSnapshot`, segmented WAL, atomic snapshots). Re-open the Aeron
transport decision only when a measured transport-bound target is missed (§9.4). If Aeron is ever a
hard requirement, use it as a transport-only layer under OpenRaft (§5), never Aeron Cluster.

**For market-data egress the answer is the opposite: adopt Aeron** (Part II). Publishing one-way,
ordered updates to many subscribers matches Aeron's model; the feed is derived from state the engine
already computes, and a slow consumer is isolated behind a bounded queue. That decision is
independent of the Raft-transport gate.

### 2. Scope: three things called "adopt Aeron"

| Option | Meaning | Verdict |
|---|---|---|
| A | Aeron as transport only under the existing `RaftNetworkV2` | Only coherent Raft-over-Aeron version; not adopted |
| B | Aeron Cluster as consensus | Java-only cluster server; a rewrite, out of scope |
| C | Aeron for client ingress only | Viable later, orthogonal; parked |
| — | Aeron for market-data egress | Implemented (Part II) |

### 3. Verified facts

- Rust ecosystem: `rusteron` 0.2.13 (`rusteron-client`, `rusteron-media-driver`) is the practical FFI
  wrapper over the Aeron C client; `aeron-rs`, `aeron` and `ergo-aeron-cluster` are stale or
  client-only. Nothing provides Raft-over-Aeron or a Rust cluster server. rusteron is pinned to
  `=0.2.13` (0.2.14+ uses an unstable API).
- Aeron transport: one-way pub/sub on `(channel, stream_id)`; reliable in-order delivery only while
  both ends are active (no store-and-forward); max message `min(term/8, 16 MiB)`; term buffers
  64 KiB–1 GiB; `offer` can return `BackPressured`; media driver is a separate per-host process;
  transport is plaintext; rusteron handles are `!Send + !Sync`, so they need a dedicated blocking
  thread.
- Aeron Cluster is a Java Consensus Module; the Rust crate is client-only.
- Repo baseline now: gRPC/tonic-only Raft RPCs, stable OpenRaft 0.10.2, durable segmented WAL +
  atomic snapshots, stream-append and cancellable snapshot transfer. No transport A/B benchmark has
  shown the transport is the bottleneck.

### 4–8. Fit, Option A sketch, costs

If built, the transport-only design needs a dedicated OS thread owning the rusteron client, a
correlation map for request/response, snapshot chunking bounded by `max_payload_length`, retry and
error mapping (backpressure, `NOT_CONNECTED`, term wrap), and tuned term sizes. Pilot convention:
`aeron_udp_port = http_port + 2000`; production uses a custom node address struct. Estimated effort
was ~4 weeks for one experienced Rust engineer; costs include a media-driver deployable on every
host, another failure mode, memory mapping (~288 MiB at 3 nodes with defaults, ~120 MiB tuned) and
plaintext transport. The staged plan (benchmark harness → codec/pipelining → snapshot streaming →
optional transport) should start only after §9.4 is met.

### 9. Decision gate

Do **not** reopen Aeron for Raft unless all preconditions hold: the gRPC path has been profiled and
the bottleneck is transport, p99 `append_entries` (64 KiB, 300 entries) is >2x the
transport-independent floor after the cheap wins, and a measured workload misses a target while the
leader is transport-bound. Vendor claims ("Aeron Cluster does 40 µs", "Aeron is faster than HTTP")
are not evidence for this stack; fsync/JSON/apply may dominate.

### 9.4 Concrete trigger to re-open this document

A measured 64 KiB/300-entry replication p99 >2x the transport-independent floor, or write throughput
plateaus below target with leader CPU idle on transport waits.

### 10. What to do instead, now

Keep gRPC/tonic and the documented cheap wins. Raft transport work is tracked as optional `#30`;
market-data egress below is independent. `docs/TRANSPORTS.md` records the gRPC-only decision.

## Part II — Market-data egress over Aeron (§11–26)

**Implemented status:** the deterministic tap, shadow book, wire encoder (wire v7, snapshot v11),
leader gating, JSONL sink, feature-gated Aeron `AeronSink` (exclusive publication per stream,
embedded or external driver, periodic reset snapshot, idle STATUS heartbeat, stream-2010 snapshot
request subscription) and consumer `AeronSource` are implemented. `tests/aeron.rs` verifies two
single-node subscribers receive identical frames under a 256-trade burst, and
`scripts/aeron-linux-lab.sh` validates Linux external-driver IPC and loopback multicast (with the
multicast scenario extended to assert wildcard receiver parity under a 300-order burst); cross-node
Kubernetes multicast is not yet validated. Remaining items: leadership-scoped publication lifecycle
(`#33`), real multi-host fabric (`#10`), concurrent image-registration determinism (`#13a`),
optional Archive transport.

### 11. Recommendation

Use Aeron as the engine→market-data edge for one-way, ordered, latency-sensitive frames, with a
deterministic feed derived off the matching path. Keep the engine's Raft consensus and storage
untouched. The design is implemented by the market-data pipeline in
`match_engine/src/market_data/` and the standalone [market-data service](../market_data_system/README.md).

### 12. Products and their source of truth

The engine's replicated order book/sequence/events are the source of truth. The feed derives trades,
BBO, depth snapshots/deltas, lifecycle, status, gaps and OHLC bars; downstream services never query
or mutate the engine's state machine on the ingest path. One process/cluster trades one symbol;
multi-symbol is deployment-level and every frame carries `symbol_id`.

### 13. Constraints

- Matching/apply stays deterministic and off the publish path: one bounded `try_send`; overflow marks
  `GAP`, never blocks apply.
- Timestamps are log-carried intake timestamps (not publish-time clocks), except idle STATUS/reset
  snapshot (engine clock) and `PurgeExpired` (`now_ms`); see `MARKET_DATA_PLAN.md`.
- Leader-only publishing by default; follower reads and handover use reset snapshots.
- A slow consumer must resynchronize from a snapshot, never back-pressure the engine.

### 14. Architecture

`apply` → depth journal + events → bounded tap → tokio processor (shadow book, BBO/last trade, bars)
→ wire encode → sink (Aeron/JSONL/NATS). A startup/takeover seeder builds the initial depth snapshot
from the state machine; the market-data task owns all derivation/encoding/IO. The separate consumer
service reconstructs per-symbol shadow state, serves Binance-style WebSocket streams and records
history; see `MARKET_DATA_WEBSOCKET.md` and `MARKET_DATA_PLAN.md`.

### 15. Channels and streams

One exclusive publication per stream (`TRADE`, `BBO`, `DEPTH_SNAPSHOT`, `DEPTH_DELTA`, `LIFECYCLE`,
`STATUS`, `BAR`; stream ids `base..base+6`, default base 2001) and a stream-2010 snapshot-request
subscription. Channel is `aeron:ipc` for co-located consumers, unicast UDP for a single collector,
or UDP multicast for many instances; never one unicast publication per market-data pod. NATS is the
documented fallback (`MARKET_DATA_PLAN.md` Profile N); Kubernetes transport constraints are in
[`AERON_K8S_MESSAGE_BUS.md`](./AERON_K8S_MESSAGE_BUS.md).

### 16. Wire format

A 64-byte little-endian header (`AMKT` magic, version 7, type, flags, `market_seq`, log position,
epoch, leader, `ts_ms`, `symbol_id`, `sub_seq`) followed by fixed bodies. Current prices/quantities/
fees are scale-18 `i128` (`Fixed`) with fee assets. `TRADE`/`LIFECYCLE` carry one entry's records in
ascending `(log_index, ordinal)`; `DEPTH_DELTA` carries post-entry totals; `BBO` is emitted for each
changed book. Additive fields are allowed only in `STATUS`; anything else bumps the version.
`wire::encode` / `wire::decode` in `match_engine/src/market_data/wire.rs` are the authoritative
codec (golden tests in the repo).

#### 16.1 Sequencing and deduplication (implemented)

Identity is `(symbol_id, stream_id, market_seq, sub_seq)`: `market_seq` is the replicated mutation
sequence (taker order sequence for `Place`, one per cancel/amend/expiry, stop cascades anchored to
the electing taker) and `sub_seq` is assigned per stream within the entry anchor; `(log_index,
ordinal)` remains the audit position. TRADE is uncapped (one message per taker); depth/BBO are one
message per changed entry; status every `status_every` sequences; `GAP` is diagnostic. A takeover
snapshot's boundary is the next sequence, so subscribers reconstruct the book from snapshot + deltas
without duplicate or missing fills.

### 17. Publishing rules

Publish only while leader (default), emit reset snapshots on leadership gain and periodically
(`--market-data-aeron-snapshot-every-ms`, default 30 s) so late subscribers can join, emit idle
STATUS heartbeats (`--market-data-aeron-heartbeat-ms`, default 1 s), emit closed and live OHLC bars
from taker timestamps, shed only `rested` lifecycle records above the batch cap (counted in STATUS),
and never sample trades. `GAP` marks queue overflow or source failure and triggers snapshot resync.

### 18. Leader changes, restarts, recovery

A new leader starts a new publication session with RESET + snapshot at its applied index; a
restart recovers from the engine snapshot v11 + WAL replay and does not duplicate published frames;
a follower installing a snapshot stops publishing until it becomes leader; consumers reconnect and
wait for the next RESET snapshot. Details and the snapshot-request flow are in the market-data
implementation and `MARKET_DATA_PLAN.md`.

### 19. Delivery contract

At-least-once delivery with deterministic dedupe keys; ordering per stream while connected;
snapshot + deltas can rebuild state; no persistence on Aeron itself (the service provides optional
JSONL archive/replay and TDengine history). Consumers must tolerate duplicates, a gap followed by
resync, and replayed archives.

### 20. Repo integration

Engine: `match_engine/src/market_data/` (`processor`, `wire`, sink traits, `aeron.rs` behind
`market-data-aeron`), CLI flags `--market-data-aeron-*`, feature `market-data-aeron`. Consumer:
`market_data_system/` (`aeron_source.rs` behind `aeron`; `--aeron-channel`, `--aeron-dir`,
embedded or external driver; NATS/JSONL fallbacks). Runtime/ops notes and flags are in
[`AGENTS.md`](../AGENTS.md), [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md) and the crate READMEs.
Keep allocation and scanning off `apply`; the journal is a reusable buffer drained per apply batch.

### 21. Operations

One supervised media driver per host (embedded driver for tests/one-host demo); tune term lengths
(trades/deltas 2–4 MiB, BBO/status 1 MiB, snapshots 4 MiB) and MTU; monitor offer failures,
back-pressure waits, tap queue high-water, publish lag, GAP count and snapshots; isolate the
plaintext Aeron network; every node may become leader, so every node needs a driver.

### 22. Testing and benchmarks

Implemented coverage includes deterministic sequencing, wire encode/decode golden tests, timestamp
and bar aggregation tests, processor gap/snapshot policy tests, embedded-driver publication,
stream-2010 snapshot request round-trips and two single-node subscribers verified for identical
frames under a 256-trade load, fragmented Aeron snapshot reassembly, the Linux external-driver
IPC/multicast lab (`scripts/aeron-linux-lab.sh`, whose multicast scenario now asserts wildcard
receiver channels and a 300-order two-subscriber parity burst), real NATS/Aeron transport fan-out
parity under load (`tests/transport_fanout.rs`, #18c) and feed-load benchmarks (`feed_load`).
Remaining evidence: real multi-host fabric and leadership-scoped publication lifecycle (`#33`,
`#10`); benchmark methodology and results live in [`PERFORMANCE.md`](./PERFORMANCE.md) and
`MARKET_DATA_PLAN.md`.

### 23. Staged plan and effort

The phases that do not require Aeron (deterministic tap/model, wire encoding, snapshots, bars,
JSONL/NATS sinks, consumer WebSocket/history service, dynamic discovery) are implemented. The
Aeron adapter and its embedded-driver/Linux IPC+multicast validation are done; multi-host
validation and leadership-scoped publication closeout remain (`#10`, `#33`).

### 24. Risks

The design's original risk table remains the checklist: multi-symbol fan-out (run one process per
symbol), lifecycle shedding (only `rested`), clock skew/non-monotonic intake timestamps (ordering
uses log position, bars carry window timestamps), tap queue sizing (configurable, bounded, GAP on
overflow). Additional current risks: single-node vs cross-node multicast validation, concurrent
image-registration race (`#13a`), and leader-change publication cleanup (`#33`).

### 25. Alternatives

Aeron (lowest latency, multicast/unicast, no broker; selected for the engine edge), gRPC
server-streaming (fine for a few consumers, no multicast), Kafka/NATS/Pulsar (durable brokers; NATS
is implemented as Profile N), raw UDP multicast (reinvents flow control), ZeroMQ (no guarantees),
Aeron Cluster (not applicable to OpenRaft).

### 26. Open questions

Resolved: `rusteron` 0.2.13 exposes exclusive publications (the sink uses
`async_add_exclusive_publication`) and the implementation uses one publication per stream; price
encoding is scale-18 i128/wire v7;
`symbol_id` comes from the one-symbol-per-process deployment; stream-2010 snapshot request is
implemented.

Still open:
- Aeron Archive client usage/retention (the service's JSONL archive/replay is implemented instead);
- unicast UDP port-per-stream vs shared port, and multicast availability in the target CNI/VPC
  (cross-node multicast remains unvalidated; see `#10` and `AERON_K8S_MESSAGE_BUS.md`);
- consumer preference for post-batch totals vs true diffs;
- lifecycle event visibility and whether `rested` may be shed for a particular downstream;
- bar stream placement/interval defaults and per-venue rate/burst profiles;
- whether the tap should also serve `/read orderbook_depth` views;
- shadow-book reconciliation cadence beyond the current snapshot/reset contract.

## Appendix A — verification log and history

The original 2026-10-30 investigation verified crate metadata/docs.rs/source for rusteron 0.2.13,
Aeron transport constants/delivery assurances and OpenRaft alpha.37 APIs without compiling or
running Aeron. The 2026-11-04 review added the gRPC pipelining/snapshot baseline. Since then the
implementation landed (`match_engine/src/market_data/aeron.rs`, `market_data_system/src/aeron_source.rs`,
Linux lab, K8s Profile A/N docs, tests and benchmarks above), and this document was condensed to a
decisions/design record. Open items are tracked in `TODO.md` (`#10`, `#13a`, `#33`).

## Appendix B — references

- rusteron: <https://github.com/gsrxyz/rusteron> · <https://docs.rs/rusteron-client/0.2.13/>
- Aeron: <https://github.com/aeron-io/aeron> · <https://aeron.io>
- Delivery assurances: <https://github.com/aeron-io/aeron/wiki/Message-Delivery-Assurances>
- Aeron Cluster (Java): <https://aeron.io/docs/distributed-systems-basics/consensus-algorithms/>
- Aeron Archive: <https://github.com/aeron-io/aeron/wiki/Archive>
- Aeron C driver: <https://github.com/aeron-io/aeron/tree/master/aeron-driver>
- ergo-aeron-cluster (client-only): <https://docs.rs/ergo-aeron-cluster/0.1.34/>
- OpenRaft network API: <https://docs.rs/openraft/0.10.2/openraft/network/>
- Repository: [`MARKET_DATA_PLAN.md`](./MARKET_DATA_PLAN.md),
  [`MARKET_DATA_WEBSOCKET.md`](./MARKET_DATA_WEBSOCKET.md),
  [`AERON_K8S_MESSAGE_BUS.md`](./AERON_K8S_MESSAGE_BUS.md),
  [`../market_data_system/README.md`](../market_data_system/README.md),
  [`MARKET_DATA_DISCOVERY.md`](./MARKET_DATA_DISCOVERY.md).
