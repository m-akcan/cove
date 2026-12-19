<p align="center">
  <img src="docs/assets/icon.png" width="96" height="96" alt="">
</p>

<h1 align="center">Cove</h1>

<p align="center">
  <b>A small, fast, free Docker engine for Apple silicon Macs, on its own hypervisor.</b><br>
  Real Docker Engine · native Mac app · Kubernetes when you want it · Apache-2.0 OR MIT
</p>

<p align="center">
  <a href="https://m-akcan.github.io/cove/">Website</a> ·
  <a href="#install">Install</a> ·
  <a href="#how-it-compares">How it compares</a> ·
  <a href="#numbers">Numbers</a> ·
  <a href="#limitations">Limitations</a>
</p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/app-terminal-dark.png">
  <img src="docs/assets/app-logs-light.png" alt="Cove.app: containers grouped by compose project, with live logs">
</picture>

Cove runs the real Docker Engine (29.x) in a minimal Linux VM. The VMM that
runs it is written from scratch on Apple's Hypervisor.framework, so every layer,
from the interrupt controller to the file sharing, is tuned for one thing:
costing as little as possible while you aren't looking at it.

* **Starts in about 0.3 s.** `docker` is ready before you've switched windows.
* **Idles at about 240 MB and half a percent of one core** with no containers
  running. Memory the
  containers stop using goes back to macOS, and disk space does too.
* **Your `docker` and `docker compose` work as they are.** It's Docker's own
  engine, not a reimplementation.
* **A Mac app that stays out of the way.** Containers, logs, stats, a terminal
  into any container, and a menu bar item. It uses no CPU in the background.
* **Kubernetes on demand.** `cove k8s on` starts k3s on the same engine, so
  pods run images you just built, with no registry.
* **Made for AI agents too.** `cove mcp` is an MCP server, so Claude Code and
  other agents can run and inspect containers.
* **Free for any use**, including commercial, under Apache-2.0 OR MIT.

> [!NOTE]
> Cove is an unofficial project in early development. Builds aren't signed
> with an Apple Developer ID, and some Docker features are missing (see
> [Limitations](#limitations)).

<p align="center">
  <img src="docs/assets/quickstart.svg" alt="cove start, docker run, docker compose up and curl, in a terminal">
</p>

## Install

You need an Apple silicon Mac with macOS 15 or later.

```bash
curl -fsSL https://m-akcan.github.io/cove/install.sh | sh
docker run --rm hello-world
```

[The script](docs/install.sh) downloads the newest release, checks its
SHA-256, and installs Cove.app and the `cove` command. If you don't have the
`docker` command, or its compose and buildx plugins, it gets them (with
Homebrew if you have it, otherwise Docker's own builds). If no other Docker
engine is set up, it makes `cove` your docker context; otherwise
`docker context use cove` switches, and `docker context use default` switches
back. Run it again to update.

### Updates

Cove asks GitHub for new releases when it starts and about once a day after
that (no account, nothing about your Mac or containers is sent). When there is
one, it says so in the sidebar and the menu bar, and **Install** downloads it,
checks its SHA-256, and restarts Cove with the new version; containers with a
restart policy come back with the engine. Under Engine → Updates you can turn
the check off, or let Cove install updates by itself while no container is
running. A Homebrew install is left to `brew upgrade cove`. This arrives with
the first release after 0.2.0; until then, run the install script again to
update.

### Homebrew

```bash
brew tap m-akcan/cove
brew trust m-akcan/cove     # Homebrew 7 asks you to trust a tap that isn't its own
brew install m-akcan/cove/cove
docker context use cove
```

This installs the app, the `cove` command, and `docker` with compose and
buildx. `brew upgrade cove` stops the engine before replacing the app.

### By hand

Get `Cove-<version>.dmg` from
[Releases](https://github.com/m-akcan/cove/releases) and drag Cove to
Applications. Cove is an unofficial project: the app isn't signed with an
Apple Developer ID or notarized, so a downloaded copy is blocked until you run
this once (the script and Homebrew do it for you):

```bash
xattr -dr com.apple.quarantine /Applications/Cove.app
```

The `cove` command is in `Cove.app/Contents/Helpers`, and `cove context`
creates the `cove` docker context.

### Build from source

Building needs Rust, Swift 6.2 or later (Xcode 26 or its command line tools),
and any Docker engine for the Linux parts: the build uses your current docker
context, or the one named in `COVE_BUILD_CONTEXT`. Cove can build itself.

```bash
git clone https://github.com/m-akcan/cove && cd cove
make guest     # Linux kernel, root filesystem and agent, built in containers
make app       # dist/Cove.app: the app, the engine and the guest
open dist/Cove.app
```

Or without the app:

```bash
make                         # the engine, signed with the hypervisor entitlement
target/release/cove start
```

## How it compares

Measured on an M4 Mac (10 cores, 16 GB) with Cove limited to 2 GB of memory.
Ranges are separate runs; the full method and the busy-Mac runs are under
[Numbers](#numbers). Docker Desktop and Colima weren't measured.

| | Cove | OrbStack |
|---|---|---|
| `docker run --rm alpine true` | **109–122 ms** | 274–278 ms |
| Bind mount, 512 MB read | **3850 MB/s** | 1150–1280 MB/s |
| Bind mount, 512 MB write | **1310 MB/s** | 890–1000 MB/s |
| Container disk write, 512 MB | **1270 MB/s** | 680–950 MB/s |
| Published port, sequential HTTP | **5.7–5.8 ms** | 6.4–6.5 ms |
| Bind mount, create 2000 small files | 250–260 ms | **160 ms** |
| Bind mount, read 2000 small files | 70 ms | **50–59 ms** |
| Bind mount, `rm -rf` 2000 files | 169 ms | **90 ms** |

Cove is faster at starting containers, bulk file I/O and networking, and
slower with many small files over bind mounts.

What you get with each, as of December 2026; check each project's site for
current terms:

| | Cove | OrbStack | Docker Desktop | Colima |
|---|---|---|---|---|
| Price for commercial use | Free | Paid | Paid above 250 employees or $10M revenue | Free |
| Open source | Yes (Apache-2.0 / MIT) | No | No | Yes (MIT) |
| Mac app | Yes | Yes | Yes | No (CLI) |
| Kubernetes | Yes (k3s) | Yes | Yes | Yes (k3s) |
| x86 (amd64) images | Emulated (QEMU, slower) | Yes (Rosetta) | Yes (Rosetta) | Yes |
| Linux machines (not containers) | No | Yes | No | Via Lima |

## Features

### The app

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/assets/app-engine-dark.png">
  <img src="docs/assets/app-engine-light.png" alt="Cove.app engine page: memory on the Mac, guest memory, memory returned to macOS">
</picture>

A native SwiftUI app (`make app`):

* containers grouped by compose project, each with its project's logo
  (Postgres, Redis, nginx and about 150 more), a running/stopped filter,
  health badges, live logs, stats, info, and a terminal into the container
  (no docker CLI needed);
* images and volumes: sort images by name, size or age, pull an image (arm64,
  or amd64 under emulation) with progress, or build one from a folder with a
  Dockerfile (`docker build` runs in Terminal);
* an engine page with the memory Activity Monitor shows, memory handed back
  to macOS, and the resource limits;
* a menu bar item with the engine state and running containers;
* update notices, and a one-click install of a new version (see
  [Updates](#updates));
* start-up settings on the engine page: the engine starts when the app opens
  (on by default), and with **Open at login** on, Cove opens at login in the
  menu bar only, so containers with a restart policy come back after a reboot.

It follows Docker's event stream instead of polling, streams logs and stats
only for the open tab, and polls engine numbers only while a window or the
menu is visible.

| | app CPU per minute | engine CPU per minute | app memory |
|---|---|---|---|
| no app | — | 0.74–0.78 s | — |
| window in front | 0.05 s | 0.87–0.88 s | 37–52 MB |
| app in background | 0.00 s | 0.59–0.61 s | |

(One engine session at 2 GB with nginx and redis running; each figure is two
60 s samples, with noise of about ±0.15 s.)

### Kubernetes

<p align="center">
  <img src="docs/assets/kubernetes.svg" alt="cove k8s on, docker build, kubectl create and expose, curl to a LoadBalancer on localhost">
</p>

```bash
cove k8s on        # first time: downloads k3s (74 MB) and checks its SHA-256
kubectl --context cove get pods -A
cove k8s off       # stops it and removes its containers; the cluster is kept
```

`cove k8s on` (or the switch on the app's engine page) runs a one-node
[k3s](https://k3s.io) cluster on Cove's own Docker engine.

* Pods can use images you built with `docker build`, with no registry. Use
  `imagePullPolicy: IfNotPresent` or `Never`.
* The API server is on `127.0.0.1:6443`, or on a free port from 16443 if
  something else has 6443; the kubeconfig says which. LoadBalancer services are published
  on the Mac like `docker run -p` ports, on all network interfaces.
* Cove adds a `cove` context to `~/.kube/config` and keeps your old file as
  `~/.kube/config.before-cove`. Your current context changes only if you had
  none. The cluster's own kubeconfig is `~/.cove/kubeconfig`.
* The kubelet never deletes Docker images: its image garbage collection and
  disk-pressure eviction are off, since the images are yours too.
* Pods show up in `docker ps`, and in the app grouped by namespace.

It costs real resources while on, so it's off by default and costs nothing
when off. At 2 GB with two small pods on a busy Mac, it used about 850 MiB
more memory and 12–14 s of CPU per minute (about a fifth of one core).

### AI agents

`cove mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server. Agents can list containers and images, read logs, inspect, run, exec
into, start, stop and remove containers.

```bash
claude mcp add cove -- cove mcp      # Claude Code; other MCP clients take the same command
```

`exec` and `remove_container` are marked destructive. That is only a hint:
whether a client asks before running them depends on the client.

### Fast disk

`cove start --fast-disk` makes container starts 20–35% faster: a `docker run`
makes about 84 disk flushes, and this lets macOS skip the write-ordering
barrier on each. The cost: if the Mac loses power suddenly (not a crash or a
restart), Docker's disk in Cove can be damaged, volumes included. It's off by
default.

## Numbers

Measured on an M4 (10 cores, 16 GB) running macOS 27.2, with Cove at
`--memory 2048` (the default is 4096) and all host cores.

| | Cove |
|---|---|
| Cold start to `docker` ready | 0.3 s |
| Idle memory (Activity Monitor, Docker running, no containers) | ~236 MiB at `--memory 2048`, ~343 MiB at 4096 |
| Idle CPU | ~0.5% of one core (0.3–0.45 s per minute) |
| Data disk on the Mac after boot and 2 image pulls | 250 MiB (sparse) |

`make bench ENGINE=cove|orbstack` (`bench/run.sh`) gives the comparison above.
OrbStack figures are from two runs. Cove figures are from one run on an
otherwise quiet Mac; the `docker run` range adds a 12-run median. Six later
runs with the Mac busy (load average about 4) were slower in every row:
`docker run` 131–148 ms, small files up to 360/140/280 ms, bind read
3480–3760 MB/s. The HTTP row is mostly `curl` start-up: the same loop against
a server on the Mac itself took 8.4 ms per request at that load. OrbStack was
running with 7 unrelated containers, so its idle figures aren't a fair
baseline and are left out.

After a burst like the benchmark, the engine's memory settles to 310 MiB within
4 minutes.

## How it works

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
    anonymous memory (`hv_vm_unmap` + `MAP_FIXED` + `hv_vm_map`), so the
    accounting is honest, unlike `MADV_FREE_REUSABLE`.
  * The agent drops cold page cache 10 s after boot, then whenever the VM is
    idle.
  * macOS charges a page twice once both the guest and virtio DMA have
    touched it. A gated `mprotect` cycle drops the host-side half: vCPUs are
    paused and device threads drained, so it takes under 1 ms
    (`crates/vmm/examples/memprobe.rs`).
* **Networking without a NIC.** Container TCP and DNS are proxied over vsock,
  and macOS makes the outbound connections. That makes it VPN-friendly, and
  `host.docker.internal` works. UDP and ping reach a TUN device that the guest
  agent reads; each flow is relayed to a macOS socket and closed when idle.
  Published TCP and UDP ports follow Docker's event stream.
* **File change events.** The Mac watches the folders running containers
  bind-mount (FSEvents, leaving out Cove's own writes) and the guest turns
  each change into an inotify event, without touching the Mac file.
* **File sharing.** virtio-fs addresses macOS files through volfs
  (`/.vol/<dev>/<ino>`), so there are no path tables and renames are free. It
  uses FUSE no-open mode with a bounded per-inode fd cache, zero-copy
  `preadv`/`pwritev`, adaptive queue polling and negative dentry caching.
  `/Users`, `/Volumes` and `/private` appear at the same paths in the VM.

## Limitations

* **x86 (amd64) images run under emulation.** Rosetta for Linux only works with
  Virtualization.framework VMs, and Cove has its own VMM, so amd64 programs
  run through QEMU user-mode emulation. CPU-heavy work is about 20 times
  slower than native (a Python loop and SHA-256: 3.4 s against 0.16 s), and
  some programs crash (SQL Server does). Use arm64 images where they exist.
* **No IPv6 destinations.** TCP, UDP, DNS and ping work over IPv4. macOS
  limits a UDP datagram the Mac sends to 9216 bytes, so larger ones are lost.
* **Bind-mount ownership is synthetic.** Files appear owned by the most recent
  non-root user that touched the mount (or root). `chown` does nothing; macOS
  still enforces access as your user. Two different non-root users writing at
  the same moment can see brief permission errors.
* **File watchers see edits made on the Mac as modify events only.** A file
  created on the Mac shows up as a modify event for it, and a deleted one as a
  change to its folder, not as create or delete events.
* Many small files over bind mounts are slower than OrbStack (see above).
* macOS 15 or later (for the in-kernel interrupt controller).
* No local domains or HTTPS for containers. The app pulls public images;
  private ones need `docker login` and `docker pull`.
* Kubernetes pod and service IPs aren't reachable from the Mac (use
  LoadBalancer services or `kubectl port-forward`).

## Development

[docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) covers releases, debugging
switches and the guest kernel's options.

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT](LICENSE-MIT), at your option.

The app shows project logos on container and image tiles, drawn from
[Simple Icons](https://simpleicons.org) (CC0). Each logo is a trademark of its
owner and only identifies the software a container runs; Cove isn't affiliated
with or endorsed by any of them. Sources and per-logo licences are in
[packaging/licenses/Logos.txt](packaging/licenses/Logos.txt).
