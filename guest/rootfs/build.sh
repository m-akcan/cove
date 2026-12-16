#!/bin/sh
# Builds the read-only EROFS root filesystem for the Cove VM.
set -eu
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
[ -f "$ROOT/guest/out/cove-agent" ] || "$ROOT/guest/agent/build.sh"
docker ${COVE_BUILD_CONTEXT:+--context "$COVE_BUILD_CONTEXT"} run --rm \
  -v "$ROOT/guest/rootfs:/cfg:ro" -v "$ROOT/guest/out:/out" alpine:3.25 sh -euc '
    apk add --no-cache erofs-utils >/dev/null
    mkdir /rootfs
    apk add --quiet --root /rootfs --initdb --keys-dir /etc/apk/keys \
      --repositories-file /etc/apk/repositories --no-cache \
      alpine-baselayout busybox busybox-binsh musl ca-certificates \
      docker-engine containerd crun runc tini-static \
      iptables ip6tables nftables e2fsprogs \
      qemu-x86_64 \
      socat  # kubectl port-forward, when Kubernetes is on
    install -m 0755 /out/cove-agent /rootfs/sbin/cove-agent
    mkdir -p /rootfs/etc/docker /rootfs/Users /rootfs/Volumes /rootfs/private /rootfs/mnt/mac /rootfs/opt
    install -m 0644 /cfg/daemon.json /rootfs/etc/docker/daemon.json
    ls -la /rootfs/usr/bin/docker-init /rootfs/sbin/tini-static 2>&1 || true; [ -e /rootfs/usr/bin/docker-init ] || ln -sf /sbin/tini-static /rootfs/usr/bin/docker-init
    # name-version, origin and license of every package, shipped in the app
    apk list --installed --root /rootfs 2>/dev/null | sed "s/ \[installed\]//" | sort > /out/packages.txt
    rm -rf /rootfs/var/cache/apk/* /rootfs/usr/share/man /rootfs/usr/share/doc
    # a new file renamed over the old one: an engine running from this
    # folder keeps reading its own copy instead of blocks changing under it
    mkfs.erofs --quiet -zlz4hc /out/rootfs.erofs.new /rootfs
    mv /out/rootfs.erofs.new /out/rootfs.erofs
    du -sh /rootfs; ls -la /out/rootfs.erofs
    /rootfs/usr/bin/dockerd --version 2>/dev/null || chroot /rootfs /usr/bin/dockerd --version
  '
