# Shared Rust libraries

`shared/` is a small Cargo workspace with two lightweight path-dependency crates consumed by the
service crates. Each service keeps its own `Cargo.toml`, lockfile, binaries and release train.

| Crate | Path | Responsibility |
| --- | --- | --- |
| `matchengine-service` | `service/` | Kubernetes `Lease` client/manager (ledger ingestor + history writer), `now_ms`, SIGINT/SIGTERM drain (`shutdown_signal`/`shutdown_signal_io`), Origin/action-header guard, bounded retry backoff and rate-limited failure warning helpers (`Backoff`/`FailureLog`) |
| `matchengine-ledger-kit` | `ledger-kit/` | Versioned postcard wire framing, generic Raft gRPC transport/network and the four unchanged Raft proto packages (spot, perp, options, delivery), shared gRPC client endpoint profile (timeouts, HTTP/2/TCP keepalive), submit coalescer/group commit, redirect helpers, collateral-bridge worker state machine + CLI helpers, snapshot-timer bootstrap |

Neither crate depends on the matching engine, ledger state machines or product HTTP/console assets.
Product command/response/snapshot types, wire versions, snapshot versions and protobuf API packages
remain in their service crates; each ledger implements the small `SubmitCommand`/`SubmitResponse` and
`BridgeProductClient` hooks, and `ledger` implements `SpotBridgeClient` once for the spot side of
the risk-ledger bridges (perp, options and delivery).

```sh
cargo fmt --manifest-path shared/Cargo.toml --all -- --check
cargo clippy --manifest-path shared/Cargo.toml --workspace --all-targets --locked -- -D warnings
cargo test --manifest-path shared/Cargo.toml --workspace --locked
```

See `docs/SHARED_COMPONENTS.md` for the reuse inventory, boundaries and deferred follow-ups.
