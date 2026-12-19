import SwiftUI

/// The menu bar panel: engine state, running containers, quick actions.
struct MenuBarView: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var monitor: EngineMonitor
    @EnvironmentObject var updater: Updater
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: "water.waves")
                    .font(.system(size: 11, weight: .bold))
                    .foregroundStyle(.white)
                    .frame(width: 22, height: 22)
                    .background(RoundedRectangle(cornerRadius: 6, style: .continuous).fill(Color.coveAccent.gradient))
                Text("Cove").font(.system(size: 13, weight: .semibold))
                Spacer()
                StatusDot(color: model.engine == .running ? .running : (model.engine == .stopped ? .secondary : .orange),
                          pulsing: model.engine == .starting || model.engine == .stopping)
                Text(stateText).font(.system(size: 12)).foregroundStyle(.secondary)
            }
            .padding(.horizontal, 14)
            .padding(.top, 12)
            .padding(.bottom, 8)

            if model.engine == .running, let s = monitor.status {
                HStack(spacing: 0) {
                    MiniStat(label: "Memory", value: Fmt.mib(s.footprint))
                    MiniStat(label: "Running", value: "\(model.runningCount)/\(model.containers.count)")
                    MiniStat(label: "Uptime", value: Fmt.duration(s.uptime))
                }
                .padding(.vertical, 8)
                .background(.quaternary.opacity(0.45), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .padding(.horizontal, 10)
                .padding(.bottom, 10)

                let running = model.containers.filter(\.isRunning)
                if !running.isEmpty {
                    Divider()
                    VStack(spacing: 0) {
                        ForEach(running.prefix(8)) { c in
                            MenuContainerRow(container: c)
                        }
                        if running.count > 8 {
                            Text("and \(running.count - 8) more…").font(.caption).foregroundStyle(.secondary).padding(.vertical, 4)
                        }
                    }
                    .padding(.vertical, 4)
                }
            }

            Divider()
            VStack(spacing: 0) {
                if let r = updater.release {
                    MenuButton(title: "Install Cove \(r.version)…", symbol: "arrow.down.circle.fill", hint: updater.busy ? "updating" : nil) {
                        showWindow()
                        if !updater.busy, updater.canInstall { model.confirmUpdate() }
                    }
                }
                MenuButton(title: "Open Cove", symbol: "macwindow") { showWindow() }
                switch model.engine {
                case .running:
                    MenuButton(title: "Stop Engine", symbol: "stop.fill") { model.stopEngine() }
                case .stopped:
                    MenuButton(title: "Start Engine", symbol: "play.fill") { model.startEngine() }
                default:
                    EmptyView()
                }
                MenuButton(title: "Quit Cove", symbol: "power", hint: model.engine == .running ? "engine keeps running" : nil) {
                    NSApp.terminate(nil)
                }
            }
            .padding(.vertical, 4)
        }
        .frame(width: 300)
        .background(WindowReader { model.menuWindow = $0 })
    }

    private func showWindow() {
        QuietLaunch.reveal()  // back in the Dock after a quiet start
        openWindow(id: "main")
        NSApp.activate()
    }

    private var stateText: String {
        switch model.engine {
        case .running: "Running"
        case .starting: "Starting…"
        case .stopping: "Stopping…"
        case .stopped: "Stopped"
        }
    }
}

struct MiniStat: View {
    let label: String
    let value: String
    var body: some View {
        VStack(spacing: 1) {
            Text(value).font(.system(size: 13, weight: .semibold, design: .rounded)).monospacedDigit()
            Text(label).font(.system(size: 10)).foregroundStyle(.secondary)
        }
        .frame(maxWidth: .infinity)
    }
}

struct MenuContainerRow: View {
    @EnvironmentObject var model: AppModel
    let container: Container
    @ViewState private var hover = false

    var body: some View {
        HStack(spacing: 9) {
            ContainerIcon(art: container.art, size: 22, badge: container.health == "unhealthy" ? .orange : nil)
            VStack(alignment: .leading, spacing: 0) {
                Text(container.displayName).font(.system(size: 12, weight: .medium)).lineLimit(1)
                if let p = container.composeProject {
                    Text(p).font(.system(size: 10)).foregroundStyle(.secondary)
                }
            }
            Spacer()
            if hover {
                IconButton("stop.fill", help: "Stop") { model.perform(container.id) { try await $0.stop(container.id) } }
            } else {
                PortChips(ports: container.publishedPorts, compact: true)
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 4)
        .background(hover ? Color.primary.opacity(0.06) : .clear)
        .onHover { hover = $0 }
    }
}

struct MenuButton: View {
    let title: String
    let symbol: String
    var hint: String?
    let action: () -> Void
    @ViewState private var hover = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 8) {
                Image(systemName: symbol).frame(width: 16).foregroundStyle(.secondary)
                Text(title)
                Spacer()
                if let hint { Text(hint).font(.system(size: 11)).foregroundStyle(.tertiary) }
            }
            .font(.system(size: 13))
            .padding(.horizontal, 14)
            .padding(.vertical, 5)
            .contentShape(Rectangle())
            .background(hover ? Color.primary.opacity(0.07) : .clear, in: RoundedRectangle(cornerRadius: 5))
        }
        .buttonStyle(.plain)
        .padding(.horizontal, 4)
        .onHover { hover = $0 }
    }
}
