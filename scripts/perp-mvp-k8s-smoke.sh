#!/usr/bin/env bash
# End-to-end smoke for a perp MVP order desk deployed in Kubernetes/OrbStack.
#
# It expects:
#   - the perp order-system BFF reachable at BASE_URL (default: port-forwarded
#     http://127.0.0.1:24310),
#   - perp collateral funded through the bridge,
#   - spot USDT already seeded for the two users.
#
# Usage:
#   ./scripts/perp-mvp-k8s-smoke.sh http://orders.match-eu-1.example
# or point BASE_URL at the shared terminal (http://terminal.match-eu-1.example)
# / any BFF that carries the btcusdt-perp target.
#
# Environment: TARGET (default btcusdt-perp), USER_A (101), USER_B (102),
# COLLATERAL (1000), PRICE (60000), SEED (1 to seed spot USDT through ledger-cli
# in the `ledger-ha-0` pod). PRICE must stay inside the instrument's mark band.
set -euo pipefail

BASE_URL=${1:-http://orders.match-eu-1.example}
TARGET=${TARGET:-btcusdt-perp}
USER_A=${USER_A:-101}
USER_B=${USER_B:-102}
COLLATERAL=${COLLATERAL:-1000}
PRICE=${PRICE:-60000}
RUN_ID=${RUN_ID:-$(date +%s)}
API="$BASE_URL/demo/api"

if [ "${SEED:-0}" = "1" ]; then
    command -v kubectl >/dev/null || { echo "kubectl is required for SEED=1" >&2; exit 1; }
    for user in "$USER_A" "$USER_B"; do
        kubectl -n match-eu-1 exec ledger-ha-0 -- \
            ledger-cli --addr 127.0.0.1:7100 seed --users "$user" --fund "USDT=50000"
    done
fi

wallet_transfer() {
    curl -sS -X POST "$API/wallet/transfer" \
        -H 'Content-Type: application/json' \
        -H 'X-Demo-Action: submit' \
        -d "{\"user_id\":$1,\"target\":\"$TARGET\",\"direction\":\"$2\",\"amount\":\"$3\",\"client_transfer_id\":\"k8s-smoke-$RUN_ID-$1-$2-$4\"}"
}

wait_transfer() {
    tid=$1
    user=$2
    i=0
    while [ "$i" -lt 900 ]; do
        state=$(curl -sS "$API/wallet/transfers?target=$TARGET&user_id=$user&limit=32" |
            python3 -c 'import json,sys; rows=json.load(sys.stdin); print(next((r["state"] for r in rows if r["transfer_id"]==sys.argv[1]), ""))' "$tid")
        [ "$state" = "complete" ] && return 0
        if [ "$state" = "failed" ]; then
            echo "bridge transfer $tid failed" >&2
            curl -sS "$API/wallet/transfers?target=$TARGET&user_id=$user&limit=32" >&2 || true
            echo >&2
            return 1
        fi
        i=$((i + 1))
        sleep 0.1
    done
    echo "bridge transfer $tid did not complete; last state=$state" >&2
    return 1
}

place_order() {
    user=$1
    side=$2
    client_id=$3
    volume=${4:-0.1}
    reduce_only=${5:-false}
    curl -sS -X POST "$API/orders" \
        -H 'Content-Type: application/json' \
        -H 'X-Demo-Action: submit' \
        -d "{\"side\":\"$side\",\"user_id\":$user,\"target\":\"$TARGET\",\"leverage\":10,\"type\":\"Limit\",\"tif\":\"GTC\",\"price\":\"$PRICE\",\"volume\":\"$volume\",\"volume_unit\":\"base\",\"maker_fee_rate\":\"0\",\"taker_fee_rate\":\"0\",\"reduce_only\":$reduce_only,\"client_order_id\":\"$RUN_ID-$client_id\"}"
}

place_market_order() {
    user=$1
    side=$2
    volume=$3
    client_id=$4
    reduce_only=${5:-false}
    curl -sS -X POST "$API/orders" \
        -H 'Content-Type: application/json' \
        -H 'X-Demo-Action: submit' \
        -d "{\"side\":\"$side\",\"user_id\":$user,\"target\":\"$TARGET\",\"leverage\":10,\"type\":\"Market\",\"tif\":\"IOC\",\"volume\":\"$volume\",\"volume_unit\":\"base\",\"maker_fee_rate\":\"0\",\"taker_fee_rate\":\"0\",\"reduce_only\":$reduce_only,\"client_order_id\":\"$RUN_ID-$client_id\"}"
}

wait_order_open() {
    url=$1
    i=0
    while [ "$i" -lt 300 ]; do
        state=$(curl -sS "$url" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("state",""))')
        [ "$state" = "open" ] && return 0
        [ "$state" = "filled" ] && return 0
        [ "$state" = "rejected" ] && { echo "order rejected at $url" >&2; return 1; }
        i=$((i + 1))
        sleep 0.1
    done
    echo "order did not open at $url" >&2
    return 1
}

position_size() {
    curl -sS "$API/perp/positions?target=$TARGET&user_id=$1" |
        python3 -c 'import json,sys; rows=json.load(sys.stdin); print(next((r["position"]["size"] for r in rows if float(r["position"]["size"]) != 0), "0"))'
}

wait_positions() {
    a=$1
    b=$2
    predicate=$3
    i=0
    while [ "$i" -lt 300 ]; do
        pa=$(position_size "$a")
        pb=$(position_size "$b")
        ok=$(python3 -c "$predicate" "$pa" "$pb")
        [ "$ok" = "True" ] && return 0
        i=$((i + 1))
        sleep 0.1
    done
    pa=$(position_size "$a")
    pb=$(position_size "$b")
    ok=$(python3 -c "$predicate" "$pa" "$pb")
    [ "$ok" = "True" ] || {
        echo "position condition not met: user_a=$pa user_b=$pb" >&2
        return 1
    }
}

deposit_a=$(wallet_transfer "$USER_A" deposit "$COLLATERAL" a)
tid_a=$(echo "$deposit_a" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("transfer_id",""))')
[ -n "$tid_a" ] || { echo "user A deposit failed: $deposit_a" >&2; exit 1; }
wait_transfer "$tid_a" "$USER_A"

deposit_b=$(wallet_transfer "$USER_B" deposit "$COLLATERAL" b)
tid_b=$(echo "$deposit_b" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("transfer_id",""))')
[ -n "$tid_b" ] || { echo "user B deposit failed: $deposit_b" >&2; exit 1; }
wait_transfer "$tid_b" "$USER_B"

buy=$(place_order "$USER_A" Buy k8s-smoke-buy)
buy_url=$(echo "$buy" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status_url",""))')
[ -n "$buy_url" ] || { echo "limit buy failed: $buy" >&2; exit 1; }
wait_order_open "$BASE_URL$buy_url"

place_order "$USER_B" Sell k8s-smoke-sell >/dev/null
wait_positions "$USER_A" "$USER_B" 'import sys; print(abs(float(sys.argv[1])) > 0)'

resting=$(place_order "$USER_B" Sell k8s-smoke-market-maker 0.05)
resting_url=$(echo "$resting" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status_url",""))')
[ -n "$resting_url" ] || { echo "resting sell failed: $resting" >&2; exit 1; }
wait_order_open "$BASE_URL$resting_url"

market=$(place_market_order "$USER_A" Buy 0.05 k8s-smoke-market-buy)
echo "$market" | grep -q 'intent_id' || { echo "market buy failed: $market" >&2; exit 1; }
wait_positions "$USER_A" "$USER_B" 'import sys; print(abs(float(sys.argv[1])) > 0.1 and abs(float(sys.argv[2])) > 0.1)'

close_maker=$(place_order "$USER_B" Buy k8s-smoke-close-maker 0.15 true)
close_url=$(echo "$close_maker" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status_url",""))')
[ -n "$close_url" ] || { echo "reduce-only resting close failed: $close_maker" >&2; exit 1; }
wait_order_open "$BASE_URL$close_url"

close_taker=$(place_market_order "$USER_A" Sell 0.15 k8s-smoke-close-market true)
echo "$close_taker" | grep -q 'intent_id' || { echo "reduce-only market close failed: $close_taker" >&2; exit 1; }
wait_positions "$USER_A" "$USER_B" 'import sys; print(abs(float(sys.argv[1])) < 1e-9 and abs(float(sys.argv[2])) < 1e-9)'

withdraw=$(wallet_transfer "$USER_A" withdraw 50 c)
tid_c=$(echo "$withdraw" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("transfer_id",""))')
[ -n "$tid_c" ] || { echo "user A withdrawal failed: $withdraw" >&2; exit 1; }
wait_transfer "$tid_c" "$USER_A"

echo "K8s perp smoke OK: limit+market+reduce-only close; deposit/withdraw complete (flat)"
