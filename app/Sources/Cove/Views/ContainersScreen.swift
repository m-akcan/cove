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
                                detail: model.containers.isEmpty ? "Run one with  docker --context cove run -d -p 8080:80 nginx" : nil)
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
        List(selection: $model.selectedContainer) {
            ForEach(model.groupedContainers, id: \.project) { group in
                if let project = group.project {
                    Section {
                        ForEach(group.items) { c in ContainerRow(container: c, indented: true).tag(c.id) }
                    } header: {
                        ProjectHeader(project: project, items: group.items)
                    }
                } else {
                    Section {
                        ForEach(group.items) { c in ContainerRow(container: c, indented: false).tag(c.id) }
                    } header: {
                        if model.groupedContainers.count > 1 { Text("Standalone") }
                    }
                }
            }
        }
        .listStyle(.inset)
        .scrollContentBackground(.hidden)
    }
}

struct ProjectHeader: View {
    @EnvironmentObject var model: AppModel
    let project: String
    let items: [Container]

    var body: some View {
        let running = items.filter(\.isRunning).count
        HStack(spacing: 6) {
            Image(systemName: "square.stack.3d.forward.dottedline").foregroundStyle(.secondary)
            Text(project).font(.system(size: 12, weight: .semibold)).foregroundStyle(.primary)
            Text("\(running)/\(items.count)").font(.system(size: 11)).foregroundStyle(.secondary).monospacedDigit()
            Spacer()
            // kubelet restarts pod containers, so only compose groups get this
            if !items.contains(where: { $0.kubeNamespace != nil }) {
                Button {
                    let ids = items.map(\.id)
                    let stop = running > 0
                    model.perform("project:\(project)") { d in
                        for id in ids {
                            if stop { try await d.stop(id) } else { try await d.start(id) }
                        }
                    }
                } label: {
                    Image(systemName: running > 0 ? "stop.fill" : "play.fill").font(.system(size: 9, weight: .bold))
                }
                .buttonStyle(.borderless)
                .help(running > 0 ? "Stop all in \(project)" : "Start all in \(project)")
            }
        }
        .padding(.vertical, 2)
    }
}

struct ContainerRow: View {
    @EnvironmentObject var model: AppModel
    let container: Container
    let indented: Bool
    @ViewState private var hover = false

    var body: some View {
        HStack(spacing: 10) {
            StatusDot(color: color(for: container), pulsing: model.busy.contains(container.id))
            VStack(alignment: .leading, spacing: 2) {
                Text(container.displayName)
                    .font(.system(size: 13, weight: .medium))
                    .lineLimit(1)
                HStack(spacing: 6) {
                    Text(container.image).lineLimit(1).truncationMode(.middle)
                    Text("·")
                    Text(container.status).lineLimit(1)
                }
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
            }
            Spacer(minLength: 6)
            if hover || model.busy.contains(container.id) {
                RowActions(container: container)
            } else {
                PortChips(ports: container.publishedPorts, compact: true)
            }
        }
        .padding(.vertical, 4)
        .padding(.leading, indented ? 4 : 0)
        .contentShape(Rectangle())
        .onHover { hover = $0 }
        .contextMenu { ContainerMenu(container: container) }
    }
}

func color(for c: Container) -> Color {
    switch c.state {
    case "running": .running
    case "paused", "restarting": .orange
    case "dead": .red
    default: Color.secondary.opacity(0.5)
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
                .contentShape(Rectangle())
                .foregroundStyle(.secondary)
        }
        .buttonStyle(.borderless)
        .help(help)
    }
}

struct PortChips: View {
    @EnvironmentObject var model: AppModel
    let ports: [PortBinding]
    var compact = false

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
                    .background(Color.coveAccent.opacity(0.13), in: Capsule())
                    .foregroundStyle(Color.coveAccent)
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

    var body: some View {
        VStack(spacing: 10) {
            Image(systemName: symbol).font(.system(size: 34, weight: .light)).foregroundStyle(.tertiary)
            Text(title).font(.headline).foregroundStyle(.secondary)
            if let detail {
                Text(detail).font(.system(size: 12, design: .monospaced)).foregroundStyle(.tertiary).textSelection(.enabled)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}
