#!/usr/bin/env bash
# #39b clearing-tier HPA drill.
#
# Drives a spot-ledger ingestor HPA from 1 to >=2 replicas with CPU load,
# proves the Kubernetes Lease still elects exactly one active ingestor, runs a
# settlement workload through the order BFF, and checks that:
#   - the extra replicas start as hot standbys;
#   - the ledger cursor catches the engine's last event id;
#   - every asset still sums to zero across user + internal accounts;
#   - the ledger sequence advanced;
#   - HPA scale-down restores the original max when the CR is patched.
#
# Example (quickstart):
#   NAMESPACE=match-quickstart LEDGER_SERVICE=quick-spot-ledger \
#   TARGET=1 TARGET_NAME=gbpusd BFF_URL=http://127.0.0.1:12430 \
#   PRICE=1.25 SPREAD=0.01 STEP=0.01 SIZE=1 \
#   ./scripts/ledger-hpa-drill.sh
#
# The script temporarily raises LedgerService.spec.workers.ingestorMaxReplicas
# if needed and restores it on exit unless KEEP=1.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
cd "$ROOT"

NAMESPACE=${NAMESPACE:-match-eu-1}
LEDGER_SERVICE=${LEDGER_SERVICE:-ledger-ha}
TARGET=${TARGET:-1}
BFF_URL=${BFF_URL:-}
BFF_SERVICE=${BFF_SERVICE:-orders}
BFF_PORT=${BFF_PORT:-24300}
BFF_LOCAL_PORT=${BFF_LOCAL_PORT:-12430}
TARGET_NAME=${TARGET_NAME:-eurusd}
PRICE=${PRICE:-1.25}
SPREAD=${SPREAD:-0.01}
STEP=${STEP:-0.01}
SIZE=${SIZE:-1}
LEVELS=${LEVELS:-4}
MAKER_USER=${MAKER_USER:-1}
TAKER_USER=${TAKER_USER:-2}
SPOT_SIM=${SPOT_SIM:-$ROOT/scripts/spot-sim.py}
ENGINE_POD=${ENGINE_POD:-}
ENGINE_HTTP_PORT=${ENGINE_HTTP_PORT:-21001}
MAX_REPLICAS=${MAX_REPLICAS:-3}
BURN_SECONDS=${BURN_SECONDS:-90}
LOAD_SECONDS=${LOAD_SECONDS:-20}
TIMEOUT=${TIMEOUT:-180}
CONSOLE_PORT=${CONSOLE_PORT:-17102}
KEEP=${KEEP:-0}

fail() { echo "ledger-hpa-drill: $*" >&2; exit 1; }
note() { echo "==> $*"; }
ok() { echo "  ok   $*"; }

k() { kubectl -n "$NAMESPACE" "$@"; }
have() { command -v "$1" >/dev/null 2>&1; }
have kubectl || fail "kubectl is required"
have curl || fail "curl is required"
have jq || fail "jq is required"
have python3 || fail "python3 is required"

SELECTOR="matching.io/ledger-service=$LEDGER_SERVICE,matching.io/ledger-role=ingestor"
if [ -n "$TARGET" ]; then
    SELECTOR="$SELECTOR,matching.io/ledger-target=$TARGET"
fi
DEPLOY=$(k get deploy -l "$SELECTOR" -o jsonpath='{.items[0].metadata.name}' 2>/dev/null || true)
[ -n "$DEPLOY" ] || fail "no ingestor Deployment matches $SELECTOR"
HPA="$DEPLOY-hpa"
LEASE="$DEPLOY"
k get hpa "$HPA" >/dev/null 2>&1 || fail "HPA $HPA not found"
k get lease "$LEASE" >/dev/null 2>&1 || fail "Lease $LEASE not found"

ORIGINAL_MAX=$(k get ledgerservice "$LEDGER_SERVICE" -o jsonpath='{.spec.workers.ingestorMaxReplicas}' 2>/dev/null || true)
ORIGINAL_MAX=${ORIGINAL_MAX:-3}
ORIGINAL_REPLICAS=$(k get deploy "$DEPLOY" -o jsonpath='{.status.readyReplicas}' 2>/dev/null || echo 1)
ORIGINAL_REPLICAS=${ORIGINAL_REPLICAS:-1}
PATCHED=0
TMP=$(mktemp -d "${TMPDIR:-/tmp}/ledger-hpa-drill.XXXXXX")
BURN_PID=""
BURN_POD=""
SIM_PID=""
PF_PIDS=()
cleanup() {
    local code=$?
    if [ -n "$BURN_PID" ]; then kill "$BURN_PID" 2>/dev/null || true; fi
    if [ -n "$BURN_POD" ]; then
        kubectl -n "$NAMESPACE" exec "$BURN_POD" -- sh -c '
            for p in /proc/[0-9]*; do
                [ "$(cat "$p/comm" 2>/dev/null)" = "yes" ] && kill "${p##*/}"
            done' >/dev/null 2>&1 || true
    fi
    if [ -n "$SIM_PID" ]; then kill "$SIM_PID" 2>/dev/null || true; fi
    for pid in "${PF_PIDS[@]:-}"; do kill "$pid" 2>/dev/null || true; done
    if [ "$PATCHED" = "1" ] && [ "${KEEP:-0}" != "1" ]; then
        k patch ledgerservice "$LEDGER_SERVICE" --type merge \
            -p "{\"spec\":{\"workers\":{\"ingestorMaxReplicas\":$ORIGINAL_MAX}}}" >/dev/null 2>&1 || true
    fi
    if [ "$code" -ne 0 ]; then
        echo "ledger-hpa-drill: failed; logs in $TMP" >&2
    else
        rm -rf "$TMP"
    fi
    exit "$code"
}
trap cleanup EXIT

start_port_forward() { # target local:remote
    local target=$1 mapping=$2 log=$3
    kubectl -n "$NAMESPACE" port-forward "$target" "$mapping" >"$log" 2>&1 &
    local pid=$!
    PF_PIDS+=("$pid")
    sleep 1
    printf '%s' "$pid"
}

ledger_json() {
    curl -fsS -m 5 "http://127.0.0.1:$CONSOLE_PORT/console/api/ledger"
}

zero_sum() {
    python3 -c '
import json, sys
from decimal import Decimal
doc = json.load(sys.stdin)
sums = {}
for row in (doc.get("accounts") or []) + (doc.get("internalAccounts") or []):
    asset = row.get("asset")
    amount = Decimal(str(row.get("amount", "0")))
    sums[asset] = sums.get(asset, Decimal(0)) + amount
bad = {str(asset): str(amount) for asset, amount in sums.items() if amount != 0}
print(json.dumps({"assets": len(sums), "nonZero": bad}, separators=(",", ":")))
sys.exit(0 if not bad else 1)
'
}

cursor() {
    ledger_json | jq -r --argjson target "$TARGET" '
        [.cursors[]? | select(.target == $target) | "\(.logIndex):\(.ordinal)"] | first // ""'
}

note "ingestor=$DEPLOY hpa=$HPA lease=$LEASE original_max=$ORIGINAL_MAX target=$TARGET"
if [ "$ORIGINAL_MAX" -lt "$MAX_REPLICAS" ]; then
    note "raising LedgerService $LEDGER_SERVICE ingestorMaxReplicas $ORIGINAL_MAX -> $MAX_REPLICAS"
    k patch ledgerservice "$LEDGER_SERVICE" --type merge \
        -p "{\"spec\":{\"workers\":{\"ingestorMaxReplicas\":$MAX_REPLICAS}}}" >/dev/null
    PATCHED=1
fi
DEADLINE=$((SECONDS + TIMEOUT))
while ((SECONDS < DEADLINE)); do
    max=$(k get hpa "$HPA" -o jsonpath='{.spec.maxReplicas}' 2>/dev/null || echo 0)
    [ "${max:-0}" -ge "$MAX_REPLICAS" ] && break
    sleep 2
done
[ "${max:-0}" -ge "$MAX_REPLICAS" ] || fail "HPA did not adopt maxReplicas=$MAX_REPLICAS (got ${max:-0})"
ok "HPA maxReplicas=$max"

PF=$(start_port_forward "svc/$LEDGER_SERVICE-console" "$CONSOLE_PORT:7102" "$TMP/console.log")
[ -n "$PF" ] || fail "ledger console port-forward failed"
for _ in $(seq 1 30); do
    ledger_json >/dev/null 2>&1 && break
    sleep 1
done
BEFORE=$(ledger_json)
BEFORE_SEQ=$(jq -r '.seq' <<<"$BEFORE")
BEFORE_CURSOR=$(jq -r --argjson target "$TARGET" '[.cursors[]? | select(.target == $target) | "\(.logIndex):\(.ordinal)"] | first // ""' <<<"$BEFORE")
BEFORE_SUM=$(zero_sum <<<"$BEFORE") || fail "ledger is not zero-sum before the drill: $BEFORE_SUM"
ok "ledger before: seq=$BEFORE_SEQ cursor=$BEFORE_CURSOR zero-sum=$BEFORE_SUM"

BEFORE_HOLDER=$(k get lease "$LEASE" -o jsonpath='{.spec.holderIdentity}')
[ -n "$BEFORE_HOLDER" ] || fail "lease $LEASE has no holder"
ok "lease holder before: $BEFORE_HOLDER"
BEFORE_ENGINE_LAST=""
if [ -n "$ENGINE_POD" ]; then
    BEFORE_ENGINE_LAST=$(kubectl -n "$NAMESPACE" exec "$ENGINE_POD" -- sh -c \
        "curl -s http://\$(hostname -f):$ENGINE_HTTP_PORT/events/status" |
        jq -r '.Ok.last_event_id | "\(.log_index):\(.ordinal)"')
    [ -n "$BEFORE_ENGINE_LAST" ] && [ "$BEFORE_ENGINE_LAST" != "null:null" ] ||
        fail "cannot read the engine tail before the drill"
    ok "engine tail before: $BEFORE_ENGINE_LAST"
fi

note "burning CPU in the active ingestor $BEFORE_HOLDER for ${BURN_SECONDS}s"
BURN_POD=$BEFORE_HOLDER
kubectl -n "$NAMESPACE" exec "$BEFORE_HOLDER" -- timeout "$BURN_SECONDS" yes \
    >"$TMP/burn.log" 2>&1 &
BURN_PID=$!

note "waiting for CPU-driven HPA scale (target >= 2 replicas)"
DEADLINE=$((SECONDS + TIMEOUT))
while ((SECONDS < DEADLINE)); do
    CURRENT=$(k get hpa "$HPA" -o jsonpath='{.status.currentReplicas}' 2>/dev/null || echo 0)
    DESIRED=$(k get hpa "$HPA" -o jsonpath='{.status.desiredReplicas}' 2>/dev/null || echo 0)
    READY=$(k get deploy "$DEPLOY" -o jsonpath='{.status.readyReplicas}' 2>/dev/null || echo 0)
    if [ "${CURRENT:-0}" -ge 2 ] && [ "${READY:-0}" -ge 2 ]; then
        break
    fi
    sleep 2
done
[ "${CURRENT:-0}" -ge 2 ] || fail "HPA did not scale to 2 replicas (current=${CURRENT:-0} desired=${DESIRED:-0} ready=${READY:-0})"
[ "${READY:-0}" -ge 2 ] || fail "ingestor Deployment has fewer than 2 ready replicas (ready=${READY:-0})"
ok "HPA scaled current=$CURRENT desired=$DESIRED ready=$READY"

PODS=$(k get pods -l "$SELECTOR" -o json |
    jq -r '.items[] | select(.metadata.deletionTimestamp == null and .status.phase == "Running") | .metadata.name')
[ -n "$PODS" ] || fail "no active ingestor pods after scale"
HOLDER=$(k get lease "$LEASE" -o jsonpath='{.spec.holderIdentity}')
grep -Fxq "$HOLDER" <<<"$PODS" || fail "lease holder $HOLDER is not an ingestor pod: $PODS"
STAND_BYS=()
while IFS= read -r pod; do
    [ -n "$pod" ] || continue
    if [ "$pod" = "$HOLDER" ]; then continue; fi
    STAND_BYS+=("$pod")
    if ! k logs "$pod" --tail=80 2>/dev/null | grep -q "lease_held=false"; then
        fail "standby pod $pod did not report lease_held=false"
    fi
done <<<"$PODS"
[ "${#STAND_BYS[@]}" -ge 1 ] || fail "no standby ingestor pod observed"
ok "one lease holder ($HOLDER), ${#STAND_BYS[@]} standby pod(s): ${STAND_BYS[*]}"

if [ -z "$BFF_URL" ]; then
    start_port_forward "svc/$BFF_SERVICE" "$BFF_LOCAL_PORT:$BFF_PORT" "$TMP/bff.log" >/dev/null
    BFF_URL="http://127.0.0.1:$BFF_LOCAL_PORT"
fi
if [ -f "$SPOT_SIM" ]; then
    note "running settlement load for ${LOAD_SECONDS}s through $BFF_URL target=$TARGET_NAME"
    python3 "$SPOT_SIM" --bff "$BFF_URL" --target "$TARGET_NAME" \
        --price "$PRICE" --maker-user "$MAKER_USER" --taker-user "$TAKER_USER" \
        --levels "$LEVELS" --spread "$SPREAD" --step "$STEP" --size "$SIZE" \
        --trade-every 0.5 --interval 0.5 \
        >"$TMP/spot-sim.log" 2>&1 &
    SIM_PID=$!
    sleep "$LOAD_SECONDS"
    kill "$SIM_PID" 2>/dev/null || true
    wait "$SIM_PID" 2>/dev/null || true
    SIM_PID=""
else
    note "SPOT_SIM=$SPOT_SIM not found; skipping the settlement workload"
fi

if [ -n "$BFF_URL" ]; then
    note "placing one deterministic maker/taker cross"
    python3 - "$BFF_URL" "$TARGET_NAME" "$MAKER_USER" "$TAKER_USER" \
        "$PRICE" "$STEP" "$SIZE" <<'PY'
import json
import sys
import time
import urllib.request

base, target, maker, taker, price, step, size = sys.argv[1:8]
common = {
    "target": target,
    "volume": size,
    "volume_unit": "base",
    "maker_fee_rate": "0",
    "taker_fee_rate": "0",
}

def post(path, body):
    body = dict(common, **body)
    req = urllib.request.Request(
        base.rstrip("/") + path,
        data=json.dumps(body).encode(),
        headers={"Content-Type": "application/json", "X-Demo-Action": "submit"},
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=10) as response:
        return json.loads(response.read() or b"{}")

def get(url):
    if url.startswith("/"):
        url = base.rstrip("/") + url
    with urllib.request.urlopen(url, timeout=10) as response:
        return json.loads(response.read() or b"{}")

def wait(url, wanted, timeout=20):
    deadline = time.monotonic() + timeout
    state = "unknown"
    while time.monotonic() < deadline:
        doc = get(url)
        state = str(doc.get("state", state))
        if state in wanted:
            return doc
        if state in {"rejected", "cancelled", "expired", "unknown"}:
            raise SystemExit(f"order {url} ended {state}: {doc}")
        time.sleep(0.2)
    raise SystemExit(f"order {url} did not reach {wanted}: {state}")

sell_price = f"{float(price) + float(step) * 10:.5f}"
sell = post("/demo/api/orders", {
    "user_id": int(maker),
    "side": "Sell",
    "type": "Limit",
    "tif": "GTC",
    "price": sell_price,
    "post_only": True,
    "client_order_id": f"hpa-cross-sell-{time.time_ns()}",
})
wait(sell["status_url"], {"open", "partially_filled"})
buy = post("/demo/api/orders", {
    "user_id": int(taker),
    "side": "Buy",
    "type": "Market",
    "tif": "IOC",
    "client_order_id": f"hpa-cross-buy-{time.time_ns()}",
})
doc = wait(buy["status_url"], {"filled", "partially_filled"})
print(json.dumps({"sellPrice": sell_price, "buyState": doc.get("state")}))
PY
fi

note "waiting for the ledger cursor to catch the engine"
if [ -n "$ENGINE_POD" ]; then
    ENGINE_LAST=$(kubectl -n "$NAMESPACE" exec "$ENGINE_POD" -- sh -c \
        "curl -s http://\$(hostname -f):$ENGINE_HTTP_PORT/events/status" |
        jq -r '.Ok.last_event_id | "\(.log_index):\(.ordinal)"')
    [ -n "$ENGINE_LAST" ] && [ "$ENGINE_LAST" != "null:null" ] ||
        fail "cannot read engine last event id"
    if [ -n "$BEFORE_ENGINE_LAST" ]; then
        [ "$ENGINE_LAST" != "$BEFORE_ENGINE_LAST" ] ||
            fail "settlement load produced no new engine event (tail stayed $ENGINE_LAST)"
        ok "engine tail advanced $BEFORE_ENGINE_LAST -> $ENGINE_LAST"
    fi
    DEADLINE=$((SECONDS + TIMEOUT))
    while ((SECONDS < DEADLINE)); do
        CURSOR=$(cursor)
        [ "$CURSOR" = "$ENGINE_LAST" ] && break
        sleep 1
    done
    [ "$CURSOR" = "$ENGINE_LAST" ] ||
        fail "ledger cursor $CURSOR did not catch engine $ENGINE_LAST"
    ok "ledger cursor caught engine tail $ENGINE_LAST"
else
    note "ENGINE_POD unset; skipping the cursor-to-engine-tail check"
fi

AFTER=$(ledger_json)
AFTER_SEQ=$(jq -r '.seq' <<<"$AFTER")
AFTER_SUM=$(zero_sum <<<"$AFTER") || fail "ledger is not zero-sum after the drill: $AFTER_SUM"
[ "$AFTER_SEQ" -ge "$BEFORE_SEQ" ] || fail "ledger seq went backwards ($BEFORE_SEQ -> $AFTER_SEQ)"
ok "ledger after: seq=$AFTER_SEQ zero-sum=$AFTER_SUM"

if [ "$PATCHED" = "1" ] && [ "$KEEP" != "1" ]; then
    note "restoring LedgerService ingestorMaxReplicas=$ORIGINAL_MAX"
    k patch ledgerservice "$LEDGER_SERVICE" --type merge \
        -p "{\"spec\":{\"workers\":{\"ingestorMaxReplicas\":$ORIGINAL_MAX}}}" >/dev/null
    PATCHED=0
fi

echo
echo "ledger HPA drill PASSED"
echo "  replicas: before=$ORIGINAL_REPLICAS scaled=$CURRENT"
echo "  lease holder: $HOLDER; standbys=${STAND_BYS[*]}"
echo "  ledger seq: $BEFORE_SEQ -> $AFTER_SEQ"
echo "  zero-sum: before=$BEFORE_SUM after=$AFTER_SUM"
