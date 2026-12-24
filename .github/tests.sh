#!/bin/bash
# Runs one part of Robin's tests, so that several jobs can share them: tests.sh <part> <parts>
set -euo pipefail
part=$1 parts=$2 n=0 args=()
if [ "$part" = 1 ]; then args=(--lib --bins); fi
for file in tests/*.rs; do
  n=$((n + 1))
  if [ $((n % parts + 1)) = "$part" ]; then args+=(--test "$(basename "$file" .rs)"); fi
done
echo "cargo test ${args[*]}"
cargo test --no-fail-fast "${args[@]}"
