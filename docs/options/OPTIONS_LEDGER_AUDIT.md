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

## Remaining prioritized backlog

| Rank | Enhancement | Evidence and impact | Effort |
|---:|---|---|---|
| **#58a (P2)** | Add a non-terminal per-contract/per-user open-order index | `orders_by_contract` collects and sorts every order for the contract, and `user_orders(open_only)` filters retained terminal history. Terminal history is capped at 10,000 orders, but expiry/liquidation/BFF reads still pay for it. | Medium |
| **#58b (P2)** | Unify the remaining risk gates and notional semantics | The IM/MM formula is now shared, but `amend_intent` still reimplements a subset and omits target-close/checkpoint/OI/account-close gates. Short notional uses `max(S,K)` in one place and only `S` in another (`types.rs:343-345,615-617`). | Medium |
| **#58c (P2)** | Batch dispatcher preparation reads | `dispatch.rs` still performs one `order` RPC per claimed record (plus the now-cached contract read). A 128-record page should use `GetOrders`/one batched read and bounded concurrency instead of serial round trips. | Medium |
| **#58d (P2)** | Move terminal archive writes off the client-response path | `append_archive` performs blocking JSON writes and `sync_data()` while the apply path waits. Use a bounded writer task or buffered append with explicit durability semantics. | Medium |
| **#58e (P2, small)** | Replace bridge metric scans with counters | `bridge_stats`/`bridge_liability` rescan transfers and accounts; the bridge reconciliation loop invokes both. Keep a pending/terminal counter and an asset liability accumulator. | Small |
| **#58f (P2, small)** | Exercise snapshot overlap in a real test | The current snapshot test completes the snapshot then calls `Arc::make_mut` manually. Run apply during encode and assert `cow_clones`, and add scale cases near the terminal-order/contract/settlement caps. | Small |
| **#58g (P3)** | Slim `OptionPositionView` if the wire can change | Each row clones a full contract spec. A page-level contract map would avoid 512 clones, but that is a response-shape change and needs a client migration plan. | Medium |
| **#58h (P3)** | Remove or justify genuinely unused helpers | `OptionPositionRisk`, `api.rs` decode helpers, `dispatch.rs::target_map`, `ingest.rs::parse_target` and worker `liveRevision` are unused. `OptionEvent.notional` and `PendingAmend.previous_price/previous_volume/delta_hold` are serialized; keep them unless a wire decision is made. | Small |

`TODO.md` tracks this table as **#58** (P2, ranked 17) and the Billboard consistency fixes below as
**#53f** (P2, ranked 16).

## LiveContract / Billboard review

### What works

- The operator writes one `LiveContract` per spot/perp/option contract with terms, engine/feed/
  ledger references, grouping, a monotonic per-contract `revision`, the per-family `status.group`
  chain revision and the immutable settlement/tombstone block.
- Options target files, the options dispatcher/ingestor and market-data discovery consume the
  rendered phase/chain revision/group. Reverted catalog revisions are rejected, and the renderer
  only swaps a target set on a content change.
- The supervisor family shard and expiry/risk workers already read the group revision and phase
  instead of inventing a second lifecycle source.

### Gaps that matter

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

These consumer fixes are tracked as **#53f** in `TODO.md`; the ledger backlog is **#58**.

## Verification

Run from `options_ledger/`:

```text
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

All three pass after the landed changes. The suite covers 73 library tests plus the options E2E,
pipeline, HA, bridge, pricer and worker integration tests.

## Non-goals

- No changes to replicated accounting, premium/margin settlement, expiry settlement or ledger
  authority for money and positions.
- No wire/snapshot version bump for purely internal index changes. Removing serialized fields is a
  compatibility decision with a migration/test plan.
- No new direct etcd client. Kubernetes CRDs/API server remain the control-plane store.
