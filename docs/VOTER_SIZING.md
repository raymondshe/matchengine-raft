# Voter sizing and membership

The number of voters is **Raft membership**, not a separate count stored in a config file. This
page collects the engine and ledger rules, the manual commands, and the Kubernetes fields that
render them.

## At a glance

| Voters | Quorum | Failures tolerated | Engine | Ledger |
|---:|---:|---:|---|---|
| 1 | 1 | 0 | single-node dev; fsync every append | dev |
| 3 | 2 | 1 | durable with `RAFT_WAL_FSYNC_MS=0`; lab profile | **production default** |
| 4 | 3 | 1 | production no-fsync profile (binary minimum) | not used (the CRD rejects even counts) |
| 5 | 3 | 2 | larger failure budget; still allowed with no fsync | optional two-failure profile |

Four voters do **not** double the failure budget: quorum is three, so one failure is tolerated.
The engine chooses four for the no-fsync profile because a committed entry is on at least three
nodes, so one node losing its unsynced tail still leaves at least two copies. Use five voters when
you need to survive two failures.

## Match engine

### Bootstrap and grow/shrink

The engine has no `--voters` flag. A fresh group is created with `/init`; later changes go through
`/add-learner` and `/change-membership`.

```sh
# Single node (the empty array is required):
curl -X POST 127.0.0.1:21001/init -H 'Content-Type: application/json' -d '[]'

# A fresh four-voter group. Addresses are HTTP API addresses; gRPC is +1000.
curl -X POST 127.0.0.1:21001/init -H 'Content-Type: application/json' \
  -d '[[1,"h1:21001"],[2,"h2:21001"],[3,"h3:21001"],[4,"h4:21001"]]'

# Grow: add a learner, wait until it catches up, then promote it.
curl -X POST 127.0.0.1:21001/add-learner -H 'Content-Type: application/json' \
  -d '[4,"h4:21001"]'
curl -X POST 127.0.0.1:21001/change-membership -H 'Content-Type: application/json' \
  -d '[1,2,3,4]'

# Shrink: change membership to the smaller voter set.
curl -X POST 127.0.0.1:21001/change-membership -H 'Content-Type: application/json' \
  -d '[1,2,3]'
```

`/change-membership` takes node **ids**, not addresses. Learners must already exist with their
addresses. The HTTP address is carried in `BasicNode.addr`; the Raft transport is always
`http_port + 1000`.

### The no-fsync voter floor

When `RAFT_WAL_FSYNC_MS` is **unset** (no fsync), the binary sets `min_voters = 4`
(`NO_FSYNC_MIN_VOTERS`):

- `/init` and `/change-membership` reject a voter set smaller than four.
- `/write` and `/write_batch` (and the gRPC write API) return `503` until the **configured
  membership** has four voters.
- The check is against configured membership, not live voters: a four-voter group with one node
  down still has quorum three and accepts writes; a three-voter membership is rejected even if all
  three nodes are reachable.
- With `RAFT_WAL_FSYNC_MS=0` (every append) or `N > 0` (periodic), `min_voters = 1`, so one- and
  three-voter demos are valid.

`./scripts/test-cluster.sh --nodes N` defaults to four. `--no-fsync` requires `N >= 4`; the script
sets `RAFT_WAL_FSYNC_MS=0` by default, so three-node demos work. With fsync enabled the script
initialises node 1 and adds learners/change-membership; with no fsync it initialises all N nodes in
one `/init` call because the single-node bootstrap would fail the four-voter floor.

### Kubernetes

`SymbolShard.spec.replicas` is the voter count for that symbol's Raft group. The default is **4**.
`SymbolShard.spec.raft.walFsync.mode` selects `every` (default), `none`, or `interval`; the
production throughput profile is four voters with `none`, while the OrbStack lab uses three with
`every` to save resources. The operator bootstraps `/init`, adds learners, waits for the catch-up
lag, and promotes them. With packing, several symbol processes share a pod, but each symbol has its
own Raft group and voter set; replicas are per group, not per pod.

## Ledger service

### Bootstrap and grow/shrink

The ledger has no `--voters` or `--replicas` flag; the count is the `--members` list used at
initialisation. Start ordinal 0 with the full set and `--init`; start the other voters with the
same `--members` but **without** `--init`.

```sh
ledger --id 0 --api-addr 0.0.0.0:7100 --raft-addr 0.0.0.0:7200 \
  --init --members 0=ledger-0.example:7200,1=ledger-1.example:7200,2=ledger-2.example:7200
# voters 1 and 2: same --members, no --init
```

Admin changes use the gRPC admin API through `ledger-cli`:

```sh
ledger-cli --addr 127.0.0.1:7100 init --member 0=host0:7200 --member 1=host1:7200 --member 2=host2:7200
ledger-cli --addr 127.0.0.1:7100 add-learner --id 3 --addr host3:7200
ledger-cli --addr 127.0.0.1:7100 change-membership --voter 0 --voter 1 --voter 2 --voter 3
```

As with the engine, learners must exist with addresses before promotion. Scaling the Kubernetes
StatefulSet is **not** a Raft membership change; add/change membership explicitly before or after
the pod exists.

### Constraints

- The ledger has **no minimum-voter gate**. One voter is valid for development; three is the
  production default; five is the optional two-failure profile. `--wal-sync false` is lab-only and
  does not force four voters.
- The durable default is fsync every append (`--wal-sync true`); a periodic
  `--wal-fsync-ms N` is a bounded-loss mode.

### Kubernetes

`LedgerService.spec.replicas` is the voter count. It defaults to **3** and must be **odd, 1–9**
(even counts are rejected). The renderer generates the `--members` list from the ordinal and the
headless Service, and only ordinal 0 receives `--init`. The static three-voter manifest uses
`minAvailable: 2`; the static five-voter manifest uses `3` (two disruptions). The `LedgerService`
renderer is conservative and uses `replicas - 1` for every size (one voluntary disruption).

- `k8s_control_plane/deploy/ledger-ha.yaml` is the three-voter cell.
- `k8s_control_plane/deploy/ledger-ha5.yaml` is the optional five-voter, two-failure profile.
- `LedgerService.spec.walFsyncMs` optionally selects a periodic ledger fsync; omitted keeps every
  append.

The operator renders, rolls and reports voter readiness; it does not change Raft membership when
`spec.replicas` changes. Use `ledger-cli add-learner`/`change-membership` for that.

## What the benchmarks used

The bare-metal 3-node comparison (`docs/RAFT_3NODE_COMPARISON.md`) used three voters for both
services with every-append fsync. That measures the durable configuration; the engine production
no-fsync profile is four voters, and the ledger optional five-voter profile was not part of that
comparison.
