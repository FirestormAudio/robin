#!/bin/bash
# Prepares Ubuntu 26.04 for Deluge's builds: Clang, the cross compiler for the device's processor, and an emulator.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
CLANG=23 GCC=16
apt-get update -q
apt-get install -qy --no-install-recommends ca-certificates curl
curl -fsSL --retry 3 https://apt.llvm.org/llvm-snapshot.gpg.key -o /etc/apt/trusted.gpg.d/apt.llvm.org.asc
. /etc/os-release
echo "deb https://apt.llvm.org/$VERSION_CODENAME/ llvm-toolchain-$VERSION_CODENAME-$CLANG main" \
  > /etc/apt/sources.list.d/llvm.list
apt-get update -q
apt-get install -qy --no-install-recommends clang-$CLANG lld-$CLANG llvm-$CLANG libclang-rt-$CLANG-dev \
  g++-$GCC g++-$GCC-arm-linux-gnueabihf qemu-user cmake ninja-build git gcc libc6-dev openssl \
  python3 python3-numpy python3-yaml rustup
ln -sf "/usr/bin/arm-linux-gnueabihf-gcc-$GCC" /usr/bin/arm-linux-gnueabihf-gcc
ln -sf "/usr/bin/arm-linux-gnueabihf-g++-$GCC" /usr/bin/arm-linux-gnueabihf-g++
git config --global --add safe.directory '*'
