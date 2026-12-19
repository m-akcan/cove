import SwiftUI

/// Live data for the container shown in the detail pane. Streams exist only
/// while the pane is on screen and are torn down when it goes away.
@MainActor
final class DetailStore: ObservableObject {
    struct Line: Identifiable {
        let id: Int
        let text: String
        let stderr: Bool
    }

    @Published var lines: [Line] = []
    @Published var details: ContainerDetails?
    @Published var samples: [StatsSample] = []
    @Published var streamError: String?

    private var logStream: UnixHTTP.Stream?
    private var statsStream: UnixHTTP.Stream?
    private var nextID = 0
    private var partial = ""
    private let maxLines = 3000

    func load(_ c: Container, docker: DockerClient) async {
        details = try? await docker.inspect(c.id)
    }

    func startLogs(_ c: Container, docker: DockerClient) {
        stopLogs()
        lines = []
        partial = ""
        let tty = details?.tty ?? false
        logStream = docker.logs(c.id, tty: tty, onText: { [weak self] isErr, text in
            Task { @MainActor in self?.append(text, stderr: isErr) }
        }, onEnd: { [weak self] err in
            Task { @MainActor in if let err { self?.streamError = err.localizedDescription } }
        })
    }

    func stopLogs() {
        logStream?.cancel()
        logStream = nil
    }

    func startStats(_ c: Container, docker: DockerClient) {
        stopStats()
        samples = []
        statsStream = docker.stats(c.id, onSample: { [weak self] s in
            Task { @MainActor in
                guard let self else { return }
                self.samples.append(s)
                if self.samples.count > 60 { self.samples.removeFirst(self.samples.count - 60) }
            }
        }, onEnd: { _ in })
    }

    func stopStats() {
        statsStream?.cancel()
        statsStream = nil
    }

    private func append(_ text: String, stderr: Bool) {
        let all = partial + text
        var parts = all.components(separatedBy: "\n")
        partial = parts.removeLast()
        for p in parts {
            lines.append(Line(id: nextID, text: stripANSI(p), stderr: stderr))
            nextID += 1
        }
        if lines.count > maxLines { lines.removeFirst(lines.count - maxLines) }
    }

    private func stripANSI(_ s: String) -> String {
        guard s.contains("\u{1B}") else { return s.replacingOccurrences(of: "\r", with: "") }
        return s.replacingOccurrences(of: "\u{1B}\\[[0-9;?]*[ -/]*[@-~]", with: "", options: .regularExpression)
            .replacingOccurrences(of: "\r", with: "")
    }

    func clear() { lines = [] }
}

struct ContainerDetail: View {
    @EnvironmentObject var model: AppModel
    let container: Container
    @StateObject private var store = DetailStore()
    private var tab: DetailTab { model.detailTab }
    private typealias Tab = DetailTab

    var body: some View {
        VStack(spacing: 0) {
            header
                .padding(.horizontal, 20)
                .padding(.top, 16)
                .padding(.bottom, 12)
            Divider()
            Group {
                switch tab {
                case .logs: LogsView(store: store, running: container.isRunning)
                case .stats: StatsView(store: store, running: container.isRunning)
                case .terminal:
                    if container.isRunning, !model.isFixture {
                        // a fresh shell per container; ends when the tab closes
                        ContainerTerminal(containerID: container.id, http: model.docker.http)
                            .id(container.id)
                            .padding(.leading, 8)
                    } else {
                        Placeholder(symbol: "terminal", title: "Not running", detail: "Start the container to open a shell in it.")
                    }
                case .info: InfoView(container: container, details: store.details)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .task {
            await store.load(container, docker: model.docker)
            if !model.isFixture { activate(tab) }
        }
        .onChange(of: model.detailTab) { _, t in activate(t) }
        .onChange(of: container.state) { _, _ in
            Task {
                await store.load(container, docker: model.docker)
                activate(tab)
            }
        }
        .onDisappear {
            store.stopLogs()
            store.stopStats()
        }
    }

    private func activate(_ t: Tab) {
        guard !model.isFixture else { return }
        switch t {
        case .logs:
            store.stopStats()
            store.startLogs(container, docker: model.docker)
        case .stats:
            store.stopLogs()
            if container.isRunning { store.startStats(container, docker: model.docker) }
        case .info, .terminal:
            store.stopLogs()
            store.stopStats()
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(alignment: .center, spacing: 12) {
                ContainerIcon(art: container.art, size: 44, dimmed: !container.isRunning)
                VStack(alignment: .leading, spacing: 4) {
                    Text(container.kubePod ?? container.name)  // pods: the pod, not k8s_…_0
                        .font(.system(size: 18, weight: .semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .textSelection(.enabled)
                    // the image beside the pills, or under them when it won't fit
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 6) { pills; imageName.fixedSize() }
                        VStack(alignment: .leading, spacing: 4) {
                            HStack(spacing: 6) { pills }
                            imageName
                        }
                    }
                    .font(.system(size: 12))
                }
                .layoutPriority(1)
                Spacer(minLength: 8)
                HStack(spacing: 6) {
                    if container.isRunning {
                        HeaderButton("terminal", "Open a shell in Terminal") { model.openShell(container) }
                        HeaderButton("arrow.clockwise", "Restart") { model.perform(container.id) { try await $0.restart(container.id) } }
                        HeaderButton("stop.fill", "Stop") { model.perform(container.id) { try await $0.stop(container.id) } }
                    } else {
                        Button { model.perform(container.id) { try await $0.start(container.id) } } label: {
                            Label("Start", systemImage: "play.fill")
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.regular)
                    }
                    HeaderButton("trash", "Delete container") { model.deleteContainer(container) }
                }
                .fixedSize()
                .disabled(model.busy.contains(container.id))
            }
            HStack {
                Picker("", selection: $model.detailTab) {
                    ForEach(Tab.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .frame(maxWidth: 300)
                Spacer(minLength: 8)
                PortChips(ports: container.publishedPorts).fixedSize()
            }
        }
    }
}

extension ContainerDetail {
    @ViewBuilder var pills: some View {
        StatusPill(container: container)
        if let h = container.health { HealthBadge(health: h).fixedSize() }
    }

    var imageName: some View {
        Text(container.image)
            .foregroundStyle(.secondary)
            .lineLimit(1)
            .truncationMode(.middle)
            .textSelection(.enabled)
            .help(container.image)
    }
}

struct HeaderButton: View {
    let symbol: String
    let help: String
    let action: () -> Void

    init(_ symbol: String, _ help: String, action: @escaping () -> Void) {
        self.symbol = symbol
        self.help = help
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 12, weight: .medium))
                .frame(width: 18, height: 16)
        }
        .buttonStyle(.bordered)
        .controlSize(.regular)
        .help(help)
    }
}

struct StatusPill: View {
    let container: Container
    var body: some View {
        let c = color(for: container)
        HStack(spacing: 4) {
            Circle().fill(c).frame(width: 6, height: 6)
            Text(label)
        }
        .font(.system(size: 10, weight: .semibold))
        .padding(.horizontal, 6)
        .padding(.vertical, 2)
        .background(c.opacity(0.16), in: Capsule())
        .foregroundStyle(container.isRunning || container.failed ? c : .secondary)
        .fixedSize()
    }

    private var label: String {
        if let code = container.exitCode, container.failed { return "Exited \(code)" }
        return container.state.capitalized
    }
}

struct LogsView: View {
    @ObservedObject var store: DetailStore
    let running: Bool
    @ViewState private var filter = ""
    @ViewState private var follow = true

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "line.3.horizontal.decrease").foregroundStyle(.tertiary)
                TextField("Filter logs", text: $filter).textFieldStyle(.plain)
                Toggle("Follow", isOn: $follow).toggleStyle(.checkbox).controlSize(.small)
                Button("Clear") { store.clear() }.controlSize(.small).buttonStyle(.borderless)
            }
            .font(.system(size: 12))
            .padding(.horizontal, 14)
            .padding(.vertical, 7)
            .background(.bar)
            Divider()
            let shown = filter.isEmpty ? store.lines : store.lines.filter { $0.text.localizedCaseInsensitiveContains(filter) }
            if shown.isEmpty {
                Placeholder(symbol: "text.alignleft", title: store.lines.isEmpty ? (running ? "Waiting for output…" : "No log output") : "No matching lines")
            } else {
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 1) {
                            ForEach(shown) { l in
                                Text(l.text.isEmpty ? " " : l.text)
                                    .foregroundStyle(l.stderr ? Color(red: 0.95, green: 0.45, blue: 0.4) : .primary)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .id(l.id)
                            }
                        }
                        .font(.system(size: 11.5, design: .monospaced))
                        .textSelection(.enabled)
                        .padding(.horizontal, 14)
                        .padding(.vertical, 10)
                    }
                    .background(Color(nsColor: .textBackgroundColor).opacity(0.6))
                    .onChange(of: store.lines.last?.id) { _, id in
                        if follow, let id { proxy.scrollTo(id, anchor: .bottom) }
                    }
                    .onAppear { if let id = shown.last?.id { proxy.scrollTo(id, anchor: .bottom) } }
                }
            }
        }
    }
}

struct StatsView: View {
    @ObservedObject var store: DetailStore
    let running: Bool

    var body: some View {
        if !running {
            Placeholder(symbol: "chart.xyaxis.line", title: "Container is not running")
        } else if let last = store.samples.last {
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    HStack(spacing: 12) {
                        StatTile(title: "CPU", value: "\(last.cpuPercent.formatted(.number.precision(.fractionLength(1))))%", values: store.samples.map(\.cpuPercent))
                        StatTile(title: "Memory", value: Fmt.bytes(last.memUsage),
                                 caption: last.memLimit > 0 ? "of \(Fmt.bytes(last.memLimit))" : nil,
                                 values: store.samples.map { Double($0.memUsage) })
                    }
                    HStack(spacing: 12) {
                        StatTile(title: "Network in", value: Fmt.bytes(last.netRx), values: [])
                        StatTile(title: "Network out", value: Fmt.bytes(last.netTx), values: [])
                    }
                    Text("Updates while this tab is open.")
                        .font(.caption).foregroundStyle(.tertiary)
                }
                .padding(20)
            }
        } else {
            ProgressView().controlSize(.small).frame(maxWidth: .infinity, maxHeight: .infinity)
        }
    }
}

struct StatTile: View {
    let title: String
    let value: String
    var caption: String?
    let values: [Double]

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title.uppercased()).font(.system(size: 10, weight: .semibold)).foregroundStyle(.secondary).tracking(0.6)
            HStack(alignment: .firstTextBaseline, spacing: 6) {
                Text(value).font(.system(size: 22, weight: .semibold, design: .rounded)).monospacedDigit()
                if let caption { Text(caption).font(.caption).foregroundStyle(.secondary) }
            }
            if values.count > 1 {
                Sparkline(values: values).frame(height: 34)
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
}

struct Sparkline: View {
    let values: [Double]
    var body: some View {
        GeometryReader { g in
            let maxV = max(values.max() ?? 1, 0.0001)
            let step = g.size.width / CGFloat(max(values.count - 1, 1))
            let pts = values.enumerated().map { i, v in
                CGPoint(x: CGFloat(i) * step, y: g.size.height * (1 - CGFloat(v / maxV) * 0.9))
            }
            ZStack {
                Path { p in
                    p.move(to: CGPoint(x: 0, y: g.size.height))
                    pts.forEach { p.addLine(to: $0) }
                    p.addLine(to: CGPoint(x: pts.last?.x ?? 0, y: g.size.height))
                    p.closeSubpath()
                }
                .fill(Color.coveAccent.opacity(0.15))
                Path { p in
                    p.addLines(pts)
                }
                .stroke(Color.coveAccent, style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
            }
        }
    }
}

struct InfoView: View {
    let container: Container
    let details: ContainerDetails?

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                InfoSection(title: "General") {
                    InfoRow("Command", details?.command.isEmpty == false ? details!.command : "—", mono: true)
                    InfoRow("Status", container.status)
                    InfoRow("Restart policy", details?.restartPolicy ?? "—")
                    if let ip = details?.ipAddress { InfoRow("IP address", ip, mono: true) }
                    if let p = container.composeProject { InfoRow("Compose project", p) }
                    InfoRow("ID", container.id, mono: true)
                }
                if !container.publishedPorts.isEmpty {
                    InfoSection(title: "Ports") {
                        ForEach(container.publishedPorts, id: \.self) { p in
                            InfoRow("localhost:\(p.publicPort ?? 0)", "→ \(p.privatePort)/\(p.type)", mono: true)
                        }
                    }
                }
                if let m = details?.mounts, !m.isEmpty {
                    InfoSection(title: "Mounts") {
                        ForEach(Array(m.enumerated()), id: \.offset) { _, mount in
                            InfoRow(mount.destination, mount.source + (mount.rw ? "" : "  (read-only)"), mono: true)
                        }
                    }
                }
                if let env = details?.env, !env.isEmpty {
                    InfoSection(title: "Environment") {
                        ForEach(env, id: \.self) { e in
                            let parts = e.split(separator: "=", maxSplits: 1).map(String.init)
                            InfoRow(parts.first ?? e, parts.count > 1 ? parts[1] : "", mono: true)
                        }
                    }
                }
            }
            .padding(20)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
    }
}

struct InfoSection<Content: View>: View {
    let title: String
    @ViewBuilder let content: Content

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(title.uppercased()).font(.system(size: 10, weight: .semibold)).foregroundStyle(.secondary).tracking(0.6)
            VStack(alignment: .leading, spacing: 0) { content }
                .padding(.vertical, 4)
                .background(.quaternary.opacity(0.35), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
        }
    }
}

struct InfoRow: View {
    let key: String
    let value: String
    var mono = false

    init(_ key: String, _ value: String, mono: Bool = false) {
        self.key = key
        self.value = value
        self.mono = mono
    }

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            Text(key).foregroundStyle(.secondary).frame(width: 150, alignment: .leading).lineLimit(1).truncationMode(.middle)
            Text(value)
                .font(mono ? .system(size: 12, design: .monospaced) : .system(size: 12))
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
        }
        .font(.system(size: 12))
        .padding(.horizontal, 12)
        .padding(.vertical, 5)
    }
}
