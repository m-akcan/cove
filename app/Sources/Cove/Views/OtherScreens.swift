import SwiftUI

struct ImagesScreen: View {
    @EnvironmentObject var model: AppModel
    @ViewState private var selection = Set<ImageSummary.ID>()
    @ViewState private var filter = ""
    @ViewState private var pulling = false
    @ViewState private var building = false
    // the column the list is sorted by, kept between launches
    @AppStorage("imageSort") private var sortKey = ImageSort.repository
    @AppStorage("imageSortAscending") private var ascending = true

    var body: some View {
        let matching = filter.isEmpty ? model.images : model.images.filter { $0.tag.localizedCaseInsensitiveContains(filter) }
        // ties (same repository, same size) fall back to the full tag, then the ID
        let shown = matching.sorted(using: [sortKey.comparator(ascending), KeyPathComparator(\.tag), KeyPathComparator(\.id)])
        Table(shown, selection: $selection, sortOrder: sortOrder) {
            TableColumn("Repository", value: \.repositorySortKey) { img in
                HStack(spacing: 8) {
                    ContainerIcon(art: img.art, size: 20, dimmed: !model.imageInUse(img))
                    Text(img.repository).fontWeight(.medium).lineLimit(1).truncationMode(.middle)
                }
            }
            .width(min: 180, ideal: 260)
            TableColumn("Tag", value: \.version) { img in Text(img.version).foregroundStyle(.secondary) }.width(min: 60, ideal: 110)
            TableColumn("ID", value: \.shortID) { img in Text(img.shortID).font(.system(size: 11, design: .monospaced)).foregroundStyle(.secondary) }
                .width(min: 90, ideal: 110)
            TableColumn("Size", value: \.size) { img in Text(Fmt.bytes(img.size)).monospacedDigit() }.width(min: 70, ideal: 90)
            TableColumn("Created", value: \.created) { img in
                Text(img.createdDate, format: .relative(presentation: .named)).foregroundStyle(.secondary).lineLimit(1)
            }
            .width(min: 80, ideal: 110)
            TableColumn("In use") { img in
                if model.imageInUse(img) {
                    Label("In use", systemImage: "checkmark.circle.fill")
                        .font(.system(size: 11, weight: .medium)).foregroundStyle(Color.running)
                } else {
                    Text("Unused").font(.system(size: 11)).foregroundStyle(.tertiary)
                }
            }
            .width(min: 60, ideal: 70)
        }
        .contextMenu(forSelectionType: ImageSummary.ID.self) { ids in
            Button("Delete", role: .destructive) {
                model.confirm("Delete \(ids.count == 1 ? "this image" : "\(ids.count) images")?", "Images used by a container can't be deleted.", button: "Delete") {
                    for id in ids { model.perform(id) { try await $0.removeImage(id) } }
                }
            }
        }
        .searchable(text: $filter, placement: .toolbar, prompt: "Filter images")
        .sheet(isPresented: $pulling) { PullSheet() }
        .sheet(isPresented: $building) { BuildSheet() }
        .toolbar {
            ToolbarItem {
                Button { pulling = true } label: { Label("Pull", systemImage: "arrow.down.circle") }
                    .help("Pull an image from a registry")
            }
            ToolbarItem {
                Button { building = true } label: { Label("Build", systemImage: "hammer") }
                    .help("Build an image from a folder with a Dockerfile")
            }
            ToolbarItem {
                Button {
                    let ids = selection
                    model.confirm("Delete \(ids.count == 1 ? "this image" : "\(ids.count) images")?", "Images used by a container can't be deleted.", button: "Delete") {
                        for id in ids { model.perform(id) { try await $0.removeImage(id) } }
                        selection = []
                    }
                } label: { Label("Delete", systemImage: "trash") }
                    .disabled(selection.isEmpty)
            }
            ToolbarItem {
                Button { model.confirmPrune() } label: { Label("Clean Up", systemImage: "sparkles") }
                    .help("Remove stopped containers, dangling images and unused volumes")
            }
        }
        .navigationTitle("Images")
        .navigationSubtitle("\(model.images.count) images · \(Fmt.bytes(model.images.reduce(0) { $0 + $1.size }))")
        .overlay {
            if model.images.isEmpty { Placeholder(symbol: "square.stack.3d.up", title: "No images") }
        }
    }
}

extension ImagesScreen {
    /// The Table's sort order, read from and written to the stored column.
    private var sortOrder: Binding<[KeyPathComparator<ImageSummary>]> {
        Binding(get: { [sortKey.comparator(ascending)] }, set: { order in
            guard let c = order.first, let key = ImageSort.allCases.first(where: { $0.comparator(true).keyPath == c.keyPath }) else { return }
            sortKey = key
            ascending = c.order == .forward
        })
    }
}

/// The columns the image list sorts by.
enum ImageSort: String, CaseIterable {
    case repository, tag, id, size, created

    func comparator(_ ascending: Bool) -> KeyPathComparator<ImageSummary> {
        let order: SortOrder = ascending ? .forward : .reverse
        switch self {
        case .repository: return KeyPathComparator(\.repositorySortKey, order: order)
        case .tag: return KeyPathComparator(\.version, order: order)
        case .id: return KeyPathComparator(\.shortID, order: order)
        case .size: return KeyPathComparator(\.size, order: order)
        case .created: return KeyPathComparator(\.created, order: order)
        }
    }
}

struct VolumesScreen: View {
    @EnvironmentObject var model: AppModel
    @ViewState private var selection = Set<Volume.ID>()

    var body: some View {
        Table(model.volumes, selection: $selection) {
            TableColumn("Name") { v in
                HStack(spacing: 6) {
                    Image(systemName: "externaldrive").foregroundStyle(.secondary)
                    Text(v.name).fontWeight(.medium).lineLimit(1).truncationMode(.middle)
                }
            }
            .width(min: 200, ideal: 280)
            TableColumn("Project") { v in Text(v.composeProject ?? "—").foregroundStyle(.secondary) }.width(min: 80, ideal: 120)
            TableColumn("Driver") { v in Text(v.driver).foregroundStyle(.secondary) }.width(min: 50, ideal: 70)
            TableColumn("Mount point") { v in
                Text(v.mountpoint).font(.system(size: 11, design: .monospaced)).foregroundStyle(.tertiary).lineLimit(1).truncationMode(.middle)
            }
        }
        .contextMenu(forSelectionType: Volume.ID.self) { ids in
            Button("Delete", role: .destructive) {
                model.confirm("Delete \(ids.count == 1 ? "this volume" : "\(ids.count) volumes")?", "The data in it is gone for good.", button: "Delete") {
                    for id in ids { model.perform(id) { try await $0.removeVolume(id) } }
                }
            }
        }
        .toolbar {
            ToolbarItem {
                Button {
                    let ids = selection
                    model.confirm("Delete \(ids.count == 1 ? "this volume" : "\(ids.count) volumes")?", "The data in it is gone for good.", button: "Delete") {
                        for id in ids { model.perform(id) { try await $0.removeVolume(id) } }
                        selection = []
                    }
                } label: { Label("Delete", systemImage: "trash") }
                    .disabled(selection.isEmpty)
            }
        }
        .navigationTitle("Volumes")
        .navigationSubtitle("\(model.volumes.count) volumes")
        .overlay {
            if model.volumes.isEmpty { Placeholder(symbol: "externaldrive", title: "No volumes") }
        }
    }
}

struct EngineScreen: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var monitor: EngineMonitor
    @AppStorage("memoryMiB") private var memoryMiB = 0
    @AppStorage("cpus") private var cpus = 0
    @AppStorage("fastDisk") private var fastDisk = false

    private let hostCores = ProcessInfo.processInfo.activeProcessorCount
    private let hostMemMiB = Int(ProcessInfo.processInfo.physicalMemory >> 20)

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 22) {
                if let s = monitor.status, model.engine == .running {
                    VStack(alignment: .leading, spacing: 4) {
                        Text("Memory on your Mac").font(.system(size: 12, weight: .medium)).foregroundStyle(.secondary)
                        HStack(alignment: .firstTextBaseline, spacing: 8) {
                            Text(Fmt.mib(s.footprint)).font(.system(size: 40, weight: .semibold, design: .rounded)).monospacedDigit()
                            Text("as shown in Activity Monitor").font(.callout).foregroundStyle(.tertiary)
                        }
                    }
                    MemoryBar(resident: s.guestResident, ceiling: s.guestRAM)
                    // one row of four, or two by two: never three and an orphan
                    let tiles = metricTiles(s)
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 12) { ForEach(tiles.indices, id: \.self) { tiles[$0].frame(minWidth: 150) } }
                        Grid(horizontalSpacing: 12, verticalSpacing: 12) {
                            GridRow { tiles[0]; tiles[1] }
                            GridRow { tiles[2]; tiles[3] }
                        }
                    }
                    if s.fastDisk {
                        Label("Fast disk is on. A sudden power cut can damage Docker's disk.", systemImage: "exclamationmark.triangle.fill")
                            .font(.callout).foregroundStyle(.orange)
                    }
                    HStack(spacing: 8) {
                        Button { model.reclaim() } label: { Label("Reclaim Memory Now", systemImage: "arrow.down.circle") }
                        Button { NSWorkspace.shared.open(CovePaths.logFile) } label: { Label("Engine Log", systemImage: "doc.text") }
                        Spacer()
                        Button(role: .destructive) { model.stopEngine() } label: { Label("Stop Engine", systemImage: "stop.fill") }
                    }
                    .controlSize(.regular)
                } else {
                    HStack {
                        Text("The engine is stopped.").foregroundStyle(.secondary)
                        Button("Start Engine") { model.startEngine() }.disabled(model.engine != .stopped)
                    }
                }

                Divider()

                VStack(alignment: .leading, spacing: 12) {
                    Text("Resources").font(.headline)
                    Text("The engine takes memory only as containers need it and hands unused memory back to macOS. Changes apply the next time the engine starts.")
                        .font(.callout).foregroundStyle(.secondary)
                    Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 10) {
                        GridRow {
                            Text("Memory limit")
                            Picker("", selection: $memoryMiB) {
                                Text("Default (4 GB)").tag(0)
                                ForEach([2048, 4096, 6144, 8192, 12288, 16384].filter { $0 <= hostMemMiB }, id: \.self) { m in
                                    Text("\(m / 1024) GB").tag(m)
                                }
                            }
                            .labelsHidden()
                            .frame(width: 160)
                        }
                        GridRow {
                            Text("CPUs")
                            Picker("", selection: $cpus) {
                                Text("All (\(hostCores))").tag(0)
                                ForEach(Array(stride(from: 2, to: hostCores, by: 2)), id: \.self) { n in Text("\(n)").tag(n) }
                            }
                            .labelsHidden()
                            .frame(width: 160)
                        }
                        GridRow(alignment: .top) {
                            Text("Fast disk")
                            VStack(alignment: .leading, spacing: 4) {
                                Toggle("", isOn: Binding(get: { fastDisk }, set: { on in
                                    if on {
                                        model.confirm("Turn on fast disk?",
                                                      "Containers start 20 to 35% faster. If your Mac loses power suddenly (not a crash or a restart), Docker's disk can be damaged, and images, containers and volumes in Cove may be lost.",
                                                      button: "Turn On") { fastDisk = true }
                                    } else {
                                        fastDisk = false
                                    }
                                }))
                                .labelsHidden().toggleStyle(.switch).controlSize(.small)
                                Text("Faster container starts. Risky only if the Mac loses power suddenly.")
                                    .font(.caption).foregroundStyle(.tertiary)
                            }
                        }
                    }
                    .font(.system(size: 13))
                }

                StartupSection()

                UpdatesSection()

                KubernetesSection()

                VStack(alignment: .leading, spacing: 8) {
                    Text("Use from the terminal").font(.headline)
                    CommandSnippet("export DOCKER_HOST=unix://\(CovePaths.dockerSocket.path)")
                    Text("Your docker context stays as it is.").font(.caption).foregroundStyle(.tertiary)
                }
            }
            .padding(28)
            .frame(maxWidth: 760, alignment: .leading)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .navigationTitle("Engine")
        .navigationSubtitle(model.engine == .running ? "Running" : "Stopped")
    }

    private func metricTiles(_ s: EngineStatus) -> [Metric] {
        [
            Metric(title: "Returned to macOS", symbol: "arrow.uturn.backward.circle", value: Fmt.mib(s.returned), caption: "freed guest memory, since start"),
            Metric(title: "CPU time", symbol: "cpu", value: "\(s.cpuSeconds.formatted(.number.precision(.fractionLength(1)))) s", caption: "total, all vCPUs"),
            Metric(title: "Uptime", symbol: "clock", value: Fmt.duration(s.uptime), caption: "booted in \(s.bootMs) ms"),
            Metric(title: "Published ports", symbol: "network", value: "\(s.ports.count)", caption: s.ports.prefix(2).joined(separator: ", ")),
        ]
    }
}

struct MemoryBar: View {
    let resident: Int64
    let ceiling: Int64

    var body: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Guest RAM in use").font(.system(size: 12, weight: .medium))
                Spacer()
                Text("\(Fmt.mib(resident)) of \(Fmt.mib(ceiling)) limit").font(.system(size: 12)).foregroundStyle(.secondary).monospacedDigit()
            }
            GeometryReader { g in
                ZStack(alignment: .leading) {
                    Capsule().fill(.quaternary)
                    Capsule()
                        .fill(LinearGradient(colors: [.coveAccent, .coveAccent.opacity(0.7)], startPoint: .leading, endPoint: .trailing))
                        .frame(width: max(6, g.size.width * CGFloat(Double(resident) / Double(max(ceiling, 1)))))
                }
            }
            .frame(height: 8)
        }
    }
}

struct Metric: View {
    let title: String
    var symbol: String?
    let value: String
    let caption: String

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 5) {
                if let symbol { Image(systemName: symbol).foregroundStyle(Color.coveAccent) }
                Text(title.uppercased()).foregroundStyle(.secondary).tracking(0.6).lineLimit(1)
            }
            .font(.system(size: 10, weight: .semibold))
            Text(value).font(.system(size: 20, weight: .semibold, design: .rounded)).monospacedDigit()
            Text(caption).font(.caption).foregroundStyle(.tertiary).lineLimit(1)
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
}

struct StartupSection: View {
    @EnvironmentObject var model: AppModel
    @AppStorage(Prefs.startEngineOnLaunch) private var startOnLaunch = true
    @AppStorage(Prefs.dockOnlyWithWindow) private var dockOnlyWithWindow = true
    @ViewState private var login = LoginItem.status

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Startup").font(.headline)
            Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 10) {
                GridRow(alignment: .top) {
                    Text("Start engine when Cove opens")
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("", isOn: $startOnLaunch)
                            .labelsHidden().toggleStyle(.switch).controlSize(.small)
                        Text("Uses the resources above. Containers with a restart policy come back with the engine.")
                            .font(.caption).foregroundStyle(.tertiary)
                    }
                }
                GridRow(alignment: .top) {
                    Text("Open at login")
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("", isOn: Binding(get: { login == .enabled || login == .requiresApproval }, set: setLogin))
                            .labelsHidden().toggleStyle(.switch).controlSize(.small)
                            .disabled(!LoginItem.isAppBundle)
                        loginHint
                    }
                }
                GridRow(alignment: .top) {
                    Text("Hide from Dock when closed")
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("", isOn: $dockOnlyWithWindow)
                            .labelsHidden().toggleStyle(.switch).controlSize(.small)
                        Text("Closing the window (⌘W) leaves Cove in the menu bar only.")
                            .font(.caption).foregroundStyle(.tertiary)
                    }
                }
            }
            .font(.system(size: 13))
        }
        .onAppear { login = LoginItem.status }
        .onReceive(NotificationCenter.default.publisher(for: NSApplication.didBecomeActiveNotification)) { _ in
            login = LoginItem.status  // may have changed in System Settings
        }
    }

    @ViewBuilder private var loginHint: some View {
        if !LoginItem.isAppBundle {
            Text("Available when Cove runs as Cove.app.").font(.caption).foregroundStyle(.tertiary)
        } else if login == .requiresApproval {
            VStack(alignment: .leading, spacing: 4) {
                Label("Needs your OK: allow Cove in System Settings → General → Login Items.", systemImage: "exclamationmark.triangle.fill")
                    .font(.caption).foregroundStyle(.orange)
                Button("Open Login Items") { LoginItem.openSystemSettings() }.controlSize(.small)
            }
        } else {
            Text("Opens in the menu bar only, without a window.").font(.caption).foregroundStyle(.tertiary)
        }
    }

    private func setLogin(_ on: Bool) {
        do {
            try LoginItem.set(on)
        } catch {
            model.error = "Couldn't \(on ? "add Cove to" : "remove Cove from") Login Items: \(error.localizedDescription)"
        }
        login = LoginItem.status
    }
}

struct UpdatesSection: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var updater: Updater
    @AppStorage(Prefs.checkForUpdates) private var checkAutomatically = true
    @AppStorage(Prefs.autoInstallUpdates) private var installAutomatically = false

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text("Updates").font(.headline)
            Grid(alignment: .leading, horizontalSpacing: 16, verticalSpacing: 10) {
                GridRow(alignment: .firstTextBaseline) {
                    Text("Version")
                    HStack(spacing: 10) {
                        Text("Cove \(updater.currentVersion)").monospacedDigit()
                        status
                        Button("Check Now") { updater.check(manual: true) }
                            .controlSize(.small)
                            .disabled(!updater.enabled || updater.busy)
                    }
                }
                GridRow(alignment: .top) {
                    Text("Check automatically")
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("", isOn: $checkAutomatically)
                            .labelsHidden().toggleStyle(.switch).controlSize(.small)
                        Text("Asks GitHub for new releases about once a day and tells you. Nothing about your Mac or containers is sent.")
                            .font(.caption).foregroundStyle(.tertiary).fixedSize(horizontal: false, vertical: true)
                    }
                }
                GridRow(alignment: .top) {
                    Text("Install automatically")
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("", isOn: $installAutomatically)
                            .labelsHidden().toggleStyle(.switch).controlSize(.small)
                            .disabled(!checkAutomatically || !updater.canInstall)
                        Text(installHint).font(.caption).foregroundStyle(.tertiary).fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            .font(.system(size: 13))
            .disabled(!updater.enabled)
        }
    }

    private var installHint: String {
        if !updater.enabled { return "Available when Cove runs as Cove.app." }
        if updater.brewManaged { return "Cove came from Homebrew: update it with brew upgrade cove." }
        if !updater.canInstall { return "Cove can't write to the folder it's in, so it can only tell you about updates." }
        return "Only while no container is running: Cove restarts to update."
    }

    @ViewBuilder private var status: some View {
        switch updater.phase {
        case .checking: Text("Checking…").foregroundStyle(.secondary)
        case .upToDate: Label("Up to date", systemImage: "checkmark.circle.fill").foregroundStyle(Color.running)
        case .available, .downloading, .installing:
            if let r = updater.release {
                Button("Cove \(r.version) is available") { model.confirmUpdate() }
                    .buttonStyle(.link)
                    .disabled(updater.busy || !updater.canInstall)
            }
        case .failed(let msg): Text(msg).foregroundStyle(.orange).lineLimit(2)
        case .idle: EmptyView()
        }
    }
}

struct KubernetesSection: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var monitor: EngineMonitor

    var body: some View {
        let s = monitor.status
        let state = s?.k8s ?? "off"
        let running = model.engine == .running
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                Text("Kubernetes").font(.headline)
                Toggle("", isOn: Binding(get: { s?.k8sWanted ?? false }, set: { model.setKubernetes($0) }))
                    .labelsHidden().toggleStyle(.switch).controlSize(.small)
                    .disabled(!running || state == "downloading" || state == "stopping")
                if running { stateLabel(state, error: s?.k8sError) }
            }
            Text("A one-node k3s cluster on Cove's Docker engine. Pods can use images you build with docker, no registry needed, and LoadBalancer services answer on localhost. While on it uses about 850 MB more memory on your Mac and a fifth of a CPU core; turning it off removes its containers and keeps the cluster for next time.")
                .font(.callout).foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if state == "running" {
                CommandSnippet("kubectl --context cove get pods -A")
            }
        }
    }

    @ViewBuilder private func stateLabel(_ state: String, error: String?) -> some View {
        switch state {
        case "downloading": Label("Downloading k3s (74 MB, once)…", systemImage: "arrow.down.circle").foregroundStyle(.secondary)
        case "starting": Label("Starting…", systemImage: "hourglass").foregroundStyle(.secondary)
        case "running": Label("Running", systemImage: "checkmark.circle.fill").foregroundStyle(.green)
        case "stopping": Label("Stopping…", systemImage: "hourglass").foregroundStyle(.secondary)
        case "error": Label(error ?? "Failed to start", systemImage: "exclamationmark.triangle.fill").foregroundStyle(.orange)
        default: EmptyView()
        }
    }
}

struct CommandSnippet: View {
    let text: String
    @ViewState private var copied = false

    init(_ text: String) { self.text = text }

    var body: some View {
        HStack {
            Text(text).font(.system(size: 12, design: .monospaced)).textSelection(.enabled).lineLimit(1).truncationMode(.middle)
            Spacer()
            Button {
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(text, forType: .string)
                copied = true
            } label: {
                Image(systemName: copied ? "checkmark" : "doc.on.doc")
            }
            .buttonStyle(.borderless)
            .help("Copy")
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
        .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }
}
