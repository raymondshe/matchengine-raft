#!/usr/bin/env bash
# Minimal OrbStack quickstart: one namespace with spot, perpetual, delivery,
# options and the control plane.
#
#   ./scripts/quickstart-orbstack.sh              # deploy and publish the ingress URLs
#   ./scripts/quickstart-orbstack.sh --build      # build the local images first
#   ./scripts/quickstart-orbstack.sh --no-forward # deploy without the ingress front door
#   ./scripts/quickstart-orbstack.sh status       # show pods, CR phases and URLs
#   ./scripts/quickstart-orbstack.sh down         # delete the namespace, demo data and front door
#
# The stack is deliberately small: one voter per ledger, three small voters per
# engine shard, one HPA-scaled market-data reader plus one history writer, one
# BFF and one terminal.
# A single-node TDengine stores historical bars; there is no Prometheus, Grafana or
# Loki. The perp mark, QQQ index and SPYI mark use live external sources
# (Binance/Bybit/Gate, Yahoo/CNBC and Yahoo/CNBC/Nasdaq); live prices need
# outbound network access.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NS=match-quickstart
OVERLAY="$ROOT/k8s_control_plane/deploy/quickstart"
CRDS="$ROOT/k8s_control_plane/deploy/crds.yaml"
VERSION="$(python3 -c 'import json;print(json.load(open("'"$ROOT"'/trading_terminal/package.json"))["version"])')"
TERMINAL_PORT="${QUICKSTART_TERMINAL_PORT:-8080}"
CONSOLE_PORT="${QUICKSTART_CONSOLE_PORT:-8099}"
ORDERS_PORT="${QUICKSTART_ORDERS_PORT:-${QUICKSTART_BFF_PORT:-18081}}"
FRONTDOOR_NAME="${QUICKSTART_FRONTDOOR_NAME:-match-quickstart-frontdoor}"
FRONTDOOR_IMAGE="${QUICKSTART_FRONTDOOR_IMAGE:-ghcr.io/nginxinc/nginx-unprivileged:1.27-alpine}"
FRONTDOOR_CONFIG_DIR="${QUICKSTART_FRONTDOOR_CONFIG_DIR:-${XDG_CACHE_HOME:-$HOME/.cache}/matchengine-quickstart-frontdoor}"
FRONTDOOR_CONFIG_FILE="$FRONTDOOR_CONFIG_DIR/default.conf"
INGRESS_NAMESPACE="${QUICKSTART_INGRESS_NAMESPACE:-ingress-nginx}"
IMAGES=(
  "matchengine-k8s-control-plane:$VERSION"
  "matchengine-trading-terminal:$VERSION"
  "matchengine-raft:$VERSION"
  "matchengine-marketdata:$VERSION"
  "matchengine-order-system:$VERSION"
  "matchengine-ledger:$VERSION"
  "matchengine-perp-ledger:$VERSION"
  "matchengine-delivery-ledger:$VERSION"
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
  local kind="$1" name="$2" timeout="${3:-3600}" start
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
  local name="$1" timeout="${2:-3600}" start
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

wait_engine_version() {
  local start
  start=$(date +%s)
  while true; do
    local stale
    stale=$(kubectl -n "$NS" get pods -l matching.io/shard \
      -o jsonpath='{range .items[*]}{.metadata.name}{" "}{.spec.containers[0].image}{" "}{.status.phase}{" "}{.status.containerStatuses[0].ready}{"\n"}{end}' 2>/dev/null \
      | awk -v want="matchengine-raft:$VERSION" 'NF && ($2 != want || $3 != "Running" || $4 != "true") {print}')
    if [ -z "$stale" ]; then
      return 0
    fi
    if [ $(( $(date +%s) - start )) -ge 3600 ]; then
      echo "engine shards not on matchengine-raft:$VERSION:" >&2
      echo "$stale" >&2
      return 1
    fi
    sleep 5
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
    if [ $(( $(date +%s) - start )) -ge 3600 ]; then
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
  topics=("gbpusd@depth5@100ms" "spyiusd@depth5@100ms" "btcusdt-perp@depth5@100ms" "ethusdt-perp@depth5@100ms")
  for strike in 600 610 620 630 640 650 660 670 680 690; do
    topics+=("qqq-${strike}c@depth5@100ms" "qqq-${strike}p@depth5@100ms")
  done
  python3 "$ROOT/scripts/quickstart-warm-marketdata.py" \
    "ws://127.0.0.1:$port/ws" "${topics[@]}" >/dev/null 2>&1 || true
  kill "$pid" >/dev/null 2>&1 || true
  wait "$pid" 2>/dev/null || true
}

cleanup_forwards() {
  # The old quickstart used kubectl port-forward workers; stop any leftovers
  # recorded by that version before the ingress front door binds the ports.
  if [ -f "/tmp/match-quickstart-port-forwards.pids" ]; then
    while read -r pid; do
      [ -n "$pid" ] && kill "$pid" >/dev/null 2>&1 || true
    done <"/tmp/match-quickstart-port-forwards.pids"
    rm -f "/tmp/match-quickstart-port-forwards.pids"
  fi
}

cleanup_frontdoor() {
  if command -v docker >/dev/null 2>&1; then
    docker rm -f "$FRONTDOOR_NAME" >/dev/null 2>&1 || true
  fi
}

write_frontdoor_server() {
  local listen_port="$1" host="$2" upstream="$3"
  local upstream_name="upstream_${listen_port}"
  cat <<EOF
upstream $upstream_name {
    server $upstream;
    keepalive 64;
    keepalive_timeout 60s;
    keepalive_requests 10000;
}

server {
    listen $listen_port;
    server_name _;
    client_max_body_size 2m;

    proxy_http_version 1.1;
    proxy_set_header Upgrade \$http_upgrade;
    proxy_set_header Connection \$connection_upgrade;
    proxy_set_header Host $host;
    proxy_set_header Origin http://$host;
    proxy_set_header X-Real-IP \$remote_addr;
    proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
    proxy_set_header X-Forwarded-Proto http;
    proxy_read_timeout 3600s;
    proxy_send_timeout 3600s;
    proxy_buffering off;

    location / {
        proxy_pass http://$upstream_name;
    }
}

EOF
}

start_frontdoor() {
  need docker
  need curl
  require_cluster
  kubectl label namespace "$INGRESS_NAMESPACE" matching.io/role=gateway --overwrite >/dev/null 2>&1 || true
  kubectl apply -f "$ROOT/k8s_control_plane/deploy/ingress-nginx.yaml" >/dev/null
  kubectl -n "$INGRESS_NAMESPACE" rollout status deployment/ingress-nginx-controller --timeout=180s >/dev/null
  local controller_ip
  controller_ip="$(kubectl -n "$INGRESS_NAMESPACE" get svc ingress-nginx-controller -o jsonpath='{.spec.clusterIP}')"
  if [ -z "$controller_ip" ] || [ "$controller_ip" = "None" ]; then
    echo "ingress-nginx controller Service has no ClusterIP" >&2
    exit 1
  fi
  mkdir -p "$FRONTDOOR_CONFIG_DIR"
  if [ -e "$FRONTDOOR_CONFIG_FILE" ] && [ ! -f "$FRONTDOOR_CONFIG_FILE" ]; then
    rm -rf "$FRONTDOOR_CONFIG_FILE"
  fi
  {
    cat <<'EOF'
# Generated by scripts/quickstart-orbstack.sh.
# Three loopback ports target the shared ingress-nginx controller; Host and
# Origin are rewritten to the matching quickstart Ingress host so the manager
# and order BFF accept same-origin browser mutations through the front door.
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      "";
}

EOF
    write_frontdoor_server 10080 terminal.match-quickstart.example "$controller_ip:80"
    write_frontdoor_server 10099 console.match-quickstart.example "$controller_ip:80"
    write_frontdoor_server 10181 orders.match-quickstart.example "$controller_ip:80"
  } >"$FRONTDOOR_CONFIG_FILE"

  docker rm -f "$FRONTDOOR_NAME" >/dev/null 2>&1 || true
  if ! docker run -d \
    --name "$FRONTDOOR_NAME" \
    --restart unless-stopped \
    -p "127.0.0.1:${TERMINAL_PORT}:10080" \
    -p "127.0.0.1:${CONSOLE_PORT}:10099" \
    -p "127.0.0.1:${ORDERS_PORT}:10181" \
    -v "$FRONTDOOR_CONFIG_FILE:/etc/nginx/conf.d/default.conf:ro" \
    "$FRONTDOOR_IMAGE" >/dev/null; then
    echo "failed to start $FRONTDOOR_NAME; check that loopback ports $TERMINAL_PORT, $CONSOLE_PORT and $ORDERS_PORT are free" >&2
    echo "old port-forwards or another process may still hold them" >&2
    exit 1
  fi
  local attempt
  for attempt in $(seq 1 30); do
    if curl -fs -m 2 -o /dev/null "http://127.0.0.1:${TERMINAL_PORT}/healthz" 2>/dev/null \
      && curl -fs -m 2 -o /dev/null "http://127.0.0.1:${CONSOLE_PORT}/api/v1/health" 2>/dev/null \
      && curl -fs -m 2 -o /dev/null "http://127.0.0.1:${ORDERS_PORT}/health" 2>/dev/null; then
      return 0
    fi
    sleep 1
  done
  echo "front door started, but the three quickstart URLs did not all answer yet" >&2
  echo "check: docker logs $FRONTDOOR_NAME" >&2
  return 1
}

up() {
  if [ "$BUILD" -eq 1 ]; then
    need docker
    "$ROOT/scripts/publish-images.sh" --build
  fi
  require_cluster
  cleanup_forwards
  if [ "$NO_FORWARD" -eq 1 ]; then
    cleanup_frontdoor
  fi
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
  # Per-expiry option shards are generated by the operator/manager and are not
  # part of the checked-in manifest. Keep every engine shard on the quickstart
  # image so an upgrade rolls the generated date shards too.
  for shard in $(kubectl -n "$NS" get symbolshards.matching.io -o jsonpath='{range .items[*]}{.metadata.name}{"\n"}{end}' 2>/dev/null); do
    image=$(kubectl -n "$NS" get symbolshards.matching.io "$shard" -o jsonpath='{.spec.image}' 2>/dev/null || true)
    if [ -n "$image" ] && [ "$image" != "matchengine-raft:$VERSION" ]; then
      kubectl -n "$NS" patch symbolshards.matching.io "$shard" --type merge \
        -p "{\"spec\":{\"image\":\"matchengine-raft:$VERSION\"}}" >/dev/null
    fi
  done

  echo "waiting for the control plane and product stack..."
  wait_rollout deployment quickstart-manager
  wait_rollout deployment quickstart-operator
  wait_statefulset nats
  wait_rollout deployment tdengine
  wait_rollout deployment quickstart-postgres
  for name in quick-spot quick-perp quick-delivery quick-options \
    quick-spot-ledger quick-perp-ledger delivery-btc delivery-eth quick-options-ledger; do
    wait_statefulset "$name"
  done
  for name in quickstart-marketdata quickstart-marketdata-history quick-orders quick-options-pricer \
    quick-spyi-index quick-xau-index delivery-btc-workers delivery-eth-workers \
    quick-spot-ledger-projector quick-spot-ledger-1-projector \
    quick-perp-ledger-projector quick-perp-ledger-1-projector; do
    wait_rollout deployment "$name"
  done
  warm_market_data
  wait_pods
  wait_engine_version
  kubectl -n "$NS" wait --for=condition=complete job/quick-seed --timeout=180s >/dev/null
  for pair in \
    "ledgerservice/quick-spot-ledger" \
    "perp-ledgerservice/quick-perp-ledger" \
    "delivery-ledgerservice/delivery-btc" \
    "delivery-ledgerservice/delivery-eth" \
    "option-ledgerservice/quick-options-ledger" \
    "marketdataservice/quickstart-marketdata" \
    "marketdataservice/quickstart-marketdata-history" \
    "ordersystem/quick-orders" \
    "tradingterminal/quick-terminal"; do
    wait_phase "${pair%%/*}" "${pair##*/}"
  done

  if [ "$NO_FORWARD" -eq 0 ]; then
    start_frontdoor
  fi
  cat <<EOF

quickstart is ready.

  Terminal       http://127.0.0.1:$TERMINAL_PORT/
  Control plane  http://127.0.0.1:$CONSOLE_PORT/
  Order BFF API  http://127.0.0.1:$ORDERS_PORT/api/v1

Demo users 0-9 have 1,000,000 USD, GBP and USDT plus 1,000 XAU, 1,000 ETH and
10 BTC on the spot ledger. Users 1-4 are reserved for manual traders; the
terminal defaults to clean demo user 1; user 2 is boosted for deep
manual/options testing (100,000,000 USD/USDT, 10,000,000 GBP, 10,000 XAU, 1,000
BTC and 10,000 ETH). The SPYI/USD market maker and trade simulator use account
1000 (1,000,000,000 USD/USDT, 100,000,000 GBP/SPYI, 100,000 XAU, 10,000 BTC
and 100,000 ETH). The external
liquidity-rs bots use dedicated accounts 9001 (spot/perp/delivery makers), 9002
(trade simulator) and 9003 (options maker), also seeded on the spot ledger.
Use the terminal Wallet page
to bridge USDT to the perpetual ledger, BTC/ETH to the delivery cell and USD to
the options ledger. The delivery page is at /?view=delivery; the option chain
has 10 calls and 10 puts at strikes 600-690.

EOF
  if [ "$NO_FORWARD" -eq 0 ]; then
    echo "Ingress front door $FRONTDOOR_NAME is running in Docker; no shell needs to stay open."
  else
    echo "Ingress front door was skipped; run without --no-forward to publish the three loopback URLs."
  fi
  cat <<EOF
  ./scripts/quickstart-orbstack.sh status
  ./scripts/quickstart-orbstack.sh down
EOF
}

down() {
  require_cluster
  cleanup_forwards
  cleanup_frontdoor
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
  kubectl -n "$NS" get tradingterminal,ledgerservice,perp-ledgerservice,option-ledgerservice,marketdataservice,ordersystem \
    -o custom-columns=KIND:.kind,NAME:.metadata.name,PHASE:.status.phase,MESSAGE:.status.message 2>/dev/null || true
  echo
  echo "Terminal       http://127.0.0.1:$TERMINAL_PORT/"
  echo "Control plane  http://127.0.0.1:$CONSOLE_PORT/"
  echo "Order BFF API  http://127.0.0.1:$ORDERS_PORT/api/v1"
  if command -v docker >/dev/null 2>&1 \
    && [ "$(docker inspect -f '{{.State.Running}}' "$FRONTDOOR_NAME" 2>/dev/null)" = "true" ]; then
    echo "Front door     $FRONTDOOR_NAME (docker)"
  else
    echo "Front door     not running (run without --no-forward to start it)"
  fi
}

action="up"
BUILD=0
NO_FORWARD=0
for arg in "$@"; do
  case "$arg" in
    up|"") action="up" ;;
    --build) BUILD=1 ;;
    --no-forward|--no-ingress) NO_FORWARD=1 ;;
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
