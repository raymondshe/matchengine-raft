#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

MODE="${1:-all}"
case "$MODE" in
  all) PATTERN="tests/api/cases/*/*/run.sh" ;;
  contract)
    exec cargo run --quiet --locked --release --manifest-path tests/api/Cargo.toml -- --check-contract
    ;;
  foundation|smoke|spot|perp|delivery|options|cross_product)
    PATTERN="tests/api/cases/$MODE/*/run.sh"
    ;;
  *)
    echo "usage: $0 [all|foundation|smoke|spot|perp|delivery|options|cross_product|contract]" >&2
    exit 2
    ;;
esac

RUN_BASE="${API_TEST_RUN_ID:-$(date +%s)-$$}"
FOUND=0
for run_sh in $PATTERN; do
  [ -x "$run_sh" ] || continue
  case_dir="$(dirname "$run_sh")"
  case_name="$(basename "$case_dir")"
  echo "==> $case_name"
  API_TEST_RUN_ID="$RUN_BASE-$case_name" "$run_sh"
  FOUND=1
done
[ "$FOUND" -eq 1 ] || { echo "no cases found for mode $MODE" >&2; exit 1; }
