# Raft backup, verify and restore drill

`match_engine`, `ledger` and `perp_ledger` all run OpenRaft on the same durable node layout:

```
<data-dir>/<prefix>-<id>/
  log/        # segmented WAL
  snapshot/   # current.snap
```

The backup contract is therefore shared. One portable implementation,
`match_engine::store::backup`, captures a stopped node's `log/` and `snapshot/`
into a checksummed bundle, verifies it, and restores it into a scratch
directory. The bundle never interprets the state machine; the service supplies
a canonical logical `StateDigest` that the drill compares after the restore.

## Bundle format

```
<out>/
  backup.json        # manifest: format, service, source, state, files[]
  SHA256SUMS         # SHA-256 for backup.json and every data file
  data/log/...
  data/snapshot/...
```

`backup.json` (`matchengine-raft-data-backup/v1`) contains:

- `service`: `engine`, `ledger` or `perp-ledger`,
- `createdAtUnix` and the absolute `source` path (audit only),
- optional `state: { hash, seq, counts }`,
- `files[]`: relative path, byte length and SHA-256.

Verification is strict:

- `SHA256SUMS` must exist and must cover `backup.json` plus exactly the
  manifest's files (no missing, duplicate or extra entries).
- Every file hash is recomputed; the `data/` tree may not contain files the
  manifest did not list.
- Restore re-verifies the whole bundle first, refuses a non-empty target, then
  copies `data/*` into the scratch directory.

This makes the bundle self-contained and tamper-evident at the file level. It
does not replace storage-level encryption or the signed restore-drill
attestation used by the control plane.

## Logical state digest

All three digests serialize as the same JSON shape:

```json
{ "hash": "<blake3-hex>", "seq": 123, "counts": { "orders": 4 } }
```

| Service | How to read it |
| --- | --- |
| engine | `GET /read` with body `"state_hash"` (or `"state_digest"`) |
| spot ledger | `ledger-cli --addr <host:port> state-digest` (gRPC `GetStateDigest`; `LedgerClient::state_digest`) |
| perp ledger | `perp-cli --perp-addr <host:port> state-digest` (JSON read `state_hash`) |

The hash is canonical and order-deterministic:

- engine: Blake3 over postcard-encoded `StateMachineData` (book bids then asks,
  parked stops, sequence, symbol config/lock, retained events, submissions);
  `counts` reports open orders/stops, retained events, submissions and the
  symbol lock.
- spot ledger: the existing Blake3 state hash over the canonical ledger state;
  `counts` reports account rows, holds, orders, outbox states, leases, targets
  and the terminal watermark.
- perp ledger: the existing Blake3 hash over the canonical perp state; `counts`
  reports accounts, holds, instruments, positions, orders, conditionals,
  decisions, bindings, outbox/leases, funding/insurance, liquidations and bridge
  transfers.

The digest includes the sequence, so a restore that silently loses or replays a
tail entry fails even when the visible object counts happen to match. For the
spot ledger the cursor/outbox bindings and holds are part of the canonical state,
which covers the `#45d` accounts/orders/cursors comparison.

## Local drill

1. Capture the source digest while the node is running.
2. Stop the node cleanly (Raft shutdown, then process exit).
3. Create the bundle from the node directory:

   ```bash
   cargo run --manifest-path match_engine/Cargo.toml --bin raft-backup -- \
     create --service ledger --source <data-dir>/<prefix>-<id> \
     --out /tmp/drill/bundle --state-digest @/tmp/drill/source.json
   ```

4. Verify every checksum:

   ```bash
   raft-backup verify --input /tmp/drill/bundle
   ```

5. Restore into a fresh scratch root (the target must not exist or be empty):

   ```bash
   raft-backup restore --input /tmp/drill/bundle --target /tmp/drill/restored
   ```

6. Boot a scratch node on the restored directory with its own data root, ports
   and node id, then capture its digest.
7. Compare the restored digest with the recorded one:

   ```bash
   raft-backup verify --input /tmp/drill/bundle --state-digest @/tmp/drill/restored.json
   ```

The final `verify` succeeds only when `hash`, `seq` and `counts` all match.
A multi-voter group should be restored as a whole, or into a single-voter
scratch cell; never start one restored voter beside live voters holding a
different applied history.

## Kubernetes PVC path

The control plane keeps the existing shard bundle format and adds target kinds:

```bash
k8s-control-plane backup <target> --kind shard|ledger|perp-ledger \
  --state-digest @source.json --out backups/<id>
k8s-control-plane backup-verify --input backups/<id> --state-digest @restored.json
```

PVC selection uses the labels the renderers already emit:

| `--kind` | PVC selector |
| --- | --- |
| `shard` (default) | `matching.io/shard=<name>` |
| `ledger` | `app.kubernetes.io/name=match-ledger,app.kubernetes.io/instance=<name>` |
| `perp-ledger` | `app.kubernetes.io/name=match-perp-ledger,app.kubernetes.io/instance=<name>` |

The manifest records `targetKind`, the target name in `shard` (kept so older
bundles, drills and the status ConfigMap stay readable), and the optional
`state` digest. `restore --drill` restores every VolumeSnapshot into a temporary
PVC, hashes the files and cleans up; `backup-verify --state-digest` compares the
recorded digest after the operator boots the scratch cell and reads its digest.

The OrbStack lab uses `local-path` and has no CSI snapshot driver, so the
scheduled manifest defaults to `crd-only`; the executable evidence on this host
is the file-level drill below. The PVC path is for a cluster with a
VolumeSnapshot/VolumeGroupSnapshot class.

## Evidence

| Test | What it proves |
| --- | --- |
| `match_engine/src/store/backup.rs::tests::backup_verify_and_restore_preserve_the_data_directory` | bundle round trip, tamper detection, extra/missing `SHA256SUMS` rejection |
| `match_engine/tests/cluster/test_restart.rs::backup_and_restore_preserve_the_engine_state_digest` | stopped engine node (persisted snapshot + WAL) -> bundle -> scratch node; `/read state_hash` and sequence match |
| `ledger/tests/single_node.rs::backup_and_restore_preserve_the_ledger_state_digest` | deposit + placed intent + quarantined outbox + engine cursor -> stopped ledger -> scratch ledger; digest and cursor match |
| `perp_ledger/tests/perp_e2e.rs::backup_and_restore_preserve_the_perp_state_digest` | instrument + collateral + perp intent -> stopped perp ledger -> scratch ledger; digest (accounts/positions/outbox/sequence) matches |
| `k8s_control_plane/src/backup.rs::tests::backup_target_selectors_follow_service_labels` | shard/ledger/perp PVC selectors |
| `k8s_control_plane/src/backup.rs::tests::backup_target_validation_uses_the_matching_catalog_map` | each target kind validates against its own catalog map |
| `k8s_control_plane/src/backup.rs::tests::state_digest_is_recorded_and_compared` | digest survives bundle write/read; hash/count/missing mismatches fail |

The engine unit test also checks that a restored node still reports the expected
`orderbook_sequence`. The ledger drills assert on the full digest equality
rather than on individual fields, so a new durable field is covered by default.
