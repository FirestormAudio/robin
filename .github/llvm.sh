#!/bin/bash
# Installs Clang where the runner has none that is new enough, and names it in ROBIN_TEST_LLVM for the job's later steps.
set -euo pipefail
if [ "$RUNNER_OS" = Windows ]; then
  version=23.1.7
  hash=525654af41500b4ead89a02f1657d23fc1351ffb3950a936155fd19bf77c5322
  name=clang+llvm-$version-x86_64-pc-windows-msvc
  mkdir -p target/llvm && cd target/llvm
  curl -fsSL --retry 3 -o llvm.tar.zst "https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/${name/+/%2B}.tar.zst"
  echo "$hash *llvm.tar.zst" | sha256sum -c -
  # Not its many libraries, which are for writing compilers.
  zstd -dc --long=30 llvm.tar.zst | tar -x --strip-components 1 "$name/bin" "$name/lib/clang"
  rm llvm.tar.zst
  llvm=$(cygpath -m "$PWD")
elif [ "$RUNNER_OS" = macOS ]; then
  brew install llvm lld
  llvm=$(brew --prefix llvm)
elif command -v pacman > /dev/null; then
  pacman -Syu --noconfirm --needed base-devel clang git lld llvm python rustup
  llvm=/usr
else
  export DEBIAN_FRONTEND=noninteractive
  . /etc/os-release
  apt-get install -qy --no-install-recommends curl
  curl -fsSL --retry 3 https://apt.llvm.org/llvm-snapshot.gpg.key -o /etc/apt/trusted.gpg.d/apt.llvm.org.asc
  echo "deb https://apt.llvm.org/$VERSION_CODENAME/ llvm-toolchain-$VERSION_CODENAME-23 main" \
    > /etc/apt/sources.list.d/llvm.list
  apt-get update -q
  apt-get install -qy --no-install-recommends clang-23 lld-23 llvm-23 libclang-rt-23-dev g++-16 gcc libc6-dev \
    python3 rustup
  llvm=/usr/lib/llvm-23
fi
echo "ROBIN_TEST_LLVM=$llvm" >> "$GITHUB_ENV"
"$llvm/bin/clang++" --version
