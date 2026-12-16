This build isn't signed with an Apple Developer ID or notarized, so macOS
blocks it until you remove the quarantine flag. Open the DMG, drag Cove to
Applications, then run once:

```bash
xattr -dr com.apple.quarantine /Applications/Cove.app
```

The `cove` command is inside the app; to put it on your PATH:

```bash
ln -s /Applications/Cove.app/Contents/Helpers/cove /opt/homebrew/bin/cove
```

To get your containers back after a reboot, turn on **Open at login** on the
app's Engine page: Cove then opens in the menu bar at login and starts the
engine (containers with a restart policy start with it). If macOS asks, allow
Cove in System Settings → General → Login Items.

You also need the `docker` command (`brew install docker`). Then:

```bash
export DOCKER_HOST=unix://$HOME/.cove/run/docker.sock
docker run --rm hello-world
```

Needs an Apple silicon Mac with macOS 15 or later. See the
[README](https://github.com/m-akcan/cove#readme) for what works and what
doesn't yet.
