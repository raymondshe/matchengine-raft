#!/usr/bin/env bash
# Build, transfer and pin the images used by the Kubernetes control plane.
#
# Preloads the pinned base images and builds the selected quickstart images in
# one `docker buildx bake --load` solve using docker/orbstack.Dockerfile:
# BuildKit cache mounts and selective COPYs, one shared rust_builder stage so
# every Rust binary compiles once, and one bake graph for all targets.
#
# Builds are the default action. Pass --load/--push/--pin without --build/--save
# to run only that action.
#
# The Rust builder only compiles the crates needed by the selected image
# targets (--only/positional targets) and defaults to 4 Cargo jobs so the
# OrbStack VM is not oversubscribed; override with --jobs/BAKE_JOBS.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
OUT="$ROOT/dist/images"
DOCKERFILE="docker/orbstack.Dockerfile"
DEFAULT_PLATFORM="linux/arm64"
PROGRESS="${BAKE_PROGRESS:-plain}"
JOBS="${BAKE_JOBS:-${CARGO_BUILD_JOBS:-4}}"
PUSH_JOBS="${BAKE_PUSH_JOBS:-4}"

IMAGES=(
  "matchengine-k8s-control-plane|$DOCKERFILE|.|k8s_control_plane"
  "matchengine-trading-terminal|$DOCKERFILE|.|trading_terminal"
  "matchengine-raft|$DOCKERFILE|.|raft"
  "matchengine-marketdata|$DOCKERFILE|.|marketdata"
  "matchengine-order-system|$DOCKERFILE|.|order_system"
  "matchengine-ledger|$DOCKERFILE|.|ledger"
  "matchengine-perp-ledger|$DOCKERFILE|.|perp_ledger"
  "matchengine-options-ledger|$DOCKERFILE|.|options_ledger"
  "matchengine-delivery-ledger|$DOCKERFILE|.|delivery_ledger"
)

# Exact digest-pinned base images from docker/orbstack.Dockerfile. Keep
# @sha256 pins so scripts/check-pins.py
# stays green; preload into the local Docker store to avoid BuildKit's ~120 s
# remote metadata/resolve stalls.
BASE_RUST="rust:1.100.1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d"
BASE_NODE="node:22-alpine@sha256:2dcba0c1231f6aeb65339ab6c76a46f4c1e5f697de5a48243abdcbf50edbc498"
BASE_DEBIAN="debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e"
BASE_NGINX="ghcr.io/nginxinc/nginx-unprivileged:1.27-alpine@sha256:e234d4f7e346c098f7b22245690372382aded5be988611eb2c53ae62231eece7"

usage() {
  cat <<'EOF'
Quick OrbStack image builder: preloads pinned base images and builds the
selected quickstart images in one `docker buildx bake --load` solve.

Usage:
  ./scripts/publish-images.sh [OPTIONS] [TARGET...]

Builds are the default action: with no options all nine images are built from
docker/orbstack.Dockerfile (BuildKit cache mounts + selective COPYs) and
loaded into the local Docker store shared by OrbStack Kubernetes. Pass
--load/--push/--pin without --build/--save to run only that action.

Images (target = Dockerfile stage):
  matchengine-k8s-control-plane   stage k8s_control_plane
  matchengine-trading-terminal    stage trading_terminal
  matchengine-raft                stage raft
  matchengine-marketdata          stage marketdata
  matchengine-order-system        stage order_system
  matchengine-ledger              stage ledger
  matchengine-perp-ledger         stage perp_ledger
  matchengine-options-ledger      stage options_ledger
  matchengine-delivery-ledger     stage delivery_ledger

Images are tagged :<VERSION>, where VERSION is read from
trading_terminal/package.json. Platform defaults to linux/arm64 (or the
PLATFORM environment variable).

Options:
  --build              Build selected images (default when no action is given)
  --save               Build selected images, then docker save tarballs to dist/images
  --load               docker load selected tarballs from dist/images
  --push               Tag and push selected images to --registry; updates
                       dist/images/digests.env
  --pin                Render k8s_control_plane/overlays/production/images.patch.yaml
                       from dist/images/digests.env (requires --registry)
  --registry HOST      Registry host used by --push/--pin
  --only TARGETS       Select images by image name or Dockerfile stage;
                       comma-separated and repeatable (positional TARGETs work too)
  --platform PLATFORM  Target platform (default: PLATFORM or linux/arm64)
  --jobs N             Cargo jobs for the Rust builder (default: BAKE_JOBS or
                       CARGO_BUILD_JOBS or 4; 0 = Cargo auto)
  --progress MODE      BuildKit progress mode for bake (default: plain;
                       also settable via the BAKE_PROGRESS environment variable)
  --dry-run, --print   Print version, selection, base-image checks, bake HCL,
                       planned commands and the resolved `bake --print` config
                       without pulling, building, saving, loading, pushing or pinning
  -h, --help           Show this help

Actions run in order: base-image preload/verify, build (one bake solve), save,
load, push, pin.

Examples:
  ./scripts/publish-images.sh
  ./scripts/publish-images.sh --only matchengine-raft
  ./scripts/publish-images.sh raft ledger
  ./scripts/publish-images.sh --dry-run
  ./scripts/publish-images.sh --save
  ./scripts/publish-images.sh --registry localhost:5000 --push --pin
EOF
}

BUILD_REQUESTED=0
ACTION_SPECIFIED=0
SAVE=0
LOAD=0
PUSH=0
PIN=0
DRY_RUN=0
REGISTRY=""
PLATFORM="${PLATFORM:-$DEFAULT_PLATFORM}"
RAW_SELECTION=""

append_raw_selection() {
  if [ -z "$1" ]; then
    echo "error: empty target selection" >&2
    exit 2
  fi
  if [ -n "$RAW_SELECTION" ]; then
    RAW_SELECTION="$RAW_SELECTION
$1"
  else
    RAW_SELECTION="$1"
  fi
}

while [ $# -gt 0 ]; do
  case "$1" in
    --build) BUILD_REQUESTED=1; ACTION_SPECIFIED=1; shift ;;
    --save) BUILD_REQUESTED=1; SAVE=1; ACTION_SPECIFIED=1; shift ;;
    --load) LOAD=1; ACTION_SPECIFIED=1; shift ;;
    --push) PUSH=1; ACTION_SPECIFIED=1; shift ;;
    --pin) PIN=1; ACTION_SPECIFIED=1; shift ;;
    --dry-run|--print) DRY_RUN=1; shift ;;
    --only)
      [ $# -ge 2 ] || { echo "error: --only needs a target value" >&2; exit 2; }
      append_raw_selection "$2"
      shift 2
      ;;
    --only=*)
      append_raw_selection "${1#--only=}"
      shift
      ;;
    --registry)
      [ $# -ge 2 ] || { echo "error: --registry needs a host" >&2; exit 2; }
      REGISTRY="$2"
      shift 2
      ;;
    --registry=*)
      REGISTRY="${1#--registry=}"
      shift
      ;;
    --platform)
      [ $# -ge 2 ] || { echo "error: --platform needs a value" >&2; exit 2; }
      PLATFORM="$2"
      shift 2
      ;;
    --platform=*)
      PLATFORM="${1#--platform=}"
      shift
      ;;
    --jobs)
      [ $# -ge 2 ] || { echo "error: --jobs needs a value" >&2; exit 2; }
      JOBS="$2"
      shift 2
      ;;
    --jobs=*)
      JOBS="${1#--jobs=}"
      shift
      ;;
    --progress)
      [ $# -ge 2 ] || { echo "error: --progress needs a mode" >&2; exit 2; }
      PROGRESS="$2"
      shift 2
      ;;
    --progress=*)
      PROGRESS="${1#--progress=}"
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    --)
      shift
      while [ $# -gt 0 ]; do
        append_raw_selection "$1"
        shift
      done
      ;;
    -*)
      echo "error: unknown option: $1" >&2
      echo "run '$0 --help' for usage" >&2
      exit 2
      ;;
    *)
      append_raw_selection "$1"
      shift
      ;;
  esac
done

if [ "$ACTION_SPECIFIED" -eq 0 ]; then
  BUILD_REQUESTED=1
fi
BUILD="$BUILD_REQUESTED"

if [ "$PUSH" -eq 1 ] || [ "$PIN" -eq 1 ]; then
  if [ -z "$REGISTRY" ]; then
    echo "error: --push/--pin needs --registry HOST" >&2
    exit 1
  fi
  REGISTRY="${REGISTRY%/}"
  if [ -z "$REGISTRY" ]; then
    echo "error: --registry must not be empty" >&2
    exit 1
  fi
fi

command -v python3 >/dev/null 2>&1 || {
  echo "error: python3 is required to read trading_terminal/package.json" >&2
  exit 1
}
if ! VERSION="$(python3 -c 'import json;print(json.load(open("trading_terminal/package.json"))["version"])' 2>/dev/null)"; then
  echo "error: could not read version from trading_terminal/package.json" >&2
  exit 1
fi
case "$VERSION" in
  ''|*[!A-Za-z0-9_.-]*)
    echo "error: invalid version '$VERSION' in trading_terminal/package.json" >&2
    exit 1
    ;;
esac
case "$PLATFORM" in
  '')
    echo "error: platform must not be empty" >&2
    exit 1
    ;;
  *\"*|*\\*|*$'\n'*)
    echo "error: invalid platform '$PLATFORM'" >&2
    exit 1
    ;;
esac
case "$JOBS" in
  ''|*[!0-9]*)
    echo "error: --jobs must be a non-negative integer" >&2
    exit 1
    ;;
esac
case "$PUSH_JOBS" in
  ''|*[!0-9]*)
    echo "error: BAKE_PUSH_JOBS must be a positive integer" >&2
    exit 1
    ;;
esac
JOBS=$((10#$JOBS))
PUSH_JOBS=$((10#$PUSH_JOBS))
if [ "$PUSH_JOBS" -lt 1 ]; then
  PUSH_JOBS=1
fi

SELECTED_LIST=""

resolve_selection() {
  local raw="$1" rest part trimmed matched spec name target existing found _dockerfile _context
  rest="$raw"
  while :; do
    case "$rest" in
      *,*)
        part="${rest%%,*}"
        rest="${rest#*,}"
        ;;
      *)
        part="$rest"
        rest=""
        ;;
    esac
    trimmed="${part#"${part%%[![:space:]]*}"}"
    trimmed="${trimmed%"${trimmed##*[![:space:]]}"}"
    if [ -z "$trimmed" ]; then
      echo "error: empty target in selection '$raw'" >&2
      exit 2
    fi
    matched=""
    for spec in "${IMAGES[@]}"; do
      IFS='|' read -r name _dockerfile _context target <<<"$spec"
      if [ "$trimmed" = "$name" ] || [ "$trimmed" = "$target" ]; then
        matched="$name"
        break
      fi
    done
    if [ -z "$matched" ]; then
      echo "error: unknown target '$trimmed'" >&2
      echo "valid targets (image name or Dockerfile stage):" >&2
      for spec in "${IMAGES[@]}"; do
        IFS='|' read -r name _dockerfile _context target <<<"$spec"
        echo "  $name (stage $target)" >&2
      done
      exit 2
    fi
    found=0
    if [ -n "$SELECTED_LIST" ]; then
      while IFS= read -r existing; do
        if [ "$existing" = "$matched" ]; then
          found=1
          break
        fi
      done <<<"$SELECTED_LIST"
    fi
    if [ "$found" -eq 0 ]; then
      if [ -n "$SELECTED_LIST" ]; then
        SELECTED_LIST="$SELECTED_LIST
$matched"
      else
        SELECTED_LIST="$matched"
      fi
    fi
    [ -n "$rest" ] || break
  done
}

if [ -n "$RAW_SELECTION" ]; then
  while IFS= read -r raw_line; do
    [ -n "$raw_line" ] || continue
    resolve_selection "$raw_line"
  done <<<"$RAW_SELECTION"
fi

SELECTED_SPECS=()
for spec in "${IMAGES[@]}"; do
  name="${spec%%|*}"
  if [ -z "$SELECTED_LIST" ]; then
    SELECTED_SPECS+=("$spec")
  else
    found=0
    while IFS= read -r existing; do
      if [ "$existing" = "$name" ]; then
        found=1
        break
      fi
    done <<<"$SELECTED_LIST"
    if [ "$found" -eq 1 ]; then
      SELECTED_SPECS+=("$spec")
    fi
  fi
done
if [ "${#SELECTED_SPECS[@]}" -eq 0 ]; then
  echo "error: no images selected" >&2
  exit 2
fi

# The Dockerfile's shared rust_builder stage only compiles the crates needed by
# the selected runtime targets. `all` keeps the default full-build command
# stable; `none` is used when only the non-Rust terminal image is selected.
RUST_TARGETS_ARG="none"
RUST_TARGETS_LIST=""
RUST_SELECTED=0
RUST_TOTAL=0
for spec in "${IMAGES[@]}"; do
  IFS='|' read -r name _dockerfile _context target <<<"$spec"
  if [ "$target" != "trading_terminal" ]; then
    RUST_TOTAL=$((RUST_TOTAL + 1))
  fi
done
for spec in "${SELECTED_SPECS[@]}"; do
  IFS='|' read -r name _dockerfile _context target <<<"$spec"
  if [ "$target" = "trading_terminal" ]; then
    continue
  fi
  RUST_SELECTED=$((RUST_SELECTED + 1))
  if [ -n "$RUST_TARGETS_LIST" ]; then
    RUST_TARGETS_LIST="$RUST_TARGETS_LIST,$target"
  else
    RUST_TARGETS_LIST="$target"
  fi
done
if [ "$RUST_SELECTED" -eq 0 ]; then
  RUST_TARGETS_ARG="none"
elif [ "$RUST_SELECTED" -eq "$RUST_TOTAL" ]; then
  RUST_TARGETS_ARG="all"
else
  RUST_TARGETS_ARG="$RUST_TARGETS_LIST"
fi

NEED_RUST=0
NEED_NODE=0
NEED_DEBIAN=0
NEED_NGINX=0
for spec in "${SELECTED_SPECS[@]}"; do
  IFS='|' read -r name _dockerfile _context target <<<"$spec"
  if [ "$target" = "trading_terminal" ]; then
    NEED_NODE=1
    NEED_NGINX=1
  else
    NEED_RUST=1
    NEED_DEBIAN=1
  fi
done
NEEDED_BASES=()
if [ "$NEED_RUST" -eq 1 ]; then NEEDED_BASES+=("$BASE_RUST"); fi
if [ "$NEED_NODE" -eq 1 ]; then NEEDED_BASES+=("$BASE_NODE"); fi
if [ "$NEED_DEBIAN" -eq 1 ]; then NEEDED_BASES+=("$BASE_DEBIAN"); fi
if [ "$NEED_NGINX" -eq 1 ]; then NEEDED_BASES+=("$BASE_NGINX"); fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/matchengine-publish-images.XXXXXX")"
BAKE_FILE="$TMP_DIR/bake.hcl"
cleanup() {
  if [ -n "${TMP_DIR:-}" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 141' PIPE

log() {
  printf '[%s] %s\n' "$(date +%H:%M:%S)" "$*"
}

write_bake_file() {
  local path="$1" spec name dockerfile context target
  {
    echo '# Generated by scripts/publish-images.sh (temporary bake file).'
    echo
    echo 'group "default" {'
    echo '  targets = ['
    for spec in "${SELECTED_SPECS[@]}"; do
      name="${spec%%|*}"
      printf '    "%s",\n' "$name"
    done
    echo '  ]'
    echo '}'
    for spec in "${SELECTED_SPECS[@]}"; do
      IFS='|' read -r name dockerfile context target <<<"$spec"
      echo
      printf 'target "%s" {\n' "$name"
      printf '  context    = "%s"\n' "$ROOT"
      printf '  dockerfile = "%s"\n' "$dockerfile"
      printf '  target     = "%s"\n' "$target"
      printf '  platforms  = ["%s"]\n' "$PLATFORM"
      printf '  tags       = ["%s:%s"]\n' "$name" "$VERSION"
      if [ "$target" != "trading_terminal" ]; then
        echo '  args       = {'
        printf '    "RUST_TARGETS"     = "%s"\n' "$RUST_TARGETS_ARG"
        if [ "$JOBS" -gt 0 ]; then
          printf '    "CARGO_BUILD_JOBS" = "%s"\n' "$JOBS"
        fi
        echo '  }'
      fi
      echo '}'
    done
  } >"$path"
}

print_summary() {
  local spec name dockerfile context target
  echo "version=$VERSION platform=$PLATFORM output=$OUT"
  echo "dockerfile=$DOCKERFILE"
  echo "jobs=$JOBS rust_targets=$RUST_TARGETS_ARG"
  echo "selected images (${#SELECTED_SPECS[@]}):"
  for spec in "${SELECTED_SPECS[@]}"; do
    IFS='|' read -r name dockerfile context target <<<"$spec"
    printf '  %s:%s (stage %s)\n' "$name" "$VERSION" "$target"
  done
}

if [ "$DRY_RUN" -eq 1 ]; then
  echo "dry run: no base images will be pulled and no build/actions will run"
  print_summary
  if [ "$BUILD" -eq 1 ]; then
    echo
    echo "base image checks (inspect, pull if missing, align local repo tag):"
    for ref in "${NEEDED_BASES[@]}"; do
      printf '  docker image inspect %s || docker pull %s; docker tag $(docker image inspect -f {{.Id}} %s) %s\n' "$ref" "$ref" "$ref" "${ref%%@*}"
    done
    write_bake_file "$BAKE_FILE"
    echo
    echo "bake file (temporary; removed on exit):"
    sed 's/^/  /' "$BAKE_FILE"
    echo
    echo "build command:"
    printf '  docker buildx bake -f %s --load --progress=%s\n' "$BAKE_FILE" "$PROGRESS"
  fi
  if [ "$SAVE" -eq 1 ]; then
    echo
    echo "save commands:"
    for spec in "${SELECTED_SPECS[@]}"; do
      name="${spec%%|*}"
      printf '  docker save %s:%s -o %s/%s-%s.tar\n' "$name" "$VERSION" "$OUT" "$name" "$VERSION"
    done
  fi
  if [ "$LOAD" -eq 1 ]; then
    echo
    echo "load commands:"
    for spec in "${SELECTED_SPECS[@]}"; do
      name="${spec%%|*}"
      printf '  docker load -i %s/%s-%s.tar\n' "$OUT" "$name" "$VERSION"
    done
  fi
  if [ "$PUSH" -eq 1 ]; then
    echo
    echo "push commands:"
    for spec in "${SELECTED_SPECS[@]}"; do
      name="${spec%%|*}"
      printf '  docker tag %s:%s %s/%s:%s\n' "$name" "$VERSION" "$REGISTRY" "$name" "$VERSION"
      printf '  docker push %s/%s:%s\n' "$REGISTRY" "$name" "$VERSION"
    done
    printf '  update %s/digests.env\n' "$OUT"
  fi
  if [ "$PIN" -eq 1 ]; then
    echo
    printf 'pin action: render k8s_control_plane/overlays/production/images.patch.yaml from %s/digests.env\n' "$OUT"
  fi
  if [ "$BUILD" -eq 1 ]; then
    echo
    echo "resolved bake config (docker buildx bake --print; no build):"
    if command -v docker >/dev/null 2>&1; then
      if ! docker buildx bake -f "$BAKE_FILE" --print; then
        echo "warning: docker buildx bake --print failed; dry-run plan above is still valid" >&2
      fi
    else
      echo "  (docker not found in PATH; skipped)"
    fi
  fi
  exit 0
fi

if [ "$BUILD" -eq 1 ] || [ "$LOAD" -eq 1 ] || [ "$PUSH" -eq 1 ]; then
  command -v docker >/dev/null 2>&1 || {
    echo "error: docker not found in PATH" >&2
    exit 1
  }
fi

base_local_digest_matches() {
  local repo_tag="$1" digest="$2" repo
  # RepoDigests entries are `repo@sha256:...` (no tag). Strip the tag from
  # `repo:tag`; registries with a port still end in `:tag`.
  repo="${repo_tag%:*}"
  docker image inspect --format '{{range .RepoDigests}}{{println .}}{{end}}' "$repo_tag" 2>/dev/null \
    | grep -Fxq "$repo@$digest"
}

preload_base_images() {
  local ref repo_tag digest image_id tag_id
  log "checking ${#NEEDED_BASES[@]} pinned base image(s)"
  for ref in "${NEEDED_BASES[@]}"; do
    repo_tag="${ref%%@*}"
    digest="${ref#*@}"
    if docker image inspect "$ref" >/dev/null 2>&1; then
      echo "  ok    $ref (local)"
    elif docker image inspect "$repo_tag" >/dev/null 2>&1 \
      && base_local_digest_matches "$repo_tag" "$digest"; then
      # A local tag carrying the pinned repo digest is already what BuildKit
      # needs; skip a slow registry pull even if inspect-by-digest-ref misses.
      echo "  ok    $repo_tag (local, pinned digest)"
    else
      echo "  pull  $ref (missing from local Docker store)"
      if ! docker pull "$ref"; then
        echo "error: failed to pull required base image $ref" >&2
        echo "hint: preload it once manually with: docker pull '$ref'" >&2
        exit 1
      fi
      if ! docker image inspect "$ref" >/dev/null 2>&1 \
        && ! { docker image inspect "$repo_tag" >/dev/null 2>&1 \
          && base_local_digest_matches "$repo_tag" "$digest"; }; then
        echo "error: $ref is still missing after docker pull" >&2
        exit 1
      fi
      echo "  ok    $ref (pulled)"
    fi
    # A digest-only pull leaves the image untagged. BuildKit resolves a
    # repo:tag@digest FROM by matching the local repo:tag; if that tag points
    # elsewhere (or is absent) it stalls on a remote registry lookup. Keep
    # the local tag aligned with the pinned digest so the bake solve starts
    # immediately with no network metadata wait.
    image_id="$(docker image inspect --format '{{.Id}}' "$ref" 2>/dev/null \
      || docker image inspect --format '{{.Id}}' "$repo_tag")"
    tag_id="$(docker image inspect --format '{{.Id}}' "$repo_tag" 2>/dev/null || true)"
    if [ "$tag_id" != "$image_id" ]; then
      if ! docker tag "$image_id" "$repo_tag"; then
        echo "error: failed to tag $repo_tag for pinned base image $ref" >&2
        exit 1
      fi
      echo "  tag   $repo_tag"
    fi
  done
}

if [ "$BUILD" -eq 1 ]; then
  if ! docker buildx version >/dev/null 2>&1; then
    echo "error: docker buildx is required for the bake build" >&2
    exit 1
  fi
  if [ ! -f "$ROOT/$DOCKERFILE" ]; then
    echo "error: missing $DOCKERFILE" >&2
    exit 1
  fi
  write_bake_file "$BAKE_FILE"
  print_summary
  preload_base_images
  log "building ${#SELECTED_SPECS[@]} image(s) in one bake solve (rust_targets=$RUST_TARGETS_ARG, jobs=$JOBS)"
  build_started="$(date +%s)"
  bake_cmd=(docker buildx bake -f "$BAKE_FILE" --load --progress="$PROGRESS")
  if ! "${bake_cmd[@]}"; then
    echo "error: docker buildx bake failed" >&2
    exit 1
  fi
  log "verifying built images"
  for spec in "${SELECTED_SPECS[@]}"; do
    name="${spec%%|*}"
    image="$name:$VERSION"
    if ! image_id="$(docker image inspect --format '{{.Id}}' "$image" 2>/dev/null)"; then
      echo "error: build finished but $image is missing from the local Docker store" >&2
      exit 1
    fi
    echo "built $image ($image_id)"
  done
  log "build finished in $(( $(date +%s) - build_started ))s"
fi

if [ "$SAVE" -eq 1 ]; then
  mkdir -p "$OUT"
  for spec in "${SELECTED_SPECS[@]}"; do
    name="${spec%%|*}"
    archive="$OUT/$name-$VERSION.tar"
    log "saving $name:$VERSION -> $archive"
    docker save "$name:$VERSION" -o "$archive"
    echo "  saved $archive"
  done
fi

if [ "$LOAD" -eq 1 ]; then
  log "loading image archives from $OUT"
  loaded=0
  missing=0
  for spec in "${SELECTED_SPECS[@]}"; do
    name="${spec%%|*}"
    archive="$OUT/$name-$VERSION.tar"
    if [ -f "$archive" ]; then
      echo "loading $archive"
      docker load -i "$archive"
      loaded=$((loaded + 1))
    else
      echo "missing archive $archive" >&2
      missing=$((missing + 1))
    fi
  done
  if [ "$loaded" -eq 0 ]; then
    echo "error: no image archives found for version $VERSION in $OUT" >&2
    exit 1
  fi
  if [ "$missing" -gt 0 ]; then
    echo "warning: $missing selected archive(s) were missing" >&2
  fi
fi

if [ "$PUSH" -eq 1 ]; then
  mkdir -p "$OUT"
  log "pushing ${#SELECTED_SPECS[@]} image(s) to $REGISTRY (parallel=$PUSH_JOBS)"
  push_started="$(date +%s)"
  new_digests="$TMP_DIR/digests.new"
  : >"$new_digests"
  push_one() {
    local name="$1" remote digest
    remote="$REGISTRY/$name:$VERSION"
    docker tag "$name:$VERSION" "$remote"
    docker push "$remote" >/dev/null
    digest="$(docker buildx imagetools inspect "$remote" --format '{{.Manifest.Digest}}' 2>/dev/null || true)"
    if [ -z "$digest" ]; then
      digest="$(docker inspect --format '{{index .RepoDigests 0}}' "$remote" | sed 's/.*@//' || true)"
    fi
    printf '%s=%s\n' "$name" "$digest" >"$TMP_DIR/digest.$name"
    echo "pushed $remote digest=$digest"
  }
  pids=""
  pid_count=0
  push_failed=0
  for spec in "${SELECTED_SPECS[@]}"; do
    name="${spec%%|*}"
    ( push_one "$name" ) &
    pids="$pids $!"
    pid_count=$((pid_count + 1))
    if [ "$pid_count" -ge "$PUSH_JOBS" ]; then
      for pid in $pids; do
        if ! wait "$pid"; then
          push_failed=1
        fi
      done
      pids=""
      pid_count=0
    fi
  done
  if [ -n "$pids" ]; then
    for pid in $pids; do
      if ! wait "$pid"; then
        push_failed=1
      fi
    done
  fi
  if [ "$push_failed" -ne 0 ]; then
    echo "error: one or more image pushes failed" >&2
    exit 1
  fi
  for spec in "${SELECTED_SPECS[@]}"; do
    name="${spec%%|*}"
    if [ ! -f "$TMP_DIR/digest.$name" ]; then
      echo "error: missing digest for $name after push" >&2
      exit 1
    fi
    cat "$TMP_DIR/digest.$name" >>"$new_digests"
  done
  python3 - "$OUT/digests.env" "$new_digests" <<'PY'
import pathlib, sys
env_path, new_path = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
digests = {}
if env_path.exists():
    for line in env_path.read_text().splitlines():
        if '=' in line:
            key, value = line.split('=', 1)
            digests[key] = value
for line in new_path.read_text().splitlines():
    if '=' in line:
        key, value = line.split('=', 1)
        digests[key] = value
env_path.write_text(''.join(f'{key}={value}\n' for key, value in digests.items()))
PY
  log "push finished in $(( $(date +%s) - push_started ))s"
fi

if [ "$PIN" -eq 1 ]; then
  python3 - "$REGISTRY" "$OUT/digests.env" <<'PY'
import pathlib, re, sys
registry, env_path = sys.argv[1], pathlib.Path(sys.argv[2])
digests = {}
if env_path.exists():
    digests = dict(line.strip().split('=', 1) for line in env_path.read_text().splitlines() if '=' in line)
# The terminal is rendered from a TradingTerminal CR, so its digest is not
# consumed by this Deployment patch — it goes into the CR's spec.image.
missing = [n for n in ('matchengine-k8s-control-plane',) if not digests.get(n)]
if missing:
    raise SystemExit('--pin needs pushed digests for: ' + ', '.join(missing) + ' (run with --push first)')
tpl = pathlib.Path('k8s_control_plane/overlays/production/images.patch.yaml.example')
def fill(match):
    image = match.group(1)
    name = image.split('/')[-1]
    digest = digests.get(name, 'REPLACE_ME').removeprefix('sha256:')
    return f'image: {registry}/{image}@sha256:{digest}'
text = re.sub(r'image: REGISTRY/([^@\s]+)@sha256:REPLACE_ME', fill, tpl.read_text())
out = pathlib.Path('k8s_control_plane/overlays/production/images.patch.yaml')
out.write_text(text)
print('wrote', out)
PY
fi
