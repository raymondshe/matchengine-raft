# Codebase size, duplication and dead/outdated-code audit

**Date:** 2026-12-16
**Baseline:** `041fc3d` plus the existing dirty working tree
**Scope:** all tracked files from `git ls-files` (763 files). The audit is read-only: no
production code, tests, manifests or existing docs were changed. Ten untracked working-tree
files (reviews and new terminal/ledger files) are excluded from the tracked totals below.
**Companion docs:** [`SHARED_COMPONENTS.md`](./SHARED_COMPONENTS.md) is the earlier duplication
review and crate-extraction proposal. This report refreshes its measurements for the current
eight-crate repository and adds the larger generated/asset, manifest, docs, script and dead-code
findings. [`PROJECT_STRUCTURE.md`](./PROJECT_STRUCTURE.md) describes the crate layout.

> **Status (2026-12-17):** partly executed since the audit. `matchengine-service` and
> `matchengine-ledger-kit` now live in `shared/` (#4/#5 first slices), the non-adopted
> `level_book`/`sorted_book` benches were removed (#7), and several superseded design/review docs
> were condensed or removed (#8). Remaining priorities: Archify export deduplication (#1), root
> Cargo workspace/lockfile (#2), fixture generation (#3), generic ledger layers (#6), testkit
> adoption (#9), script/frontend dedup (#10) and the remaining docs consolidation. Measurements
> below are the 2026-12-16 baseline.

## 1. Executive summary

The ">500k lines" impression is real but mostly not handwritten production logic. A raw
`git ls-files | xargs wc -l` reports about **657.8k** "lines", of which **612.9k** are text lines
and the remaining **~44.9k** are newline bytes counted inside 25 binary image files (13.5 MB of
PNG/JPG). Of the 612.9k text lines:

- **169,165 lines (27.6%)** are ten generated Archify HTML architecture documents. They share
  **11,017 identical lines** of viewer CSS/JS/i18n/licensing boilerplate; all ten documents
  together contain only 13,488 distinct lines and 219-491 non-common lines each.
- **30,626 lines (5.0%)** are nine lockfiles, including **28,706 lines across eight Cargo.lock
  files**.
- **~103,000 lines (17%)** are Rust tests: 63,654 lines in `tests/` / `*tests.rs` files plus
  approximately 39,500 lines of inline `#[cfg(test)]` modules inside `src/` (approximate brace
  scan; see methodology). The actual handwritten production Rust (excluding test modules and
  benchmarks) is roughly **164,000 lines** including binaries.
- **59,781 lines (9.8%)** are Markdown documentation (46,507 in `docs/`, 13,274 in root files
  such as `TODO.md`, `AGENTS.md`, `README.md` and `README_CN.md`).
- **19,499 lines** are YAML, of which two repetitive Kubernetes fixtures
  (`deploy/options-qqq.yaml` and `deploy/quickstart/platform.yaml`) alone are 10,259 lines.
- **20,850 lines** are TypeScript/TSX/CSS/frontend source (19,184 in `trading_terminal/` and
  small web assets in other crates) and **9,666 lines** are embedded console HTML/JS.

A **100k-line reduction is comfortably achievable without deleting tests or behavior**. The
first two mechanical items alone — deduplicating/retiring generated Archify exports and
unifying the Cargo lockfiles — remove roughly **175k-190k lines**. A further **15k-25k lines**
of real source and configuration consolidation is credible through a shared ledger/service kit,
generated Kubernetes fixtures, script/test cleanup and removal of non-adopted prototypes.

## 2. Measurements

### 2.1 Methodology and caveats

- Counts use tracked paths from `git ls-files` (working-tree contents, so uncommitted edits are
  included). Files are read as bytes; files containing NUL bytes in the first 8 KiB are treated
  as binaries and excluded from line tables (25 files, 13,461,767 bytes).
- Inline test sizes are **approximate**, derived by locating `#[cfg(test)] mod ...` blocks and
  matching braces (or resolving file-based test modules). This over/under-counts slightly
  around braces in strings/macros; it is intended for order-of-magnitude separation, not exact
  attribution.
- Another workstream has uncommitted modifications in `ledger/src/ingest.rs`,
  `k8s_control_plane/src/operator.rs`, `k8s_control_plane/src/render.rs` and related files.
  Those paths were read only; small count drift (a few lines) during the audit is possible.
- `market_data_system/web/lightweight-charts.js` is vendored minified JS: 7 physical lines but
  198,600 bytes. It is not counted as handwritten source.

### 2.2 Text lines by category

| Category | Lines | Files | Notes |
| --- | ---: | ---: | --- |
| Rust `src` (non-bin, incl. inline tests) | 190,672 | 181 | ~151k production + ~39.5k approximate inline tests |
| Rust `src/bin` | 13,265 | 28 | 17 ledger/worker binaries across spot/perp/options |
| Rust `tests/` and `*tests.rs` | 63,654 | 78 | integration tests and separate test modules |
| Rust benches | 11,356 | 25 | incl. two non-adopted book prototypes (2,069) |
| Rust examples | 1,144 | 7 | replay/dump tools |
| **Rust subtotal** | **280,091** | **319** | |
| Generated Archify HTML docs | 169,165 | 10 | 9.77 MB; 11,017 common lines |
| Custom HTML wireframe | 582 | 1 | `docs/options/options-terminal-wireframe.html` |
| Archify SVG exports | 3,121 | 2 | 473,796 bytes; generated diagram exports |
| Markdown in `docs/` | 46,507 | 80 | |
| Markdown at root/READMEs | 13,274 | 31 | incl. `TODO.md` 4,414, `AGENTS.md` 972 |
| Lockfiles | 30,626 | 9 | 8 Cargo.lock = 28,706; npm lock = 1,920 |
| Frontend TS/TSX/CSS | 20,850 | 82 | `trading_terminal/` 19,184 + crate web CSS |
| Embedded console HTML/JS | 9,666 | 13 | HTML 5,290 + JS 4,376 |
| YAML | 19,499 | 48 | Kubernetes/CI/observability manifests |
| Shell/Python scripts | 15,912 | 63 | 45 scripts under `scripts/` = 15,405 |
| Proto definitions | 1,061 | 7 | |
| JSON/JSONL fixtures | 916 | 38 | |
| Other text | 1,669 | 35 | `.toml`, `.dockerfile`, templates, misc |
| **Total text** | **612,939** | **738** | binaries excluded (25 files) |

The raw `wc -l` total is **~657.8k** because binary image files contain ~44.9k newline bytes.
Directory-level subtotals (text lines) are: `docs/` 219,375; `k8s_control_plane/` 84,913;
`match_engine/` 72,968; `market_data_system/` 44,915; `perp_ledger/` 40,326;
`options_ledger/` 39,696; `ledger/` 33,819; `order_system/` 32,133; `trading_terminal/` 21,762;
`scripts/` 15,405; root files 7,249; `.github/` 376.

### 2.3 Where the >500k impression comes from

| Bucket | Lines | Share of text | Assessment |
| --- | ---: | ---: | --- |
| Generated Archify HTML + SVG | 172,286 | 28.1% | Generated presentation artifacts; replace/share viewer |
| Rust tests (separate + inline approx.) | ~103,000 | 16.8% | Real coverage, valuable; keep, don't count as bloat |
| Markdown docs + root docs | 59,781 | 9.8% | Much active; some superseded/point-in-time docs |
| Lockfiles | 30,626 | 5.0% | Mechanical consolidation via a workspace |
| Handwritten production Rust (`src` + `bin`) | ~164,500 | 26.8% | Main codebase; ~10k lines of real duplication |
| Frontend + embedded consoles | 30,516 | 5.0% | Real UI; small shared-theme/code savings |
| YAML | 19,499 | 3.2% | Repeated full-chain fixtures account for >half |
| Scripts/other/config/proto | ~23,000 | 3.8% | Some shared-helper duplication |

### 2.4 Duplicated generated assets

#### Archify architecture HTML (largest single saving)

All ten `docs/**/*.html` architecture pages (excluding the 582-line wireframe) are standalone
Archify 3.3.5 exports. Each embeds the same viewer stylesheet, scripts, font base64, i18n JSON
and license notices, then one SVG diagram and optional source-evidence JSON.

| File | Lines |
| --- | ---: |
| `docs/kubernetes-console-architecture.html` | 17,203 |
| `docs/matchengine-raft-spot-perp.html` | 17,029 |
| `docs/options/options-system-architecture.html` | 17,011 |
| `docs/matchengine-raft-architecture.html` | 16,912 |
| `docs/perp/perp-ha.html` | 16,912 |
| `docs/matchengine-raft-thread-model.html` | 16,846 |
| `docs/matchengine-raft-runtime.html` | 16,842 |
| `docs/order-clearing-engine.html` | 16,830 |
| `docs/historical-bars-tdengine.html` | 16,792 |
| `docs/ledger-scale-design.html` | 16,788 |
| **Total** | **169,165** |

- Lines shared by all ten: **11,017**. Union of distinct lines across all ten: **13,488**.
- Non-shared content per document: **219-491 lines** (the actual diagram plus optional evidence).
- Bytes: **9.77 MB** for the ten HTMLs; the two generated SVGs add 473,796 bytes/3,119 lines.
- They are linked from about a dozen Markdown documents (for example
  [`OPTIONS_SYSTEM_DESIGN.md`](./options/OPTIONS_SYSTEM_DESIGN.md),
  [`LEDGER_SCALE_DESIGN.md`](./LEDGER_SCALE_DESIGN.md),
  [`KUBERNETES_CONTROL_PLANE.md`](./KUBERNETES_CONTROL_PLANE.md),
  [`RUNBOOK.md`](./RUNBOOK.md), [`perp/README.md`](./perp/README.md)).
- `.archify/` is untracked and gitignored (71 MB of generation runs/screenshots), so there is
  no tracked source-of-truth to regenerate from today. Options:
  1. Keep one shared viewer asset (one copy of the ~11k-line template) plus one compact
     SVG/JSON payload per diagram, or
  2. Commit only lean SVG/PNG exports and generate the interactive HTML on demand via the
     Archify skill, or
  3. Move generated pages out of the tracked tree (docs site/artifact) and leave links to the
     existing SVG/screenshots.
  Any option must preserve the license/attribution notice once in the shared viewer and update
  the existing Markdown links. Replacing the duplicate boilerplate saves about
  **154,000-169,000 lines**; the two SVGs are also generated exports (3,119 lines).

#### Embedded console assets (smaller, already partly shared)

| Crate | Assets | Lines | Notes |
| --- | --- | ---: | --- |
| `match_engine/web/console` | `index.html`, `app.js`, `app.css` | 1,459 | Embedded by `network/console.rs` |
| `ledger/web/console` | `index.html`, `app.js`, `app.css` | 1,347 | Full ledger console |
| `ledger/web/console-lite` | `index.html`, `app.js`, `app.css` | 429 | Shared by perp/options status consoles via relative `include_str!` |
| `order_system/web` | `index.html`, `app.js`, `app.css` | 2,960 | Already includes `match_engine/web/console/app.css` |
| `market_data_system/web` | `index.html`, `app.js`, `app.css` | 1,438 | Plus 198.6 KB vendored `lightweight-charts.js` |
| `k8s_control_plane/static` | `index.html` | 3,690 | Inline SPA |
| `trading_terminal` | React/TS/CSS | 19,184 | Includes tests; CSS is 2,190 lines |

- `match_engine/web/console/app.css` and `ledger/web/console/app.css` are **93% similar**
  (345/351 lines matched); a shared base theme saves ~300 lines and prevents drift.
- The console action-header guard is duplicated in engine console, ledger console and
  `order_system/src/api.rs` (see [`SHARED_COMPONENTS.md`](./SHARED_COMPONENTS.md) §4 rows
  3-4); schema/guard extraction is a low-risk service-kit slice.
- `order_system` already reuses the engine CSS and `perp`/`options` already reuse
  `console-lite`; reuse there is working and should be extended rather than replaced.
- `market_data_system/web/lightweight-charts.js` is minified vendor code; not a line-count
  target, though producing it at build time instead of committing 199 KB is optional hygiene.

### 2.5 Duplicated Kubernetes fixtures

`k8s_control_plane` has 19,079 lines of manifest YAML. Two fixtures dominate:

| File | Lines | Repetition |
| --- | ---: | --- |
| `k8s_control_plane/deploy/options-qqq.yaml` | 6,945 | 82 `OptionSeries` + 82 `TradingSymbol` + 82 `SymbolDeployment` + 82 `SymbolRoute` + 1 shard/etc. |
| `k8s_control_plane/deploy/quickstart/platform.yaml` | 3,314 | 20 `OptionSeries`, 22 `TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, plus cell/ledger/perp/options/order-system objects (112 YAML documents) |

These are hand-maintained expanded catalogs of the same shape the control plane already
renders. A compact chain specification plus a generator (or manager-generated manifests
checked in only for lab use) can shrink the two files from **10,259 lines** to roughly
**500-1,500 lines**, saving **~8,500-9,500 lines** in fixtures alone while keeping
`kubectl apply -f` usable via a generated file in CI/lab workflows. This is a medium-risk
change because `RUNBOOK.md`, `options-orbstack-smoke.sh`, `docs/options/OPTIONS_SYSTEM_DESIGN.md`
and live lab state reference these exact object names and targets; coordinate with the active
`k8s_control_plane` workstream before editing.

### 2.6 Cross-crate Rust duplication (measured)

Similarity is `SequenceMatcher` ratio over physical lines; `matched` is the number of matched
lines. This updates [`SHARED_COMPONENTS.md`](./SHARED_COMPONENTS.md) §4 for the three ledger
crates that now exist (`ledger`, `perp_ledger`, `options_ledger`).

| Component | Copies (lines) | Similarity (matched lines) | Consolidation potential |
| --- | --- | --- | --- |
| `src/network/grpc.rs` | ledger 816, perp 831, options 831 | 0.98 (810), 0.98 (810), 1.00 (829) | One generic Raft gRPC transport with per-product proto/service names; save ~1,650 |
| `src/network/mod.rs` | 86 × 3 | 1.00 (86) | Identical helper (`raft_addr_from_http` etc.); save ~172 |
| `src/submit.rs` | 488, 487, 487 | 0.98-1.00 (480-487) | Identical submit coalescer/queue; save ~975 |
| `src/bridge.rs` | perp 520, options 520 | 0.92 (477, only 86 changed lines) | Identical bridge state machine with spot/perp vs spot/options names/types; save ~500-520 |
| `src/dispatch.rs` | perp 895, options 880 (ledger 1,581 diverged) | 0.80 (714) | Shared claim/lease→engine batch→ledger bind loop; parameterize product commands/keys; save ~500-700 |
| `src/client.rs` | perp 1,382, options 1,379 (ledger 994) | 0.65 (898) | Shared leader-aware gRPC client/redirect/retry; save ~600-850 |
| `src/api.rs` | ledger 764, perp 1,233, options 1,318 | 0.62-0.68 (649-872) | Shared service scaffolding/status/console/health plumbing with product dispatch; save ~800-1,100 |
| `src/status.rs` | perp 631, options 597 (ledger 61) | 0.70 (427) | Shared health/metrics/console server; save ~400-500 |
| `src/wire.rs` | 120, 112, 112 | 0.81-0.85 (94-95) | Shared length-prefixed postcard framing helper; save ~150 |
| `src/bin/perp-bridge.rs` vs `options-bridge.rs` | 228, 228 | 0.88 (201) | Same worker CLI/loop; save ~200 |
| `src/bin/perp-ledger.rs` vs `options-ledger.rs` | 344, 326 | 0.76 (253) | Shared ledger binary bootstrap; save ~150-250 |
| `build.rs` / `proto/ledger_raft.proto` | 19 × 3 / 50 × 3 | identical build.rs; similar proto envelopes | Shared build helper / proto include; save ~50-100 |
| `ledger/src/lease.rs` vs `market_data_system/src/history/lease.rs` | 878, 978 | 0.87 (805) | Shared K8s Lease client; save ~850-950 |
| Tests: perp vs options `bridge`/`status`/`ha` | 514+533, 353+265, 361+789 | matched 349 / 219 / 295 | Shared test scenarios/harness; save ~500-900 without dropping coverage |

Additional smaller duplication noted in [`SHARED_COMPONENTS.md`](./SHARED_COMPONENTS.md) §4
(console schema/action guard, snapshot framing/atomic write, `now_ms` in many files, service
shutdown paths, control-plane domain enum copies) remains valid; the numbers there are from
2026-12-05 and should be refreshed as slices land. `match_engine/src/store/log_store.rs` and
`StorageConfig`/domain types are already reused correctly and are the model to follow.

### 2.7 Outdated or point-in-time documentation and code

These are editorial candidates, not mechanical deletes; owners should confirm before removing
history/decisions.

| Path | Lines | Evidence / assessment |
| --- | ---: | --- |
| `docs/spot/IN_MEMORY_ASSET_MANAGEMENT.md` | 2,377 | Investigation/design dated 2026-12-01; slices 0-4 implemented in `ledger/`, current contract is summarized in `ledger/README.md` and `AGENTS.md`. Condense to decisions/links: save ~1,500-2,000. |
| `docs/DEMO_ORDER_SYSTEM.md` | 1,366 | Last updated 2026-11-04; predates ledger-only default, perp/options BFF and terminal changes; `order_system/README.md` is the current 491-line reference. Condense/retire old design detail: save ~800-1,000. |
| `docs/THIRD_PARTY_INVESTIGATION.md` | 1,638 | Historical external-repo survey; conclusions already in TODO/PERFORMANCE; archive or condense: save ~800-1,200. |
| `docs/perp/PERPETUAL_DESIGN.md` | 1,422 | Design proposal whose foundation/vertical slices are implemented; product README + AGENTS own the current contract. Keep decisions, trim implemented guide: save ~600-800. |
| `docs/AERON_SOLUTION.md` | 1,195 | Explicitly stale status: says "No Aeron code exists in this repo" and "Aeron adapter ... pending" against alpha.37 baseline, while `match_engine/src/market_data/aeron.rs` (426 lines), `market_data_system/src/aeron_source.rs` (613 lines) and the Aeron lab exist. Archive/condense: save ~800-1,000. |
| `docs/spot/LEDGER_RAFT_IMPLEMENTATION.md` | 870 | Implementation blueprint already landed and duplicated in `ledger/README.md`; keep architecture decisions: save ~400-600. |
| `docs/options/OPTIONS_SYSTEM_SURVEY.md` | 827 | Research input superseded by `OPTIONS_SYSTEM_DESIGN.md`; trim to survey summary: save ~300-500. |
| `docs/MARKET_DATA_SYSTEM_AUDIT_2026-11-30.md` | 746 | Point-in-time audit with a long remediated-findings history; unresolved items live in TODO. Archive/condense after checking open findings: save ~300-500. |
| `docs/RAFT_REVIEW.md` + `docs/CODE_REVIEW.md` | 416 + 392 | Reviews against old versions/diff ranges; findings either fixed or in TODO. Archive/condense: save ~500-700. |
| `docs/zh-CN/*` + `README_CN.md` | ~3,072 | Translations duplicate English content; update cadence differs (last zh-CN edit 2026-12-15). Keep if Chinese docs are a product requirement; otherwise a policy decision, not a code cleanup. |

Editorial docs consolidation is roughly **4,000-6,000 lines** if the superseded design/review
prose is condensed rather than simply hidden. `docs/RUNBOOK.md` (2,657),
`docs/KUBERNETES_CONTROL_PLANE.md` (2,539), `docs/API_REFERENCE.md` (974),
`docs/HISTORICAL_BARS.md` (2,053), `docs/PERFORMANCE.md` (2,176), `AGENTS.md` (972) and the
product READMEs are active references and should not be bulk-deleted. `TODO.md` (4,414 lines)
is an active issue log; archival of completed sections could save ~2,000-3,000 lines but needs
a project-owner policy because other workflows quote it.

Non-adopted benchmark prototypes are truly removable: `match_engine/benches/level_book.rs`
(1,061 lines) and `sorted_book.rs` (1,008 lines) are explicitly documented as not production
and not adopted in `AGENTS.md` and `docs/PERFORMANCE.md`; the measured conclusions are already
recorded. Removing both files plus their `[[bench]]` entries saves exactly **2,069 lines** and
compile time with no production behavior change (only `apply_path`, `book_replay`,
`replay_mix` are in the bench-regression CI gate).

### 2.8 Scripts and other duplication

- `scripts/` is 15,405 lines across 45 shell/Python scripts. Helper functions are repeated
  across files: `cleanup` appears in 10 scripts, `usage` in 8, `die` in 5, `rpc`/`place_order`/
  `wait_http`/`wait_ready`/`write_config` in 4 each, plus repeated `start_node`/`poll_ready`
  logic in the OrbStack/drill scripts. A `scripts/lib.sh` for logging/HTTP wait/kubectl
  preflight and shared drill helpers is a safe ~300-600 line reduction.
- The three order-flow simulators (`scripts/spot-sim.py` 482, `perp-sim.py` 753,
  `options-sim.py` 1,086 = 2,321 lines) each define the same `fmt`/`quantize`/`BffError`/`Bff`
  client skeleton; spot vs perp match 173 of the first 340 lines (0.51 similarity), perp vs
  options 119 (0.35), spot vs options 113 (0.33). A `scripts/sim_common.py` or one subcommand
  simulator can save ~500-800 lines without changing their CLI behavior.
- `scripts/operator-acceptance.sh` (2,211), `options-supervisor-drills.sh` (498),
  `options-expiry-rotation-drills.sh` (332) and `ledger-hpa-drill.sh` (354) share assertion,
  port-forward and supervisor-config helpers; deduplicating those helpers is another
  ~200-400 lines.
- `scripts/check-docs.py` (304) enforces doc/code sync; keep it and extend it if generated
  export conventions are changed.

### 2.9 Legacy/conditional code paths to verify before deleting

- `order_system` still carries `OrderEntryMode::Inline` (the migration fallback) and direct
  engine-write branches alongside the ledger-only default. `order_system/README.md` already
  documents inline as controlled rollback; removing it (and the `--order-entry` switch) is
  possible only after confirming no deployment/target still uses targets without a ledger.
  `engine_grpc.rs` is still needed for engine reads, so the saving is mostly the inline
  write/cancel/amend branches, not the whole client (investigate ~1,000-2,000 lines; not
  counted in the top-10 total).
- `order_system/src/private_events.rs` (141 lines) is labelled a legacy single-purpose
  wrapper around the shared `EventHub`, but `docs/API_REFERENCE.md` still documents the route
  as available; keep it as a compatibility route unless API consumers are retired.
- `k8s_control_plane/deploy/terminal.yaml` (255 lines) is a documented legacy fallback for the
  OrbStack lab; it is still referenced by `docs/RUNBOOK.md`, `README.md` and `README_CN.md`.
  Retire only together with those instructions.
- `order_system/src/freeze.rs` (1,215) intentionally mirrors the demo estimate policy in
  `docs/spot/FEE_DEDUCTION.md`; it is not dead, but its fee/notional rules overlap the ledger
  settlement semantics. Sharing a pure calculation helper would prevent drift rather than
  deleting the demo fallback.
- `ledger` has its own full console (`ledger/src/console.rs` 1,755 + 1,347 asset lines) while
  `perp_ledger` and `options_ledger` share `console-lite` (429 asset lines). Migrating the full
  console to a shared schema/theme is a larger UI refactor; only the shared base CSS/action
  guard (≈300-500 lines) is a clear low-risk first slice.

## 3. Priority recommendations and estimated savings

Estimates are physical-line reductions; they are deliberately ranges where a refactor keeps
some product-specific glue. The top four items are mechanical/generated and carry little
behavior risk; the rest are source refactors or editorial cleanups.

| Priority | Opportunity | Type | Est. lines saved | Risk / conditions |
| --- | --- | --- | ---: | --- |
| 1 | Replace/share the ten generated Archify HTML docs (and optionally the two SVG exports): one viewer + per-diagram payloads, or lean exports/on-demand generation | Generated assets | **155,000-172,000** (HTML alone 169,165; +SVG 3,119) | Low code risk; must preserve interactive links from Markdown, Archify license/attribution and `.archify/` regeneration workflow |
| 2 | Root virtual Cargo workspace with one `Cargo.lock` for the seven workspace-able crates (keep fuzz crate out if nightly/libFuzzer isolation is required; keep npm `package-lock.json`) | Mechanical build/config | **19,000-22,000** | Low-medium; update per-crate `--locked` CI jobs, Docker build contexts and manifests to copy the root lock; no behavior change |
| 3 | Replace the two expanded Kubernetes fixture catalogs (`options-qqq.yaml` 6,945 + `quickstart/platform.yaml` 3,314) with compact chain specs + generator/manager-rendered manifests | Generated fixtures | **8,000-9,500** | Medium; exact object names/targets used by RUNBOOK/smoke scripts/live lab; defer while `k8s_control_plane` operator/render work is active |
| 4 | Extract exact-copy ledger infrastructure into `matchengine-ledger-kit`: `network/{mod,grpc}.rs`, `submit.rs`, `wire.rs`, `bridge.rs` (perp/options), build/proto helper, worker bin scaffolding | Source refactor (near-exact) | **4,200-4,800** | Medium; keep per-product proto package names, envelope versions and snapshot schemas unchanged; wire-golden tests required |
| 5 | Service/console kit: shared Kubernetes `Lease` client (ledger + market_data), `now_ms`/signal shutdown, action-header guard, console schema/base CSS, snapshot atomic-write/staging primitives | Source refactor (small modules) | **2,400-3,200** | Low-medium; touches several crates but preserves behavior; do `Lease` first (~850 alone) |
| 6 | Generic ledger layers: perp/options `dispatch` claim-batch loop, leader-aware `client`, `api` server scaffolding and `status` console/metrics across the three ledgers | Source refactor (traits/callbacks) | **2,500-3,500** | Medium-high; requires generic trait boundaries and must not share state schemas; do after #4 |
| 7 | Delete non-adopted benchmark prototypes `level_book.rs` and `sorted_book.rs` (+ Cargo bench entries) | Mechanical deletion | **2,069** | Low; results already in `docs/PERFORMANCE.md`; keep bench-regression suite intact |
| 8 | Condense/archive superseded design and point-in-time review docs listed in §2.7 | Editorial/docs | **4,000-6,000** | Low-medium; owner review to preserve decision history/links |
| 9 | Share test harness/testkit and dedupe near-identical perp/options bridge/status/HA tests (keep coverage) | Test refactor | **1,200-2,000** | Low-medium; coverage must not shrink; use `matchengine-testkit` proposal |
| 10 | Script shared library + simulator common base/subcommands | Script cleanup | **1,000-1,500** | Low; preserve CLI flags and outputs used by RUNBOOK/CI |
| — | **Top-10 total (not all additive across overlapping docs/assets)** | | **~190,000-224,000** | First two items alone already exceed 100k |

Conditional/later candidates **not** included in the table: removing the migration-era
`order_system` inline fallback (~1-2k after product sign-off); unifying the engine and ledger
Raft transport fork (additional ~500-1,000 beyond #4, high wire-coupling risk, do only after a
wire freeze); sharing generic ledger outbox/state-machine scaffolding across the three
`state.rs` files (20k lines combined, potential 3-6k saving but high settlement/snapshot risk);
slimming translations/TODO/AGENTS if documentation policy allows (3-7k editorial lines).

## 4. Reuse architecture proposal

[`SHARED_COMPONENTS.md`](./SHARED_COMPONENTS.md) §6-§9 already proposes a layered shared-crate
design (`matchengine-types`, `matchengine-marketdata-wire`, `matchengine-service`,
`matchengine-client`, `matchengine-raftkit`, `matchengine-testkit`) and recommends against
merging the services/binaries. This audit supports that direction and adds one crate suggested
by the three-ledger duplication:

| Crate | Responsibility | Consumers | First safe slices |
| --- | --- | --- | --- |
| `matchengine-types` | Domain enums/types copied into control plane, gRPC/HTTP serialization-independent types | all Rust crates | Extract `AssetClass`, `FeeAssetPolicy`, `StpMode`, `SymbolConfig`-adjacent enums; re-export from engine |
| `matchengine-marketdata-wire` | Engine market-data wire structs/encode/decode + golden tests | engine, market_data_system | Decouples market data from the full engine graph |
| `matchengine-service` | K8s `Lease` client, health/ready, `now_ms`, SIGTERM/Ctrl-C drain, action-header guard, console schema/base CSS | engine, ledger, perp/options ledgers, order_system, market_data_system, control plane | Move `Lease` first (878 vs 978 lines, 0.87 similarity); then guards/lifecycle/console CSS |
| `matchengine-ledger-kit` | Product-generic ledger transport/framing/coalescer/bridge/dispatch scaffolding and worker CLI helpers; parameterized over per-product commands/wire versions | ledger, perp_ledger, options_ledger | Exact copies first: `network/{mod,grpc}.rs`, `submit.rs`, `wire.rs`, `bridge.rs`; keep proto packages and envelope/snapshot versions per product |
| `matchengine-client` | Leader-aware clients (HTTP engine + gRPC engine/ledger), redirect/retry/backoff policy | ledger, order_system, market_data_system, perp/options ledgers | Unify after types/service; preserve per-service error mapping |
| `matchengine-raftkit` | Shared Raft transport/snapshot staging/atomic write across engine and ledgers | engine, ledgers | Last, after wire freeze; keep existing proto package names so no coordinated voter upgrade is needed for an extraction |
| `matchengine-testkit` | Temp dirs, port offsets, `wait_secs` scaling, node spawn, HTTP/ledger helpers | all crates' tests | Adopt in ledger tests first; dedupe perp/options status/bridge/HA cases |

**Hard boundaries and constraints:**

- **Do not share state schemas or snapshot formats across products.** Engine snapshot v11/wire
  v7, spot ledger envelope 6/snapshot 7, perp envelope 8/snapshot 8, options envelope 3/snapshot
  3 are separate release trains; extraction must preserve encoded bytes, proto package names
  and voter-rollout contracts. A shared library can be generic over these versions but must
  not collapse them.
- **Preserve crash/fail-closed semantics:** outbox claim/lease idempotency, ingest cursor and
  fatal-page close-only gate, bridge two-leg idempotency, WAL fsync/truncation behavior,
  snapshot staging validation, deterministic allocation ceilings (`apply_path --check`). Keep
  golden/wire/snapshot/failover/crash tests in each slice; do not run a behavior refactor
  while `ledger/src/ingest.rs` or `k8s_control_plane/{operator,render}.rs` are being actively
  changed by another workstream.
- **Keep process boundaries and independent release cadences:** one engine per symbol, ledger
  voter groups per product, stateless BFF, market-data fan-out, control plane. Shared crates
  are libraries, not merged binaries.
- **Generated artifacts need one owner:** shared Archify viewer/payload (or lean exports),
  workspace lockfile, generated manifests; add a check like `scripts/check-docs.py` /
  `scripts/check-pins.py` so they do not drift back into duplicated exports.

## 5. Phased low-risk cleanup plan

No cleanup was performed in this audit. Suggested sequencing once the report is agreed:

1. **Phase 0 — decisions (no code):** confirm interactive-doc policy, workspace/lockfile policy,
   `zh-CN` docs policy and owner sign-off for superseded docs. Record the constraints above.
2. **Phase 1 — mechanical, largest reduction (≈180k-195k lines):**
   - Replace/deduplicate generated Archify HTML/SVG with a shared viewer + payloads or lean
     exports; update Markdown links; preserve one license/attribution block.
   - Introduce the root virtual Cargo workspace (seven crates; keep fuzz/npm separate) and one
     `Cargo.lock`; update per-crate CI `--locked` jobs, Docker copy steps and `AGENTS.md`
     command notes. Verify every CI job still passes with `--locked`.
   - Remove non-adopted `level_book.rs` / `sorted_book.rs` benches and their Cargo entries
     after confirming `docs/PERFORMANCE.md` retains the conclusions.
3. **Phase 2 — exact-copy and small-module reuse (≈4k-7k lines):**
   - `matchengine-service`: move `Lease` client first, then `now_ms`/shutdown, action guard,
     shared console base CSS/schema and snapshot atomic-write helpers.
   - `matchengine-ledger-kit`: extract `network/{mod,grpc}.rs`, `submit.rs`, `wire.rs`,
     `bridge.rs` and build/proto helpers; add golden wire/snapshot tests before deleting
     copies; keep each ledger binary and release train unchanged.
   - `matchengine-types` small extraction and control-plane copy removal.
4. **Phase 3 — medium refactors and content consolidation (≈8k-14k lines):**
   - Generic ledger `dispatch`/`client`/`api`/`status` layers and testkit adoption/dedupe of
     perp/options status/bridge/HA tests.
   - Script shared library and simulator base; shared frontend CSS/fetch hooks.
   - Editorial docs consolidation from §2.7; generate the two Kubernetes fixture catalogs
     after the active control-plane workstream settles.
5. **Phase 4 — conditional/high-risk cleanup (optional):**
   - Retire `order_system` inline/migration path after rollout confirmation.
   - Unify engine/ledger Raft transport after wire freeze; consider generic ledger state/outbox
     scaffolding; decide on translations/TODO/AGENTS slimming.

**Verification per phase:** run the full CI matrix from `AGENTS.md` before any commit (engine,
ledger, perp_ledger, options_ledger, order_system, market_data_system, k8s_control_plane fmt +
clippy + tests and `--locked` variants, MSRV checks, `fuzz/` fmt, `apply_path --check`, and
`python3 scripts/check-docs.py` / `scripts/check-pins.py` where docs/manifests change). Do not
commit unless the user asks; keep each slice separate so wire/snapshot compatibility can be
reviewed independently.

## 6. Immediate recommendation

Start with **Phase 1**: retire/deduplicate the ten Archify HTML exports and add the root Cargo
workspace lockfile. Those two mechanical changes can remove **~175k-190k tracked lines**,
essentially the entire ~100k target, with no production behavior change. Then take the exact
copy extraction of `network/{mod,grpc}.rs`, `submit.rs`, `wire.rs` and `bridge.rs` (≈4k lines)
as the first real source-reuse slice, while leaving the active `ledger/src/ingest.rs` and
`k8s_control_plane/{operator,render}.rs` work untouched.
