# Control Plane & Operational Consoles — open items

- **Review date:** 2026-12-15; condensed to open items 2026-12-17.
- **Scope:** manager API/GUI, embedded engine/ledger consoles, manifests/plans, backup/health and
  guarded actions in the OrbStack `match-quickstart` lab.
- **Status:** this file lists only the findings that still have open or partial work. The closed
  OPS-02–OPS-15 fixes and their source verification are recorded in
  [`HISTORY.md`](./HISTORY.md) and tracked as #61b–#61o in [`TODO.md`](../TODO.md). Closed P0/P1/P2
  work is not repeated here.

## Open items

| Finding | Piece | Priority | Remaining work |
|---|---|---|---|
| **OPS-01** | #61a | P0 production gate | Manager/console OIDC+PKCE/RBAC/TLS, session+CSRF tokens, internal-only listener and authenticated actor attribution for every mutation and console action. Treat the quickstart listener as loopback-only until this lands. |
| **OPS-16** | #61p | P3 | Expose selected read-only `/ready` and `/metrics` summaries through the console proxy, ship persisted console action logs to an external sink, allow pod selection per process and tighten per-kind whitelists. |
| **OPS-17** | #61q | P3 | `role=dialog`/`aria-modal`/focus trap+restore for modals, fix nav `aria-selected` semantics, add reduced-motion support, wrap tables and improve small-screen behavior. |
| **OPS-18** | #61r | P3 | Cell overview/health wall, global search/filter, bulk guarded actions with per-item results, change history/rollback, config diff, secret-reference preflight and SSE live updates. |

## Notes

- `OPS-01` overlaps the internal security gates #1a/#1c/#1d/#1e; user-facing authentication (#1b)
  remains postponed with user management.
- The ranked queue and the per-piece acceptance notes live in [`TODO.md`](../TODO.md) (#61).
- The review's temporary shard/PVCs and other live test resources were cleaned up on 2026-12-15.
