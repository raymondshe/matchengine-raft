#!/usr/bin/env bash
set -euo pipefail

# Read-only acceptance check for the OrbStack options cell.
# Apply k8s_control_plane/deploy/options-qqq.yaml first. This script never
# mutates the cluster.

NS=${NS:-match-eu-1}
SERVICE=${SERVICE:-options-qqq}
MARKETDATA=${MARKETDATA:-qqq-options-marketdata}
KUBECTL=${KUBECTL:-kubectl}

phase=$($KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{.status.phase}')
ready=$($KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{.status.readyReplicas}')
replicas=$($KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{.status.replicas}')
contracts=$($KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{.status.contracts}')
registered=$($KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{.status.registeredContracts}')
discovery=$($KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{.status.discoveryReady}')

echo "OptionLedgerService $NS/$SERVICE: $phase voters=$ready/$replicas contracts=$contracts registered=$registered discoveryReady=$discovery"
$KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{range .status.listings[*]}{.series}{" contract="}{.contract}{" "}{.phase}{"\n"}{end}'

if [ "$phase" != "Ready" ]; then
    echo "options cell is not Ready" >&2
    $KUBECTL -n "$NS" get option-ledgerservices "$SERVICE" -o jsonpath='{range .status.conditions[*]}{.type}{"="}{.status}{" "}{.reason}{" "}{.message}{"\n"}{end}' >&2
    exit 1
fi
if [ "$registered" -lt "$contracts" ] || [ "$discovery" != "true" ]; then
    echo "market-data discovery gate has not passed" >&2
    exit 1
fi

# The discovery-only market-data service must report Ready too. Its status was
# historically stuck at "feed not ready" because it has no static symbols.
md_phase=$($KUBECTL -n "$NS" get marketdataservice "$MARKETDATA" -o jsonpath='{.status.phase}')
md_message=$($KUBECTL -n "$NS" get marketdataservice "$MARKETDATA" -o jsonpath='{.status.message}')
ready_symbols=$($KUBECTL -n "$NS" get marketdataservice "$MARKETDATA" -o jsonpath='{range .status.symbols[?(@.ready)]}x{end}')
echo "MarketDataService $NS/$MARKETDATA: $md_phase $md_message"
if [ "$md_phase" != "Ready" ] || [ -z "$ready_symbols" ]; then
    echo "discovery-only market-data service is not serving a ready symbol" >&2
    exit 1
fi

$KUBECTL -n "$NS" get marketdataregistrations \
    -l "matching.io/option-ledger-service=$SERVICE" \
    -o custom-columns=NAME:.metadata.name,SYMBOL:.spec.symbol,SYMBOL_ID:.spec.symbol_id,PRODUCT:.spec.product
$KUBECTL -n "$NS" get optionexpiries,optionseries -o custom-columns=KIND:.kind,NAME:.metadata.name,PHASE:.status.phase,MESSAGE:.status.message 2>/dev/null || true
$KUBECTL -n "$NS" get pods -l "app.kubernetes.io/name=match-options-ledger,app.kubernetes.io/instance=$SERVICE"

echo "options cell smoke passed"
