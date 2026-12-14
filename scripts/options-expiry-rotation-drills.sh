#!/usr/bin/env bash
set -euo pipefail

# S5 multi-expiry options rotation, failure and rollback drills (#54-S5).
#
#   ./scripts/options-expiry-rotation-drills.sh status
#   ./scripts/options-expiry-rotation-drills.sh add
#   ./scripts/options-expiry-rotation-drills.sh failure
#   ./scripts/options-expiry-rotation-drills.sh rollback
#   ./scripts/options-expiry-rotation-drills.sh all
#
# `add` raises `listing.session.liveExpiries` by one, waits for the new date's
# shard and contracts, and proves every pre-existing pod kept its UID and
# restart count (new date pods are expected). `failure` applies an invalid
# strike spacing, raises `liveExpiries`, proves the planner reports a conflict
# and the existing chain keeps serving, then restores the spec. `rollback`
# removes the added date's generated CRs/bindings and restores the original
# `liveExpiries`; existing dates stay ready throughout. `all` runs
# failure -> add -> rollback and leaves the cell as it started.
#
# The script targets the quickstart QQQ cell by default. It needs a reachable
# manager (`MANAGER`) and order BFF (`BFF`), normally via:
#   kubectl -n match-quickstart port-forward svc/quickstart-manager 8099:8099
#   kubectl -n match-quickstart port-forward svc/quick-orders 24300:24300

NS=${NS:-match-quickstart}
SERVICE=${SERVICE:-quick-options-ledger}
BFF=${BFF:-http://127.0.0.1:24300}
MANAGER=${MANAGER:-http://127.0.0.1:8099}
ANCHOR=${ANCHOR:-650}
STATE=${STATE:-/tmp/options-s5-state.json}
TIMEOUT=${TIMEOUT:-420}
KUBECTL=${KUBECTL:-kubectl}
JQ=${JQ:-jq}

log()  { printf '%s\n' "$*"; }
step() { printf '\n== %s\n' "$*"; }
ok()   { printf 'ok   %s\n' "$*"; }
die()  { printf 'fail %s\n' "$*" >&2; exit 1; }

kc() { "$KUBECTL" -n "$NS" "$@"; }

service_json() { kc get option-ledgerservice "$SERVICE" -o json; }
live_expiries() { service_json | "$JQ" -r '.spec.listing.session.liveExpiries'; }
spacing() { service_json | "$JQ" -r '.spec.listing.strike.spacing'; }
chain_count() { service_json | "$JQ" -r '[.status.chain.expiries[]?] | length'; }
chain_expiries() { service_json | "$JQ" -r '.status.chain.expiries[]? | .expiry'; }
chain_ready() { service_json | "$JQ" -r '.status.chain.expiries[]? | select(.ready > 0) | .expiry'; }
chain_snapshot() { service_json | "$JQ" -c '.status.chain.expiries // []'; }

bff_chain() { curl -fsS "$BFF/options/v1/chain"; }
bff_expiry_count() {
    # The BFF target list is the catalog the terminal builds its chain
    # from; /options/v1/chain without a target selects one underlying/pricer
    # page and is not a whole-cell count.
    curl -fsS "$BFF/demo/api/backends" | python3 -c '
import json,sys
d=json.load(sys.stdin)
expiries={t.get("options_expiry_ts") for t in d.get("targets",[]) if t.get("product")=="options" and t.get("options_expiry_ts")}
print(len(expiries))
'
}
plan_conflicts() {
    curl -fsS "$MANAGER/api/v1/option-ledger-services/$SERVICE/plan?anchor=$ANCHOR" |
        "$JQ" -c '[.conflicts[]? | .code]'
}

restart_snapshot() {
    kc get pods -o json | python3 -c '
import json,sys
items=json.load(sys.stdin)["items"]
rows=[]
for pod in items:
    name=pod["metadata"]["name"]
    if not any(k in name for k in ("quick-options", "quick-orders", "quickstart-manager", "quickstart-operator")):
        continue
    restarts=sum(int(s.get("restartCount",0)) for s in (pod.get("status",{}).get("containerStatuses") or []))
    uid=pod["metadata"].get("uid","")
    rows.append(f"{name}\t{uid}\t{restarts}")
for row in sorted(rows):
    print(row)
'
}

compare_restarts() { # before after
    python3 - "$1" "$2" <<'PY'
import sys
def load(text):
    out={}
    for line in text.splitlines():
        name,uid,restarts=line.split("\t")
        out[(name,uid)]=int(restarts)
    return out
before=load(sys.argv[1]); after=load(sys.argv[2])
missing=[key for key in before if key not in after]
changed=[(key,before[key],after[key]) for key in before if key in after and after[key]!=before[key]]
if missing or changed:
    print("pre-existing pods changed:", missing, changed, file=sys.stderr)
    sys.exit(1)
print(f"ok   {len(before)} pre-existing pods kept UID and restart count")
PY
}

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

wait_chain_count() { [ "$(chain_count)" -eq "$1" ]; }
wait_bff_count() { [ "$(bff_expiry_count)" -eq "$1" ]; }
wait_all_ready() { # expiry...
    local expected=("$@") expiry start=$SECONDS all
    while :; do
        all=1
        for expiry in "${expected[@]}"; do
            if ! service_json | "$JQ" -e --arg expiry "$expiry" \
                '.status.chain.expiries[] | select(.expiry == $expiry and .ready == .contracts and .contracts > 0)' \
                >/dev/null 2>&1; then
                all=0
                break
            fi
        done
        if [ "$all" -eq 1 ]; then
            ok "all expiries have ready contracts"
            return 0
        fi
        if ((SECONDS - start >= TIMEOUT)); then
            die "expiries did not all become ready within ${TIMEOUT}s"
        fi
        sleep 2
    done
}

plan_has_conflict() {
    [ "$(plan_conflicts)" != "[]" ]
}

plan_clean() {
    [ "$(plan_conflicts)" = "[]" ]
}

expiry_ready() {
    service_json | "$JQ" -e --arg expiry "$1" \
        '.status.chain.expiries[] | select(.expiry == $expiry and .ready == .contracts and .contracts > 0)' \
        >/dev/null
}

statefulset_ready() {
    local ready replicas
    ready=$(kc get statefulset "$1" -o jsonpath='{.status.readyReplicas}' 2>/dev/null || true)
    replicas=$(kc get statefulset "$1" -o jsonpath='{.spec.replicas}' 2>/dev/null || true)
    [ -n "$ready" ] && [ "$ready" = "$replicas" ]
}

statefulset_absent() {
    ! kc get statefulset "$1" >/dev/null 2>&1
}

shard_pods_absent() {
    ! kc get pods -l "app.kubernetes.io/instance=$1" -o name 2>/dev/null | grep -q .
}

new_expiries() { # before-json now-json
    python3 - "$1" "$2" <<'PY'
import json,sys
before={e["expiry"] for e in json.loads(sys.argv[1])}
now=json.loads(sys.argv[2])
for e in now:
    if e["expiry"] not in before:
        print(e["expiry"])
PY
}

write_state() { # live before-count added-expiry date shard
    python3 - "$STATE" "$1" "$2" "$3" "$4" "$5" <<'PY'
import json,sys
path,live,count,expiry,date,shard=sys.argv[1:]
json.dump({"liveExpiries":int(live),"beforeCount":int(count),"expiry":expiry,"date":date,"shard":shard},open(path,"w"))
PY
}

phase_status() {
    step "phase: status"
    log "liveExpiries=$(live_expiries) generated expiries=$(chain_count) BFF expiries=$(bff_expiry_count)"
    service_json | "$JQ" -r '.status.chain.expiries[]? | "\(.expiry) \(.phase) ready=\(.ready)/\(.contracts)"'
}

phase_add() {
    step "phase: add a live expiry"
    local before_json before_count before_live before_restarts before_bff target new expiry date shard
    before_json=$(chain_snapshot)
    before_count=$(chain_count)
    before_live=$(live_expiries)
    before_restarts=$(restart_snapshot)
    before_bff=$(bff_expiry_count)
    target=$((before_live + 1))
    log "chain before: $before_count expiries, liveExpiries=$before_live, BFF expiries=$before_bff"

    kc patch option-ledgerservice "$SERVICE" --type merge \
        -p "{\"spec\":{\"listing\":{\"session\":{\"liveExpiries\":$target}}}}" >/dev/null
    wait_for "a new expiry in status.chain" "$TIMEOUT" wait_chain_count "$((before_count + 1))"
    new=$(new_expiries "$before_json" "$(chain_snapshot)")
    [ -n "$new" ] || die "could not identify the added expiry"
    expiry=$(head -1 <<<"$new")
    date=${expiry##*-}
    local selector="matching.io/options-chain=$SERVICE,matching.io/options-chain-date=$date"
    shard=$(kc get symboldeployments -l "$selector" -o json 2>/dev/null |
        "$JQ" -r '.items[0].spec.shardRef // empty')
    [ -n "$shard" ] || die "could not resolve the shard for $expiry"
    log "added $expiry (shard $shard)"
    wait_all_ready $(chain_expiries | tr '\n' ' ')
    wait_for "new expiry $expiry ready" "$TIMEOUT" expiry_ready "$expiry"
    wait_for "BFF chain grows" "$TIMEOUT" wait_bff_count "$((before_bff + 1))"

    # The new shard and every pre-existing date must be ready.
    wait_for "shard $shard ready" "$TIMEOUT" statefulset_ready "$shard"
    local confirm_ready
    confirm_ready=$(service_json | "$JQ" --arg e "$expiry" -r '.status.chain.expiries[] | select(.expiry == $e) | "\(.ready)/\(.contracts)"')
    case "$confirm_ready" in
        */*) [ "${confirm_ready%%/*}" -eq "${confirm_ready##*/}" ] || die "$expiry is not fully ready" ;;
        *) die "$expiry readiness is missing" ;;
    esac
    ok "$expiry is $confirm_ready ready"

    compare_restarts "$before_restarts" "$(restart_snapshot)"
    write_state "$before_live" "$before_count" "$expiry" "$date" "$shard"
    ok "added $expiry without restarting any pre-existing pod"
}

phase_failure() {
    step "phase: failed rotation is fail-closed"
    local before_json before_count before_restarts old_spacing before_live conflicts
    before_json=$(chain_snapshot)
    before_count=$(chain_count)
    before_restarts=$(restart_snapshot)
    old_spacing=$(spacing)
    before_live=$(live_expiries)
    log "baseline: $before_count expiries, liveExpiries=$before_live, spacing=$old_spacing"

    kc patch option-ledgerservice "$SERVICE" --type merge \
        -p "{\"spec\":{\"listing\":{\"strike\":{\"spacing\":\"0\"},\"session\":{\"liveExpiries\":$((before_live + 1))}}}}" >/dev/null
    wait_for "planner conflict" 90 plan_has_conflict
    conflicts=$(plan_conflicts)
    ok "planner rejected the invalid rotation: $conflicts"

    # Give the operator at least one reconcile to observe the invalid spec.
    sleep 70
    [ "$(chain_count)" -eq "$before_count" ] ||
        die "failed rotation changed the chain ($(chain_count) != $before_count)"
    ok "chain stayed at $before_count expiries"
    wait_all_ready $(chain_expiries | tr '\n' ' ')
    ok "existing expiries stayed ready"
    [ "$(bff_expiry_count)" -eq "$(printf '%s' "$before_json" | "$JQ" -r 'map(.expiry) | length')" ] ||
        die "BFF chain count changed during the failed rotation"
    ok "BFF chain kept serving the existing expiries"

    kc patch option-ledgerservice "$SERVICE" --type merge \
        -p "{\"spec\":{\"listing\":{\"strike\":{\"spacing\":\"$old_spacing\"},\"session\":{\"liveExpiries\":$before_live}}}}" >/dev/null
    wait_for "planner has no conflicts after restore" 90 plan_clean
    sleep 70
    [ "$(chain_count)" -eq "$before_count" ] || die "chain changed after restoring the spec"
    wait_all_ready $(chain_expiries | tr '\n' ' ')
    compare_restarts "$before_restarts" "$(restart_snapshot)"
    ok "failed rotation left no partial date and no restarted pod"
}

phase_rollback() {
    step "phase: roll back the added expiry"
    [ -f "$STATE" ] || die "missing $STATE; run the add phase first"
    local before_live before_count expiry date shard current
    before_live=$("$JQ" -r '.liveExpiries' "$STATE")
    before_count=$("$JQ" -r '.beforeCount' "$STATE")
    expiry=$("$JQ" -r '.expiry' "$STATE")
    date=$("$JQ" -r '.date' "$STATE")
    shard=$("$JQ" -r '.shard' "$STATE")
    current=$(chain_count)
    log "removing $expiry (shard $shard), restoring liveExpiries=$before_live"
    [ "$current" -eq $((before_count + 1)) ] ||
        die "expected $((before_count + 1)) expiries before rollback, got $current"

    # Drop the bindings first so the planner no longer keeps the date.
    local contracts
    contracts=$(service_json | "$JQ" -c --arg needle "-$date-" \
        '[.spec.contracts[] | select(.series | contains($needle) | not)]')
    kc patch option-ledgerservice "$SERVICE" --type merge \
        -p "{\"spec\":{\"contracts\":$contracts}}" >/dev/null
    kc patch option-ledgerservice "$SERVICE" --type merge \
        -p "{\"spec\":{\"listing\":{\"session\":{\"liveExpiries\":$before_live}}}}" >/dev/null

    # Remove the generated objects for the date. Shard last so its supervisor
    # stops the children after the plans/bindings are gone.
    local selector="matching.io/options-chain=$SERVICE,matching.io/options-chain-date=$date"
    for kind in tradingsymbols optionseries symboldeployments symbolroutes; do
        kc delete "$kind" -l "$selector" --ignore-not-found --wait=false >/dev/null
    done
    kc delete optionexpiries -l "$selector" --ignore-not-found --wait=false >/dev/null
    kc delete symbolshard "$shard" --ignore-not-found --wait=false >/dev/null

    wait_for "chain returns to $before_count expiries" "$TIMEOUT" wait_chain_count "$before_count"
    wait_for "BFF chain returns to $before_count expiries" "$TIMEOUT" wait_bff_count "$before_count"
    wait_for "shard $shard removed" "$TIMEOUT" statefulset_absent "$shard"
    wait_for "date $date pods removed" "$TIMEOUT" shard_pods_absent "$shard"
    wait_all_ready $(chain_expiries | tr '\n' ' ')
    ok "existing expiries ready after rollback"
    rm -f "$STATE"
    ok "rolled back $expiry"
}

phase=${1:-all}
case "$phase" in
    status)   phase_status ;;
    add)      phase_add ;;
    failure)  phase_failure ;;
    rollback) phase_rollback ;;
    all)
        phase_failure
        phase_add
        phase_rollback
        phase_status
        ;;
    *) die "unknown phase $phase (expected status|add|failure|rollback|all)" ;;
esac

step "S5 rotation drills passed"
