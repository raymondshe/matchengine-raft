#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../../.." && pwd)"
cd "$ROOT"

CASE_ID="API-SMOKE-01"
export API_TEST_RUN_ID="${API_TEST_RUN_ID:-$(date +%s)-$$}"
exec cargo run --quiet --locked --release --manifest-path tests/api/Cargo.toml -- --case "$CASE_ID" "$@"
