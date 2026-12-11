#!/usr/bin/env bash
# Daily options-chain rotation drill for the quickstart OrbStack lab.
#
#   ./scripts/options-daily-rotation.sh plan        # read-only T/T+1/T+2 preview
#   ./scripts/options-daily-rotation.sh live        # add a date and prove zero restarts
#   ./scripts/options-daily-rotation.sh pods        # print current restart counts
#
# `live` raises `listing.session.liveExpiries` from 1 to 2 (or 2 to 3) and waits
# for the new expiry in the BFF chain. It never scales or restarts a deployment;
# the operator, supervisor, ledger bootstrap, pricer, worker supervisor and BFF
# must pick the date up from their mounted ConfigMaps. The restart counts are
# compared before and after, excluding the CR patch itself.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
NS="${NAMESPACE:-match-quickstart}"
SERVICE="${SERVICE:-quick-options-ledger}"
SYSTEM="${SYSTEM:-quick-orders}"
MANAGER="${MANAGER:-http://127.0.0.1:8099}"
BFF="${BFF:-http://127.0.0.1:24300}"
KUBECTL="${KUBECTL:-/Applications/OrbStack.app/Contents/MacOS/xbin/kubectl}"

usage() {
  echo "usage: $0 [plan|live|pods]" >&2
  exit 2
}

restart_counts() {
  "$KUBECTL" -n "$NS" get pods -o json | python3 -c '
import json,sys
pods=json.load(sys.stdin)["items"]
rows=[]
for pod in pods:
    name=pod["metadata"]["name"]
    labels=pod["metadata"].get("labels",{})
    if not any(k in name for k in ("quick-options", "quick-orders", "quickstart-manager", "quickstart-operator")):
        continue
    statuses=pod.get("status",{}).get("containerStatuses",[]) or []
    restarts=sum(int(s.get("restartCount",0)) for s in statuses)
    images=sorted({s.get("image","") for s in statuses})
    rows.append((name,restarts,",".join(images),pod["metadata"].get("uid","")))
for name,restarts,images,uid in sorted(rows):
    print(f"{restarts}\t{name}\t{images}\t{uid}")
'
}

restart_snapshot() {
  restart_counts | awk -F '\t' '{print $2"="$1"@"$4}' | sort
}

case "${1:-}" in
  plan)
    now="$(python3 -c 'import time;print(int(time.time()*1000))')"
    for day in 0 1 2; do
      at=$((now + day * 86400000))
      echo "=== nowMs=$at (+${day}d) ==="
      curl -fsS "$MANAGER/api/v1/option-ledger-services/$SERVICE/plan?nowMs=$at" | python3 -c '
import json,sys
plan=json.load(sys.stdin)
print("nextListingAtMs", plan.get("nextListingAtMs"))
for expiry in plan.get("expiries", []):
    contracts=expiry.get("contracts", [])
    print(expiry.get("expiry"), "due=", expiry.get("due"), "contracts=", len(contracts))
    for contract in contracts[:2]:
        print("  ", contract.get("series"), "contract=", contract.get("contract"),
              "target=", contract.get("target"), "slot=", contract.get("slot"))
'
    done
    ;;

  live)
    if ! "$KUBECTL" -n "$NS" get option-ledgerservice "$SERVICE" >/dev/null 2>&1; then
      echo "missing OptionLedgerService $SERVICE in $NS" >&2
      exit 1
    fi
    current="$("$KUBECTL" -n "$NS" get option-ledgerservice "$SERVICE" -o jsonpath='{.spec.listing.session.liveExpiries}')"
    target=$((current + 1))
    chain_before="$(curl -fsS "$BFF/options/v1/chain" 2>/dev/null || true)"
    before_count="$(printf '%s' "$chain_before" | python3 -c 'import json,sys; d=json.load(sys.stdin); print(len({str(row.get("expiryTs","")) for row in d.get("contracts",[])}))' 2>/dev/null || echo 0)"
    echo "chain expiries before: $before_count"
    echo "restart counts before (liveExpiries=$current):"
    restart_counts
    before="$(restart_snapshot)"
    echo "raising liveExpiries to $target"
    "$KUBECTL" -n "$NS" patch option-ledgerservice "$SERVICE" --type merge \
      -p "{\"spec\":{\"listing\":{\"session\":{\"liveExpiries\":$target}}}}"
    deadline=$((SECONDS + 180))
    while [ "$SECONDS" -lt "$deadline" ]; do
      chain="$(curl -fsS "$BFF/options/v1/chain" 2>/dev/null || true)"
      expiries="$(printf '%s' "$chain" | python3 -c 'import json,sys; d=json.load(sys.stdin); print("\n".join(str(row.get("expiryTs","")) for row in d.get("contracts",[])))' 2>/dev/null || true)"
      count="$(printf '%s' "$expiries" | sed '/^$/d' | sort -u | wc -l | tr -d ' ')"
      echo "chain expiries=$count"
      if [ "${count:-0}" -gt "${before_count:-0}" ]; then
        break
      fi
      sleep 5
    done
    if [ "${count:-0}" -le "${before_count:-0}" ]; then
      echo "new expiry did not appear before the deadline" >&2
      exit 1
    fi
    after="$(restart_snapshot)"
    echo "restart counts after:"
    restart_counts
    if [ "$before" != "$after" ]; then
      echo "restart counts changed across the listing:" >&2
      diff <(printf '%s\n' "$before") <(printf '%s\n' "$after") >&2 || true
      exit 1
    fi
    echo "zero-restart listing verified: no restart count changed"
    ;;

  pods)
    restart_counts
    ;;

  *)
    usage
    ;;
esac
