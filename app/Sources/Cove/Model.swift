import AppKit
import Combine
import SwiftUI

/// UserDefaults keys the app reads outside SwiftUI views.
enum Prefs {
    /// Start the engine when the app opens (on by default).
    static let startEngineOnLaunch = "startEngineOnLaunch"
    /// Look for new releases on GitHub (on by default).
    static let checkForUpdates = "checkForUpdates"
    /// Install them by itself when no container is running (off by default).
    static let autoInstallUpdates = "autoInstallUpdates"
    static let lastUpdateCheck = "lastUpdateCheck"
    /// The version a notification already went out for.
    static let notifiedUpdate = "notifiedUpdate"
    /// Closing the window takes Cove out of the Dock and the app switcher,
    /// leaving it in the menu bar (on by default).
    static let dockOnlyWithWindow = "dockOnlyWithWindow"

    static func registerDefaults() {
        UserDefaults.standard.register(defaults: [startEngineOnLaunch: true, checkForUpdates: true, autoInstallUpdates: false,
                                                     dockOnlyWithWindow: true])
    }
}

enum EngineState: Equatable {
    case stopped, starting, running, stopping
}

@MainActor
final class EngineMonitor: ObservableObject {
    @Published var status: EngineStatus?
}

enum DetailTab: String, CaseIterable { case logs = "Logs", stats = "Stats", terminal = "Terminal", info = "Info" }

/// The container list's All / Running / Stopped switch.
enum StateFilter: String, CaseIterable { case all = "All", running = "Running", stopped = "Stopped" }

enum Pane: String, CaseIterable, Identifiable {
    case containers = "Containers"
    case images = "Images"
    case volumes = "Volumes"
    case engine = "Engine"
    var id: String { rawValue }
    var symbol: String {
        switch self {
        case .containers: "shippingbox"
        case .images: "square.stack.3d.up"
        case .volumes: "externaldrive"
        case .engine: "gauge.with.dots.needle.33percent"
        }
    }
}

/// App state. Everything is event-driven: the container list follows the
/// Docker events stream, engine up/down follows the run directory, and the
/// engine's own numbers are polled only while a Cove window or the menu is
/// on screen.
@MainActor
final class AppModel: ObservableObject {
    @Published var engine: EngineState = .stopped
    /// Engine numbers live in their own object: they change every poll, and
    /// publishing them from here would re-render the whole window each time.
    let monitor = EngineMonitor()
    var status: EngineStatus? {
        get { monitor.status }
        set { if monitor.status != newValue { monitor.status = newValue } }
    }
    @Published var containers: [Container] = []
    @Published var images: [ImageSummary] = []
    @Published var volumes: [Volume] = []
    @Published var section: Pane = .containers {
        didSet { if oldValue != section { updatePolling() } }
    }
    @Published var selectedContainer: String?
    @Published var detailTab: DetailTab = .logs
    @Published var search = ""
    @Published var stateFilter: StateFilter = .all
    @Published var error: String?
    @Published var busy: Set<String> = []
    /// The container list is current: the engine is running and has been
    /// listed, or a probe found it stopped. Until then `runningCount` says 0
    /// only because nothing has loaded yet.
    private(set) var settled = false

    let docker = DockerClient(socketPath: CovePaths.dockerSocket.path)
    let updater: Updater
    private var events: UnixHTTP.Stream?
    private var watcher: RunDirWatcher?
    private var pollTimer: Timer?
    private var refreshScheduled = false
    private let fixtures: Bool
    var isFixture: Bool { fixtures }
    /// Set until the first probe answers: then, if nothing is running and
    /// the preference is on, start the engine (once per launch).
    private var autoStartPending: Bool

    init(fixtures: Bool = false, autoStart: Bool = false) {
        self.fixtures = fixtures
        self.autoStartPending = autoStart && !fixtures
        self.updater = Updater(enabled: autoStart && !fixtures)
        updater.model = self
        guard !fixtures else { return }
        watcher = RunDirWatcher { [weak self] in self?.probe() }
        watchVisibility()
        probe()
        updater.start()
    }

    // MARK: engine lifecycle

    /// Re-derive engine state from the sockets (the CLI may start/stop it too).
    private let tracePoll = ProcessInfo.processInfo.environment["COVE_TRACE_POLL"] != nil

    func probe() {
        guard !fixtures else { return }
        if tracePoll { print("probe \(Date().timeIntervalSince1970) window=\(windowVisible) menu=\(menuVisible)") ; fflush(stdout) }
        Task {
            let st = await EngineControl.send("status", timeout: 2).map(EngineStatus.init)
            let up = st?.ready == true
            if let st { status = st }
            if autoStartPending {
                autoStartPending = false
                // Nothing answers on cove.sock: no engine, not even one still
                // booting. An engine started elsewhere is left alone.
                // (after an update the engine comes back if it was running)
                if st == nil, engine == .stopped,
                   UserDefaults.standard.bool(forKey: Prefs.startEngineOnLaunch) || CommandLine.arguments.contains("--resume-engine") {
                    startEngine()
                    return
                }
            }
            // Engine started elsewhere (CLI) and still booting: look again soon.
            if st != nil, !up, engine == .stopped {
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in self?.probe() }
            }
            if up {
                if engine != .running && engine != .stopping {
                    engine = .running
                    connectEvents()
                    refreshAll()
                }
            } else if st == nil {
                if engine == .stopped, !settled {
                    settled = true
                    updater.engineSettled()
                }
                if engine == .running || engine == .stopping {
                    engine = .stopped
                    settled = true
                    disconnectEvents()
                    containers = []
                    images = []
                    volumes = []
                    status = nil
                }
            }
        }
    }

    func startEngine() {
        guard engine == .stopped else { return }
        engine = .starting
        settled = false
        error = nil
        Task {
            var args = ["start"]
            let d = UserDefaults.standard
            if d.integer(forKey: "memoryMiB") > 0 { args += ["--memory", String(d.integer(forKey: "memoryMiB"))] }
            if d.integer(forKey: "cpus") > 0 { args += ["--cpus", String(d.integer(forKey: "cpus"))] }
            if d.bool(forKey: "fastDisk") { args.append("--fast-disk") }
            let r = await EngineControl.run(args)
            let st = await EngineControl.send("status", timeout: 2).map(EngineStatus.init)
            if r.ok, st?.ready == true {
                status = st
                engine = .running
                connectEvents()
                refreshAll()
            } else {
                let out = r.output.trimmingCharacters(in: .whitespacesAndNewlines)
                if !r.ok {
                    error = out
                } else if st == nil {
                    // `cove start` saw a live pid but nothing answers: say so
                    // instead of sitting at "stopped" with no reason.
                    error = "The engine didn't start (\(out.isEmpty ? "no output" : out)). See \(CovePaths.logFile.path)."
                }
                engine = .stopped
                // An engine started elsewhere and still booting: follow it.
                if st != nil { probe() }
            }
        }
    }

    func stopEngine() {
        guard engine == .running else { return }
        engine = .stopping
        disconnectEvents()
        Task {
            _ = await EngineControl.run(["stop"])
            probe()
        }
    }

    /// Stop the engine and wait until it's down (an update replaces it).
    func stopEngineForUpdate() async {
        guard engine == .running || engine == .starting else { return }
        engine = .stopping
        settled = false
        disconnectEvents()
        _ = await EngineControl.run(["stop"])
        probe()
    }

    func confirmUpdate() {
        guard let r = updater.release else { return }
        let n = runningCount
        let what = n == 0 ? "Cove quits and opens again with the new version."
            : "Cove quits and opens again, and the engine restarts: your \(n == 1 ? "running container stops" : "\(n) running containers stop"), and those with a restart policy start again."
        confirm("Install Cove \(r.version)?", what, button: "Install and Restart") { self.updater.install() }
    }

    func reclaim() {
        Task { _ = await EngineControl.send("reclaim") }
    }

    /// Kubernetes takes effect right away; the engine remembers the choice.
    func setKubernetes(_ on: Bool) {
        status?.k8sWanted = on
        status?.k8s = on ? "starting" : "stopping"
        Task { _ = await EngineControl.send(on ? "k8s on" : "k8s off", timeout: 5) }
    }

    // MARK: visibility-scoped polling

    /// The main window and the menu bar panel, reported by WindowReader.
    /// Visibility is read from the windows themselves (occlusion, key state)
    /// rather than onAppear/onDisappear, which a MenuBarExtra may not send.
    weak var mainWindow: NSWindow? {
        didSet {
            if let w = mainWindow, w !== oldValue, !fixtures { QuietLaunch.windowAppeared(w) }
            updatePolling()
        }
    }
    weak var menuWindow: NSWindow? {
        didSet {
            updatePolling()
            if menuWindow != nil { updater.checkIfDue() }
        }
    }
    private var observers: [NSObjectProtocol] = []

    private func watchVisibility() {
        let nc = NotificationCenter.default
        for name in [NSWindow.didChangeOcclusionStateNotification, NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification,
                     NSWindow.willCloseNotification, NSApplication.didBecomeActiveNotification, NSApplication.didResignActiveNotification] {
            observers.append(nc.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.updatePolling() }
            })
        }
    }

    private var windowVisible: Bool {
        guard let w = mainWindow, w.isVisible, !w.isMiniaturized else { return false }
        return NSApp.isActive && w.occlusionState.contains(.visible)
    }
    private var menuVisible: Bool {
        guard let w = menuWindow else { return false }
        return w.isVisible && w.occlusionState.contains(.visible)
    }

    /// Engine numbers refresh only while someone can see them: every 2 s on
    /// the Engine page or in the menu, every 5 s for the sidebar card.
    private func updatePolling() {
        guard !fixtures else { return }
        let menu = menuVisible
        let want = windowVisible || menu
        let interval: TimeInterval = (menu || section == .engine) ? 2 : 5
        if want, pollTimer?.timeInterval != interval {
            pollTimer?.invalidate()
            probe()
            let t = Timer(timeInterval: interval, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self else { return }
                    self.updatePolling()
                    if self.pollTimer != nil { self.probe() }
                }
            }
            t.tolerance = interval / 4
            RunLoop.main.add(t, forMode: .common)
            pollTimer = t
        } else if !want {
            pollTimer?.invalidate()
            pollTimer = nil
        }
    }

    // MARK: docker data

    private func connectEvents() {
        disconnectEvents()
        events = docker.events(onEvent: { [weak self] _ in
            Task { @MainActor in self?.scheduleRefresh() }
        }, onEnd: { [weak self] _ in
            Task { @MainActor in
                self?.events = nil
                self?.probe()
            }
        })
    }

    private func disconnectEvents() {
        events?.cancel()
        events = nil
    }

    /// Coalesce bursts of events (compose up emits dozens) into one re-list.
    private func scheduleRefresh() {
        guard !refreshScheduled else { return }
        refreshScheduled = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self] in
            self?.refreshScheduled = false
            self?.refreshAll()
        }
    }

    func refreshAll() {
        guard !fixtures, engine == .running else { return }
        Task {
            async let c = docker.containers()
            async let i = docker.images()
            async let v = docker.volumes()
            do {
                let (cs, ims, vols) = try await (c, i, v)
                containers = Self.latestPodContainers(cs.filter { !$0.isKubeSandbox })
                    .sorted { ($0.group ?? $0.name, $0.name) < ($1.group ?? $1.name, $1.name) }
                images = ims.sorted { $0.tag < $1.tag }
                volumes = vols.sorted { $0.name < $1.name }
                if !settled {
                    settled = true
                    updater.engineSettled()
                }
            } catch {
                self.error = error.localizedDescription
            }
        }
    }

    // MARK: actions

    func perform(_ key: String, _ action: @escaping (DockerClient) async throws -> Void) {
        busy.insert(key)
        Task {
            do {
                try await action(docker)
            } catch {
                self.error = error.localizedDescription
            }
            busy.remove(key)
            refreshAll()
        }
    }

    func prune() {
        perform("prune") { d in
            let n = try await d.prune()
            await MainActor.run { self.error = nil; self.toast = "Reclaimed \(Fmt.bytes(n))" }
        }
    }

    @Published var toast: String?

    struct Confirmation: Identifiable {
        let id = UUID()
        let title: String
        let message: String
        let button: String
        let action: () -> Void
    }
    @Published var confirmation: Confirmation?

    func confirm(_ title: String, _ message: String, button: String, action: @escaping () -> Void) {
        confirmation = Confirmation(title: title, message: message, button: button, action: action)
    }

    func deleteContainer(_ c: Container) {
        let go = { self.perform(c.id) { try await $0.removeContainer(c.id) } }
        if c.isRunning {
            confirm("Delete \(c.name)?", "The container is running. It will be stopped and removed; its volumes are kept.", button: "Delete", action: go)
        } else {
            go()
        }
    }

    func confirmPrune() {
        confirm("Clean up?", "Removes all stopped containers, dangling images and volumes no container uses. This can't be undone.",
                button: "Clean Up") { self.prune() }
    }

    func openShell(_ c: Container) {
        let script = """
        #!/bin/sh
        clear
        export DOCKER_HOST=unix://\(CovePaths.dockerSocket.path)
        exec docker exec -it \(c.id) sh -c 'command -v bash >/dev/null && exec bash || exec sh'
        """
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("cove-shell-\(c.shortID).command")
        do {
            try script.write(to: url, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
            NSWorkspace.shared.open(url)
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// `docker build` in Terminal, against Cove's engine.
    func buildInTerminal(folder: URL, tag: String) {
        let q = { (s: String) in "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'" }
        let script = """
        #!/bin/sh
        export DOCKER_HOST=unix://\(CovePaths.dockerSocket.path)
        export PATH="$PATH:/opt/homebrew/bin:/usr/local/bin"
        cd \(q(folder.path)) || exit 1
        clear
        echo "docker build -t \(tag) ."
        docker build -t \(q(tag)) .
        echo
        echo "Press Return to close."
        read _
        """
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("cove-build-\(UUID().uuidString.prefix(8)).command")
        do {
            try script.write(to: url, atomically: true, encoding: .utf8)
            try FileManager.default.setAttributes([.posixPermissions: 0o700], ofItemAtPath: url.path)
            NSWorkspace.shared.open(url)
        } catch {
            self.error = error.localizedDescription
        }
    }

    func openPort(_ p: PortBinding) {
        guard let port = p.publicPort, let url = URL(string: "http://localhost:\(port)") else { return }
        NSWorkspace.shared.open(url)
    }

    // MARK: derived

    var runningCount: Int { containers.filter(\.isRunning).count }
    /// Nothing would be interrupted by restarting the engine right now.
    var idle: Bool { settled && (engine == .stopped || (engine == .running && runningCount == 0)) }

    /// The kubelet keeps a pod container's last run after a restart, for
    /// its logs; list only the newest run of each.
    static func latestPodContainers(_ cs: [Container]) -> [Container] {
        var newest: [String: Container] = [:]
        var out: [Container] = []
        for c in cs {
            guard let ns = c.kubeNamespace, let pod = c.kubePod, let name = c.labels?["io.kubernetes.container.name"] else {
                out.append(c)
                continue
            }
            let key = "\(ns)/\(pod)/\(name)"
            if let seen = newest[key], seen.created >= c.created { continue }
            newest[key] = c
        }
        return out + newest.values
    }

    /// Containers grouped by compose project; standalone ones under nil.
    var groupedContainers: [(project: String?, items: [Container])] {
        let q = search.lowercased()
        let filtered = containers.filter {
            switch stateFilter {
            case .all: break
            case .running: guard $0.isRunning else { return false }
            case .stopped: guard !$0.isRunning else { return false }
            }
            return q.isEmpty || $0.name.lowercased().contains(q) || $0.image.lowercased().contains(q) || ($0.group ?? "").lowercased().contains(q)
        }
        var groups: [String: [Container]] = [:]
        var loose: [Container] = []
        for c in filtered {
            if let p = c.group { groups[p, default: []].append(c) } else { loose.append(c) }
        }
        var out: [(String?, [Container])] = groups.keys.sorted().map { ($0, groups[$0]!) }
        if !loose.isEmpty { out.append((nil, loose)) }
        return out
    }

    func imageInUse(_ img: ImageSummary) -> Bool {
        containers.contains { c in img.repoTags?.contains(c.image) == true || img.id.contains(c.image) }
    }

    // MARK: fixtures (snapshot mode)

    func loadFixtures() {
        engine = .running
        updater.loadFixture()
        status = EngineStatus(ready: true, bootMs: 707, uptime: 3 * 3600 + 1260, pid: 4242, footprint: 247 << 20, cpuSeconds: 12.4,
                              returned: 3_481 << 20, guestResident: 221 << 20, guestRAM: 2048 << 20, ports: ["0.0.0.0:8080/tcp", "127.0.0.1:5432/tcp"])
        func c(_ name: String, _ image: String, _ state: String, _ status: String, _ ports: [Int] = [], project: String? = nil, service: String? = nil) -> Container {
            var labels: [String: String] = [:]
            if let project { labels["com.docker.compose.project"] = project }
            if let service { labels["com.docker.compose.service"] = service }
            return Container(id: UUID().uuidString.replacingOccurrences(of: "-", with: "").lowercased() + "0000",
                             names: ["/" + name], image: image, state: state, status: status,
                             ports: ports.map { PortBinding(ip: "0.0.0.0", privatePort: $0 == 8080 ? 80 : $0, publicPort: $0, type: "tcp") },
                             labels: labels, created: 0)
        }
        containers = [
            c("shop-web-1", "nginx:alpine", "running", "Up 3 hours", [8080], project: "shop", service: "web"),
            c("shop-api-1", "node:24-alpine", "running", "Up 3 hours", [3000], project: "shop", service: "api"),
            c("shop-db-1", "postgres:18-alpine", "running", "Up 3 hours (healthy)", [5432], project: "shop", service: "db"),
            c("shop-cache-1", "redis:alpine", "running", "Up 3 hours", project: "shop", service: "cache"),
            c("ollama", "ollama/ollama:latest", "running", "Up 25 minutes", [11434]),
            c("quirky_hopper", "alpine:3.25", "exited", "Exited (0) 2 minutes ago"),
            c("docs-preview", "squidfunk/mkdocs-material", "exited", "Exited (137) 1 hour ago", [8000]),
            c("billing-worker", "localhost:5000/acme/billing:dev@sha256:9f86d081884c7d65", "running", "Up 12 minutes (unhealthy)", project: "billing", service: "worker"),
            c("billing-ledger", "acme/ledger:dev", "exited", "Exited (1) 4 minutes ago", project: "billing", service: "ledger"),
            c("billing-store-1", "minio/minio:latest", "running", "Up 12 minutes (healthy)", [9000, 9001], project: "billing", service: "store"),
        ]
        selectedContainer = containers.first?.id
        func ago(days: Int) -> Int64 { Int64(Date().timeIntervalSince1970) - Int64(days * 86400 + 3600) }
        images = [
            ImageSummary(id: "sha256:a1b2c3d4e5f6a7b8", repoTags: ["nginx:alpine"], size: 52_100_000, created: ago(days: 12), containers: 1),
            ImageSummary(id: "sha256:b2c3d4e5f6a7b8c9", repoTags: ["node:24-alpine"], size: 161_400_000, created: ago(days: 5), containers: 1),
            ImageSummary(id: "sha256:c3d4e5f6a7b8c9d0", repoTags: ["postgres:18-alpine"], size: 278_900_000, created: ago(days: 21), containers: 1),
            ImageSummary(id: "sha256:d4e5f6a7b8c9d0e1", repoTags: ["redis:alpine"], size: 61_200_000, created: ago(days: 30), containers: 1),
            ImageSummary(id: "sha256:e5f6a7b8c9d0e1f2", repoTags: ["ollama/ollama:latest"], size: 3_120_000_000, created: ago(days: 2), containers: 1),
            ImageSummary(id: "sha256:f6a7b8c9d0e1f2a3", repoTags: ["alpine:3.25"], size: 8_400_000, created: ago(days: 60), containers: 1),
            ImageSummary(id: "sha256:0a1b2c3d4e5f6a7b", repoTags: nil, size: 412_000_000, created: ago(days: 0), containers: 0),
        ]
        volumes = [
            Volume(name: "shop_pgdata", driver: "local", mountpoint: "/var/lib/docker/volumes/shop_pgdata/_data", createdAt: nil, labels: ["com.docker.compose.project": "shop"]),
            Volume(name: "ollama-models", driver: "local", mountpoint: "/var/lib/docker/volumes/ollama-models/_data", createdAt: nil, labels: nil),
            Volume(name: "3f1c9e0a7b2d", driver: "local", mountpoint: "/var/lib/docker/volumes/3f1c9e0a7b2d/_data", createdAt: nil, labels: nil),
        ]
    }
}

enum Fmt {
    static func bytes(_ n: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: n, countStyle: .memory)
    }
    static func mib(_ n: Int64) -> String { bytes(n) }
    static func duration(_ s: Int) -> String {
        if s < 60 { return "\(s)s" }
        if s < 3600 { return "\(s / 60)m" }
        if s < 86400 { return "\(s / 3600)h \(s % 3600 / 60)m" }
        return "\(s / 86400)d \(s % 86400 / 3600)h"
    }
}
