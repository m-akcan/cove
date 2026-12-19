Already on Cove 0.3.0 or later? Cove shows this update in its sidebar and
menu bar; click **Install** (or use Engine → Updates → Check Now). Otherwise,
install or update with:

```bash
curl -fsSL https://m-akcan.github.io/cove/install.sh | sh
```

or with Homebrew:

```bash
brew tap m-akcan/cove && brew trust m-akcan/cove
brew install m-akcan/cove/cove
```

To install the DMG by hand: this build isn't signed with an Apple Developer ID
or notarized, so after dragging Cove to Applications, run once:

```bash
xattr -dr com.apple.quarantine /Applications/Cove.app
```

To get your containers back after a reboot, turn on **Open at login** on the
app's Engine page: Cove then opens in the menu bar at login and starts the
engine (containers with a restart policy start with it). If macOS asks, allow
Cove in System Settings → General → Login Items.

Needs an Apple silicon Mac with macOS 15 or later. See the
[README](https://github.com/m-akcan/cove#readme) for what works and what
doesn't yet.
