#!/usr/bin/env bash
# Build dependencies for release binaries, on Ubuntu 24.04: its glibc (2.39)
# is the oldest the prebuilt ONNX Runtime accepts, so what is built here runs
# on every distribution with that glibc or a later one.
# Used by dev/release/Containerfile and by the GitHub workflow.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
apt-get update
apt-get install -y --no-install-recommends \
  ca-certificates curl git file python3 binutils xz-utils \
  build-essential pkg-config cmake perl make clang libclang-dev nasm meson ninja-build \
  libpipewire-0.3-dev libasound2-dev libxkbcommon-dev libwayland-dev
rm -rf /var/lib/apt/lists/*
if ! command -v cargo >/dev/null; then
  curl -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain stable
fi
