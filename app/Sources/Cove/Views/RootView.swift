import SwiftUI

extension Color {
    static let coveAccent = Color(red: 0.13, green: 0.62, blue: 0.66)
    static let running = Color(red: 0.20, green: 0.74, blue: 0.40)
}

struct RootView: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        NavigationSplitView {
            Sidebar()
                .navigationSplitViewColumnWidth(min: 190, ideal: 210, max: 260)
        } detail: {
            Group {
                switch model.engine {
                case .running:
                    switch model.section {
                    case .containers: ContainersScreen()
                    case .images: ImagesScreen()
                    case .volumes: VolumesScreen()
                    case .engine: EngineScreen()
                    }
                case .stopped where model.section == .engine:
                    EngineScreen()
                default:
                    EngineOffView()
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
        }
        .overlay(alignment: .bottom) { Banner() }
        .tint(.coveAccent)
        .background(WindowReader { model.mainWindow = $0 })
        .alert(model.confirmation?.title ?? "", isPresented: Binding(get: { model.confirmation != nil }, set: { if !$0 { model.confirmation = nil } }),
               presenting: model.confirmation) { c in
            Button(c.button, role: .destructive) { c.action() }
            Button("Cancel", role: .cancel) {}
        } message: { c in
            Text(c.message)
        }
    }
}

struct Sidebar: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        VStack(spacing: 0) {
            List(selection: Binding(get: { model.section }, set: { if let s = $0 { model.section = s } })) {
                Section {
                    ForEach(Pane.allCases) { s in
                        Label(s.rawValue, systemImage: s.symbol)
                            .badge(badge(for: s))
                            .tag(s)
                    }
                }
            }
            .listStyle(.sidebar)
            UpdateCard()
                .padding(.horizontal, 10)
            EngineCard()
                .padding(10)
        }
    }

    private func badge(for s: Pane) -> Int {
        guard model.engine == .running else { return 0 }
        switch s {
        case .containers: return model.runningCount
        case .images: return model.images.count
        case .volumes: return model.volumes.count
        case .engine: return 0
        }
    }
}

/// A new Cove release, above the engine card.
struct UpdateCard: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var updater: Updater

    var body: some View {
        if let r = updater.release, !updater.dismissed || updater.busy {
            VStack(alignment: .leading, spacing: 8) {
                HStack(spacing: 6) {
                    Image(systemName: "arrow.down.circle.fill").foregroundStyle(Color.coveAccent)
                    VStack(alignment: .leading, spacing: 1) {
                        Text("Update available").font(.system(size: 12, weight: .semibold))
                        Text("Cove \(r.version)").font(.system(size: 11)).foregroundStyle(.secondary).lineLimit(1)
                    }
                    Spacer(minLength: 0)
                    if !updater.busy {
                        Button { updater.dismissed = true } label: {
                            Image(systemName: "xmark").font(.system(size: 9, weight: .bold)).foregroundStyle(.secondary)
                        }
                        .buttonStyle(.plain)
                        .help("Hide for now")
                    }
                }
                switch updater.phase {
                case .downloading(let p):
                    ProgressView(value: p).controlSize(.small)
                    Text("Downloading… \(Int(p * 100))%").font(.system(size: 11)).foregroundStyle(.secondary).monospacedDigit()
                case .installing:
                    Text("Restarting Cove…").font(.system(size: 11)).foregroundStyle(.secondary)
                default:
                    if case .failed(let msg) = updater.phase {
                        Text(msg).font(.system(size: 11)).foregroundStyle(.orange).fixedSize(horizontal: false, vertical: true)
                    }
                    HStack(spacing: 8) {
                        if updater.brewManaged {
                            Text("brew upgrade cove").font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
                        } else if updater.canInstall {
                            Button("Install") { model.confirmUpdate() }
                                .buttonStyle(.borderedProminent).controlSize(.small)
                        } else {
                            Button("Download") { NSWorkspace.shared.open(r.page) }
                                .buttonStyle(.borderedProminent).controlSize(.small)
                        }
                        Button("What's new") { NSWorkspace.shared.open(r.page) }
                            .buttonStyle(.link).font(.system(size: 11))
                    }
                }
            }
            .padding(10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.coveAccent.opacity(0.1), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(Color.coveAccent.opacity(0.3), lineWidth: 0.5))
        }
    }
}

/// Engine status + start/stop, pinned to the bottom of the sidebar.
struct EngineCard: View {
    @EnvironmentObject var model: AppModel
    @EnvironmentObject var monitor: EngineMonitor

    var body: some View {
        HStack(spacing: 10) {
            StatusDot(color: dotColor, pulsing: model.engine == .starting || model.engine == .stopping)
            VStack(alignment: .leading, spacing: 1) {
                Text(title).font(.system(size: 12, weight: .semibold))
                Text(subtitle).font(.system(size: 11)).foregroundStyle(.secondary).monospacedDigit().lineLimit(1)
            }
            Spacer(minLength: 4)
            Button {
                model.engine == .running ? model.stopEngine() : model.startEngine()
            } label: {
                Image(systemName: model.engine == .running ? "stop.fill" : "play.fill")
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(model.engine == .running ? Color.secondary : Color.white)
                    .frame(width: 24, height: 24)
                    .background(Circle().fill(model.engine == .running ? AnyShapeStyle(.quaternary) : AnyShapeStyle(Color.coveAccent)))
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .disabled(model.engine == .starting || model.engine == .stopping)
            .help(model.engine == .running ? "Stop engine" : "Start engine")
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 8)
        .background(.quaternary.opacity(0.5), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 10, style: .continuous).strokeBorder(.separator.opacity(0.5), lineWidth: 0.5))
    }

    private var dotColor: Color {
        switch model.engine {
        case .running: .running
        case .starting, .stopping: .orange
        case .stopped: .secondary
        }
    }
    private var title: String {
        switch model.engine {
        case .running: "Running"
        case .starting: "Starting…"
        case .stopping: "Stopping…"
        case .stopped: "Stopped"
        }
    }
    private var subtitle: String {
        guard model.engine == .running, let s = monitor.status else { return "Docker engine" }
        return "\(Fmt.mib(s.footprint)) in use"
    }
}

struct StatusDot: View {
    var color: Color
    var pulsing = false
    var size: CGFloat = 8

    var body: some View {
        // A repeatForever animation keeps redrawing the window after the
        // value it animates stops changing. Two separate views, so that the
        // animation goes away together with the pulsing one.
        if pulsing {
            PulsingDot(color: color, size: size)
        } else {
            Circle().fill(color).frame(width: size, height: size)
        }
    }
}

private struct PulsingDot: View {
    let color: Color
    let size: CGFloat
    @ViewState private var dim = false

    var body: some View {
        Circle()
            .fill(color)
            .frame(width: size, height: size)
            .opacity(dim ? 0.35 : 1)
            .animation(.easeInOut(duration: 0.7).repeatForever(), value: dim)
            .onAppear { dim = true }
    }
}

struct EngineOffView: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        VStack(spacing: 14) {
            Image(systemName: "water.waves")
                .font(.system(size: 44, weight: .light))
                .foregroundStyle(Color.coveAccent.gradient)
            Text(model.engine == .starting ? "Starting the engine…" : "The Docker engine is not running")
                .font(.title3.weight(.semibold))
            Text("Cove boots a tiny Linux VM in under a second and gives the memory back when it's idle.")
                .font(.callout)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 360)
            if model.engine == .starting {
                ProgressView().controlSize(.small).padding(.top, 4)
            } else {
                Button {
                    model.startEngine()
                } label: {
                    Label("Start Engine", systemImage: "play.fill").padding(.horizontal, 8)
                }
                .buttonStyle(.borderedProminent)
                .controlSize(.large)
                .padding(.top, 4)
            }
        }
        .padding(40)
    }
}

/// Errors and toasts.
struct Banner: View {
    @EnvironmentObject var model: AppModel

    var body: some View {
        if let msg = model.error ?? model.toast {
            HStack(spacing: 8) {
                Image(systemName: model.error != nil ? "exclamationmark.triangle.fill" : "checkmark.circle.fill")
                    .foregroundStyle(model.error != nil ? .orange : .running)
                Text(msg).font(.callout).lineLimit(3)
                Button {
                    model.error = nil
                    model.toast = nil
                } label: {
                    Image(systemName: "xmark").font(.system(size: 10, weight: .bold))
                }
                .buttonStyle(.borderless)
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 9)
            .background(.regularMaterial, in: Capsule())
            .shadow(color: .black.opacity(0.15), radius: 8, y: 2)
            .padding(.bottom, 16)
            .transition(.move(edge: .bottom).combined(with: .opacity))
            .task(id: msg) {
                guard model.error == nil else { return }
                try? await Task.sleep(for: .seconds(3))
                model.toast = nil
            }
        }
    }
}

/// SwiftUI's `@State` resolves to a macro whose plugin ships only with Xcode;
/// the alias picks the plain property wrapper so the app builds with the
/// Command Line Tools alone.
typealias ViewState<Value> = SwiftUI.State<Value>

/// Reports the NSWindow hosting a SwiftUI view.
struct WindowReader: NSViewRepresentable {
    let onWindow: (NSWindow?) -> Void

    final class Probe: NSView {
        var onWindow: ((NSWindow?) -> Void)?
        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            onWindow?(window)
        }
    }

    func makeNSView(context: Context) -> Probe {
        let v = Probe()
        v.onWindow = onWindow
        return v
    }

    func updateNSView(_ v: Probe, context: Context) {}
}
