#!/usr/bin/env bash
# Live GBP/USD spot grid demo on the OrbStack match-quickstart lab.
#
# Expects the spot ledger services to run the grid-aware image (wire v10 /
# snapshot v14). Drives the grid through the ledger gRPC API via
# `ledger/examples/spot_grid_lab.rs` on the existing gbpusd target.
#
# Usage: ./scripts/demo-spot-grid.sh [quick-spot-ledger-1|quick-spot-ledger]

set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NS=match-quickstart
SERVICE="${1:-quick-spot-ledger-1}"
LOCAL_PORT=17110
REMOTE_PORT="${REMOTE_PORT:-7110}"

if [[ "$SERVICE" == "quick-spot-ledger" ]]; then
  REMOTE_PORT=7100
  LOCAL_PORT=17100
fi

cleanup() {
  [[ -n "${PF_PID:-}" ]] && kill "$PF_PID" 2>/dev/null || true
}
trap cleanup EXIT

kubectl -n "$NS" port-forward "svc/$SERVICE" "$LOCAL_PORT:$REMOTE_PORT" >/dev/null 2>&1 &
PF_PID=$!
sleep 2

cargo run --quiet --offline --locked \
  --manifest-path "$ROOT/ledger/Cargo.toml" \
  --example spot_grid_lab -- "127.0.0.1:$LOCAL_PORT"
