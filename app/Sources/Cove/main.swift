import AppKit
import SwiftUI

// `Cove --snapshot <dir>` renders each screen with fixture data into PNGs
// (used to check the UI without driving the real window); otherwise run the app.
let args = CommandLine.arguments
if let i = args.firstIndex(of: "--icon"), i + 1 < args.count {
    MainActor.assumeIsolated { Snapshotter.icon(into: URL(fileURLWithPath: args[i + 1])) }
} else if let i = args.firstIndex(of: "--snapshot"), i + 1 < args.count {
    MainActor.assumeIsolated {
        let dir = URL(fileURLWithPath: args[i + 1])
        if args.contains("--live") {
            Snapshotter.live(into: dir, dark: args.contains("--dark"), select: args.firstIndex(of: "--select").map { args[$0 + 1] })
        } else {
            Snapshotter.run(into: dir, dark: args.contains("--dark"))
        }
    }
} else if let i = args.firstIndex(of: "--login-item") {
    // `Cove.app/Contents/MacOS/Cove --login-item on|off|status`: the same
    // switch as Engine → Startup → Open at login, for scripts and installers.
    let want = i + 1 < args.count ? args[i + 1] : "status"
    do {
        if want == "on" || want == "off" { try LoginItem.set(want == "on") }
        let s: String = switch LoginItem.status {
        case .enabled: "enabled"
        case .requiresApproval: "requires approval (System Settings → General → Login Items)"
        case .notRegistered: "off"
        case .notFound: "not found"
        @unknown default: "unknown"
        }
        print("open at login: \(s)")
        exit(0)
    } catch {
        print("open at login: \(error.localizedDescription)")
        exit(1)
    }
} else {
    Prefs.registerDefaults()
    CoveApp.main()
}

@MainActor
enum Snapshotter {
    static func run(into dir: URL, dark: Bool) {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)

        let missing = IconCatalog.missingSymbols()
        if !missing.isEmpty { print("missing SF Symbols: \(missing.joined(separator: ", "))") }
        let model = AppModel(fixtures: true)
        model.loadFixtures()
        let size = NSSize(width: 1120, height: 700)
        for pane in Pane.allCases {
            model.section = pane
            shoot(pane.rawValue.lowercased(), size: size, RootView(), model: model, dir: dir, dark: dark)
        }
        model.section = .containers
        model.selectedContainer = model.containers.first { $0.name == "quirky_hopper" }?.id
        shoot("containers-stopped", size: size, RootView(), model: model, dir: dir, dark: dark)
        // the awkward rows: two ports, digest image + unhealthy, failed exit, healthy
        for name in ["billing-store-1", "billing-worker", "billing-ledger", "shop-db-1"] {
            model.selectedContainer = model.containers.first { $0.name == name }?.id
            shoot("containers-\(name)", size: size, RootView(), model: model, dir: dir, dark: dark)
        }
        shoot("containers-narrow", size: NSSize(width: 980, height: 600), RootView(), model: model, dir: dir, dark: dark)
        model.selectedContainer = model.containers.first { $0.name == "billing-ledger" }?.id
        model.detailTab = .terminal
        shoot("containers-terminal-stopped", size: size, RootView(), model: model, dir: dir, dark: dark)
        model.detailTab = .logs
        model.engine = .stopped
        shoot("engine-off", size: size, RootView(), model: model, dir: dir, dark: dark)
        model.loadFixtures()
        // the whole settings page, down to Updates
        model.section = .engine
        shoot("engine-tall", size: NSSize(width: 1120, height: 1500), RootView(), model: model, dir: dir, dark: dark)
        model.section = .containers
        shoot("logos", size: NSSize(width: 1120, height: 900), LogoSheet(), model: model, dir: dir, dark: dark)
        shoot("menubar", size: NSSize(width: 300, height: 510), MenuBarView().fixedSize(), model: model, dir: dir, dark: dark)
    }
    static func shoot(_ name: String, size: NSSize, _ view: some View, model: AppModel, dir: URL, dark: Bool, settle: Double = 0.9) {
        let host = NSHostingView(rootView: view.environmentObject(model).environmentObject(model.monitor).environmentObject(model.updater))
        let win = NSWindow(contentRect: NSRect(origin: .zero, size: size), styleMask: [.titled, .fullSizeContentView], backing: .buffered, defer: false)
        win.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        win.backgroundColor = .windowBackgroundColor
        win.contentView = host
        // Views that render on the display link (the terminal) need an
        // on-screen window; keep it nearly transparent.
        if ProcessInfo.processInfo.environment["COVE_SNAP_ONSCREEN"] != nil {
            win.setFrameOrigin(NSPoint(x: 40, y: 40))
            win.level = .floating  // occluded terminals stop drawing
        } else {
            win.setFrameOrigin(NSPoint(x: -20000, y: -20000))
        }
        if ProcessInfo.processInfo.environment["COVE_SNAP_KEY"] != nil {
            // focused-window look: accent-coloured selection
            NSApp.activate(ignoringOtherApps: true)
            win.makeKeyAndOrderFront(nil)
            wait(0.3)
            // and the container list focused, as after clicking a row
            func table(in v: NSView) -> NSTableView? {
                if let t = v as? NSTableView, t.numberOfRows > 0, t.selectedRow >= 0 { return t }
                for sub in v.subviews { if let t = table(in: sub) { return t } }
                return nil
            }
            if let t = table(in: host) { win.makeFirstResponder(t) }
        } else {
            win.orderFront(nil)
        }
        wait(settle)
        host.layoutSubtreeIfNeeded()
        if ProcessInfo.processInfo.environment["COVE_SNAP_ONSCREEN"] != nil {
            // what the window server actually shows
            let p = Process()
            p.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
            p.arguments = ["-x", "-o", "-l\(win.windowNumber)", dir.appendingPathComponent("\(name)\(dark ? "-dark" : "")-screen.png").path]
            try? p.run(); p.waitUntilExit()
        }
        // Render the whole window layer tree (frame view included) so
        // backgrounds drawn by layers show up, which cacheDisplay misses.
        let frameView = win.contentView!.superview!
        frameView.wantsLayer = true
        let scale = win.backingScaleFactor
        let px = NSSize(width: size.width * scale, height: size.height * scale)
        guard let ctx = CGContext(data: nil, width: Int(px.width), height: Int(px.height), bitsPerComponent: 8, bytesPerRow: 0,
                                  space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue),
              let layer = frameView.layer else { return }
        ctx.scaleBy(x: scale, y: scale)
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx, flipped: false)
        NSColor.windowBackgroundColor.setFill()
        NSRect(origin: .zero, size: size).fill()
        NSGraphicsContext.restoreGraphicsState()
        layer.render(in: ctx)
        // views that draw themselves (the terminal) don't show in the layer
        // tree: paint them over their frames with AppKit's display cache
        guard let img = ctx.makeImage() else { return }
        let rep = NSBitmapImageRep(cgImage: img)
        let url = dir.appendingPathComponent("\(name)\(dark ? "-dark" : "").png")
        try? rep.representation(using: .png, properties: [:])?.write(to: url)
        win.orderOut(nil)
        win.contentView = nil  // tear the views down, as closing a window would
        print(url.path)
    }


    static func wait(_ seconds: Double, until done: () -> Bool = { false }) {
        let end = Date().addingTimeInterval(seconds)
        while Date() < end && !done() {
            // pump AppKit events too, like NSApp.run(): window visibility
            // (occlusion) arrives as events, and the terminal only draws
            // while its window is visible
            if let e = NSApp.nextEvent(matching: .any, until: Date().addingTimeInterval(0.05), inMode: .default, dequeue: true) {
                NSApp.sendEvent(e)
            }
        }
    }

    /// Real engine, real data: exercises start, the events stream, logs and stats.
    static func live(into dir: URL, dark: Bool, select: String?) {
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        app.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let model = AppModel()
        wait(2) { model.engine == .running }
        if model.engine == .stopped {
            let t0 = Date()
            model.startEngine()
            wait(60) { model.engine == .running }
            print("start via app: \(model.engine) in \(Int(Date().timeIntervalSince(t0) * 1000)) ms \(model.error ?? "")")
        }
        wait(5) { !model.containers.isEmpty }
        print("containers: \(model.containers.map(\.name)) images: \(model.images.count) volumes: \(model.volumes.count)")
        let size = NSSize(width: 1120, height: 700)
        model.selectedContainer = model.containers.first { $0.name == select }?.id ?? model.containers.first(where: \.isRunning)?.id
        // COVE_SNAP_TYPE: what to type into the Terminal tab (for README shots)
        ContainerTerminal.autoType = (ProcessInfo.processInfo.environment["COVE_SNAP_TYPE"] ?? "echo typed-in-cove; uname -sm; stty size") + "\r"
        for tab in DetailTab.allCases {
            model.detailTab = tab
            shoot("live-\(tab.rawValue.lowercased())", size: size, RootView(), model: model, dir: dir, dark: dark, settle: tab == .terminal ? Double(ProcessInfo.processInfo.environment["COVE_SNAP_TERM_HOLD"] ?? "4") ?? 4 : tab == .stats ? 4 : 2)
        }
        for pane in [Pane.images, .volumes, .engine] {
            model.section = pane
            shoot("live-\(pane.rawValue.lowercased())", size: size, RootView(), model: model, dir: dir, dark: dark)
        }
        ExecSession.closeAllNow()
        shoot("live-menubar", size: NSSize(width: 300, height: 420), MenuBarView().fixedSize(), model: model, dir: dir, dark: dark)
    }

    /// The app icon at 1024 px (bundle.sh turns it into an .icns).
    static func icon(into url: URL) {
        _ = NSApplication.shared
        let view = AppIcon().frame(width: 1024, height: 1024)
        let r = ImageRenderer(content: view)
        r.scale = 1
        guard let cg = r.cgImage else { return }
        try? NSBitmapImageRep(cgImage: cg).representation(using: .png, properties: [:])?.write(to: url)
    }
}

/// Every bundled logo on its tile, to eyeball after regenerating BrandLogos.swift.
struct LogoSheet: View {
    var body: some View {
        let slugs = BrandLogos.icons.keys.sorted()
        LazyVGrid(columns: Array(repeating: GridItem(.fixed(70), spacing: 4), count: 15), spacing: 6) {
            ForEach(slugs, id: \.self) { slug in
                VStack(spacing: 2) {
                    ContainerIcon(art: IconCatalog.logoTile(slug), size: 32)
                    Text(slug).font(.system(size: 8)).lineLimit(1).frame(width: 68)
                }
            }
        }
        .padding(16)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
    }
}

struct AppIcon: View {
    var body: some View {
        ZStack {
            RoundedRectangle(cornerRadius: 185, style: .continuous)
                .fill(LinearGradient(colors: [Color(red: 0.09, green: 0.47, blue: 0.55), Color(red: 0.05, green: 0.24, blue: 0.33)],
                                     startPoint: .top, endPoint: .bottom))
                .frame(width: 824, height: 824)
                .shadow(color: .black.opacity(0.25), radius: 18, y: 10)
            Circle()
                .fill(RadialGradient(colors: [Color(red: 0.55, green: 0.93, blue: 0.88).opacity(0.55), .clear], center: .center, startRadius: 0, endRadius: 330))
                .frame(width: 660, height: 660)
                .offset(y: -90)
            Image(systemName: "water.waves")
                .font(.system(size: 400, weight: .semibold))
                .foregroundStyle(LinearGradient(colors: [.white, Color(red: 0.78, green: 0.97, blue: 0.95)], startPoint: .top, endPoint: .bottom))
                .offset(y: 20)
        }
        .frame(width: 1024, height: 1024)
    }
}
