#!/bin/sh
# Builds the static aarch64-musl guest agent inside an arm64 Rust container.
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CTX="${SKIFF_BUILD_CONTEXT:-orbstack}"
mkdir -p "$ROOT/guest/out" "$ROOT/.cache/cargo"
docker --context "$CTX" run --rm \
  -v "$ROOT/guest/agent:/src" -v "$ROOT/.cache/cargo:/usr/local/cargo/registry" -v "$ROOT/guest/out:/out" \
  -w /src rust:1-alpine sh -euc '
    cargo build --release --target-dir /tmp/target 2>&1 | grep -vE "^\s+(Compiling|Downloaded|Downloading)" || true
    cp /tmp/target/release/skiff-agent /out/skiff-agent
    ls -la /out/skiff-agent
  '
