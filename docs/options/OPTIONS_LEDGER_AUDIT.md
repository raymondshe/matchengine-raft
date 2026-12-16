# Options ledger and LiveContract Billboard review

Date: 2026-12-14

## Scope

This consolidates the `LiveContract`/Billboard usage review and the `options_ledger`
performance/cleanup review. Findings are based on the current source; the "landed" section is
verified by `cargo fmt`, Clippy and the full `options_ledger` test suite. The goal is to reduce
apply/read latency, allocation, API-server churn and duplicated code without changing replicated
accounting semantics, wire/snapshot formats or the authoritative ledger contract.

## Executive summary

- `options_ledger` already has the right foundations: copy-on-write snapshots, per-user/per-contract
  position indexes, per-user order history, pending-outbox indexes and incremental open-interest
  counters. The biggest remaining costs are paths that still scan retained order history and
  serial per-record RPCs in the workers.
- The highest-impact defects from the first pass are fixed: a margin quote no longer clones the
  entire ledger, account risk and sell caps use their position indexes, the targeted outbox claim
  stops after `limit`, settlement pages the contract index, and terminal order retention uses a
  membership set.
- `LiveContract` is effective as an operator-written projection and as an annotation source for
  options target files and market-data registrations. It is not yet the normalized read model that
  most services consume directly. A small set of consistency defects matter more than the unused
  fields.
- Cleanup must stay evidence-led. `OptionEvent.notional`, `PendingAmend.previous_*`/`delta_hold`
  and the canonical snapshot shape are serialized; removing them is a wire/snapshot change, not a
  free cleanup.

## Landed in this pass

| Change | Effect | Files |
|---|---|---|
| `OptionStateMachine::margin_quote` computes under the state lock | No full-ledger clone per quote and no `Arc`-induced COW copy of the ledger on a concurrent apply | `src/store/state_machine.rs`, `src/api.rs` |
| `state_digest` hashes the `Arc` snapshot off-lock | Removes the eager full-state clone from the backup/digest path; a concurrent apply may pay one COW copy, which is acceptable for a rare admin read | `src/store/state_machine.rs` |
| `account_risk_requirements` uses the direct `(user, contract)` position | Removed a scan of every position per account-risk read | `src/state.rs` |
| `user_overview` selects asset/contract/risk from `user_positions` | Bounded per-user work instead of a global position scan | `src/state.rs` |
| Sell caps use `user_positions` and `contract_positions` ranges | Short-notional/contract and open-interest caps no longer scan all positions | `src/state.rs` |
| `stats().pending_outbox` uses `outbox_pending.len()` | O(1) instead of scanning the outbox on every scrape | `src/state.rs` |
| `positions_page` starts at the cursor via a `BTreeSet` range | Later pages no longer filter the prefix of the index | `src/state.rs` |
| `positions_by_contract` resolves the spec and mark once per page | Removes per-row contract clone and mark-vector search on risk pages | `src/state.rs` |
| `position_view` shares a `position_view_with` helper | One closed-position rule for all views | `src/state.rs` |
| `response_records` does three direct outbox lookups | No full-outbox scan per intent/bind response | `src/state.rs` |
| Targeted `pending_outbox_page` lazily merges ordered per-target indexes with a `BinaryHeap` | A claim of `limit` records no longer materializes and sorts every target match | `src/state.rs` |
| `settle_expiry` pages `contract_positions` and checks completion through the same index | Settlement work is bounded by the contract's positions, not the whole position map | `src/state.rs` |
| Settlement emits each user's risk event inside `settle_position` | Removed the post-command scan of up to 500k settlement rows | `src/state.rs` |
| Terminal-order retention uses a derived `terminal_order_set` | `record_terminal_order` is O(1) instead of `VecDeque::contains` | `src/state.rs` |
| `remove_order` removes exact outbox-index keys | No per-target `retain` over the index on every terminal order | `src/state.rs` |
| `has_open_orders` runs only for `Settled`/`Delisted` transitions | Status writes that cannot need the check stay O(1) | `src/state.rs` |
| Snapshot load builds indexes once; install moves/clones the `Arc` body | Avoids a duplicate derived-index rebuild and a snapshot body copy | `src/state.rs`, `src/store/state_machine.rs` |
| Dispatcher caches the contract spec per claimed page | Removes one contract RPC per record when a page shares a contract | `src/dispatch.rs` |
| Shared `stress_margin_terms` helper for quote and account risk | One stress IM/MM formula instead of two copies; notional is returned once | `src/state.rs` |
| Risk worker short-circuits `Settled`/`Delisted` contracts | Idle ticks for terminal contracts skip mark and position reads | `src/risk_close.rs` |
| Removed the discarded `buyer_paid` computation | Dead local work on every fill | `src/state.rs` |

Added regression tests: `positions_page_resumes_after_the_cursor` and
`targeted_outbox_page_merges_targets_in_sequence_order`.

## Follow-ups landed 2026-12-15 (#58a–#58f)

| Change | Effect | Files |
|---|---|---|
| **#58a** derived `contract_orders`, `contract_open_orders` and `user_open_orders` indexes | `orders_by_contract` and `orders_for_user(open_only)` no longer scan retained history; `has_open_orders` is O(1). Indexes update on place/bind/confirm/fill/terminal/prune and rebuild once on snapshot load. | `src/state.rs` |
| **#58b** shared placement gates for amends and `max(S,K)` short notional | `amend_intent` now runs the same contract/target/bridge/last-trade gates plus the placement quote gates (checkpoint, account close-only, OI/short/position caps, reduce-only reservation excluding the amended order). Existing short positions use `max(S,K) × multiplier` notional in the account cap. | `src/state.rs`, `src/types.rs` |
| **#58c** batched `GetOrders` RPC and bounded preparation reads | The protobuf API adds additive `GetOrders` (up to 4096 ids, one state lock); the client chunks at 512 and falls back to 16-way bounded single-order reads on an older voter. The dispatcher reads a claimed page's intents in one call and prefetches contract specs with bounded 16-way concurrency. | `proto/ledger.proto`, `src/api.rs`, `src/client.rs`, `src/dispatch.rs` |
| **#58d** background terminal archive writer | Apply hands pruned rows to a bounded 256-batch `ArchiveSink` thread and returns without JSON encode/fsync. The writer coalesces queued batches and syncs each batch; overflow is explicitly best-effort and logged, and clean drop drains and joins the writer. Terminal-order cap pruning also archives the removed order. | `src/store/state_machine.rs`, `src/state.rs` |
| **#58e** incremental bridge counters and liability accumulator | `bridge_stats`/`bridge_liability` and `stats()` use retained terminal counters and a per-asset user-collateral accumulator maintained by every user bucket change and rebuilt on load. Bridge failure stays idempotent without duplicate terminal entries. | `src/state.rs` |
| **#58f** real snapshot/apply overlap and cap-boundary tests | The 100k-position snapshot test starts `build_snapshot`, applies a real Raft entry while the encode holds the Arc, and asserts `cow_clones == 1` with the snapshot retaining the pre-apply sequence. Exact-boundary tests cover terminal orders, contracts and settlement records. | `src/store/state_machine.rs`, `src/state.rs` |

## Completed P3 cleanup (#58g–#58h, 2026-12-15)

| Piece | Change | Effect | Files |
|---|---|---|---|
| **#58g** page-level position shape | `positions_page` and `positions_by_contract` now return `OptionPositionPage`: a `contracts` map and a `marks` map keyed once per distinct contract on the page plus flat `positions` rows. `OptionPositionView` remains for single-position and user-state/overview reads. The risk-close worker, `OptionLedgerClient`, the status console (and its JS) and tests were migrated; the console still renders the same position columns. | A 512-row risk page clones one contract spec per distinct contract instead of 512 full specs. The two read keys are a response-shape change; all in-tree clients are migrated. | `src/types.rs`, `src/state.rs`, `src/store/state_machine.rs`, `src/client.rs`, `src/risk_close.rs`, `src/status.rs`, `ledger/web/console-lite/app.js` |
| **#58h** dead-helper cleanup | Removed unused `OptionPositionRisk`, `api.rs` decode helpers (`decode_account`/`decode_order`/`decode_outbox`/`decode_cursor`), `dispatch.rs::target_map`, `ingest.rs::parse_target` and the unused worker `OptionTargetEntry.live_revision` field. Kept serialized `OptionEvent.notional` and `PendingAmend.previous_*`/`delta_hold` fields. | Reduces dead API surface; operator `liveRevision` annotations still parse/are ignored by the worker target parser. | `src/types.rs`, `src/api.rs`, `src/dispatch.rs`, `src/ingest.rs`, `src/targets.rs` |

`TODO.md` tracks #58 as complete (P2 #58a–#58f plus P3 #58g–#58h). The Billboard consistency fixes
below were landed as **#53f** (P2) on 2026-12-15.

## LiveContract / Billboard review

**Resolution (2026-12-15):** all six consumer gaps below were fixed by **#53f** (see
`TODO.md` History): expiry-scoped option registration families, the deployment slot in
`spot_feed`, real supervisor `engine_members` in BFF targets, one BFF/terminal risk-phase set
with the compact `GET /demo/api/target-phases` refresh, explicit reserved-field documentation,
and `contract_hash` as the projection's terms-change gate. No product service watches
`livecontracts` directly; the direct-etcd B5 service remains deferred (#53e).

### What works

- The operator writes one `LiveContract` per spot/perp/option contract with terms, engine/feed/
  ledger references, grouping, a monotonic per-contract `revision`, the per-family `status.group`
  chain revision and the immutable settlement/tombstone block.
- Options target files, the options dispatcher/ingestor and market-data discovery consume the
  rendered phase/chain revision/group. Reverted catalog revisions are rejected, and the renderer
  only swaps a target set on a content change.
- The supervisor family shard and expiry/risk workers already read the group revision and phase
  instead of inventing a second lifecycle source.

### Gaps found (fixed by #53f)

1. **Stale target metadata in the terminal.** The options view deliberately disables the desk
   poll (`App.tsx`), but the options target list (including `phase`) comes from that same desk
   state. A phase/revision change after page load is not reflected until a reload or a desk view
   switch. The BFF's `feed_pending` gate is also stricter/looser than the ticket: the BFF accepts
   `feed_pending`, while `OptionTicket.tsx` treats every phase except `trading`/`listed`/`ready`
   as closed. The same page can therefore show "closed" while the BFF would accept the order.
2. **Family identity is inconsistent.** Options `MarketDataRegistration` uses the underlying code
   (`QQQ`) as `family` (`render.rs`), while `LiveContract` uses the expiry-scoped
   `option_family` (`QQQ-261225`). Two expiries of one underlying merge into one discovery group,
   so a group-level phase/revision can be applied to the wrong expiry.
3. **Supervisor BFF targets omit members.** `LiveContract.engine.members` is populated, but the
   order-system target renderer emits an empty member list for supervisor targets. The BFF client
   then has only one engine address and cannot retry across the slot's voters after a leader
   change. Dedicated targets already get the member list.
4. **Fields claim more than they provide.** `status.history_ready` is hardcoded `false`,
   `status.risk` and `status.ledger_applied_seq` are `None`, and spot/perp `spec.ledger` is `None`.
   No product service lists or watches `livecontracts`, so these fields are currently schema
   documentation rather than gates. Either populate and consume them, or mark them explicitly as
   reserved; a field that silently defaults to "not ready" is a trap for the next consumer.
5. **`spot_feed` assumes slot 0.** `billboard.rs::spot_feed` passes slot `0` to `contract_feed`
   even for a nonzero supervisor slot, so a spot deployment's feed block can name the wrong
   per-slot channel.
6. **`contract_hash` has no consumer.** It is computed and stored but nothing compares it. It
   could become the cheap "terms changed?" gate for reconcile, or be removed from the rendered
   annotation set.

### Recommended order

1. **Consistency fixes (small, high value).** Make the registration family expiry-scoped, pass the
   deployment slot to `spot_feed`, align the BFF and terminal phase sets (treat `feed_pending` as
   orderable in the ticket), and keep the options target metadata fresh with a lightweight
   phase/revision read instead of re-enabling the full desk poll.
2. **Routing completeness.** Render `LiveContract.engine.members` into supervisor BFF targets and
   add a test that kills the leader and proves the client follows a member/hint. Do not add a
   second routing authority.
3. **Decide what Billboard is.** If it is a public read model, add a manager list/detail endpoint
   with revision filters and let services read it through the manager, not by joining CRDs. If it
   is an internal projection, document that and stop advertising unpopulated fields. Do not add
   direct etcd clients.
4. **Populate or reserve.** `risk`, `history_ready`, `ledger_applied_seq` and spot/perp `ledger`
   need a producer and a consumer, or a comment that they are reserved. Do the same for worker
   `liveRevision` and `observed_revision` before deleting anything.
5. **Terms hash.** Use `contract_hash` to skip unchanged reconciles/annotations, or drop it from
   the rendered payload.

These consumer fixes were landed as **#53f**. The options-ledger audit backlog #58 is complete
(#58a–#58f P2 follow-ups plus #58g–#58h P3 cleanup).

## Verification

Run from `options_ledger/`:

```text
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

All three pass after the landed changes. The suite covers 85 library tests plus the options E2E,
pipeline, HA, bridge, pricer and worker integration tests.

## Non-goals

- No changes to replicated accounting, premium/margin settlement, expiry settlement or ledger
  authority for money and positions.
- No wire/snapshot version bump for purely internal index changes. Removing serialized fields is a
  compatibility decision with a migration/test plan.
- No new direct etcd client. Kubernetes CRDs/API server remain the control-plane store.
