#!/usr/bin/env bash
set -euo pipefail

# S4 options supervisor family-shard drills (#54-S4).
#
# Runs against a live options cell whose family shard uses supervisor packing:
#   1. readiness  - sample contracts have one child per pod, a 3-voter group,
#                   a leader and a ready LiveContract;
#   2. add        - add one temporary option contract (series/symbol/deployment
#                   plus ledger binding) and prove the child starts on every
#                   pod while the existing contracts keep quorum;
#   3. remove     - drain the temporary child and restore the original process
#                   set without disturbing existing contracts;
#   4. roll       - replace one pod at a time (reverse ordinal order). Every
#                   sampled contract keeps a leader and at least two reachable
#                   voters, then returns to 3/3 before the next pod.
#
# This mutates the cluster. The `all` phase removes the temporary contract; a
# standalone `add` leaves it for a later `remove` run, and a failed run cleans it
# via the EXIT trap. It never changes an existing contract's terms, engine
# image, ledger data or settlement records.
#
# Usage:
#   scripts/options-supervisor-drills.sh [all|readiness|add|remove|roll]
#
# Defaults target the quickstart QQQ 261214 family shard. Override with
# NS/SERVICE/SHARD/EXPIRY/SAMPLE_COUNT/TIMEOUT (seconds).

NS=${NS:-match-quickstart}
SERVICE=${SERVICE:-quick-options-ledger}
SHARD=${SHARD:-quick-options-261214}
EXPIRY=${EXPIRY:-qqq-261214}
TMP_CONTRACT=${TMP_CONTRACT:-990001}
TMP_STRIKE=${TMP_STRIKE:-999}
TMP_RIGHT=${TMP_RIGHT:-call}
SAMPLE_COUNT=${SAMPLE_COUNT:-2}
TIMEOUT=${TIMEOUT:-300}
KUBECTL=${KUBECTL:-kubectl}
JQ=${JQ:-jq}

TMP_NAME="qqq-${EXPIRY#qqq-}-${TMP_STRIKE}-${TMP_RIGHT:0:1}"
TMP_DEPLOYMENT="${TMP_NAME}-q1"
TMP_LIVE="option-${TMP_NAME}"
TEMP_ACTIVE=0
SUCCESS=0

log()  { printf '%s\n' "$*"; }
step() { printf '\n== %s\n' "$*"; }
ok()   { printf 'ok   %s\n' "$*"; }
die()  { printf 'fail %s\n' "$*" >&2; exit 1; }

kc() { "$KUBECTL" -n "$NS" "$@"; }

cleanup() {
    if [ "$TEMP_ACTIVE" -eq 0 ]; then
        return
    fi
    step "cleanup temporary contract $TMP_NAME"
    remove_binding >/dev/null 2>&1 || true
    kc delete livecontract "$TMP_LIVE" --ignore-not-found >/dev/null 2>&1 || true
    kc delete symboldeployment "$TMP_DEPLOYMENT" --ignore-not-found >/dev/null 2>&1 || true
    kc delete optionseries "$TMP_NAME" --ignore-not-found >/dev/null 2>&1 || true
    kc delete tradingsymbol "$TMP_NAME" --ignore-not-found >/dev/null 2>&1 || true
    TEMP_ACTIVE=0
    log "cleanup requested"
}
trap 'if [ "$SUCCESS" -eq 0 ]; then cleanup; fi' EXIT

wait_for() { # label timeout command...
    local label=$1 timeout=$2
    shift 2
    local start=$SECONDS
    while ! "$@" >/dev/null 2>&1; do
        if ((SECONDS - start >= timeout)); then
            die "$label timed out after ${timeout}s"
        fi
        sleep 2
    done
    ok "$label"
}

shard_pods() {
    kc get pods -l "app.kubernetes.io/instance=$SHARD" -o name 2>/dev/null |
        sed 's#^pod/##' | sort
}

pod_ip() {
    kc get pod "$1" -o jsonpath='{.status.podIP}'
}

supervisor_json() { # pod
    kc exec "$1" -c supervisor -- \
        curl -sS -m 5 http://127.0.0.1:9090/processes
}

child_present() { # pod child
    supervisor_json "$1" |
        "$JQ" -e --arg name "$2" '.running[] | select(.name == $name)' >/dev/null
}

child_absent() { ! child_present "$@"; }

engine_json() { # pod port path
    local ip
    ip=$(pod_ip "$1")
    kc exec "$1" -c supervisor -- \
        curl -sS -m 5 "http://$ip:$2$3"
}

contract_cluster() { # pod port
    engine_json "$1" "$2" /console/api/cluster
}

cluster_min_ok() { # pod port min_reachable
    contract_cluster "$1" "$2" |
        "$JQ" -e --argjson min "$3" \
            '(.leader_id != null) and ([.nodes[] | select(.reachable == true)] | length >= $min)' \
            >/dev/null
}

cluster_full_ok() { # pod port
    contract_cluster "$1" "$2" |
        "$JQ" -e '(.leader_id != null)
            and ([.nodes[] | select(.role == "voter")] | length == 3)
            and ([.nodes[] | select(.reachable == true)] | length == 3)' \
            >/dev/null
}

engine_ready() { # pod port
    engine_json "$1" "$2" /health |
        "$JQ" -e '.ready == true and .healthy == true' >/dev/null
}

live_ready() { # name
    local value
    value=$(kc get livecontract "$1" -o json 2>/dev/null) || return 1
    "$JQ" -e '.status.ready == true
        and (.status.engineReady == true)
        and (.status.contractApplied == true)
        and (.status.phase == "ready" or .status.phase == "trading")' <<<"$value" >/dev/null
}

live_absent() { ! kc get livecontract "$1" >/dev/null 2>&1; }

process_entry() { # child-prefix
    kc get cm "${SHARD}-shard" -o json |
        "$JQ" -r '.data["processes.json"] | fromjson
            | .processes[] | select(.name == "'"$1"'") | .httpPort' | head -1
}

process_count() {
    kc get cm "${SHARD}-shard" -o json |
        "$JQ" -r '.data["processes.json"] | fromjson | .processes | length'
}

wait_child_everywhere() { # child timeout [present|absent]
    local child=$1 timeout=$2 want=${3:-present}
    local start=$SECONDS pod
    while :; do
        local good=0 pods
        pods=$(shard_pods)
        for pod in $pods; do
            if [ "$want" = present ] && child_present "$pod" "$child"; then
                good=$((good + 1))
            elif [ "$want" = absent ] && child_absent "$pod" "$child"; then
                good=$((good + 1))
            fi
        done
        if [ "$good" -eq 3 ]; then
            ok "$child $want on all three pods"
            return 0
        fi
        if ((SECONDS - start >= timeout)); then
            die "$child was not $want on all pods within ${timeout}s"
        fi
        sleep 2
    done
}

wait_cluster_full() { # name port timeout
    local name=$1 port=$2 timeout=${3:-$TIMEOUT}
    local start=$SECONDS pod
    while :; do
        for pod in $(shard_pods); do
            if cluster_full_ok "$pod" "$port" 2>/dev/null; then
                ok "$name has 3/3 reachable voters and a leader (via $pod)"
                return 0
            fi
        done
        if ((SECONDS - start >= timeout)); then
            die "$name did not reach 3/3 voters within ${timeout}s"
        fi
        sleep 2
    done
}

sample_contracts() { # emits "name port" lines
    kc get cm "${SHARD}-shard" -o json |
        "$JQ" -r --arg tmp "$TMP_NAME" '
            .data["processes.json"] | fromjson
            | [.processes[] | select(.name != $tmp)]
            | .[0:'"$SAMPLE_COUNT"']
            | .[] | "\(.name) \(.httpPort)"'
}

assert_samples() { # [full|min]
    local mode=${1:-full} spec name port
    while read -r name port; do
        [ -n "$name" ] || continue
        if [ "$mode" = full ]; then
            wait_cluster_full "$name" "$port" "$TIMEOUT"
        else
            local pod
            for pod in $(shard_pods); do
                if cluster_min_ok "$pod" "$port" 2 2>/dev/null; then
                    ok "$name kept a leader and >=2 voters (via $pod)"
                    break
                fi
            done
        fi
        local start=$SECONDS
        while ! live_ready "option-${name}"; do
            if ((SECONDS - start >= TIMEOUT)); then
                die "LiveContract option-${name} is not ready"
            fi
            sleep 2
        done
        ok "LiveContract option-${name} is ready"
    done <<<"$(sample_contracts)"
}

bff_target_present() { # contract
    kc get cm quick-orders-options-targets -o json |
        "$JQ" -e --argjson contract "$1" '
            .data["options-targets.json"] | fromjson
            | .targets[] | select(.optionsContract == $contract)' >/dev/null
}

remove_binding() {
    local current
    current=$(kc get option-ledgerservices "$SERVICE" -o json |
        "$JQ" -c --argjson contract "$TMP_CONTRACT" '
            [.spec.contracts[] | select(.contract != $contract)]')
    kc patch option-ledgerservices "$SERVICE" --type merge \
        -p "{\"spec\":{\"contracts\":$current}}" >/dev/null
}

add_binding() {
    local current
    current=$(kc get option-ledgerservices "$SERVICE" -o json |
        "$JQ" -c --argjson contract "$TMP_CONTRACT" \
            --arg series "$TMP_NAME" '
            [.spec.contracts[] | select(.contract != $contract)]
            + [{"contract":$contract,"target":$contract,"series":$series,"engineId":0}]')
    kc patch option-ledgerservices "$SERVICE" --type merge \
        -p "{\"spec\":{\"contracts\":$current}}" >/dev/null
}

phase_readiness() {
    step "phase: readiness"
    local pods pod spec name port
    pods=$(shard_pods)
    [ "$(wc -w <<<"$pods")" -eq 3 ] || die "expected three shard pods, got: $pods"
    for pod in $pods; do
        wait_for "child process list on $pod" 60 supervisor_json "$pod"
    done
    assert_samples full
    local count
    count=$(process_count)
    ok "$SHARD hosts $count child processes"
}

phase_add() {
    step "phase: add a contract"
    local existing_count slot base_port http_port pod
    slot=$(kc get cm "${SHARD}-shard" -o json |
        "$JQ" -r '.data["processes.json"] | fromjson | ([.processes[].slot] | max) + 1')
    base_port=$(kc get symbolshard "$SHARD" -o jsonpath='{.spec.network.httpBasePort}')
    http_port=$((base_port + slot))
    [ "$http_port" -lt 65000 ] || die "no free port for slot $slot"

    if kc get optionseries "$TMP_NAME" >/dev/null 2>&1 ||
        kc get livecontract "$TMP_LIVE" >/dev/null 2>&1; then
        log "removing a stale temporary contract from an earlier run"
        TEMP_ACTIVE=1
        cleanup
    fi
    existing_count=$(process_count)

    kc apply -f - <<EOF
apiVersion: matching.io/v1
kind: TradingSymbol
metadata:
  name: $TMP_NAME
  namespace: $NS
  labels:
    matching.io/options-chain: $SERVICE
    matching.io/options-chain-date: "${EXPIRY#qqq-}"
    matching.io/s4-drill: "true"
spec:
  symbolId: $TMP_CONTRACT
  base: { code: QQQ, class: etf, decimals: 2 }
  quote: { code: USD, class: fiat, decimals: 2 }
  priceDecimals: 2
  priceTick: "0.01"
  baseLot: "1"
  generation: 1
  owner: $SERVICE
  feeAssetPolicy: quote
  stp: cancel_resting
---
apiVersion: matching.io/v1
kind: OptionSeries
metadata:
  name: $TMP_NAME
  namespace: $NS
  labels:
    matching.io/options-chain: $SERVICE
    matching.io/options-chain-date: "${EXPIRY#qqq-}"
    matching.io/s4-drill: "true"
spec:
  underlying: qqq
  expiry: $EXPIRY
  symbol: $TMP_NAME
  strike: "$TMP_STRIKE"
  right: $TMP_RIGHT
  multiplier: "100"
  priceTick: "0.01"
  qtyStep: "1"
  minOrder: "1"
  maxOrder: "1000"
  maxPosition: "10000"
  maxExercise: "1000"
  makerFee: "0"
  takerFee: "0.0003"
  exerciseFee: "0"
  settlementFee: "0"
  priceBandBps: 500
  maxLeverage: 5
  insurancePool: 1
  exerciseStyle: european
  settlementStyle: cash
  generation: 1
---
apiVersion: matching.io/v1
kind: SymbolDeployment
metadata:
  name: $TMP_DEPLOYMENT
  namespace: $NS
  labels:
    matching.io/options-chain: $SERVICE
    matching.io/options-chain-date: "${EXPIRY#qqq-}"
    matching.io/s4-drill: "true"
spec:
  symbolRef: $TMP_NAME
  shardRef: $SHARD
  generation: 1
  desiredState: Active
  configHash: ""
  raftIdOffset: 0
  placement:
    slot: $slot
    httpPort: $http_port
EOF
    TEMP_ACTIVE=1
    add_binding
    ok "created $TMP_NAME at slot $slot port $http_port and appended the ledger binding"

    wait_child_everywhere "$TMP_NAME" "$TIMEOUT"
    wait_for "LiveContract $TMP_LIVE ready" "$TIMEOUT" live_ready "$TMP_LIVE"
    wait_cluster_full "$TMP_NAME" "$http_port" "$TIMEOUT"
    for pod in $(shard_pods); do
        engine_ready "$pod" "$http_port" ||
            die "$TMP_NAME engine is not ready on $pod"
        ok "$TMP_NAME engine is ready on $pod"
    done
    wait_for "existing contracts keep quorum after the add" "$TIMEOUT" assert_samples full
    local after
    after=$(process_count)
    [ "$after" -eq $((existing_count + 1)) ] ||
        die "process count $after, expected $((existing_count + 1))"
    ok "process count grew $existing_count -> $after"
    bff_target_present "$TMP_CONTRACT" ||
        die "BFF options target file does not list contract $TMP_CONTRACT"
    ok "BFF options target file hot-added contract $TMP_CONTRACT"
    log "temporary contract left in place; run the remove phase (or all) to drain it"
}

phase_remove() {
    step "phase: remove and drain the contract"
    local before after
    if ! kc get optionseries "$TMP_NAME" >/dev/null 2>&1 &&
        ! kc get livecontract "$TMP_LIVE" >/dev/null 2>&1; then
        die "no temporary contract $TMP_NAME to remove"
    fi
    before=$(process_count)
    remove_binding
    kc delete livecontract "$TMP_LIVE" --ignore-not-found >/dev/null
    kc delete symboldeployment "$TMP_DEPLOYMENT" --ignore-not-found >/dev/null
    kc delete optionseries "$TMP_NAME" --ignore-not-found >/dev/null
    kc delete tradingsymbol "$TMP_NAME" --ignore-not-found >/dev/null
    TEMP_ACTIVE=0
    wait_child_everywhere "$TMP_NAME" "$TIMEOUT" absent
    after=$(process_count)
    [ "$after" -eq $((before - 1)) ] ||
        die "process count $after, expected $((before - 1))"
    ok "process count shrank $before -> $after"
    wait_for "existing contracts keep quorum after the remove" "$TIMEOUT" assert_samples full
    local start=$SECONDS
    while bff_target_present "$TMP_CONTRACT" 2>/dev/null; do
        if ((SECONDS - start >= TIMEOUT)); then
            die "BFF options target file still lists removed contract $TMP_CONTRACT"
        fi
        sleep 2
    done
    ok "BFF options target file dropped contract $TMP_CONTRACT"
}

phase_roll() {
    step "phase: one-pod replacement roll"
    local spec name port ordinal pod victim survivors start
    spec=$(sample_contracts | head -1)
    name=${spec%% *}
    port=${spec##* }
    live_ready "option-${name}" || die "sample LiveContract option-${name} is not ready"
    wait_cluster_full "$name" "$port" "$TIMEOUT"

    for ordinal in 2 1 0; do
        victim="${SHARD}-${ordinal}"
        step "replacing $victim"
        survivors=$(shard_pods | grep -v "^${victim}$" | head -2)
        local old_uid new_uid saw_quorum=0
        old_uid=$(kc get pod "$victim" -o jsonpath='{.metadata.uid}')
        kc delete pod "$victim" --wait=false >/dev/null
        start=$SECONDS
        # The StatefulSet recreates the pod with the same name, so wait for a
        # new UID rather than for the name to disappear.
        while :; do
            new_uid=$(kc get pod "$victim" -o jsonpath='{.metadata.uid}' 2>/dev/null || true)
            [ -n "$new_uid" ] && [ "$new_uid" != "$old_uid" ] && break
            for pod in $survivors; do
                if cluster_min_ok "$pod" "$port" 2 2>/dev/null; then
                    saw_quorum=1
                    break
                fi
            done
            if ((SECONDS - start >= TIMEOUT)); then
                die "$victim did not get a replacement within ${TIMEOUT}s"
            fi
            sleep 1
        done
        if [ "$saw_quorum" -eq 0 ]; then
            start=$SECONDS
            while :; do
                for pod in $survivors; do
                    if cluster_min_ok "$pod" "$port" 2 2>/dev/null; then
                        saw_quorum=1
                        break
                    fi
                done
                [ "$saw_quorum" -eq 1 ] && break
                if ((SECONDS - start >= 30)); then
                    die "$name lost its leader/quorum while $victim was replaced"
                fi
                sleep 1
            done
        fi
        ok "$name kept a leader and >=2 voters while $victim was down"
        wait_for "$victim Ready" "$TIMEOUT" kc wait --for=condition=Ready "pod/$victim"
        wait_child_everywhere "$name" "$TIMEOUT"
        wait_cluster_full "$name" "$port" "$TIMEOUT"
        wait_for "LiveContract option-${name} ready after replacing $victim" "$TIMEOUT" \
            live_ready "option-${name}"
        ok "LiveContract option-${name} is ready after replacing $victim"
        wait_for "existing samples keep quorum after replacing $victim" "$TIMEOUT" \
            assert_samples full
    done
}

phase=${1:-all}
case "$phase" in
    readiness) phase_readiness ;;
    add)       phase_readiness; phase_add ;;
    remove)    phase_remove ;;
    roll)      phase_readiness; phase_roll ;;
    all)
        phase_readiness
        phase_add
        phase_remove
        phase_roll
        ;;
    *)
        die "unknown phase $phase (expected all|readiness|add|remove|roll)"
        ;;
esac

SUCCESS=1
step "S4 drills passed"
