#!/bin/sh

set -eu

# V1 perpetual MVP: spot ledger (USDT custody/escrow), perp ledger, one perp
# engine, perp dispatcher, perp ingestor, collateral bridge and the demo BFF.
#
# The BFF listens on http://127.0.0.1:24500. Users 1 and 2 are funded with spot
# USDT; start trading_terminal (see the end of this script) to bridge into perp
# from the Collateral wallet, then trade BTC/USDT from the order ticket.

cd "$(dirname "$0")/.."

# The demo runs one engine voter; the four-voter floor applies only when WAL
# fsync is disabled in the engine.
export RAFT_WAL_FSYNC_MS=${RAFT_WAL_FSYNC_MS:-0}

BFF_ADDR=${MVP_BFF_ADDR:-127.0.0.1:24500}
PERP_ENGINE=${MVP_PERP_ENGINE:-127.0.0.1:24501}
SPOT_LEDGER_API=${MVP_SPOT_LEDGER_API:-127.0.0.1:27500}
SPOT_LEDGER_RAFT=${MVP_SPOT_LEDGER_RAFT:-127.0.0.1:27501}
PERP_LEDGER_API=${MVP_PERP_LEDGER_API:-127.0.0.1:27600}
PERP_LEDGER_RAFT=${MVP_PERP_LEDGER_RAFT:-127.0.0.1:27601}
PERP_MARK_API=${MVP_PERP_MARK_API:-127.0.0.1:27700}
MARKET_DATA_ADDR=${MVP_MARKET_DATA_ADDR:-127.0.0.1:24800}
TERMINAL_ADDR=${MVP_TERMINAL_ADDR:-127.0.0.1:24600}
DATA_DIR=${MVP_DATA_DIR:-/tmp/matchengine-perp-mvp}
USER_A=${MVP_USER_A:-1}
USER_B=${MVP_USER_B:-2}
FUND=${MVP_FUND:-50000}

PERP_GRPC=$(( $(echo "$PERP_ENGINE" | sed 's/.*://') + 1000 ))

SPOT_LEDGER_PID=
PERP_LEDGER_PID=
PERP_ENGINE_PID=
DISPATCH_PID=
INGEST_PID=
BRIDGE_PID=
MARK_PID=
FUNDING_PID=
LIQUIDATOR_PID=
MARKET_DATA_PID=
DEMO_PID=

cleanup() {
    trap - EXIT INT TERM
    for pid in "$DEMO_PID" "$MARKET_DATA_PID" "$LIQUIDATOR_PID" "$FUNDING_PID" "$MARK_PID" "$BRIDGE_PID" "$INGEST_PID" "$DISPATCH_PID" "$PERP_ENGINE_PID" "$PERP_LEDGER_PID" "$SPOT_LEDGER_PID"; do
        if [ -n "$pid" ]; then
            kill "$pid" 2>/dev/null || true
        fi
    done
    wait 2>/dev/null || true
}
trap cleanup EXIT INT TERM

wait_http() {
    addr=$1
    name=$2
    i=0
    while [ "$i" -lt 200 ]; do
        if curl -sf "http://$addr/health" >/dev/null 2>&1; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    echo "$name at $addr did not become healthy" >&2
    return 1
}

wait_ready() {
    addr=$1
    name=$2
    i=0
    while [ "$i" -lt 200 ]; do
        if curl -sf "http://$addr/ready" >/dev/null 2>&1; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    echo "$name at $addr did not elect a leader" >&2
    return 1
}

wait_command() {
    name=$1
    shift
    i=0
    while ! "$@" >/dev/null 2>&1; do
        i=$((i + 1))
        if [ "$i" -ge 200 ]; then
            echo "$name did not become ready" >&2
            return 1
        fi
        sleep 0.1
    done
}

write_config() {
    addr=$1
    name=$2
    config=$3
    response=$(curl -sf -X POST "http://$addr/write" \
        -H 'Content-Type: application/json' \
        -d "{\"ConfigureSymbol\":{\"config\":$config}}")
    case "$response" in
        *'"Err"'*)
            echo "failed to configure $name: $response" >&2
            exit 1
            ;;
        *configured*)
            echo "configured $name"
            ;;
        *)
            echo "failed to configure $name: $response" >&2
            exit 1
            ;;
    esac
}

cargo build --manifest-path match_engine/Cargo.toml
cargo build --manifest-path ledger/Cargo.toml
cargo build --manifest-path perp_ledger/Cargo.toml
cargo build --manifest-path order_system/Cargo.toml
if [ -z "${MVP_SMOKE:-}" ]; then
    cargo build --manifest-path market_data_system/Cargo.toml
fi

if [ -z "${MVP_DATA_DIR:-}" ]; then
    rm -rf "$DATA_DIR"
fi
mkdir -p "$DATA_DIR/logs"

echo "Starting spot ledger on $SPOT_LEDGER_API (raft $SPOT_LEDGER_RAFT)"
./ledger/target/debug/ledger \
    --id 1 \
    --api-addr "$SPOT_LEDGER_API" \
    --raft-addr "$SPOT_LEDGER_RAFT" \
    --data-dir "$DATA_DIR/spot-ledger" \
    --instance-prefix spot \
    --wal-sync false \
    --init \
    >"$DATA_DIR/logs/spot-ledger.log" 2>&1 &
SPOT_LEDGER_PID=$!

echo "Starting perp ledger on $PERP_LEDGER_API (raft $PERP_LEDGER_RAFT)"
./perp_ledger/target/debug/perp-ledger \
    --id 1 \
    --api-addr "$PERP_LEDGER_API" \
    --raft-addr "$PERP_LEDGER_RAFT" \
    --data-dir "$DATA_DIR/perp-ledger" \
    --instance-prefix perp \
    --wal-sync false \
    --init \
    >"$DATA_DIR/logs/perp-ledger.log" 2>&1 &
PERP_LEDGER_PID=$!

wait_command "spot ledger" ./ledger/target/debug/ledger-cli \
    --addr "$SPOT_LEDGER_API" account --user "$USER_A" --asset USDT
wait_command "perp ledger" ./perp_ledger/target/debug/perp-cli \
    --perp-addr "$PERP_LEDGER_API" stats

echo "Starting perp engine on $PERP_ENGINE (gRPC $PERP_GRPC)"
./match_engine/target/debug/matchengine-raft \
    --id 1 \
    --http-addr "$PERP_ENGINE" \
    --data-dir "$DATA_DIR/engine" \
    --instance-prefix mvp-perp \
    --snapshot-interval-ms 0 \
    --market-data-log "$DATA_DIR/market-data.jsonl" \
    >"$DATA_DIR/logs/perp-engine.log" 2>&1 &
PERP_ENGINE_PID=$!

wait_http "$PERP_ENGINE" "perp engine"
curl -sf -X POST "http://$PERP_ENGINE/init" \
    -H 'Content-Type: application/json' -d '[]' >/dev/null
wait_ready "$PERP_ENGINE" "perp engine"

write_config "$PERP_ENGINE" "BTC/USDT perpetual" '{
  "symbol_id": 1,
  "base_asset": {"code": "BTC", "class": "crypto", "decimals": 8},
  "quote_asset": {"code": "USDT", "class": "stablecoin", "decimals": 2},
  "price_decimals": 2,
  "price_tick": "0.01",
  "base_lot": "0.0001",
  "fee_asset_policy": "quote"
}'

# Configure the perp instrument (idempotent: a rerun prints the existing spec).
i=0
until ./perp_ledger/target/debug/perp-cli \
    --perp-addr "$PERP_LEDGER_API" \
    configure-instrument \
    --instrument 1 \
    --target 1 \
    --symbol-id 1 \
    --base BTC \
    --quote USDT \
    --price-tick 0.01 \
    --qty-step 0.0001 \
    --max-leverage 20 \
    --maker-fee 0 \
    --taker-fee 0; do
    i=$((i + 1))
    if [ "$i" -ge 100 ]; then
        echo "perp instrument configuration did not become ready" >&2
        exit 1
    fi
    sleep 0.2
done

# Fund two spot users so one can take the other's perp order.
for user in "$USER_A" "$USER_B"; do
    ./ledger/target/debug/ledger-cli \
        --addr "$SPOT_LEDGER_API" \
        seed --users "$user" --fund "USDT=$FUND"
done

echo "Starting perp dispatcher, ingestor, collateral bridge and index/mark service"
./perp_ledger/target/debug/perp-dispatcher \
    --ledger-addr "$PERP_LEDGER_API" \
    --engine "1=$PERP_ENGINE=1" \
    --cell 0 \
    --poll-ms 25 \
    >"$DATA_DIR/logs/perp-dispatcher.log" 2>&1 &
DISPATCH_PID=$!

./perp_ledger/target/debug/perp-ingestor \
    --ledger-addr "$PERP_LEDGER_API" \
    --engine "$PERP_ENGINE" \
    --engine-id 1 \
    --target 1 \
    --instrument 1 \
    --start-at-oldest \
    --poll-ms 50 \
    >"$DATA_DIR/logs/perp-ingestor.log" 2>&1 &
INGEST_PID=$!

./perp_ledger/target/debug/perp-bridge \
    --perp-addr "$PERP_LEDGER_API" \
    --spot-addr "$SPOT_LEDGER_API" \
    --asset USDT \
    --poll-ms 100 \
    run \
    >"$DATA_DIR/logs/perp-bridge.log" 2>&1 &
BRIDGE_PID=$!

# The lab mark source is the deterministic mock at 60000 so the demo orders
# stay in-band. A production deployment uses `--live` (Binance/OKX/Bybit).
./perp_ledger/target/debug/perp-mark \
    --ledger-addr "$PERP_LEDGER_API" \
    --instrument 1 \
    --listen "$PERP_MARK_API" \
    --interval-ms 1000 \
    --checkpoint-ms 60000 \
    --trigger \
    --mock-index 60000 \
    --mock-bid 59990 \
    --mock-ask 60010 \
    --mock-last 60000 \
    --mock-funding 0.0001 \
    >"$DATA_DIR/logs/perp-mark.log" 2>&1 &
MARK_PID=$!
wait_http "$PERP_MARK_API" "perp mark service"

# Funding and liquidation risk workers. The lab mark is the 60000 mock, so the
# demo positions stay above liquidation; the smoke drives one funding epoch
# explicitly and the risk drill can lower the mark to exercise liquidation.
./perp_ledger/target/debug/perp-funding \
    --ledger-addr "$PERP_LEDGER_API" \
    --mark-addr "$PERP_MARK_API" \
    --instrument 1 \
    --interval-ms 60000 \
    --settle-on-start \
    --rate 0.01 \
    >"$DATA_DIR/logs/perp-funding.log" 2>&1 &
FUNDING_PID=$!

./perp_ledger/target/debug/perp-liquidator \
    --ledger-addr "$PERP_LEDGER_API" \
    --mark-addr "$PERP_MARK_API" \
    --instrument 1 \
    --interval-ms 1000 \
    --target-health 1.25 \
    --budget 16 \
    >"$DATA_DIR/logs/perp-liquidator.log" 2>&1 &
LIQUIDATOR_PID=$!

cat >"$DATA_DIR/targets.json" <<EOF
{"targets":[{
  "id": "btcusdt",
  "label": "BTC/USDT Perp",
  "engine": "$PERP_ENGINE",
  "engine_id": 1,
  "product": "perpetual",
  "perpLedgerAddr": "$PERP_LEDGER_API",
  "perpInstrument": 1,
  "perpTarget": 1,
  "perpMarkAddr": "$PERP_MARK_API"
}]}
EOF

echo "Starting demo BFF on $BFF_ADDR"
./order_system/target/debug/matchengine-raft-demo \
    --addr "$BFF_ADDR" \
    --targets "$DATA_DIR/targets.json" \
    >"$DATA_DIR/logs/demo.log" 2>&1 &
DEMO_PID=$!

wait_http "$BFF_ADDR" "demo BFF"

if [ -z "${MVP_SMOKE:-}" ]; then
    echo "Starting market-data WebSocket service on $MARKET_DATA_ADDR"
    ./market_data_system/target/debug/matchengine-marketdata \
        --addr "$MARKET_DATA_ADDR" \
        --symbol btcusdt:1:BTC:USDT \
        --market-data-log "$DATA_DIR/market-data.jsonl" \
        >"$DATA_DIR/logs/market-data.log" 2>&1 &
    MARKET_DATA_PID=$!
    wait_http "$MARKET_DATA_ADDR" "market data"
fi

if [ -n "${MVP_SMOKE:-}" ]; then
    echo "Running MVP smoke flow..."
    sleep 1
    api="http://$BFF_ADDR/api/v1"

    wallet_transfer() {
        curl -sS -X POST "$api/wallet/transfer" \
            -H 'Content-Type: application/json' \
            -H 'X-Demo-Action: submit' \
            -d "{\"user_id\":$1,\"target\":\"btcusdt\",\"direction\":\"$2\",\"amount\":\"$3\",\"client_transfer_id\":\"smoke-$1-$2-$4\"}"
    }

    wait_transfer() {
        tid=$1
        i=0
        while [ "$i" -lt 600 ]; do
            state=$(curl -sS "$api/wallet/transfers?target=btcusdt&user_id=$2&limit=32" | \
                python3 -c 'import json,sys; rows=json.load(sys.stdin); print(next((r["state"] for r in rows if r["transfer_id"]==sys.argv[1]), ""))' "$tid")
            [ "$state" = "complete" ] && return 0
            if [ "$state" = "failed" ]; then
                echo "bridge transfer $tid failed" >&2
                return 1
            fi
            i=$((i + 1))
            sleep 0.1
        done
        echo "bridge transfer $tid did not complete; last state=$state" >&2
        curl -sS "$api/wallet/transfers?target=btcusdt&user_id=$2&limit=32" >&2 || true
        echo >&2
        return 1
    }

    place_order() {
        user=$1
        side=$2
        client_id=$3
        volume=${4:-0.1}
        reduce_only=${5:-false}
        curl -sS -X POST "$api/orders" \
            -H 'Content-Type: application/json' \
            -H 'X-Demo-Action: submit' \
            -d "{\"side\":\"$side\",\"user_id\":$user,\"target\":\"btcusdt\",\"leverage\":10,\"type\":\"Limit\",\"tif\":\"GTC\",\"price\":\"60000\",\"volume\":\"$volume\",\"volume_unit\":\"base\",\"maker_fee_rate\":\"0\",\"taker_fee_rate\":\"0\",\"reduce_only\":$reduce_only,\"client_order_id\":\"$client_id\"}"
    }

    place_market_order() {
        user=$1
        side=$2
        volume=$3
        client_id=$4
        reduce_only=${5:-false}
        curl -sS -X POST "$api/orders" \
            -H 'Content-Type: application/json' \
            -H 'X-Demo-Action: submit' \
            -d "{\"side\":\"$side\",\"user_id\":$user,\"target\":\"btcusdt\",\"leverage\":10,\"type\":\"Market\",\"tif\":\"IOC\",\"volume\":\"$volume\",\"volume_unit\":\"base\",\"maker_fee_rate\":\"0\",\"taker_fee_rate\":\"0\",\"reduce_only\":$reduce_only,\"client_order_id\":\"$client_id\"}"
    }

    wait_order_open() {
        url=$1
        i=0
        while [ "$i" -lt 200 ]; do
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
        curl -sS "$api/perp/positions?target=btcusdt&user_id=$1" | \
            python3 -c 'import json,sys; rows=json.load(sys.stdin); print(next((r["position"]["size"] for r in rows if float(r["position"]["size"]) != 0), "0"))'
    }

    deposit_a=$(wallet_transfer "$USER_A" deposit 1000 a)
    tid_a=$(echo "$deposit_a" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("transfer_id",""))')
    [ -n "$tid_a" ] || { echo "user A deposit failed: $deposit_a" >&2; exit 1; }
    wait_transfer "$tid_a" "$USER_A"

    deposit_b=$(wallet_transfer "$USER_B" deposit 1000 b)
    tid_b=$(echo "$deposit_b" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("transfer_id",""))')
    [ -n "$tid_b" ] || { echo "user B deposit failed: $deposit_b" >&2; exit 1; }
    wait_transfer "$tid_b" "$USER_B"

    buy=$(place_order "$USER_A" Buy smoke-buy)
    buy_url=$(echo "$buy" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status_url",""))')
    [ -n "$buy_url" ] && wait_order_open "http://$BFF_ADDR$buy_url"

    place_order "$USER_B" Sell smoke-sell >/dev/null
    i=0
    while [ "$i" -lt 200 ]; do
        a=$(position_size "$USER_A")
        b=$(position_size "$USER_B")
        if [ "$a" != "0" ] && [ "$b" != "0" ]; then
            break
        fi
        i=$((i + 1))
        sleep 0.1
    done
    a=$(position_size "$USER_A")
    b=$(position_size "$USER_B")
    [ "$a" != "0" ] && [ "$b" != "0" ] || {
        echo "positions did not open: user_a=$a user_b=$b" >&2
        exit 1
    }

    # Market order: a resting user-B sell gives the market buy a reference
    # price and liquidity. Both positions must grow to 0.15.
    resting=$(place_order "$USER_B" Sell smoke-market-maker 0.05)
    resting_url=$(echo "$resting" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status_url",""))')
    [ -n "$resting_url" ] || { echo "resting sell failed: $resting" >&2; exit 1; }
    wait_order_open "http://$BFF_ADDR$resting_url"

    market=$(place_market_order "$USER_A" Buy 0.05 smoke-market-buy)
    echo "$market" | grep -q 'intent_id' || { echo "market buy failed: $market" >&2; exit 1; }
    i=0
    while [ "$i" -lt 200 ]; do
        a=$(position_size "$USER_A")
        b=$(position_size "$USER_B")
        grown=$(python3 -c 'import sys; print(abs(float(sys.argv[1])) > 0.1 and abs(float(sys.argv[2])) > 0.1)' "$a" "$b")
        [ "$grown" = "True" ] && break
        i=$((i + 1))
        sleep 0.1
    done
    a=$(position_size "$USER_A")
    b=$(position_size "$USER_B")
    grown=$(python3 -c 'import sys; print(abs(float(sys.argv[1])) > 0.1 and abs(float(sys.argv[2])) > 0.1)' "$a" "$b")
    [ "$grown" = "True" ] || {
        echo "market order did not grow positions: user_a=$a user_b=$b" >&2
        exit 1
    }

    # Funding: settle one explicit epoch after the positions exist. The long
    # pays 0.15 * 6 = 0.9 USDT, the short receives it.
    funding=$(./perp_ledger/target/debug/perp-cli --perp-addr "$PERP_LEDGER_API" funding --instrument 1)
    index=$(echo "$funding" | python3 -c 'import json,sys; print(json.load(sys.stdin)["index"])')
    next_index=$(python3 -c 'import sys; from decimal import Decimal; print(Decimal(sys.argv[1]) + Decimal("6"))' "$index")
    ./perp_ledger/target/debug/perp-cli --perp-addr "$PERP_LEDGER_API" \
        funding-settle --instrument 1 --epoch 1001 --index "$next_index" >/dev/null
    echo "funding epoch settled at index $next_index"

    # Reduce-only close: B rests a reduce-only buy to close the short; A sends a
    # reduce-only market sell to close the long without reserving new margin.
    close_maker=$(place_order "$USER_B" Buy smoke-close-maker 0.15 true)
    close_url=$(echo "$close_maker" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("status_url",""))')
    [ -n "$close_url" ] || { echo "reduce-only resting close failed: $close_maker" >&2; exit 1; }
    wait_order_open "http://$BFF_ADDR$close_url"

    close_taker=$(place_market_order "$USER_A" Sell 0.15 smoke-close-market true)
    echo "$close_taker" | grep -q 'intent_id' || { echo "reduce-only market close failed: $close_taker" >&2; exit 1; }
    i=0
    while [ "$i" -lt 200 ]; do
        a=$(position_size "$USER_A")
        b=$(position_size "$USER_B")
        flat=$(python3 -c 'import sys; print(abs(float(sys.argv[1])) < 1e-9 and abs(float(sys.argv[2])) < 1e-9)' "$a" "$b")
        [ "$flat" = "True" ] && break
        i=$((i + 1))
        sleep 0.1
    done
    a=$(position_size "$USER_A")
    b=$(position_size "$USER_B")
    flat=$(python3 -c 'import sys; print(abs(float(sys.argv[1])) < 1e-9 and abs(float(sys.argv[2])) < 1e-9)' "$a" "$b")
    [ "$flat" = "True" ] || {
        echo "reduce-only close did not flatten positions: user_a=$a user_b=$b" >&2
        exit 1
    }

    withdraw=$(wallet_transfer "$USER_A" withdraw 50 c)
    tid_c=$(echo "$withdraw" | python3 -c 'import json,sys; print(json.load(sys.stdin).get("transfer_id",""))')
    [ -n "$tid_c" ] || { echo "user A withdrawal failed: $withdraw" >&2; exit 1; }
    wait_transfer "$tid_c" "$USER_A"

    echo "MVP smoke OK: limit+market+funding+reduce-only close; deposit/withdraw complete (flat)"
    exit 0
fi

echo
echo "Order BFF:       http://$BFF_ADDR"
echo "Perp engine:     http://$PERP_ENGINE  (BTC/USDT)"
echo "Spot ledger:     $SPOT_LEDGER_API"
echo "Perp ledger:     $PERP_LEDGER_API"
echo "Logs:            $DATA_DIR/logs"
echo "Market data:     http://$MARKET_DATA_ADDR  (btcusdt)"
echo "Trading terminal:"
echo "  cd trading_terminal && \\"
echo "    TERMINAL_MD_UPSTREAM=http://$MARKET_DATA_ADDR \\"
echo "    TERMINAL_DESK_UPSTREAM=http://$BFF_ADDR \\"
echo "    npm run dev -- --port $(echo "$TERMINAL_ADDR" | sed 's/.*://')"
echo "  open http://$TERMINAL_ADDR/"
echo
echo "Users $USER_A and $USER_B each have $FUND spot USDT."
echo "1. User $USER_A: open the terminal, Collateral wallet -> Deposit 5000, wait for 'complete'."
echo "2. Place a Buy 0.1 BTC @ 60000 limit order."
echo "3. Switch User ID to $USER_B, deposit 5000, then Sell 0.1 BTC @ 60000."
echo "4. The wallet's Perp positions table shows +0.1 / -0.1 after the fill."
echo "5. Tick Reduce-only and submit the opposite side to close the position."
echo "6. Withdraw part of the collateral and watch the transfer settle."
echo
echo "Check without the terminal:"
echo "  ./perp_ledger/target/debug/perp-cli --perp-addr $PERP_LEDGER_API positions --user $USER_A"
echo "  ./perp_ledger/target/debug/perp-cli --perp-addr $PERP_LEDGER_API account --user $USER_A --asset USDT"
echo "  ./ledger/target/debug/ledger-cli --addr $SPOT_LEDGER_API account --user $USER_A --asset USDT"
echo
echo "Press Ctrl-C to stop the MVP stack."

wait "$DEMO_PID"
