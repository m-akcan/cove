#!/bin/sh
# Builds the Cove guest kernel inside an arm64 Linux container.
# Usage (from repo root): guest/kernel/build.sh
set -eu
KVER="${KVER:-7.3.9}"
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
CTX="${COVE_BUILD_CONTEXT:-orbstack}"
mkdir -p "$ROOT/guest/out" "$ROOT/.cache"
docker --context "$CTX" run --rm \
  -v "$ROOT/guest/kernel:/cfg:ro" -v "$ROOT/guest/out:/out" -v "$ROOT/.cache:/cache" \
  -e KVER="$KVER" alpine:3.25 sh -euc '
    apk add --no-cache build-base flex bison bc elfutils-dev openssl-dev perl linux-headers xz diffutils findutils >/dev/null
    cd /cache
    [ -f linux-$KVER.tar.xz ] || wget -q https://cdn.kernel.org/pub/linux/kernel/v${KVER%%.*}.x/linux-$KVER.tar.xz
    rm -rf /tmp/linux && mkdir /tmp/linux && tar -xJf linux-$KVER.tar.xz -C /tmp/linux --strip-components=1
    cd /tmp/linux
    for p in /cfg/*.patch; do [ -f "$p" ] && patch -s -p1 < "$p"; done
    KCONFIG_ALLCONFIG=/cfg/cove.config make -s allnoconfig
    # report any requested option that did not stick
    grep -E "^CONFIG_" /cfg/cove.config | while IFS== read k v; do
      if [ "$v" = n ]; then grep -q "^$k=" .config && echo "MISMATCH $k wanted n"; else
      grep -qx "$k=$v" .config || echo "MISMATCH $k wanted $v got $(grep "^$k=" .config || echo unset)"; fi
    done > /out/kconfig-mismatch.txt || true
    make -s -j"$(nproc)" Image
    cp arch/arm64/boot/Image /out/Image
    cp .config /out/kernel.config
    ls -la /out/Image
  '
