import AppKit
import CryptoKit
@preconcurrency import UserNotifications

/// New Cove releases from GitHub.
///
/// Checking: once at launch, then whenever the window or the menu shows or
/// the Mac wakes and a day has passed since the last look. No timer runs.
///
/// Installing: download the release's DMG, check its SHA-256 against the
/// release's .sha256 file (what install.sh does), copy Cove.app out of it,
/// stop the engine, quit, and let a small script swap the app bundles and
/// open Cove again. The old app is kept in ~/.cove/updates/previous.
@MainActor
final class Updater: ObservableObject {
    struct Release: Equatable, Sendable {
        var version: String
        var page: URL
        var dmg: URL
        var checksum: URL
    }

    enum Phase: Equatable {
        case idle
        case checking
        case upToDate
        case available
        case downloading(Double)
        case installing
        case failed(String)
    }

    @Published private(set) var phase: Phase = .idle
    @Published private(set) var release: Release?
    /// The sidebar card was closed: hide it until the next version.
    @Published var dismissed = false

    private(set) var currentVersion = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "0"
    weak var model: AppModel?
    private var staged: (version: String, app: URL)?
    /// An automatic install waits for the container list to load.
    private var autoInstallPending = false
    private var observers: [NSObjectProtocol] = []

    static let repo = "m-akcan/cove"
    /// COVE_UPDATE_FEED points at another releases list (tests use a file:// one).
    private let feedOverride = ProcessInfo.processInfo.environment["COVE_UPDATE_FEED"].flatMap(URL.init(string:))
    private var feed: URL { feedOverride ?? URL(string: "https://api.github.com/repos/\(Self.repo)/releases?per_page=10")! }

    /// Only a real Cove.app updates itself: not `swift run`, not snapshot mode.
    let enabled: Bool

    init(enabled: Bool) {
        self.enabled = enabled && LoginItem.isAppBundle
    }

    // MARK: where things are

    static var updatesDir: URL { CovePaths.home.appendingPathComponent("updates") }
    private var appURL: URL { Bundle.main.bundleURL }

    /// Installed with Homebrew: then `brew upgrade` updates it, not Cove.
    var brewManaged: Bool {
        ["/opt/homebrew/Caskroom/cove", "/usr/local/Caskroom/cove"].contains { FileManager.default.fileExists(atPath: $0) }
    }

    /// Cove can replace itself only where it may write (usually /Applications).
    var canInstall: Bool {
        !brewManaged && FileManager.default.isWritableFile(atPath: appURL.deletingLastPathComponent().path)
    }

    var busy: Bool {
        switch phase {
        case .checking, .downloading, .installing: true
        default: false
        }
    }

    // MARK: checking

    /// At launch: show the outcome of an update that just ran, look for a
    /// new one, and look again later when someone looks at Cove.
    func start() {
        guard enabled else { return }
        reportLastInstall()
        let nc = NotificationCenter.default
        for name in [NSWindow.didBecomeKeyNotification, NSApplication.didBecomeActiveNotification] {
            observers.append(nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.checkIfDue() }
            })
        }
        observers.append(NSWorkspace.shared.notificationCenter.addObserver(forName: NSWorkspace.didWakeNotification, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.checkIfDue() }
        })
        if UserDefaults.standard.bool(forKey: Prefs.checkForUpdates) { check() }
    }

    /// The menu bar panel opened (it doesn't post the notifications above).
    func checkIfDue() {
        guard enabled, UserDefaults.standard.bool(forKey: Prefs.checkForUpdates) else { return }
        let last = UserDefaults.standard.double(forKey: Prefs.lastUpdateCheck)
        if Date().timeIntervalSince1970 - last >= 24 * 3600 { check() }
    }

    /// `manual`: someone pressed Check Now, so say when something fails.
    func check(manual: Bool = false) {
        guard enabled, !busy else { return }
        let before = phase
        phase = .checking
        // count the attempt: a failure looks again in an hour, not on every focus
        UserDefaults.standard.set(Date().timeIntervalSince1970 - 23 * 3600, forKey: Prefs.lastUpdateCheck)
        Task {
            do {
                let newest = try await Self.newestRelease(feed: feed, userAgent: "Cove/\(currentVersion)")
                UserDefaults.standard.set(Date().timeIntervalSince1970, forKey: Prefs.lastUpdateCheck)
                guard let newest, Self.isNewer(newest.version, than: currentVersion) else {
                    release = nil
                    phase = .upToDate
                    return
                }
                let isNew = release?.version != newest.version
                release = newest
                phase = .available
                if isNew {
                    dismissed = false
                    notify(newest)
                }
                if UserDefaults.standard.bool(forKey: Prefs.autoInstallUpdates) { installIfIdle() }
            } catch {
                // an automatic check stays quiet when offline
                phase = manual ? .failed("Couldn't check for updates: \(error.localizedDescription)") : (before == .available ? .available : .idle)
            }
        }
    }

    nonisolated static func isNewer(_ a: String, than b: String) -> Bool {
        a.compare(b, options: .numeric) == .orderedDescending
    }

    private struct GitHubRelease: Decodable {
        var tag_name: String
        var draft: Bool?
        var html_url: String
        var assets: [Asset]
        struct Asset: Decodable {
            var name: String
            var browser_download_url: String
        }
    }

    /// The newest published release that has a DMG and its checksum.
    /// Prereleases count: Cove's unsigned builds ship as prereleases.
    nonisolated static func newestRelease(feed: URL, userAgent: String) async throws -> Release? {
        var req = URLRequest(url: feed, timeoutInterval: 20)
        req.setValue("application/vnd.github+json", forHTTPHeaderField: "Accept")
        req.setValue(userAgent, forHTTPHeaderField: "User-Agent")
        let (data, resp) = try await URLSession.shared.data(for: req)
        if let http = resp as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
            throw UpdateError("GitHub answered HTTP \(http.statusCode)")
        }
        let releases = try JSONDecoder().decode([GitHubRelease].self, from: data)
        var best: Release?
        for r in releases where r.draft != true {
            let v = r.tag_name.hasPrefix("v") ? String(r.tag_name.dropFirst()) : r.tag_name
            func asset(_ name: String) -> URL? {
                r.assets.first { $0.name == name }.flatMap { URL(string: $0.browser_download_url) }
            }
            guard let dmg = asset("Cove-\(v).dmg"), let sum = asset("Cove-\(v).dmg.sha256"), let page = URL(string: r.html_url) else { continue }
            if best == nil || isNewer(v, than: best!.version) {
                best = Release(version: v, page: page, dmg: dmg, checksum: sum)
            }
        }
        return best
    }

    // MARK: telling people

    /// One macOS notification per new version, when Cove isn't in front.
    private func notify(_ r: Release) {
        guard feedOverride == nil, !NSApp.isActive,
              UserDefaults.standard.string(forKey: Prefs.notifiedUpdate) != r.version else { return }
        UserDefaults.standard.set(r.version, forKey: Prefs.notifiedUpdate)
        let center = UNUserNotificationCenter.current()
        center.requestAuthorization(options: [.alert]) { granted, _ in
            guard granted else { return }
            let content = UNMutableNotificationContent()
            content.title = "Cove \(r.version) is available"
            content.body = "Open Cove to install it. You have \(Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? "an older version")."
            center.add(UNNotificationRequest(identifier: "update-\(r.version)", content: content, trigger: nil))
        }
    }

    /// Clicking the notification: bring up the window (with the update card).
    static func showApp() {
        QuietLaunch.reveal()
        // opening the running app sends it a reopen event, and SwiftUI opens
        // the main window if none is showing
        NSWorkspace.shared.openApplication(at: Bundle.main.bundleURL, configuration: .init())
    }

    // MARK: installing

    /// Pressed Install (after the confirmation).
    func install() {
        guard let r = release, canInstall, !busy else { return }
        Task { await install(r, quiet: false, automatic: false) }
    }

    /// The automatic route: only when nothing would be interrupted.
    private func installIfIdle() {
        guard let r = release, canInstall, !busy, let model else { return }
        guard model.settled else {
            autoInstallPending = true  // engineSettled() tries again
            return
        }
        autoInstallPending = false
        guard model.idle else { return }
        let windowShown = model.mainWindow?.isVisible == true
        Task { await install(r, quiet: !windowShown, automatic: true) }
    }

    /// The model knows what's running now.
    func engineSettled() {
        if autoInstallPending { installIfIdle() }
    }

    private func install(_ r: Release, quiet: Bool, automatic: Bool = false) async {
        var engineStopped = false
        do {
            let app = try await prepare(r)
            // the download took a while: something may have started meanwhile
            if automatic, model?.idle != true {
                phase = .available
                return
            }
            phase = .installing
            let engineUp = model?.engine == .running || model?.engine == .starting
            if engineUp {
                await model?.stopEngineForUpdate()
                engineStopped = true
            }
            try launchSwap(newApp: app, resumeEngine: engineUp, quiet: quiet)
            NSApp.terminate(nil)
        } catch {
            phase = .failed("The update didn't install: \(error.localizedDescription)")
            if engineStopped { model?.startEngine() }
        }
    }

    /// Download, check and unpack the release; the result is cached until
    /// the next version.
    private func prepare(_ r: Release) async throws -> URL {
        if let s = staged, s.version == r.version, FileManager.default.fileExists(atPath: s.app.path) { return s.app }
        let fm = FileManager.default
        let dir = Self.updatesDir.appendingPathComponent(r.version)
        try? fm.removeItem(at: dir)
        try fm.createDirectory(at: dir, withIntermediateDirectories: true)
        let dmg = dir.appendingPathComponent("Cove-\(r.version).dmg")

        phase = .downloading(0)
        try await Self.download(r.dmg, to: dmg) { [weak self] p in
            if case .downloading = self?.phase { self?.phase = .downloading(p) }
        }
        var req = URLRequest(url: r.checksum, timeoutInterval: 20)
        req.setValue("Cove/\(currentVersion)", forHTTPHeaderField: "User-Agent")
        let (sumData, _) = try await URLSession.shared.data(for: req)
        let want = String(decoding: sumData, as: UTF8.self).split(whereSeparator: \.isWhitespace).first.map(String.init)?.lowercased()
        let got = try await Task.detached { try Self.sha256(of: dmg) }.value
        guard let want, want == got else {
            try? fm.removeItem(at: dir)
            throw UpdateError("the download's checksum doesn't match the release (expected \(want ?? "none"), got \(got))")
        }

        let app = dir.appendingPathComponent("Cove.app")
        try await Self.extract(dmg, to: app)
        try? fm.removeItem(at: dmg)
        // what came out has to be Cove, the version we asked for, intact
        let info = NSDictionary(contentsOf: app.appendingPathComponent("Contents/Info.plist"))
        guard info?["CFBundleIdentifier"] as? String == Bundle.main.bundleIdentifier,
              info?["CFBundleShortVersionString"] as? String == r.version else {
            throw UpdateError("the DMG doesn't hold Cove \(r.version)")
        }
        let verify = await Shell.run("/usr/bin/codesign", ["--verify", "--strict", app.path])
        guard verify.status == 0 else { throw UpdateError("the new app's code signature is broken: \(verify.output)") }
        staged = (r.version, app)
        return app
    }

    nonisolated private static func download(_ url: URL, to dest: URL, progress: @escaping @MainActor (Double) -> Void) async throws {
        var observation: NSKeyValueObservation?
        defer { observation?.invalidate() }
        try await withCheckedThrowingContinuation { (cont: CheckedContinuation<Void, Error>) in
            let task = URLSession.shared.downloadTask(with: url) { tmp, resp, err in
                if let err { return cont.resume(throwing: err) }
                if let http = resp as? HTTPURLResponse, !(200..<300).contains(http.statusCode) {
                    return cont.resume(throwing: UpdateError("download failed with HTTP \(http.statusCode)"))
                }
                guard let tmp else { return cont.resume(throwing: UpdateError("download failed")) }
                do {
                    try? FileManager.default.removeItem(at: dest)
                    try FileManager.default.moveItem(at: tmp, to: dest)
                    cont.resume()
                } catch {
                    cont.resume(throwing: error)
                }
            }
            observation = task.progress.observe(\.fractionCompleted) { p, _ in
                let f = p.fractionCompleted
                Task { @MainActor in progress(f) }
            }
            task.resume()
        }
    }

    nonisolated private static func sha256(of file: URL) throws -> String {
        let h = try FileHandle(forReadingFrom: file)
        defer { try? h.close() }
        var hasher = SHA256()
        while let chunk = try h.read(upToCount: 1 << 20), !chunk.isEmpty { hasher.update(data: chunk) }
        return hasher.finalize().map { String(format: "%02x", $0) }.joined()
    }

    /// Copy Cove.app out of the DMG.
    private static func extract(_ dmg: URL, to app: URL) async throws {
        let mnt = dmg.deletingLastPathComponent().appendingPathComponent("mnt")
        try FileManager.default.createDirectory(at: mnt, withIntermediateDirectories: true)
        let attach = await Shell.run("/usr/bin/hdiutil", ["attach", "-quiet", "-nobrowse", "-noautoopen", "-readonly", "-mountpoint", mnt.path, dmg.path])
        guard attach.status == 0 else { throw UpdateError("couldn't open the DMG: \(attach.output)") }
        let copy = await Shell.run("/usr/bin/ditto", [mnt.appendingPathComponent("Cove.app").path, app.path])
        _ = await Shell.run("/usr/bin/hdiutil", ["detach", "-quiet", mnt.path])
        try? FileManager.default.removeItem(at: mnt)
        guard copy.status == 0 else { throw UpdateError("couldn't copy Cove.app out of the DMG: \(copy.output)") }
    }

    /// Start the script that swaps the apps once this process has exited.
    private func launchSwap(newApp: URL, resumeEngine: Bool, quiet: Bool) throws {
        let fm = FileManager.default
        let dir = Self.updatesDir
        let script = dir.appendingPathComponent("swap.sh")
        try Self.swapScript.write(to: script, atomically: true, encoding: .utf8)
        try? fm.removeItem(at: dir.appendingPathComponent("result"))
        let logURL = CovePaths.home.appendingPathComponent("logs/update.log")
        try fm.createDirectory(at: logURL.deletingLastPathComponent(), withIntermediateDirectories: true)
        if !fm.fileExists(atPath: logURL.path) { fm.createFile(atPath: logURL.path, contents: nil) }
        let log = try FileHandle(forWritingTo: logURL)
        try log.seekToEnd()

        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/sh")
        p.arguments = [script.path, String(getpid()), appURL.path, newApp.path,
                       dir.appendingPathComponent("previous/Cove.app").path,
                       resumeEngine ? "1" : "0", quiet ? "1" : "0"]
        p.standardInput = FileHandle.nullDevice
        p.standardOutput = log
        p.standardError = log
        try p.run()
    }

    /// $1 pid to wait for, $2 the installed app, $3 the new app, $4 where the
    /// old app goes, $5 1 = start the engine again, $6 1 = open without a window.
    private static let swapScript = """
    #!/bin/sh
    # Written by Cove: swaps in a new Cove.app once Cove has quit.
    pid=$1 app=$2 new=$3 old=$4 resume=$5 quiet=$6
    result=$(dirname "$old")/../result
    echo "$(date '+%Y-%m-%d %H:%M:%S') installing $new over $app"
    n=0
    while kill -0 "$pid" 2>/dev/null; do
        n=$((n + 1))
        [ "$n" -gt 600 ] && { echo "Cove didn't quit"; echo "failed Cove didn't quit" >"$result"; exit 1; }
        sleep 0.1
    done
    rm -rf "$old"
    mkdir -p "$(dirname "$old")"
    if mv "$app" "$old"; then
        if mv "$new" "$app"; then
            echo "ok $(defaults read "$app/Contents/Info.plist" CFBundleShortVersionString 2>/dev/null)" >"$result"
        else
            echo "couldn't move the new app in; putting the old one back"
            rm -rf "$app"
            mv "$old" "$app"
            echo "failed couldn't put the new app in $(dirname "$app")" >"$result"
        fi
    else
        echo "couldn't move the old app aside"
        echo "failed couldn't replace $app" >"$result"
    fi
    xattr -dr com.apple.quarantine "$app" 2>/dev/null
    set -- -n
    [ -n "${COVE_HOME:-}" ] && set -- "$@" --env "COVE_HOME=$COVE_HOME"
    set -- "$@" "$app" --args
    [ "$resume" = 1 ] && set -- "$@" --resume-engine
    [ "$quiet" = 1 ] && set -- "$@" --background
    echo "open $*"
    open "$@"
    """

    /// The swap script leaves a one-line result for the app it opens.
    private func reportLastInstall() {
        let url = Self.updatesDir.appendingPathComponent("result")
        guard let line = try? String(contentsOf: url, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines) else { return }
        try? FileManager.default.removeItem(at: url)
        if line.hasPrefix("ok") {
            model?.toast = "Updated to Cove \(currentVersion)"
            // the new app is in place: the download isn't needed any more
            for v in (try? FileManager.default.contentsOfDirectory(atPath: Self.updatesDir.path)) ?? [] where v.first?.isNumber == true {
                try? FileManager.default.removeItem(at: Self.updatesDir.appendingPathComponent(v))
            }
        } else {
            model?.error = "The update didn't install (\(line.dropFirst("failed ".count))). See \(CovePaths.home.path)/logs/update.log."
        }
    }

    // MARK: snapshot mode

    func loadFixture() {
        currentVersion = "0.2.0"
        release = Release(version: "0.3.0", page: URL(string: "https://github.com/\(Self.repo)/releases")!,
                          dmg: URL(string: "https://example.invalid")!, checksum: URL(string: "https://example.invalid")!)
        phase = .available
    }
}

struct UpdateError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}

/// Run a command and collect its output, off the main thread.
enum Shell {
    static func run(_ exe: String, _ args: [String]) async -> (status: Int32, output: String) {
        await withCheckedContinuation { cont in
            DispatchQueue.global(qos: .userInitiated).async {
                let p = Process()
                p.executableURL = URL(fileURLWithPath: exe)
                p.arguments = args
                let pipe = Pipe()
                p.standardOutput = pipe
                p.standardError = pipe
                do { try p.run() } catch { return cont.resume(returning: (-1, error.localizedDescription)) }
                let data = pipe.fileHandleForReading.readDataToEndOfFile()
                p.waitUntilExit()
                cont.resume(returning: (p.terminationStatus, String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)))
            }
        }
    }
}
