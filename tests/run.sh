#!/bin/bash
# Runs all of Robin's tests, several test programs at a time: tests/run.sh [programs at a time]
set -euo pipefail
cd "$(dirname "$0")/.."
at_once=${1:-5}
cores=$(getconf _NPROCESSORS_ONLN)
export RUST_TEST_THREADS=$(((cores + at_once - 1) / at_once))
# The tests' workspaces are too large for a small /tmp.
export TMPDIR=$PWD/target/tmp
logs=$PWD/target/test-logs
mkdir -p "$TMPDIR" "$logs"
export logs

cargo test --no-run --quiet
run() {
  local name=$1 what=(--test "$1") begun=$SECONDS
  if [ "$name" = lib ]; then what=(--lib); fi
  if cargo test --quiet "${what[@]}" > "$logs/$name.log" 2>&1; then
    echo "ok      $name, $((SECONDS - begun)) s"
  else
    echo "FAILED  $name: see target/test-logs/$name.log"
    grep -A3 'panicked at' "$logs/$name.log" | cut -c1-300 | head -30 || true
    exit 1
  fi
}
export -f run
{ echo lib; basename -s .rs tests/*.rs; } | xargs -P "$at_once" -I{} bash -c 'run {}'
