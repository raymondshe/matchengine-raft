# Control Plane & Operational Consoles — open items

- **Review date:** 2026-12-15; condensed to open items 2026-12-17.
- **Scope:** manager API/GUI, embedded engine/ledger consoles, manifests/plans, backup/health and
  guarded actions in the OrbStack `match-quickstart` lab.
- **Status:** this file lists only the findings that still have open or partial work. The closed
  OPS-02–OPS-09 fixes and their live/source verification are recorded in
  [`HISTORY.md`](./HISTORY.md) and tracked as #61b–#61i in [`TODO.md`](../TODO.md). Closed P0/P1
  work is not repeated here.

## Open items

| Finding | Piece | Priority | Remaining work |
|---|---|---|---|
| **OPS-01** | #61a | P0 production gate | Manager/console OIDC+PKCE/RBAC/TLS, session+CSRF tokens, internal-only listener and authenticated actor attribution for every mutation and console action. Treat the quickstart listener as loopback-only until this lands. |
| **OPS-10** | #61o | P2 | Add schema-driven create/edit/scale/plan/delete forms (or a guarded YAML/CR diff editor) and the missing update/delete endpoints for every service family with validation and audit. |
| **OPS-11** | #61j (partial) | P2 | Shared `ErrorBody`/`ApiError` with `requestId`/`issues` and `validation_failed` exists. Remaining: wrap Axum extractor/query/body/405 paths in the same JSON envelope, scope `create_empty_shard` validation to the candidate, and render expandable field-level issues in the GUI. |
| **OPS-12** | #61k (partial) | P2 | `marketdata-live`/`marketdata-plan` deep links and the quickstart terminal fallback link are landed. Remaining: add options to the live-refresh tick and show the quickstart order-desk front-door hint when no ingress is configured. |
| **OPS-13** | #61l | P2 | Server-side paging/filter/search/grouping (contracts by expiry; symbols by state/family), remove the bogus spot-ledger discovery line, surface chain/conditions, avoid whole-table rerenders and add a global search palette. |
| **OPS-14** | #61m | P2 | Readiness covering K8s API/CRD watch/operator lease/heartbeat/last reconcile/backup freshness; expose operator metrics service/links, a clickable validation drawer and conditions/observedGeneration/log views. |
| **OPS-15** | #61n | P2 | `Idempotency-Key` + operation resources/SSE, `resourceVersion` preconditions, transactional/batched CRD persistence and typed Kubernetes 409/422 mapping; concurrent-operator tests. |
| **OPS-16** | #61p | P3 | Expose selected read-only `/ready` and `/metrics` summaries through the console proxy, ship persisted console action logs to an external sink, allow pod selection per process and tighten per-kind whitelists. |
| **OPS-17** | #61q | P3 | `role=dialog`/`aria-modal`/focus trap+restore for modals, fix nav `aria-selected` semantics, add reduced-motion support, wrap tables and improve small-screen behavior. |
| **OPS-18** | #61r | P3 | Cell overview/health wall, global search/filter, bulk guarded actions with per-item results, change history/rollback, config diff, secret-reference preflight and SSE live updates. |

## Notes

- `OPS-01` overlaps the internal security gates #1a/#1c/#1d/#1e; user-facing authentication (#1b)
  remains postponed with user management.
- The ranked queue and the per-piece acceptance notes live in [`TODO.md`](../TODO.md) (#61).
- The review's temporary shard/PVCs and other live test resources were cleaned up on 2026-12-15.
