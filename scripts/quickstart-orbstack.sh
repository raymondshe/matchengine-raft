#!/usr/bin/env bash
# Minimal OrbStack quickstart: one namespace with spot, perpetual, options and
# the control plane.
#
#   ./scripts/quickstart-orbstack.sh              # deploy and print the URLs
#   ./scripts/quickstart-orbstack.sh --build      # build the eight local images first
#   ./scripts/quickstart-orbstack.sh --no-forward # deploy, then exit (no port-forward)
#   ./scripts/quickstart-orbstack.sh status       # show pods, CR phases and URLs
#   ./scripts/quickstart-orbstack.sh down         # delete the namespace and demo data
#
# The stack is deliberately small: one voter per ledger, three small voters per
# engine shard, one NATS-fed market-data service, one BFF and one terminal.
# A single-node TDengine stores historical bars; there is no Prometheus, Grafana or
# Loki. The perp mark and QQQ index use live external sources (Binance/Bybit/Gate
# and Yahoo/Nasdaq); live prices need outbound network access.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NS=match-quickstart
OVERLAY="$ROOT/k8s_control_plane/deploy/quickstart"
CRDS="$ROOT/k8s_control_plane/deploy/crds.yaml"
VERSION="$(python3 -c 'import json;print(json.load(open("'"$ROOT"'/trading_terminal/package.json"))["version"])')"
TERMINAL_PORT="${QUICKSTART_TERMINAL_PORT:-8080}"
CONSOLE_PORT="${QUICKSTART_CONSOLE_PORT:-8099}"
IMAGES=(
  "matchengine-k8s-control-plane:$VERSION"
  "matchengine-trading-terminal:$VERSION"
  "matchengine-raft:$VERSION"
  "matchengine-marketdata:$VERSION"
  "matchengine-order-system:$VERSION"
  "matchengine-ledger:$VERSION"
  "matchengine-perp-ledger:$VERSION"
  "matchengine-options-ledger:$VERSION"
)

usage() {
  sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || {
    echo "missing $1 in PATH" >&2
    exit 1
  }
}

require_cluster() {
  need kubectl
  kubectl cluster-info >/dev/null 2>&1 || {
    echo "OrbStack Kubernetes is not reachable; start OrbStack first" >&2
    exit 1
  }
}

check_images() {
  need docker
  local missing=0
  for image in "${IMAGES[@]}"; do
    if ! docker image inspect "$image" >/dev/null 2>&1; then
      echo "missing image $image" >&2
      missing=1
    fi
  done
  if [ "$missing" -ne 0 ]; then
    echo "build the quickstart images with: ./scripts/publish-images.sh --build" >&2
    exit 1
  fi
}

apply_crds() {
  kubectl apply -f "$CRDS" >/dev/null
  # CRDs are cluster-scoped and may already be installed; wait until the API
  # serves the cell CRD before applying the catalog.
  for i in $(seq 1 60); do
    if kubectl get crd cells.matching.io >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  echo "timed out waiting for matching.io CRDs" >&2
  exit 1
}

ensure_service_cidr() {
  # OrbStack's default /25 can be full when a full lab already runs. Kubernetes
  # 1.33+ supports adding a second range without touching existing Services.
  if ! kubectl get servicecidr >/dev/null 2>&1; then
    return 0
  fi
  kubectl apply -f - >/dev/null <<'EOF'
apiVersion: networking.k8s.io/v1
kind: ServiceCIDR
metadata:
  name: match-quickstart-services
spec:
  cidrs:
    - 10.96.0.0/24
EOF
}

wait_phase() {
  local kind="$1" name="$2" timeout="${3:-300}" start
  start=$(date +%s)
  while true; do
    if [ "$(kubectl -n "$NS" get "$kind" "$name" -o jsonpath='{.status.phase}' 2>/dev/null)" = "Ready" ]; then
      return 0
    fi
    if [ $(( $(date +%s) - start )) -ge "$timeout" ]; then
      echo "timed out waiting for $kind/$name to become Ready" >&2
      kubectl -n "$NS" describe "$kind" "$name" 2>/dev/null | tail -20 >&2 || true
      return 1
    fi
    sleep 2
  done
}

wait_rollout() {
  local kind="$1" name="$2"
  kubectl -n "$NS" rollout status "$kind/$name" --timeout=300s >/dev/null
}

wait_statefulset() {
  local name="$1" timeout="${2:-300}" start
  start=$(date +%s)
  while true; do
    local desired ready
    desired=$(kubectl -n "$NS" get statefulset "$name" -o jsonpath='{.spec.replicas}' 2>/dev/null || true)
    ready=$(kubectl -n "$NS" get statefulset "$name" -o jsonpath='{.status.readyReplicas}' 2>/dev/null || true)
    if [ -n "$desired" ] && [ "$desired" != "0" ] && [ "$ready" = "$desired" ]; then
      return 0
    fi
    if [ $(( $(date +%s) - start )) -ge "$timeout" ]; then
      echo "timed out waiting for statefulset/$name ($ready/$desired ready)" >&2
      kubectl -n "$NS" get pods -l "matching.io/shard=$name" 2>/dev/null >&2 || true
      return 1
    fi
    sleep 2
  done
}

wait_pods() {
  local start
  start=$(date +%s)
  while true; do
    local bad
    bad=$(kubectl -n "$NS" get pods --no-headers 2>/dev/null | awk '
      $1 ~ /^quick-seed-/ { next }
      $3 == "Succeeded" || $3 == "Completed" { next }
      {
        split($2, ready, "/")
        if ($3 != "Running" || ready[1] != ready[2]) {
          print $1 " " $2 " " $3
          bad = 1
        }
      }
      END { exit bad ? 0 : 1 }
    ' || true)
    if [ -z "$bad" ]; then
      return 0
    fi
    if [ $(( $(date +%s) - start )) -ge 360 ]; then
      echo "pods not ready:" >&2
      echo "$bad" >&2
      kubectl -n "$NS" get pods >&2
      return 1
    fi
    sleep 3
  done
}

# Ask the engines for a depth snapshot through the same subscription path the
# terminal uses. Without this, a quiet market has no depth cache and the
# options-ledger discovery status stays Progressing until someone opens a chart.
warm_market_data() {
  command -v python3 >/dev/null 2>&1 || return 0
  local port="${QUICKSTART_WARM_PORT:-24844}" pid
  kubectl -n "$NS" port-forward svc/quickstart-marketdata "$port:24804" \
    >"/tmp/match-quickstart-warm-forward.log" 2>&1 &
  pid=$!
  sleep 1
  local -a topics
  topics=("gbpusd@depth5@100ms" "btcusdt-perp@depth5@100ms")
  for strike in 600 610 620 630 640 650 660 670 680 690; do
    topics+=("qqq-${strike}c@depth5@100ms" "qqq-${strike}p@depth5@100ms")
  done
  python3 "$ROOT/scripts/quickstart-warm-marketdata.py" \
    "ws://127.0.0.1:$port/ws" "${topics[@]}" >/dev/null 2>&1 || true
  kill "$pid" >/dev/null 2>&1 || true
  wait "$pid" 2>/dev/null || true
}

start_forwards() {
  cleanup_forwards
  : >"/tmp/match-quickstart-port-forwards.pids"
  nohup kubectl -n "$NS" port-forward "svc/quick-terminal" "$TERMINAL_PORT:80" \
    >"/tmp/match-quickstart-terminal-forward.log" 2>&1 &
  echo $! >>"/tmp/match-quickstart-port-forwards.pids"
  nohup kubectl -n "$NS" port-forward "svc/quickstart-manager" "$CONSOLE_PORT:8099" \
    >"/tmp/match-quickstart-console-forward.log" 2>&1 &
  echo $! >>"/tmp/match-quickstart-port-forwards.pids"
  sleep 2
}

cleanup_forwards() {
  if [ -f "/tmp/match-quickstart-port-forwards.pids" ]; then
    while read -r pid; do
      [ -n "$pid" ] && kill "$pid" >/dev/null 2>&1 || true
    done <"/tmp/match-quickstart-port-forwards.pids"
    rm -f "/tmp/match-quickstart-port-forwards.pids"
  fi
}

trap cleanup_forwards EXIT INT TERM

up() {
  if [ "$BUILD" -eq 1 ]; then
    need docker
    "$ROOT/scripts/publish-images.sh" --build
  fi
  require_cluster
  check_images
  apply_crds
  ensure_service_cidr
  # A completed Job has an immutable pod template; a new image tag would make
  # `kubectl apply` fail on an existing quickstart. Recreate the seed Job so
  # the apply stays idempotent (the seed itself only tops up missing balances).
  kubectl -n "$NS" delete job quick-seed --ignore-not-found >/dev/null 2>&1 || true
  # The NATS cluster is a StatefulSet; kubectl apply does not adopt the old
  # single-node Deployment of the same name.
  kubectl -n "$NS" delete deployment/nats --ignore-not-found >/dev/null 2>&1 || true
  kubectl apply -k "$OVERLAY" >/dev/null

  echo "waiting for the control plane and product stack..."
  wait_rollout deployment quickstart-manager
  wait_rollout deployment quickstart-operator
  wait_statefulset nats
  wait_rollout deployment tdengine
  for name in quick-spot quick-perp quick-options \
    quick-spot-ledger quick-perp-ledger quick-options-ledger; do
    wait_statefulset "$name"
  done
  for name in quickstart-marketdata quick-orders quick-terminal quick-options-pricer quick-perp-mark \
    quick-perp-funding quick-perp-liquidator; do
    wait_rollout deployment "$name"
  done
  warm_market_data
  wait_pods
  kubectl -n "$NS" wait --for=condition=complete job/quick-seed --timeout=180s >/dev/null
  for pair in \
    "ledgerservice/quick-spot-ledger" \
    "perp-ledgerservice/quick-perp-ledger" \
    "option-ledgerservice/quick-options-ledger" \
    "marketdataservice/quickstart-marketdata" \
    "ordersystem/quick-orders"; do
    wait_phase "${pair%%/*}" "${pair##*/}"
  done

  if [ "$NO_FORWARD" -eq 0 ]; then
    start_forwards
  fi
  cat <<EOF

quickstart is ready.

  Terminal       http://127.0.0.1:$TERMINAL_PORT/
  Control plane  http://127.0.0.1:$CONSOLE_PORT/

Demo users 0-9 have 1,000,000 USD, GBP and USDT on the spot ledger. Use the
terminal Wallet page to bridge USDT to the perpetual ledger and USD to the
options ledger. The option chain has 10 calls and 10 puts at strikes 600-690.

EOF
  if [ "$NO_FORWARD" -eq 0 ]; then
    echo "Keep this shell open for the port-forward; Ctrl-C stops only the forwards."
  else
    echo "Port-forwards were skipped; run without --no-forward or use kubectl port-forward."
  fi
  cat <<EOF
  ./scripts/quickstart-orbstack.sh status
  ./scripts/quickstart-orbstack.sh down
EOF
  if [ "$NO_FORWARD" -eq 1 ]; then
    return 0
  fi
  wait
}

down() {
  require_cluster
  cleanup_forwards
  kubectl delete namespace "$NS" --ignore-not-found --wait=true
  kubectl delete clusterrole quickstart-node-reader quickstart-cluster-reader --ignore-not-found
  kubectl delete clusterrolebinding quickstart-node-reader quickstart-cluster-reader --ignore-not-found
  kubectl delete servicecidr match-quickstart-services --ignore-not-found 2>/dev/null || true
  echo "removed namespace $NS (CRDs and built images are kept)"
}

status() {
  require_cluster
  kubectl -n "$NS" get pods -o wide 2>/dev/null || true
  echo
  kubectl -n "$NS" get ledgerservice,perp-ledgerservice,option-ledgerservice,marketdataservice,ordersystem \
    -o custom-columns=KIND:.kind,NAME:.metadata.name,PHASE:.status.phase,MESSAGE:.status.message 2>/dev/null || true
  echo
  echo "Terminal       http://127.0.0.1:$TERMINAL_PORT/"
  echo "Control plane  http://127.0.0.1:$CONSOLE_PORT/"
}

action="up"
BUILD=0
NO_FORWARD=0
for arg in "$@"; do
  case "$arg" in
    up|"") action="up" ;;
    --build) BUILD=1 ;;
    --no-forward) NO_FORWARD=1 ;;
    down|--down) action="down" ;;
    status) action="status" ;;
    *) usage ;;
  esac
done

case "$action" in
  up) up ;;
  down) down ;;
  status) status ;;
  *) usage ;;
esac
