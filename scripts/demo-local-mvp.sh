#!/bin/sh

set -eu

# Bare-metal, single-node spot + perpetual demo. No Kubernetes, no OrbStack and
# no multi-voter Raft: each engine and ledger runs one process, each with one
# symbol. This is the lowest-resource way to exercise the real services:
#
#   spot ledger + spot engine      BTC/USDT (symbol 1, ledger target 11)
#   perp ledger + perp engine      BTC/USDT (symbol 2, perp target 1)
#   spot dispatcher + ingestor
#   perp dispatcher + ingestor + bridge + mark
#   order BFF with both targets
#   optional market-data service and React terminal
#
# The ledgers run with --wal-sync false and the engines with
# RAFT_WAL_FSYNC_MS=0, which is fast and single-node-friendly but not durable.
# Use the OrbStack/Kubernetes path for replication, failover and durable WALs.
#
# Usage:
#   ./scripts/demo-local-mvp.sh
#   ./scripts/demo-local-mvp.sh --smoke
#   ./scripts/demo-local-mvp.sh --release --smoke
#   ./scripts/demo-local-mvp.sh --terminal
#
# All addresses can be overridden with LOCAL_* environment variables; see the
# defaults below. Ctrl-C stops every process this script started.

cd "$(dirname "$0")/.."

export RAFT_WAL_FSYNC_MS=${RAFT_WAL_FSYNC_MS:-0}

BFF_ADDR=${LOCAL_BFF_ADDR:-127.0.0.1:24900}
SPOT_ENGINE=${LOCAL_SPOT_ENGINE:-127.0.0.1:24901}
PERP_ENGINE=${LOCAL_PERP_ENGINE:-127.0.0.1:24902}
SPOT_LEDGER_API=${LOCAL_SPOT_LEDGER_API:-127.0.0.1:27800}
SPOT_LEDGER_RAFT=${LOCAL_SPOT_LEDGER_RAFT:-127.0.0.1:27801}
PERP_LEDGER_API=${LOCAL_PERP_LEDGER_API:-127.0.0.1:27900}
PERP_LEDGER_RAFT=${LOCAL_PERP_LEDGER_RAFT:-127.0.0.1:27901}
PERP_MARK_API=${LOCAL_PERP_MARK_API:-127.0.0.1:27950}
MARKET_DATA_ADDR=${LOCAL_MARKET_DATA_ADDR:-127.0.0.1:24980}
TERMINAL_ADDR=${LOCAL_TERMINAL_ADDR:-127.0.0.1:24990}
DATA_DIR=${LOCAL_DATA_DIR:-/tmp/matchengine-local-mvp}
USER_A=${LOCAL_USER_A:-1}
USER_B=${LOCAL_USER_B:-2}
SPOT_BASE=${LOCAL_SPOT_BASE:-10}
SPOT_QUOTE=${LOCAL_SPOT_QUOTE:-1000000}
PERP_DEPOSIT=${LOCAL_PERP_DEPOSIT:-1000}
PERP_WITHDRAW=${LOCAL_PERP_WITHDRAW:-100}
PRICE=${LOCAL_PRICE:-60000}
SPOT_TARGET=btcusdt
PERP_TARGET=btcusdt-perp
SPOT_LEDGER_TARGET=11
PERP_LEDGER_TARGET=1
PERP_INSTRUMENT=1
SPOT_SYMBOL_ID=1
PERP_SYMBOL_ID=2

SMOKE=0
WITH_MARKET_DATA=1
WITH_MARKET_DATA_EXPLICIT=0
TERMINAL=0
RISK_WORKERS=0
RELEASE=0
KEEP_DATA=0
NODE_BIN=

find_node() {
    if command -v node >/dev/null 2>&1; then
        command -v node
        return 0
    fi
    for candidate in \
        /opt/homebrew/bin/node \
        /usr/local/bin/node \
        "$HOME/.volta/bin/node" \
        "$HOME/.local/bin/node" \
        "$HOME/.asdf/shims/node" \
        "$HOME/.nvm/current/bin/node"; do
        if [ -x "$candidate" ]; then
            echo "$candidate"
            return 0
        fi
    done
    for candidate in "$HOME"/.nvm/versions/node/*/bin/node; do
        if [ -x "$candidate" ]; then
            echo "$candidate"
            return 0
        fi
    done
    return 1
}

usage() {
    cat <<'EOF'
Usage: scripts/demo-local-mvp.sh [options]

  --smoke            Start the stack, run the spot+perp smoke, then exit
  --risk-workers     Start perp-funding and perp-liquidator (off by default)
  --market-data      Start the market-data WebSocket service (default, except --smoke)
  --no-market-data   Skip the market-data service
  --terminal         Start the Vite trading terminal
  --release          Build and run release binaries
  --keep-data        Reuse the data directory instead of deleting it
  --data-dir DIR     Data directory (default /tmp/matchengine-local-mvp)
  -h, --help         Show this help

Environment overrides: LOCAL_BFF_ADDR, LOCAL_SPOT_ENGINE, LOCAL_PERP_ENGINE,
LOCAL_SPOT_LEDGER_API, LOCAL_SPOT_LEDGER_RAFT, LOCAL_PERP_LEDGER_API,
LOCAL_PERP_LEDGER_RAFT, LOCAL_PERP_MARK_API, LOCAL_MARKET_DATA_ADDR,
LOCAL_TERMINAL_ADDR, LOCAL_DATA_DIR, LOCAL_USER_A, LOCAL_USER_B,
LOCAL_SPOT_BASE, LOCAL_SPOT_QUOTE, LOCAL_PERP_DEPOSIT, LOCAL_PERP_WITHDRAW,
LOCAL_PRICE.
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --smoke)
            SMOKE=1
            ;;
        --risk-workers)
            RISK_WORKERS=1
            ;;
        --market-data)
            WITH_MARKET_DATA=1
            WITH_MARKET_DATA_EXPLICIT=1
            ;;
        --no-market-data)
            WITH_MARKET_DATA=0
            WITH_MARKET_DATA_EXPLICIT=1
            ;;
        --terminal)
            TERMINAL=1
            ;;
        --release)
            RELEASE=1
            ;;
        --keep-data)
            KEEP_DATA=1
            ;;
        --data-dir)
            if [ "$#" -lt 2 ]; then
                echo "--data-dir needs a directory" >&2
                exit 2
            fi
            DATA_DIR=$2
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "unknown option: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
    shift
done

# A smoke run is a build/CI-style check; skip the optional market-data service
# unless the caller explicitly asked for it. The terminal is already off by
# default; --terminal still works with --smoke if the UI is part of the check.
if [ "$SMOKE" = 1 ] && [ "$WITH_MARKET_DATA_EXPLICIT" = 0 ]; then
    WITH_MARKET_DATA=0
fi
if [ "$TERMINAL" = 1 ] && [ "$WITH_MARKET_DATA" = 0 ]; then
    echo "terminal requested; enabling the market-data service" >&2
    WITH_MARKET_DATA=1
fi

if [ "$TERMINAL" = 1 ]; then
    NODE_BIN=$(find_node || true)
    if [ -z "$NODE_BIN" ]; then
        echo "Node.js 18+ is required for --terminal but was not found on PATH." >&2
        echo "Install Node or add it to PATH (checked Homebrew, volta, asdf and nvm)." >&2
        exit 2
    fi
    NODE_VERSION=$("$NODE_BIN" --version 2>/dev/null || true)
    NODE_MAJOR=$(printf '%s' "$NODE_VERSION" | sed 's/^v//; s/\..*//')
    if [ -n "$NODE_MAJOR" ] && [ "$NODE_MAJOR" -lt 18 ] 2>/dev/null; then
        echo "Node.js 18+ is required for --terminal; found $NODE_VERSION at $NODE_BIN." >&2
        exit 2
    fi
    if [ ! -f trading_terminal/node_modules/vite/bin/vite.js ]; then
        echo "trading_terminal dependencies are missing; run:" >&2
        echo "  (cd trading_terminal && npm install)" >&2
        exit 2
    fi
fi

PROFILE=debug
CARGO_PROFILE=
if [ "$RELEASE" = 1 ]; then
    PROFILE=release
    CARGO_PROFILE=--release
fi

ENGINE=./match_engine/target/$PROFILE/matchengine-raft
LEDGER=./ledger/target/$PROFILE/ledger
LEDGER_CLI=./ledger/target/$PROFILE/ledger-cli
SPOT_DISPATCHER=./ledger/target/$PROFILE/dispatcher
SPOT_INGESTOR=./ledger/target/$PROFILE/ingestor
PERP_LEDGER=./perp_ledger/target/$PROFILE/perp-ledger
PERP_CLI=./perp_ledger/target/$PROFILE/perp-cli
PERP_DISPATCHER=./perp_ledger/target/$PROFILE/perp-dispatcher
PERP_INGESTOR=./perp_ledger/target/$PROFILE/perp-ingestor
PERP_BRIDGE=./perp_ledger/target/$PROFILE/perp-bridge
PERP_MARK=./perp_ledger/target/$PROFILE/perp-mark
PERP_FUNDING=./perp_ledger/target/$PROFILE/perp-funding
PERP_LIQUIDATOR=./perp_ledger/target/$PROFILE/perp-liquidator
BFF=./order_system/target/$PROFILE/matchengine-raft-demo
MARKET_DATA_BIN=./market_data_system/target/$PROFILE/matchengine-marketdata

SPOT_LEDGER_PID=
PERP_LEDGER_PID=
SPOT_ENGINE_PID=
PERP_ENGINE_PID=
SPOT_DISPATCH_PID=
SPOT_INGEST_PID=
PERP_DISPATCH_PID=
PERP_INGEST_PID=
BRIDGE_PID=
MARK_PID=
FUNDING_PID=
LIQUIDATOR_PID=
MARKET_DATA_PID=
BFF_PID=
TERMINAL_PID=

cleanup() {
    trap - EXIT INT TERM
    # The shell prints one "Terminated" job notice per background child. The
    # stack is intentionally disposable, so suppress those notices on shutdown.
    exec 2>/dev/null
    for name in TERMINAL_PID BFF_PID MARKET_DATA_PID LIQUIDATOR_PID FUNDING_PID \
        MARK_PID BRIDGE_PID PERP_INGEST_PID PERP_DISPATCH_PID SPOT_INGEST_PID \
        SPOT_DISPATCH_PID PERP_ENGINE_PID SPOT_ENGINE_PID PERP_LEDGER_PID SPOT_LEDGER_PID; do
        eval "pid=\$$name"
        if [ -n "$pid" ]; then
            kill "$pid" 2>/dev/null || true
        fi
    done
    # Do not let one slow drain keep the script (or its ports) alive. SIGKILL
    # the survivors after a short grace period; the script exits immediately.
    sleep 0.5
    for name in TERMINAL_PID BFF_PID MARKET_DATA_PID LIQUIDATOR_PID FUNDING_PID \
        MARK_PID BRIDGE_PID PERP_INGEST_PID PERP_DISPATCH_PID SPOT_INGEST_PID \
        SPOT_DISPATCH_PID PERP_ENGINE_PID SPOT_ENGINE_PID PERP_LEDGER_PID SPOT_LEDGER_PID; do
        eval "pid=\$$name"
        if [ -n "$pid" ]; then
            kill -KILL "$pid" 2>/dev/null || true
        fi
    done
}
trap cleanup EXIT
trap 'cleanup; exit 130' INT
trap 'cleanup; exit 143' TERM

port_of() {
    echo "$1" | sed 's/.*://'
}

check_port() {
    port=$1
    label=$2
    if command -v lsof >/dev/null 2>&1; then
        if lsof -nP -iTCP:"$port" -sTCP:LISTEN >/dev/null 2>&1; then
            echo "$label port $port is already in use." >&2
            echo "Stop the previous stack or override the address (see --help)." >&2
            return 1
        fi
    fi
}

wait_http() {
    addr=$1
    name=$2
    i=0
    while [ "$i" -lt 300 ]; do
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
    log=${3:-}
    i=0
    while [ "$i" -lt 300 ]; do
        if curl -sf "http://$addr/ready" >/dev/null 2>&1; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    echo "$name at $addr did not become ready" >&2
    curl -s "http://$addr/ready" >&2 || true
    echo >&2
    if [ -n "$log" ] && [ -f "$log" ]; then
        echo "--- $log (tail) ---" >&2
        tail -n 30 "$log" >&2 || true
    fi
    return 1
}

wait_root() {
    addr=$1
    name=$2
    pid=$3
    log=$4
    i=0
    while [ "$i" -lt 300 ]; do
        if curl -sf "http://$addr/" >/dev/null 2>&1; then
            return 0
        fi
        if [ -n "$pid" ] && ! kill -0 "$pid" 2>/dev/null; then
            echo "$name exited before serving $addr" >&2
            if [ -n "$log" ] && [ -f "$log" ]; then
                echo "--- $log (tail) ---" >&2
                tail -n 30 "$log" >&2 || true
            fi
            return 1
        fi
        i=$((i + 1))
        sleep 0.1
    done
    echo "$name at $addr did not serve its root page" >&2
    if [ -n "$log" ] && [ -f "$log" ]; then
        echo "--- $log (tail) ---" >&2
        tail -n 30 "$log" >&2 || true
    fi
    return 1
}

wait_command() {
    name=$1
    shift
    i=0
    while ! "$@" >/dev/null 2>&1; do
        i=$((i + 1))
        if [ "$i" -ge 300 ]; then
            echo "$name did not become ready" >&2
            return 1
        fi
        sleep 0.1
    done
}

wait_mark() {
    i=0
    while [ "$i" -lt 300 ]; do
        if curl -sf "http://$PERP_MARK_API/v1/mark/$PERP_INSTRUMENT" 2>/dev/null | \
            python3 -c 'import json,sys; sys.exit(0 if json.load(sys.stdin).get("healthy") else 1)' 2>/dev/null; then
            return 0
        fi
        i=$((i + 1))
        sleep 0.1
    done
    echo "perp mark at $PERP_MARK_API did not become healthy" >&2
    return 1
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

check_port "$(port_of "$BFF_ADDR")" "BFF"
check_port "$(port_of "$SPOT_ENGINE")" "spot engine HTTP"
check_port "$(( $(port_of "$SPOT_ENGINE") + 1000 ))" "spot engine gRPC"
check_port "$(port_of "$PERP_ENGINE")" "perp engine HTTP"
check_port "$(( $(port_of "$PERP_ENGINE") + 1000 ))" "perp engine gRPC"
check_port "$(port_of "$SPOT_LEDGER_API")" "spot ledger API"
check_port "$(port_of "$SPOT_LEDGER_RAFT")" "spot ledger Raft"
check_port "$(port_of "$PERP_LEDGER_API")" "perp ledger API"
check_port "$(port_of "$PERP_LEDGER_RAFT")" "perp ledger Raft"
check_port "$(port_of "$PERP_MARK_API")" "perp mark"
if [ "$WITH_MARKET_DATA" = 1 ]; then
    check_port "$(port_of "$MARKET_DATA_ADDR")" "market data"
fi
if [ "$TERMINAL" = 1 ]; then
    check_port "$(port_of "$TERMINAL_ADDR")" "trading terminal"
fi

echo "Building the local stack ($PROFILE)..."
cargo build $CARGO_PROFILE --manifest-path match_engine/Cargo.toml
cargo build $CARGO_PROFILE --manifest-path ledger/Cargo.toml
cargo build $CARGO_PROFILE --manifest-path perp_ledger/Cargo.toml
cargo build $CARGO_PROFILE --manifest-path order_system/Cargo.toml
if [ "$WITH_MARKET_DATA" = 1 ]; then
    cargo build $CARGO_PROFILE --manifest-path market_data_system/Cargo.toml
fi

if [ "$KEEP_DATA" = 0 ]; then
    rm -rf "$DATA_DIR"
fi
mkdir -p "$DATA_DIR/logs"

SPOT_LEDGER_INIT=
if [ ! -d "$DATA_DIR/spot-ledger/spot-1" ]; then
    SPOT_LEDGER_INIT=--init
fi
PERP_LEDGER_INIT=
if [ ! -d "$DATA_DIR/perp-ledger/perp-1" ]; then
    PERP_LEDGER_INIT=--init
fi

echo "Starting spot ledger on $SPOT_LEDGER_API (raft $SPOT_LEDGER_RAFT)"
"$LEDGER" \
    --id 1 \
    --api-addr "$SPOT_LEDGER_API" \
    --raft-addr "$SPOT_LEDGER_RAFT" \
    --data-dir "$DATA_DIR/spot-ledger" \
    --instance-prefix spot \
    --wal-sync false \
    $SPOT_LEDGER_INIT \
    >"$DATA_DIR/logs/spot-ledger.log" 2>&1 &
SPOT_LEDGER_PID=$!

echo "Starting perp ledger on $PERP_LEDGER_API (raft $PERP_LEDGER_RAFT)"
"$PERP_LEDGER" \
    --id 1 \
    --api-addr "$PERP_LEDGER_API" \
    --raft-addr "$PERP_LEDGER_RAFT" \
    --data-dir "$DATA_DIR/perp-ledger" \
    --instance-prefix perp \
    --wal-sync false \
    $PERP_LEDGER_INIT \
    >"$DATA_DIR/logs/perp-ledger.log" 2>&1 &
PERP_LEDGER_PID=$!

wait_command "spot ledger" "$LEDGER_CLI" \
    --addr "$SPOT_LEDGER_API" account --user "$USER_A" --asset USDT
wait_command "perp ledger" "$PERP_CLI" \
    --perp-addr "$PERP_LEDGER_API" stats

echo "Starting spot engine on $SPOT_ENGINE"
"$ENGINE" \
    --id 1 \
    --http-addr "$SPOT_ENGINE" \
    --data-dir "$DATA_DIR/spot-engine" \
    --instance-prefix local-spot \
    --snapshot-interval-ms 0 \
    --market-data-log "$DATA_DIR/spot-market-data.jsonl" \
    >"$DATA_DIR/logs/spot-engine.log" 2>&1 &
SPOT_ENGINE_PID=$!

echo "Starting perp engine on $PERP_ENGINE"
"$ENGINE" \
    --id 1 \
    --http-addr "$PERP_ENGINE" \
    --data-dir "$DATA_DIR/perp-engine" \
    --instance-prefix local-perp \
    --snapshot-interval-ms 0 \
    --market-data-log "$DATA_DIR/perp-market-data.jsonl" \
    >"$DATA_DIR/logs/perp-engine.log" 2>&1 &
PERP_ENGINE_PID=$!

wait_http "$SPOT_ENGINE" "spot engine"
wait_http "$PERP_ENGINE" "perp engine"
if ! curl -sf "http://$SPOT_ENGINE/ready" >/dev/null 2>&1; then
    curl -s -X POST "http://$SPOT_ENGINE/init" \
        -H 'Content-Type: application/json' -d '[]' >/dev/null 2>&1 || true
fi
if ! curl -sf "http://$PERP_ENGINE/ready" >/dev/null 2>&1; then
    curl -s -X POST "http://$PERP_ENGINE/init" \
        -H 'Content-Type: application/json' -d '[]' >/dev/null 2>&1 || true
fi
wait_ready "$SPOT_ENGINE" "spot engine"
wait_ready "$PERP_ENGINE" "perp engine"

write_config "$SPOT_ENGINE" "spot BTC/USDT" "{
  \"symbol_id\": $SPOT_SYMBOL_ID,
  \"base_asset\": {\"code\": \"BTC\", \"class\": \"crypto\", \"decimals\": 8},
  \"quote_asset\": {\"code\": \"USDT\", \"class\": \"stablecoin\", \"decimals\": 2},
  \"price_decimals\": 2,
  \"price_tick\": \"0.01\",
  \"base_lot\": \"0.0001\",
  \"fee_asset_policy\": \"received\"
}"

write_config "$PERP_ENGINE" "perp BTC/USDT" "{
  \"symbol_id\": $PERP_SYMBOL_ID,
  \"base_asset\": {\"code\": \"BTC\", \"class\": \"crypto\", \"decimals\": 8},
  \"quote_asset\": {\"code\": \"USDT\", \"class\": \"stablecoin\", \"decimals\": 2},
  \"price_decimals\": 2,
  \"price_tick\": \"0.01\",
  \"base_lot\": \"0.0001\",
  \"fee_asset_policy\": \"quote\"
}"

i=0
until "$PERP_CLI" \
    --perp-addr "$PERP_LEDGER_API" \
    configure-instrument \
    --instrument "$PERP_INSTRUMENT" \
    --target "$PERP_LEDGER_TARGET" \
    --symbol-id "$PERP_SYMBOL_ID" \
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

for user in "$USER_A" "$USER_B"; do
    "$LEDGER_CLI" \
        --addr "$SPOT_LEDGER_API" \
        seed --users "$user" --fund "BTC=$SPOT_BASE" --fund "USDT=$SPOT_QUOTE"
done

echo "Starting spot dispatcher/ingestor and perp dispatcher/ingestor/bridge/mark"
"$SPOT_DISPATCHER" \
    --ledger-addr "$SPOT_LEDGER_API" \
    --engine "$SPOT_LEDGER_TARGET=$SPOT_ENGINE=1" \
    --poll-ms 25 \
    >"$DATA_DIR/logs/spot-dispatcher.log" 2>&1 &
SPOT_DISPATCH_PID=$!

"$SPOT_INGESTOR" \
    --ledger-addr "$SPOT_LEDGER_API" \
    --engine-addr "$SPOT_ENGINE" \
    --engine-id 1 \
    --target "$SPOT_LEDGER_TARGET" \
    --idle-wait-ms 50 \
    >"$DATA_DIR/logs/spot-ingestor.log" 2>&1 &
SPOT_INGEST_PID=$!

"$PERP_DISPATCHER" \
    --ledger-addr "$PERP_LEDGER_API" \
    --engine "$PERP_LEDGER_TARGET=$PERP_ENGINE=1" \
    --cell 0 \
    --poll-ms 25 \
    >"$DATA_DIR/logs/perp-dispatcher.log" 2>&1 &
PERP_DISPATCH_PID=$!

"$PERP_INGESTOR" \
    --ledger-addr "$PERP_LEDGER_API" \
    --engine "$PERP_ENGINE" \
    --engine-id 1 \
    --target "$PERP_LEDGER_TARGET" \
    --instrument "$PERP_INSTRUMENT" \
    --start-at-oldest \
    --poll-ms 50 \
    >"$DATA_DIR/logs/perp-ingestor.log" 2>&1 &
PERP_INGEST_PID=$!

"$PERP_BRIDGE" \
    --perp-addr "$PERP_LEDGER_API" \
    --spot-addr "$SPOT_LEDGER_API" \
    --asset USDT \
    --poll-ms 100 \
    run \
    >"$DATA_DIR/logs/perp-bridge.log" 2>&1 &
BRIDGE_PID=$!

"$PERP_MARK" \
    --ledger-addr "$PERP_LEDGER_API" \
    --instrument "$PERP_INSTRUMENT" \
    --listen "$PERP_MARK_API" \
    --interval-ms 1000 \
    --checkpoint-ms 60000 \
    --trigger \
    --mock-index "$PRICE" \
    --mock-bid "$(python3 -c "print($PRICE - 10)")" \
    --mock-ask "$(python3 -c "print($PRICE + 10)")" \
    --mock-last "$PRICE" \
    --mock-funding 0.0001 \
    >"$DATA_DIR/logs/perp-mark.log" 2>&1 &
MARK_PID=$!
wait_http "$PERP_MARK_API" "perp mark service"
wait_mark

if [ "$RISK_WORKERS" = 1 ]; then
    "$PERP_FUNDING" \
        --ledger-addr "$PERP_LEDGER_API" \
        --mark-addr "$PERP_MARK_API" \
        --instrument "$PERP_INSTRUMENT" \
        --interval-ms 60000 \
        --settle-on-start \
        --rate 0.01 \
        >"$DATA_DIR/logs/perp-funding.log" 2>&1 &
    FUNDING_PID=$!

    "$PERP_LIQUIDATOR" \
        --ledger-addr "$PERP_LEDGER_API" \
        --mark-addr "$PERP_MARK_API" \
        --instrument "$PERP_INSTRUMENT" \
        --interval-ms 1000 \
        --target-health 1.25 \
        --budget 16 \
        >"$DATA_DIR/logs/perp-liquidator.log" 2>&1 &
    LIQUIDATOR_PID=$!
fi

cat >"$DATA_DIR/targets.json" <<EOF
{"targets":[
  {"id":"$SPOT_TARGET","label":"BTC/USDT Spot","engine":"$SPOT_ENGINE","engineId":1,
   "product":"spot","ledgerAddr":"$SPOT_LEDGER_API","ledgerTarget":$SPOT_LEDGER_TARGET},
  {"id":"$PERP_TARGET","label":"BTC/USDT Perp","engine":"$PERP_ENGINE","engineId":1,
   "product":"perpetual","perpLedgerAddr":"$PERP_LEDGER_API","perpInstrument":$PERP_INSTRUMENT,
   "perpTarget":$PERP_LEDGER_TARGET,"perpMarkAddr":"$PERP_MARK_API"}
]}
EOF

echo "Starting demo BFF on $BFF_ADDR"
"$BFF" \
    --addr "$BFF_ADDR" \
    --targets "$DATA_DIR/targets.json" \
    >"$DATA_DIR/logs/demo.log" 2>&1 &
BFF_PID=$!
wait_http "$BFF_ADDR" "demo BFF"

if [ "$WITH_MARKET_DATA" = 1 ]; then
    touch "$DATA_DIR/spot-market-data.jsonl" "$DATA_DIR/perp-market-data.jsonl"
    echo "Starting market-data WebSocket service on $MARKET_DATA_ADDR"
    "$MARKET_DATA_BIN" \
        --addr "$MARKET_DATA_ADDR" \
        --symbol "$SPOT_TARGET:$SPOT_SYMBOL_ID:BTC:USDT" \
        --market-data-log "$DATA_DIR/spot-market-data.jsonl" \
        --symbol "$PERP_TARGET:$PERP_SYMBOL_ID:BTC:USDT" \
        --market-data-log "$DATA_DIR/perp-market-data.jsonl" \
        --mark-url "$PERP_TARGET:$PERP_INSTRUMENT:http://$PERP_MARK_API" \
        >"$DATA_DIR/logs/market-data.log" 2>&1 &
    MARKET_DATA_PID=$!
    wait_ready "$MARKET_DATA_ADDR" "market data" "$DATA_DIR/logs/market-data.log"
fi

if [ "$TERMINAL" = 1 ]; then
    echo "Starting the trading terminal on $TERMINAL_ADDR (node $NODE_BIN)"
    (
        cd trading_terminal
        PATH="$(dirname "$NODE_BIN"):$PATH"
        export PATH
        TERMINAL_MD_UPSTREAM="http://$MARKET_DATA_ADDR" \
        TERMINAL_DESK_UPSTREAM="http://$BFF_ADDR" \
        exec "$NODE_BIN" ./node_modules/vite/bin/vite.js --host 127.0.0.1 \
            --port "$(echo "$TERMINAL_ADDR" | sed 's/.*://')" --strictPort
    ) >"$DATA_DIR/logs/terminal.log" 2>&1 &
    TERMINAL_PID=$!
    wait_root "$TERMINAL_ADDR" "trading terminal" "$TERMINAL_PID" "$DATA_DIR/logs/terminal.log"
fi

if [ "$SMOKE" = 1 ]; then
    echo "Running the spot+perp smoke flow..."
    python3 scripts/local-stack-smoke.py \
        --bff "http://$BFF_ADDR" \
        --spot-target "$SPOT_TARGET" \
        --perp-target "$PERP_TARGET" \
        --user-a "$USER_A" \
        --user-b "$USER_B" \
        --spot-price "$PRICE" \
        --perp-price "$PRICE" \
        --perp-deposit "$PERP_DEPOSIT" \
        --perp-withdraw "$PERP_WITHDRAW" \
        --perp-instrument "$PERP_INSTRUMENT" \
        --perp-cli "$PERP_CLI" \
        --perp-ledger "$PERP_LEDGER_API" \
        --timeout 30
    echo "Local MVP smoke passed."
    exit 0
fi

echo
echo "Order BFF:         http://$BFF_ADDR"
echo "Spot engine:       http://$SPOT_ENGINE  ($SPOT_TARGET)"
echo "Perp engine:       http://$PERP_ENGINE  ($PERP_TARGET)"
echo "Spot ledger:       $SPOT_LEDGER_API  (target $SPOT_LEDGER_TARGET)"
echo "Perp ledger:       $PERP_LEDGER_API  (target $PERP_LEDGER_TARGET)"
echo "Perp mark:         http://$PERP_MARK_API/v1/mark/$PERP_INSTRUMENT"
if [ "$WITH_MARKET_DATA" = 1 ]; then
    echo "Market data:       http://$MARKET_DATA_ADDR"
fi
if [ "$TERMINAL" = 1 ]; then
    echo "Trading terminal:  http://$TERMINAL_ADDR/"
else
    echo "Trading terminal:  not started; use --terminal (http://$TERMINAL_ADDR/)"
fi
echo "Logs:              $DATA_DIR/logs"
echo "Data:              $DATA_DIR"
echo
echo "Users $USER_A and $USER_B each have $SPOT_BASE BTC and $SPOT_QUOTE USDT on spot."
echo "1. Start the terminal with --terminal, choose 'BTC/USDT Spot', and place a buy and a sell at $PRICE."
echo "2. Choose 'BTC/USDT Perp', deposit collateral from the wallet, then trade."
echo "3. The perp ticket supports leverage, market orders and a reduce-only close."
echo
echo "Check without the terminal:"
echo "  $LEDGER_CLI --addr $SPOT_LEDGER_API account --user $USER_A --asset USDT"
echo "  $PERP_CLI --perp-addr $PERP_LEDGER_API positions --user $USER_A"
echo
echo "Press Ctrl-C to stop the local stack."

wait "$BFF_PID"
