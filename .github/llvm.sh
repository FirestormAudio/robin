#!/bin/bash
# Installs Clang where the runner has none that is new enough, and names it in ROBIN_TEST_LLVM for the job's later steps.
set -euo pipefail
if [ "$RUNNER_OS" = Windows ]; then
  # Arm's, whose default target is not Microsoft's. LLVM's own is, and Robin does not build for that.
  version=23.1.0
  hash=f1aec4fd8ae5c74186c00f620a8c1eea9d03d4d51db2eba5bcd4e707b4c19fe7
  name=ATfE-$version-Windows-x86_64
  mkdir -p target/llvm && cd target/llvm
  curl -fsSL --retry 3 -O "https://github.com/arm/arm-toolchain/releases/download/release-$version-ATfE/$name.zip"
  echo "$hash *$name.zip" | sha256sum -c -
  7z x -bso0 -bsp0 "$name.zip" -xr'!clang-runtimes' -xr'!docs'
  if [ -d "$name" ]; then cd "$name"; fi
  llvm=$(cygpath -m "$PWD")
elif [ "$RUNNER_OS" = macOS ]; then
  brew install llvm lld
  llvm=$(brew --prefix llvm)
elif command -v pacman > /dev/null; then
  # With GCC, for the machine itself and for Arm's boards.
  pacman -Syu --noconfirm --needed base-devel arm-none-eabi-gcc arm-none-eabi-newlib clang git lld llvm python rustup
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
