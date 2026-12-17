import SwiftUI

struct ContainersScreen: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        HSplitView {
            ContainerList()
                .frame(minWidth: 340, idealWidth: 420, maxWidth: 560)
            Group {
                if let id = model.selectedContainer, let c = model.containers.first(where: { $0.id == id }) {
                    ContainerDetail(container: c).id(c.id)
                } else {
                    Placeholder(symbol: "shippingbox", title: model.containers.isEmpty ? "No containers yet" : "Select a container",
                                detail: model.containers.isEmpty ? "Run one from the terminal:" : nil,
                                command: model.containers.isEmpty ? "docker --context cove run -d -p 8080:80 nginx" : nil)
                }
            }
            .frame(minWidth: 420, maxWidth: .infinity, maxHeight: .infinity)
        }
        .searchable(text: $model.search, placement: .toolbar, prompt: "Filter containers")
        .toolbar {
            ToolbarItem {
                Button { model.confirmPrune() } label: { Label("Clean Up", systemImage: "sparkles") }
                    .help("Remove stopped containers, dangling images and unused volumes")
                    .disabled(model.busy.contains("prune"))
            }
        }
        .navigationTitle("Containers")
        .navigationSubtitle("\(model.runningCount) running · \(model.containers.count) total")
    }
}

struct ContainerList: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Picker("", selection: $model.stateFilter) {
                    ForEach(StateFilter.allCases, id: \.self) { f in
                        Text("\(f.rawValue) \(count(f))").tag(f)
                    }
                }
                .pickerStyle(.segmented)
                .labelsHidden()
                .controlSize(.small)
                .fixedSize()
                Spacer()
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 8)
            Divider()
            let groups = model.groupedContainers
            if groups.isEmpty, !model.containers.isEmpty {
                Placeholder(symbol: "line.3.horizontal.decrease.circle", title: "No \(model.stateFilter == .all ? "matching" : model.stateFilter.rawValue.lowercased()) containers")
            } else {
                List(selection: $model.selectedContainer) {
                    ForEach(groups, id: \.project) { group in
                        Section {
                            ForEach(group.items) { c in ContainerRow(container: c).tag(c.id) }
                        } header: {
                            if let project = group.project {
                                ProjectHeader(project: project, items: group.items)
                            } else if groups.count > 1 {
                                GroupHeader(symbol: "shippingbox", title: "Standalone", running: group.items.filter(\.isRunning).count, total: group.items.count)
                            }
                        }
                    }
                }
                .listStyle(.inset)
                .scrollContentBackground(.hidden)
            }
        }
    }

    private func count(_ f: StateFilter) -> Int {
        switch f {
        case .all: model.containers.count
        case .running: model.runningCount
        case .stopped: model.containers.count - model.runningCount
        }
    }
}

/// A list section's title: an icon, the name and how many are running.
struct GroupHeader<Trailing: View>: View {
    let symbol: String
    let title: String
    let running: Int
    let total: Int
    @ViewBuilder var trailing: Trailing

    var body: some View {
        HStack(spacing: 6) {
            Image(systemName: symbol)
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(Color.coveAccent)
                .frame(width: 16)
            Text(title).font(.system(size: 12, weight: .semibold)).foregroundStyle(.primary).lineLimit(1)
            Text("\(running)/\(total)")
                .font(.system(size: 10, weight: .semibold).monospacedDigit())
                .padding(.horizontal, 5)
                .padding(.vertical, 1)
                .background((running > 0 ? Color.running : Color.secondary).opacity(0.14), in: Capsule())
                .foregroundStyle(running > 0 ? Color.running : .secondary)
                .help("\(running) of \(total) running")
            Spacer()
            trailing
        }
        .padding(.vertical, 3)
    }
}

extension GroupHeader where Trailing == EmptyView {
    init(symbol: String, title: String, running: Int, total: Int) {
        self.init(symbol: symbol, title: title, running: running, total: total) { EmptyView() }
    }
}

struct ProjectHeader: View {
    @EnvironmentObject var model: AppModel
    let project: String
    let items: [Container]

    var body: some View {
        let running = items.filter(\.isRunning).count
        let kube = items.contains { $0.kubeNamespace != nil }
        GroupHeader(symbol: kube ? "helm" : "square.stack.3d.up.fill", title: project, running: running, total: items.count) {
            // kubelet restarts pod containers, so only compose groups get this
            if !kube {
                Button {
                    let ids = items.map(\.id)
                    let stop = running > 0
                    model.perform("project:\(project)") { d in
                        for id in ids {
                            if stop { try await d.stop(id) } else { try await d.start(id) }
                        }
                    }
                } label: {
                    Label(running > 0 ? "Stop all" : "Start all", systemImage: running > 0 ? "stop.fill" : "play.fill")
                        .font(.system(size: 10, weight: .medium))
                        .labelStyle(.titleAndIcon)
                        .padding(.horizontal, 7)
                        .padding(.vertical, 2)
                        .background(.quaternary.opacity(0.7), in: Capsule())
                        .foregroundStyle(.secondary)
                        .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .disabled(model.busy.contains("project:\(project)"))
                .help(running > 0 ? "Stop every container in \(project)" : "Start every container in \(project)")
            }
        }
    }
}

struct ContainerRow: View {
    @EnvironmentObject var model: AppModel
    let container: Container
    @ViewState private var hover = false

    var body: some View {
        let busy = model.busy.contains(container.id)
        // a focused list paints the selection in the system accent: fixed
        // colours (red text, teal chips) vanish on it, hierarchical ones adapt
        let selected = model.selectedContainer == container.id
        HStack(spacing: 11) {
            ContainerIcon(art: container.art, size: 30, dimmed: !container.isRunning,
                          badge: color(for: container), pulsing: busy)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(container.displayName)
                        .font(.system(size: 13, weight: .medium))
                        .lineLimit(1)
                    if let h = container.health, h != "healthy" { HealthBadge(health: h, solid: selected) }
                }
                HStack(spacing: 5) {
                    Text(container.statusText)
                        .foregroundStyle(container.failed && !selected ? Color.red.opacity(0.85) : .secondary)
                        .lineLimit(1)
                        .layoutPriority(1)
                    Text("·").foregroundStyle(.tertiary)
                    Text(container.image).foregroundStyle(.tertiary).lineLimit(1).truncationMode(.middle)
                }
                .font(.system(size: 11))
            }
            Spacer(minLength: 6)
            if hover || busy {
                RowActions(container: container)
            } else {
                PortChips(ports: container.publishedPorts, compact: true, plain: selected)
            }
        }
        .padding(.vertical, 5)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .contextMenu { ContainerMenu(container: container) }
    }
}

func color(for c: Container) -> Color {
    switch c.state {
    case "running": c.health == "unhealthy" ? .orange : .running
    case "paused", "restarting": .orange
    case "dead": .red
    default: c.failed ? .red : Color.secondary.opacity(0.6)
    }
}

struct RowActions: View {
    @EnvironmentObject var model: AppModel
    let container: Container

    var body: some View {
        HStack(spacing: 2) {
            if container.isRunning {
                IconButton("terminal", help: "Open shell") { model.openShell(container) }
                IconButton("stop.fill", help: "Stop") { model.perform(container.id) { try await $0.stop(container.id) } }
            } else {
                IconButton("play.fill", help: "Start") { model.perform(container.id) { try await $0.start(container.id) } }
            }
            IconButton("trash", help: "Delete") { model.deleteContainer(container) }
        }
        .disabled(model.busy.contains(container.id))
    }
}

struct ContainerMenu: View {
    @EnvironmentObject var model: AppModel
    let container: Container

    var body: some View {
        if container.isRunning {
            Button("Stop") { model.perform(container.id) { try await $0.stop(container.id) } }
            Button("Restart") { model.perform(container.id) { try await $0.restart(container.id) } }
            Button("Open Shell") { model.openShell(container) }
        } else {
            Button("Start") { model.perform(container.id) { try await $0.start(container.id) } }
        }
        ForEach(container.publishedPorts, id: \.self) { p in
            Button("Open localhost:\(p.publicPort ?? 0)") { model.openPort(p) }
        }
        Divider()
        Button("Copy ID") {
            NSPasteboard.general.clearContents()
            NSPasteboard.general.setString(container.id, forType: .string)
        }
        Button("Delete", role: .destructive) { model.deleteContainer(container) }
    }
}

struct IconButton: View {
    let symbol: String
    let help: String
    let action: () -> Void
    @ViewState private var hover = false

    init(_ symbol: String, help: String, action: @escaping () -> Void) {
        self.symbol = symbol
        self.help = help
        self.action = action
    }

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 11, weight: .semibold))
                .frame(width: 24, height: 22)
                .foregroundStyle(hover ? .primary : .secondary)
                .background(hover ? Color.primary.opacity(0.08) : .clear, in: RoundedRectangle(cornerRadius: 5, style: .continuous))
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hover = $0 }
        .help(help)
    }
}

struct PortChips: View {
    @EnvironmentObject var model: AppModel
    let ports: [PortBinding]
    var compact = false
    /// neutral colours, for a selected row
    var plain = false

    var body: some View {
        HStack(spacing: 4) {
            ForEach(ports.prefix(compact ? 2 : 8), id: \.self) { p in
                Button { model.openPort(p) } label: {
                    HStack(spacing: 3) {
                        Text(verbatim: "\(p.publicPort ?? 0)")
                        if !compact {
                            Image(systemName: "arrow.up.right").font(.system(size: 8, weight: .bold))
                        }
                    }
                    .font(.system(size: 11, weight: .medium).monospacedDigit())
                    .padding(.horizontal, 7)
                    .padding(.vertical, 3)
                    .background(plain ? AnyShapeStyle(.quaternary) : AnyShapeStyle(Color.coveAccent.opacity(0.13)), in: Capsule())
                    .foregroundStyle(plain ? AnyShapeStyle(.secondary) : AnyShapeStyle(Color.coveAccent))
                }
                .buttonStyle(.plain)
                .help("Open http://localhost:\(p.publicPort ?? 0) (container port \(p.privatePort)/\(p.type))")
            }
            if compact && ports.count > 2 {
                Text("+\(ports.count - 2)").font(.system(size: 11)).foregroundStyle(.secondary)
            }
        }
    }
}

struct Placeholder: View {
    let symbol: String
    let title: String
    var detail: String?
    var command: String?

    var body: some View {
        VStack(spacing: 12) {
            Image(systemName: symbol)
                .font(.system(size: 26, weight: .regular))
                .foregroundStyle(Color.coveAccent.opacity(0.8))
                .frame(width: 64, height: 64)
                .background(Circle().fill(Color.coveAccent.opacity(0.1)))
            Text(title).font(.headline).foregroundStyle(.secondary)
            if let detail {
                Text(detail).font(.callout).foregroundStyle(.secondary).multilineTextAlignment(.center)
            }
            if let command {
                Text(command)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .textSelection(.enabled)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            }
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
