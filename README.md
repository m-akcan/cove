# Cove

A tiny, fast, free Docker engine for Apple silicon Macs, built on its own VMM.

Cove runs the real Docker Engine (29.x) in a minimal Linux VM. The VMM is
written from scratch on Hypervisor.framework, so every layer can be tuned for
idle cost. It's free for commercial use under Apache-2.0 OR MIT.

## Install

Needs an Apple silicon Mac with macOS 15 or later.

* **Homebrew:** `brew install --cask m-akcan/cove/cove`. This installs
  Cove.app and the `cove` command.
* **Download:** open `Cove-<version>.dmg` from the
  [releases](https://github.com/m-akcan/cove/releases) and drag Cove to
  Applications. The `cove` command is inside the app at
  `Cove.app/Contents/Helpers/cove`; link it into your PATH if you want it.

Cove runs Docker's engine but doesn't include the `docker` command. If you
don't have it, run `brew install docker`. Then either
`export DOCKER_HOST=unix://$HOME/.cove/run/docker.sock` or run `cove context`
and use `docker --context cove`. Your current docker context isn't changed.

There are no releases yet: the repository is private, and releases need the
signing setup below.

## Build from source

Needs Rust, Xcode's command line tools, and a working Docker (any) to build
the Linux side. `COVE_BUILD_CONTEXT` names its docker context (default
`orbstack`).

```bash
make guest   # kernel + rootfs + agent (builds in containers)
make         # host binary, signed with the hypervisor entitlement
target/release/cove start
target/release/cove context        # creates the `cove` docker context (doesn't switch to it)
docker --context cove run --rm hello-world
```

`cove start --fast-disk` makes container starts 20–35% faster: a `docker run`
makes about 84 disk flushes, and this option lets macOS skip the write-ordering
barrier on each. The cost: if the Mac loses power suddenly (not a crash or a
restart), Docker's disk in Cove can be damaged, including volumes. It is off by
default, and `cove status` shows when it is on.

## The app

```bash
make app            # dist/Cove.app: SwiftUI app + engine + guest (no Xcode; first build fetches SwiftTerm)
open dist/Cove.app
```

A native SwiftUI window shows containers grouped by compose project, with
live logs, stats, a terminal and info. The terminal opens a shell in the
container through the Docker API (no docker CLI needed), using
[SwiftTerm](https://github.com/migueldeicaza/SwiftTerm) for emulation. It also lists images and volumes, and an engine
page has memory numbers and resource limits. A menu bar item shows engine
state and running containers. The app talks only to Cove's own socket and
never changes your docker context. Quitting the app leaves the engine
running.

Idle cost, measured in one engine session at 2 GB with two compose
containers (nginx, redis) running. Each figure is two 60 s samples; sample
noise is about ±0.15 s.

| | app CPU / min | engine CPU / min | app memory |
|---|---|---|---|
| no app | — | 0.74–0.78 s | — |
| window in front | 0.05 s | 0.87–0.88 s | 37–52 MB |
| app in background | 0.00 s | 0.59–0.61 s | |

The container list updates from the Docker events stream.
Engine numbers are polled only while a window or the menu is visible.
Logs and stats stream only for the open tab.

## Releases

`make release` builds `dist/Cove-<version>.dmg`. The app inside is signed with
a Developer ID, notarized by Apple and stapled, so it opens on any Mac without
warnings. It also writes the DMG's SHA-256 and a filled-in Homebrew cask,
`dist/cove.rb`. It needs:

* a "Developer ID Application" certificate in your keychain (Apple Developer
  Program), or its name in `COVE_SIGN_IDENTITY` if you have several;
* notarization credentials: a profile saved with
  `xcrun notarytool store-credentials <name>`, passed as `COVE_NOTARY_PROFILE`.

`COVE_SIGN_IDENTITY=- make release` builds the same DMG signed for your Mac
only. That's useful for testing the steps, but on other Macs Gatekeeper
blocks it (and kills the `cove` command if Homebrew installed it).

Pushing a `v<version>` tag runs `.github/workflows/release.yml`:

1. It builds the guest on an arm64 Linux runner and the app on a macOS
   runner.
2. With the signing secrets listed at the top of that file, it signs,
   notarizes and creates a draft GitHub release to check and publish.
   Without them it keeps an unsigned test DMG as a workflow artifact.

The Homebrew tap is a separate public repository, `m-akcan/homebrew-cove`,
with the release's `cove.rb` at `Casks/cove.rb`. Both releases and the tap
need the repositories to be public.

## AI agents

`cove mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server on stdin/stdout. It lets an agent list containers and images, read
logs, inspect, run, exec into, start, stop and remove containers on Cove. It
talks to Cove's socket directly and leaves your docker context alone.
`exec` and `remove_container` are marked destructive. That is only a hint:
whether a client asks before running them depends on the client and its settings.

```bash
claude mcp add cove -- "$PWD/target/release/cove" mcp      # Claude Code
```

Other MCP clients take the same command: `cove mcp`.

## Kubernetes

```bash
cove k8s on        # first time: downloads k3s (74 MB) and checks its sha256
kubectl --context cove get pods -A
cove k8s off       # stops it and removes its containers; the cluster is kept
```

`cove k8s on` runs a one-node [k3s](https://k3s.io) cluster on Cove's own
Docker engine, so pods can use images you built with `docker build`, with no
registry (use `imagePullPolicy: IfNotPresent` or `Never`). The API server is on
`127.0.0.1:6443`. LoadBalancer services are published on the Mac like
`docker run -p` ports: on localhost and on your Mac's other network
interfaces. The engine page in the app has the same switch.

* It stays on across engine restarts until you turn it off.
* The cluster's kubeconfig is `~/.cove/kubeconfig`. Cove also adds a `cove`
  context to `~/.kube/config` (with `kubectl`; the old file is kept as
  `~/.kube/config.before-cove`). Your current context changes only if you had
  none. If you set `KUBECONFIG`, add `~/.cove/kubeconfig` to it.
* The kubelet never deletes Docker images: its image garbage collection and
  disk-pressure eviction are off, since the images are yours too.
* Pod containers show up in `docker ps` and in the app, grouped by namespace.
* It costs real resources while on, so it's off by default and costs
  nothing when off. Measured at 2 GB with two small app pods on a busy Mac
  (load average 2–5):
  * Memory on the Mac (Activity Monitor): 1165 MiB with Kubernetes on,
    315 MiB with it off, so about 850 MiB more. One measurement each.
  * Engine CPU: 11.7–13.7 s per minute in five measurements (about a fifth of
    one core), against 0.6 s with Kubernetes off (one measurement).
  * Inside the VM, k3s, dockerd and containerd each take about a third of
    that CPU; dockerd and containerd answer the kubelet's once-a-second
    container checks. Turning off k3s's network-policy, Helm and cloud
    controllers, or limiting it to 2 Go threads, didn't measurably help.

## Numbers

These were measured on an M4 (10 cores, 16 GB) running macOS 27.2, with Cove at
`--memory 2048` (the default is 4096) and all host cores. OrbStack ran alongside, carrying the user's
own 7 containers, so its idle figures are not a baseline and are left out.

| | Cove |
|---|---|
| Cold start to `docker` ready | 0.3 s (0.77 s before the HZ=1000 kernel) |
| Idle memory (Activity Monitor / `phys_footprint`, Docker running, 0 containers) | ~236 MiB at `--memory 2048`, ~343 MiB at the default 4096 |
| Idle CPU | ~0.5% of one core (0.3–0.45 s per minute) |
| Data disk on the Mac after boot plus 2 image pulls | 250 MiB (sparse, TRIM-backed) |

`make bench ENGINE=cove|orbstack` (`bench/run.sh`) reports medians and
throughput. OrbStack figures cover two runs. Cove figures are from one run on an otherwise quiet Mac after the HZ=1000
kernel; the `docker run` range adds a 12-run median. Six later runs with the
Mac busy (load average about 4) were slower in every row: `docker run`
131–148 ms, small files up to 360/140/280 ms, bind read 3480–3760 MB/s.
The HTTP row is mostly `curl` start-up: the same loop against a server on
the Mac itself took 8.4 ms per request at that load.

| | Cove | OrbStack |
|---|---|---|
| `docker run --rm alpine true` | 109–122 ms | 274–278 ms |
| Bind mount, 512 MB write | 1310 MB/s | 890–1000 MB/s |
| Bind mount, 512 MB read | 3850 MB/s | 1150–1280 MB/s |
| Bind mount, create 2000 small files | 250–260 ms | 160 ms |
| Bind mount, read 2000 small files | 70 ms | 50–59 ms |
| Bind mount, `rm -rf` 2000 files | 169 ms | 90 ms |
| Container disk write, 512 MB | 1270 MB/s | 680–950 MB/s |
| Published port, sequential HTTP (curl from macOS) | 5.7–5.8 ms/req | 6.4–6.5 ms/req |

Cove is ahead on container start, bulk I/O and networking, and behind on
small-file metadata over bind mounts.

After a burst (the benchmark above), the engine's memory settles to 310 MiB
within 4 minutes; before the free-memory changes it held 441 MiB. Docker Desktop and Colima were not
measured.

## Architecture

```
macOS                                         Linux guest (7.3.9, built-in only)
┌──────────────────────────────┐              ┌───────────────────────────────┐
│ cove (one process)           │              │ cove-agent (PID 1)            │
│  VMM: HVF + in-kernel GICv3  │  virtio-mmio │  mounts, zram, tuning         │
│  ├ virtio-blk  (EROFS root,  │◄────────────►│  dockerd + containerd + crun  │
│  │   sparse ext4 data disk)  │              │  TCP/DNS proxy (nftables)     │
│  ├ virtio-fs   (/Users ...)  │              │  docker.sock ↔ vsock bridge   │
│  ├ virtio-vsock (all I/O)    │              │  idle page-cache reclaim      │
│  ├ virtio-balloon (free page │              └───────────────────────────────┘
│  │   reporting)              │
│  └ virtio-rng                │
│  docker.sock, ports, DNS     │
└──────────────────────────────┘
```

* **Idle costs nothing.** With the in-kernel GIC, WFI and the virtual timer
  never leave the macOS kernel. The agent, port forwarder and reaper sleep
  until there is work. Guest housekeeping is stretched out (`stat_interval`,
  power-efficient workqueues, NO_HZ).
* **Disk space goes back to macOS.** The data disk is a sparse file.
  DISCARD/WRITE_ZEROES punch APFS holes, and the guest filesystem uses a
  small journal with no reserved blocks.
* **Memory goes back to macOS.**
  * Free page reporting returns freed guest blocks by remapping fresh
    anonymous memory (`hv_vm_unmap` + `MAP_FIXED` + `hv_vm_map`). The
    accounting is honest, unlike `MADV_FREE_REUSABLE`.
  * The agent drops cold page cache 10 s after boot, then whenever the VM is
    idle.
  * macOS charges a page twice once both the guest and virtio DMA have
    touched it. A gated `mprotect` cycle drops the host-side half: vCPUs are
    paused and device threads drained, so it takes under 1 ms. The
    experiment is in `crates/vmm/examples/memprobe.rs`.
* **Networking without a NIC.**
  * Container TCP and DNS are transparently proxied over vsock, and macOS
    makes the outbound connections. That makes it VPN-friendly, and
    `host.docker.internal` works.
  * Published ports follow the Docker events stream.
* **File sharing.** virtio-fs addresses macOS files through volfs
  (`/.vol/<dev>/<ino>`), so there are no path tables and renames are free.
  It uses FUSE no-open mode with a bounded per-inode fd cache, zero-copy
  `preadv`/`pwritev`, adaptive queue polling, and negative dentry caching.
  `/Users`, `/Volumes` and `/private` appear at the same paths in the VM.

## Limitations (today)

* **x86 images are not supported.** Rosetta for Linux works only with
  Virtualization.framework VMs, and Cove uses its own Hypervisor.framework VMM.
  qemu-user binfmt emulation is the planned (slow) fallback.
* **Networking is TCP plus DNS, IPv4 only.**
  * No ICMP: `ping` fails.
  * No UDP other than DNS: neither outbound UDP nor `-p …/udp` works.
  * No IPv6 destinations (AAAA lookups do resolve).
* **Bind-mount ownership is synthetic.**
  * Files appear owned by the most recent non-root user that accessed the
    mount, or by root if none has.
  * `chown` is a no-op. macOS still enforces real access as your user.
  * Two different non-root users writing to bind mounts at the same moment
    can see brief permission errors.
* **No inotify for edits made on the Mac.** Containers see changes within
  about 1 s, but file watchers inside containers need polling mode.
* Small-file metadata over bind mounts is slower than OrbStack's (see above).
* Requires macOS 15+ for the in-kernel GIC.
* The app has no image pull/build UI and no local domains or HTTPS.
* Kubernetes: pod and service IPs aren't reachable from the Mac (use
  LoadBalancer services or `kubectl port-forward`). Port 6443 on the Mac
  must be free; what happens when another cluster holds it is untested.
* Known TODO: vsock RX scheduling isn't round-robin yet, so one very busy
  connection can delay others.

## Debugging

`COVE_KERNEL_ARGS="cpuidle_haltpoll.force=1"` turns on guest halt polling
(an arm64 port of Linux's cpuidle-haltpoll, `guest/kernel/0001-arm64-haltpoll.patch`):
vCPUs spin briefly before halting. In three runs with the Mac busy (load
average 5 to 8), small-file work over bind mounts was about 25% faster in two
and twice as slow in the third; idle CPU rose about 40% and `docker run` got
slower. It is off by default. It has not been measured on an idle Mac.

`cove exec <cmd>` runs a shell command in the VM. `cove ledger` dumps memory
accounting. `COVE_LOG=debug` turns on debug logging. `COVE_TRACE_MEM=1`
traces footprint during boot.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT](LICENSE-MIT), at your option.
