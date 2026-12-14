#!/usr/bin/env bash
# Multi-node NATS drill (#8).
#
# Verifies the three-pod Core + JetStream StatefulSet from deploy/nats.yaml:
#   1. every pod is ready and JetStream sees a three-server cluster;
#   2. Core publish/subscribe works through the client Service;
#   3. an R3 JetStream stream retains a message across deletion of the pod
#      hosting the stream leader (a new leader is elected);
#   4. Core still works through a surviving witness pod afterwards.
#
# The drill is destructive only to the NATS StatefulSet: it deletes one pod
# (the StatefulSet recreates it from its PVC). It never touches engines,
# ledgers or market-data pods. Run it after applying deploy/nats.yaml:
#
#   ./scripts/nats-ha-drill.sh
#   NAMESPACE=match-quickstart NATS_RELEASE=nats ./scripts/nats-ha-drill.sh
#
# Override NATS_DRILL_PORT/NATS_MONITOR_PORT if the local ports are busy.
set -euo pipefail

NAMESPACE=${NAMESPACE:-match-eu-1}
RELEASE=${NATS_RELEASE:-nats}
LOCAL_PORT=${NATS_DRILL_PORT:-14222}
MONITOR_PORT=${NATS_MONITOR_PORT:-18222}
TIMEOUT=${TIMEOUT:-180}
SKIP_JETSTREAM=${SKIP_JETSTREAM:-0}
KEEP=${KEEP:-0}

SCRIPT_DIR=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
PROBE="$SCRIPT_DIR/nats_ha_probe.py"

fail() {
    echo "nats-ha-drill: $*" >&2
    exit 1
}

note() {
    echo "==> $*"
}

k() {
    kubectl -n "$NAMESPACE" "$@"
}

command -v kubectl >/dev/null || fail "kubectl is required"
command -v python3 >/dev/null || fail "python3 is required"
command -v curl >/dev/null || fail "curl is required"
[ -f "$PROBE" ] || fail "missing $PROBE"

k get statefulset "$RELEASE" >/dev/null 2>&1 ||
    fail "statefulset/$RELEASE not found in $NAMESPACE; apply k8s_control_plane/deploy/nats.yaml first"

PF_PID=""
PF_LOG=$(mktemp -t nats-ha-drill.XXXXXX)

stop_port_forward() {
    if [ -n "$PF_PID" ]; then
        kill "$PF_PID" 2>/dev/null || true
        wait "$PF_PID" 2>/dev/null || true
        PF_PID=""
    fi
}

cleanup() {
    stop_port_forward
    rm -f "$PF_LOG"
}
trap cleanup EXIT

start_port_forward() { # target (service/x or pod/x)
    local target=$1
    stop_port_forward
    : >"$PF_LOG"
    kubectl -n "$NAMESPACE" port-forward "$target" \
        "$LOCAL_PORT:4222" "$MONITOR_PORT:8222" >"$PF_LOG" 2>&1 &
    PF_PID=$!
    local deadline=$((SECONDS + 30))
    while ((SECONDS < deadline)); do
        if curl -fsS "http://127.0.0.1:$MONITOR_PORT/varz" >/dev/null 2>&1; then
            return 0
        fi
        if ! kill -0 "$PF_PID" 2>/dev/null; then
            cat "$PF_LOG" >&2 || true
            fail "port-forward to $target exited"
        fi
        sleep 0.5
    done
    cat "$PF_LOG" >&2 || true
    fail "timed out opening port-forward to $target"
}

wait_nats_ready() {
    local want=${1:-3}
    local deadline=$((SECONDS + TIMEOUT)) desired ready
    while ((SECONDS < deadline)); do
        desired=$(k get statefulset "$RELEASE" -o jsonpath='{.spec.replicas}' 2>/dev/null || true)
        ready=$(k get statefulset "$RELEASE" -o jsonpath='{.status.readyReplicas}' 2>/dev/null || true)
        if [ "$desired" = "$want" ] && [ "$ready" = "$want" ]; then
            return 0
        fi
        sleep 2
    done
    k get pods -l app.kubernetes.io/name=nats -o wide >&2 || true
    fail "statefulset/$RELEASE did not reach $want/$want ready"
}

pod_uid() {
    k get pod "$1" -o jsonpath='{.metadata.uid}' 2>/dev/null || true
}

wait_replacement() {
    local pod=$1 old_uid=$2 deadline=$((SECONDS + TIMEOUT)) uid ready
    while ((SECONDS < deadline)); do
        uid=$(pod_uid "$pod")
        ready=$(k get pod "$pod" -o jsonpath='{.status.containerStatuses[0].ready}' 2>/dev/null || true)
        if [ -n "$uid" ] && [ "$uid" != "$old_uid" ] && [ "$ready" = "true" ]; then
            return 0
        fi
        sleep 1
    done
    fail "pod/$pod was not recreated and ready"
}

wait_cluster_size() {
    local want=${1:-3}
    local deadline=$((SECONDS + TIMEOUT))
    while ((SECONDS < deadline)); do
        if curl -fsS "http://127.0.0.1:$MONITOR_PORT/varz" 2>/dev/null |
            python3 -c '
import json, sys
want = int(sys.argv[1])
value = json.load(sys.stdin)
cluster = value.get("cluster") or {}
js = value.get("jetstream") or {}
meta = js.get("meta") or {}
assert cluster.get("name") == "matchengine", cluster
assert meta.get("cluster_size") == want, meta
print("server {} meta_leader {} cluster_size {}".format(value.get("server_name"), meta.get("leader"), meta.get("cluster_size")))
' "$want" 2>/dev/null; then
            return 0
        fi
        sleep 1
    done
    fail "JetStream did not report a $want-server cluster"
}

probe() {
    python3 "$PROBE" --url "nats://127.0.0.1:$LOCAL_PORT" "$@"
}

json_field() {
    python3 -c 'import json, sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"
}

note "waiting for statefulset/$RELEASE (3 pods)"
wait_nats_ready 3

note "opening a client port-forward through the $RELEASE Service"
start_port_forward "svc/$RELEASE"
if [ "$SKIP_JETSTREAM" != "1" ]; then
    wait_cluster_size 3
fi

note "Core publish/subscribe round trip"
probe core

if [ "$SKIP_JETSTREAM" = "1" ]; then
    note "SKIP_JETSTREAM=1: choosing the first pod for a Core failover check"
    pods=$(k get pods -l app.kubernetes.io/name=nats \
        -o jsonpath='{range .items[*]}{.metadata.name}{"\n"}{end}' | sort)
    leader=$(printf '%s\n' "$pods" | head -1)
    witness=$(printf '%s\n' "$pods" | grep -Fxv "$leader" | head -1)
else
    note "creating an R3 JetStream stream and retaining a message"
    prepared=$(probe prepare)
    printf '%s\n' "$prepared"
    leader=$(printf '%s\n' "$prepared" | json_field stream_leader)
    note "stream leader is $leader"
    probe verify >/dev/null
fi

# Pick a witness pod that is not the one we are about to delete. The
# port-forward stays attached to this surviving pod across the failover.
pods=$(k get pods -l app.kubernetes.io/name=nats \
    -o jsonpath='{range .items[*]}{.metadata.name}{"\n"}{end}' | sort)
witness=$(printf '%s\n' "$pods" | grep -Fxv "$leader" | head -1)

note "moving the port-forward to witness pod/$witness"
start_port_forward "pod/$witness"
if [ "$SKIP_JETSTREAM" != "1" ]; then
    wait_cluster_size 3
    note "verifying the stream before the failure"
    probe verify
fi

old_uid=$(pod_uid "$leader")
[ -n "$old_uid" ] || fail "cannot read the UID of pod/$leader"
note "deleting pod/$leader (StatefulSet will recreate it from its PVC)"
k delete pod "$leader" --wait=false >/dev/null
wait_replacement "$leader" "$old_uid"
wait_nats_ready 3
if [ "$SKIP_JETSTREAM" != "1" ]; then
    wait_cluster_size 3
    note "verifying the retained JetStream message after leader failover"
    deadline=$((SECONDS + 60))
    while :; do
        if probe verify; then
            break
        fi
        if ((SECONDS >= deadline)); then
            fail "JetStream stream did not recover after the pod failure"
        fi
        sleep 1
    done
    if [ "$KEEP" != "1" ]; then
        probe delete >/dev/null
        note "deleted the drill stream (KEEP=1 keeps it)"
    fi
fi

note "Core publish/subscribe round trip through the surviving cluster"
probe core

if [ "$SKIP_JETSTREAM" = "1" ]; then
    note "PASS: 3-pod NATS Core failover (JetStream skipped)"
else
    note "PASS: 3-pod NATS Core failover and replicated JetStream retention"
fi
