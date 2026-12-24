#!/bin/bash
# Fetches Deluge's toolchain, of the version DELUGE_TOOLCHAIN, into target/dbt and tells the job's later steps where it is:
# deluge-toolchain.sh <system>, such as linux-x86_64.tar.gz
set -euo pipefail
ARCHIVE="dbt-toolchain-$DELUGE_TOOLCHAIN-$1"
mkdir -p target/dbt && cd target/dbt
url="https://github.com/SynthstromAudible/dbt-toolchain/releases/download/v$DELUGE_TOOLCHAIN/$ARCHIVE"
curl -fsSL --retry 3 -O "$url" -O "$url.sha256"
test "$(openssl dgst -sha256 "$ARCHIVE" | awk '{print $NF}')" = "$(awk '{print $1}' "$ARCHIVE.sha256")"
case "$ARCHIVE" in
  *.zip) 7z x -bso0 -bsp0 "$ARCHIVE" ;; # it holds Cyrillic names, which tar.exe refuses
  *) tar -xzf "$ARCHIVE" ;;
esac
rm "$ARCHIVE"
folder="$PWD/$(dirname "$(find . -maxdepth 3 -type d -name atfe | head -1)")"
if [ "$RUNNER_OS" = Windows ]; then
  folder="$(cygpath -m "$folder")"
  echo "ROBIN_TEST_LLVM=$folder/atfe" >> "$GITHUB_ENV"
fi
echo "DBT=$folder" >> "$GITHUB_ENV"
