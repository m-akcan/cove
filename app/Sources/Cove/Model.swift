import AppKit
import Combine
import SwiftUI

enum EngineState: Equatable {
    case stopped, starting, running, stopping
}

@MainActor
final class EngineMonitor: ObservableObject {
    @Published var status: EngineStatus?
}

enum DetailTab: String, CaseIterable { case logs = "Logs", stats = "Stats", info = "Info" }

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
    @Published var error: String?
    @Published var busy: Set<String> = []

    let docker = DockerClient(socketPath: CovePaths.dockerSocket.path)
    private var events: UnixHTTP.Stream?
    private var watcher: RunDirWatcher?
    private var pollTimer: Timer?
    private var refreshScheduled = false
    private let fixtures: Bool
    var isFixture: Bool { fixtures }

    init(fixtures: Bool = false) {
        self.fixtures = fixtures
        guard !fixtures else { return }
        watcher = RunDirWatcher { [weak self] in self?.probe() }
        probe()
    }

    // MARK: engine lifecycle

    /// Re-derive engine state from the sockets (the CLI may start/stop it too).
    func probe() {
        guard !fixtures else { return }
        Task {
            let st = await EngineControl.send("status", timeout: 2).map(EngineStatus.init)
            let up = st?.ready == true
            if let st { status = st }
            if up {
                if engine != .running && engine != .stopping {
                    engine = .running
                    connectEvents()
                    refreshAll()
                }
            } else if st == nil {
                if engine == .running || engine == .stopping {
                    engine = .stopped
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
        error = nil
        Task {
            var args = ["start"]
            let d = UserDefaults.standard
            if d.integer(forKey: "memoryMiB") > 0 { args += ["--memory", String(d.integer(forKey: "memoryMiB"))] }
            if d.integer(forKey: "cpus") > 0 { args += ["--cpus", String(d.integer(forKey: "cpus"))] }
            let r = await EngineControl.run(args)
            let st = await EngineControl.send("status", timeout: 2).map(EngineStatus.init)
            if r.ok, st?.ready == true {
                status = st
                engine = .running
                connectEvents()
                refreshAll()
            } else {
                if !r.ok { error = r.output.trimmingCharacters(in: .whitespacesAndNewlines) }
                engine = .stopped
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

    func reclaim() {
        Task { _ = await EngineControl.send("reclaim") }
    }

    // MARK: visibility-scoped polling

    private var windowVisible = false
    private var menuVisible = false
    private var appActive = true

    func setWindowVisible(_ v: Bool) { windowVisible = v; updatePolling() }
    func setMenuVisible(_ v: Bool) { menuVisible = v; updatePolling() }
    func setAppActive(_ v: Bool) { appActive = v; updatePolling() }

    /// Engine numbers refresh only while someone can see them: every 2 s on
    /// the Engine page or in the menu, every 5 s for the sidebar card.
    private func updatePolling() {
        guard !fixtures else { return }
        let want = (windowVisible && appActive) || menuVisible
        let interval: TimeInterval = (menuVisible || (section == .engine && appActive)) ? 2 : 5
        if want, pollTimer?.timeInterval != interval {
            pollTimer?.invalidate()
            probe()
            let t = Timer(timeInterval: interval, repeats: true) { [weak self] _ in
                Task { @MainActor in self?.probe() }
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
                containers = cs.sorted { ($0.composeProject ?? $0.name, $0.name) < ($1.composeProject ?? $1.name, $1.name) }
                images = ims.sorted { $0.tag < $1.tag }
                volumes = vols.sorted { $0.name < $1.name }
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

    func openPort(_ p: PortBinding) {
        guard let port = p.publicPort, let url = URL(string: "http://localhost:\(port)") else { return }
        NSWorkspace.shared.open(url)
    }

    // MARK: derived

    var runningCount: Int { containers.filter(\.isRunning).count }

    /// Containers grouped by compose project; standalone ones under nil.
    var groupedContainers: [(project: String?, items: [Container])] {
        let q = search.lowercased()
        let filtered = q.isEmpty ? containers : containers.filter {
            $0.name.lowercased().contains(q) || $0.image.lowercased().contains(q) || ($0.composeProject ?? "").lowercased().contains(q)
        }
        var groups: [String: [Container]] = [:]
        var loose: [Container] = []
        for c in filtered {
            if let p = c.composeProject { groups[p, default: []].append(c) } else { loose.append(c) }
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
        ]
        selectedContainer = containers.first?.id
        images = [
            ImageSummary(id: "sha256:a1b2c3d4e5f6a7b8", repoTags: ["nginx:alpine"], size: 52_100_000, created: 0, containers: 1),
            ImageSummary(id: "sha256:b2c3d4e5f6a7b8c9", repoTags: ["node:24-alpine"], size: 161_400_000, created: 0, containers: 1),
            ImageSummary(id: "sha256:c3d4e5f6a7b8c9d0", repoTags: ["postgres:18-alpine"], size: 278_900_000, created: 0, containers: 1),
            ImageSummary(id: "sha256:d4e5f6a7b8c9d0e1", repoTags: ["redis:alpine"], size: 61_200_000, created: 0, containers: 1),
            ImageSummary(id: "sha256:e5f6a7b8c9d0e1f2", repoTags: ["ollama/ollama:latest"], size: 3_120_000_000, created: 0, containers: 1),
            ImageSummary(id: "sha256:f6a7b8c9d0e1f2a3", repoTags: ["alpine:3.25"], size: 8_400_000, created: 0, containers: 1),
            ImageSummary(id: "sha256:0a1b2c3d4e5f6a7b", repoTags: nil, size: 412_000_000, created: 0, containers: 0),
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
    static func mib(_ n: Int64) -> String {
        let m = Double(n) / 1_048_576
        return m >= 1024 ? String(format: "%.1f GB", m / 1024) : String(format: "%.0f MB", m)
    }
    static func duration(_ s: Int) -> String {
        if s < 60 { return "\(s)s" }
        if s < 3600 { return "\(s / 60)m" }
        if s < 86400 { return "\(s / 3600)h \(s % 3600 / 60)m" }
        return "\(s / 86400)d \(s % 86400 / 3600)h"
    }
}
