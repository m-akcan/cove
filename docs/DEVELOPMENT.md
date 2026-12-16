# Developing Cove

## Layout

* `crates/vmm`: the virtual machine monitor (Hypervisor.framework, virtio devices).
* `crates/cove`: the `cove` command and engine daemon (ports, DNS, MCP, Kubernetes).
* `guest/`: the Linux kernel config and patches, the root filesystem, and
  `cove-agent`, which runs as PID 1 in the VM.
* `app/`: the SwiftUI app (Swift Package Manager, no Xcode project).
* `bench/`: `make bench ENGINE=cove|orbstack`.
* `docs/`: the website (GitHub Pages) and its assets.

## Building

`make guest` builds the kernel, agent and root filesystem in containers, with
your current docker context or the one named by `COVE_BUILD_CONTEXT`. Cove can
build its own guest: on an M4 with Cove at 2 GB that took 4 minutes.

## Releases

`make release` builds `dist/Cove-<version>.dmg`, its SHA-256, and a filled-in
Homebrew cask (`dist/cove.rb`). With a "Developer ID Application" certificate
in the keychain and notarization credentials
(`xcrun notarytool store-credentials <name>`, passed as `COVE_NOTARY_PROFILE`),
the app is signed, notarized by Apple and stapled. `COVE_SIGN_IDENTITY=-`
builds an unsigned DMG instead.

Pushing a `v<version>` tag runs `.github/workflows/release.yml`. It builds the
guest on an arm64 Linux runner and the app on a macOS runner. With the signing
secrets listed at the top of that file, it signs, notarizes and creates a draft
GitHub release to check and publish. Without them, it builds an unsigned DMG
and creates a draft prerelease whose notes
(`packaging/unsigned-release-notes.md`) explain how to open it.

## Debugging

* `cove exec <cmd>` runs a shell command in the VM.
* `cove ledger` dumps memory accounting.
* `COVE_LOG=debug` turns on debug logging; `COVE_TRACE_MEM=1` traces memory
  during boot.
* `COVE_KERNEL_ARGS="cpuidle_haltpoll.force=1"` turns on guest halt polling
  (an arm64 port of Linux's cpuidle-haltpoll,
  `guest/kernel/0001-arm64-haltpoll.patch`): vCPUs spin briefly before
  halting. In three runs with the Mac busy (load average 5 to 8), small-file
  work over bind mounts was about 25% faster in two and twice as slow in the
  third; idle CPU rose about 40% and `docker run` got slower. It's off by
  default and hasn't been measured on an idle Mac.

## Recording the demos

The terminal animations in `docs/assets/*.svg` are real recordings:
`asciinema rec` of a scripted session, converted with
`python3 docs/tools/cast2svg.py demo.cast docs/assets/demo.svg`. App
screenshots come from the app's snapshot mode:
`Cove --snapshot <dir> --live [--dark] [--select <container>]`.
