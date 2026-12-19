import AppKit
import ServiceManagement

/// "Open at login": the system owns this setting (System Settings → General
/// → Login Items), so the app reads it from there instead of keeping a copy.
enum LoginItem {
    static var status: SMAppService.Status { SMAppService.mainApp.status }

    static func set(_ on: Bool) throws {
        if on { try SMAppService.mainApp.register() } else { try SMAppService.mainApp.unregister() }
    }

    static func openSystemSettings() { SMAppService.openSystemSettingsLoginItems() }

    /// Login items need an app bundle; `swift run` or the bare binary has none.
    static var isAppBundle: Bool { Bundle.main.bundleURL.pathExtension == "app" }
}

/// Opened at login (or with `--background`): start in the menu bar only, with
/// no window and no Dock icon, until someone opens the window. Closing the
/// window later goes back to that menu-bar-only state, unless Engine →
/// Startup says to keep the Dock icon (Prefs.dockOnlyWithWindow).
@MainActor
enum QuietLaunch {
    /// The first main window that shows up gets closed.
    private(set) static var pending = false
    private static weak var mainWindow: NSWindow?
    /// The window taken off screen at launch; its late attach is not a reopen.
    private static weak var hidden: NSWindow?
    static let trace = ProcessInfo.processInfo.environment["COVE_TRACE_LAUNCH"] != nil

    /// Call from applicationDidFinishLaunching: the open-application Apple
    /// event, which says whether this is a login launch, is current only then.
    static func begin() {
        let ev = NSAppleEventManager.shared().currentAppleEvent
        let atLogin = ev?.eventID == kAEOpenApplication
            && ev?.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
        let quiet = atLogin || CommandLine.arguments.contains("--background")
        if trace { print("launch: event=\(ev.map { String(fourCharCode: $0.eventID) } ?? "none") atLogin=\(atLogin) quiet=\(quiet) windows=\(NSApp.windows.map(describe))"); fflush(stdout) }
        NotificationCenter.default.addObserver(forName: NSWindow.willCloseNotification, object: nil, queue: .main) { note in
            guard let w = note.object as? NSWindow, isMainWindow(w) else { return }
            MainActor.assumeIsolated { windowClosed(w) }
        }
        guard quiet else { return }
        NSApp.setActivationPolicy(.accessory)
        pending = true
        if let w = mainWindow ?? NSApp.windows.first(where: isMainWindow), w.isVisible {
            hide(w)
        }
        // SwiftUI may not open the window at all (or not yet): stop waiting
        // after a moment so a window the user opens later stays open.
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { pending = false }
    }

    /// The main window attached to its view (see AppModel.mainWindow).
    static func windowAppeared(_ w: NSWindow) {
        mainWindow = w
        if trace { print("launch: window \(describe(w)) pending=\(pending)"); fflush(stdout) }
        if w === hidden { return }
        if pending {
            hide(w)
        } else {
            showInDock()
        }
    }

    /// Someone asked for the window: show it, and the Dock icon.
    static func reveal() {
        pending = false
        showInDock()
    }

    /// The main window closed (Cmd+W, the close button): leave the Dock and
    /// the app switcher, if the setting says so. The menu bar item stays.
    private static func windowClosed(_ w: NSWindow) {
        guard UserDefaults.standard.bool(forKey: Prefs.dockOnlyWithWindow) else { return }
        if trace { print("launch: closed \(describe(w))"); fflush(stdout) }
        // willClose comes while the window is still on screen: switch once
        // it is gone, and only if no main window came back in the meantime.
        DispatchQueue.main.async {
            guard !NSApp.windows.contains(where: { isMainWindow($0) && $0.isVisible }) else { return }
            NSApp.setActivationPolicy(.accessory)
        }
    }

    private static func showInDock() {
        if NSApp.activationPolicy() != .regular { NSApp.setActivationPolicy(.regular) }
    }

    private static func hide(_ w: NSWindow) {
        pending = false
        hidden = w
        if trace { print("launch: closing \(describe(w))"); fflush(stdout) }
        // SwiftUI has already ordered the window in when the app finishes
        // launching, but nothing reached the screen yet: take it out in this
        // same run loop turn, and close it (so "Open Cove" makes a fresh one)
        // once SwiftUI is done setting it up.
        w.orderOut(nil)
        DispatchQueue.main.async { w.close() }
    }

    static func isMainWindow(_ w: NSWindow) -> Bool {
        w.identifier?.rawValue.hasPrefix("main") == true
    }

    private static func describe(_ w: NSWindow) -> String {
        "\(type(of: w))(\(w.identifier?.rawValue ?? "-"), visible=\(w.isVisible))"
    }
}

private extension String {
    init(fourCharCode c: UInt32) {
        self = String(decoding: [24, 16, 8, 0].map { UInt8((c >> $0) & 0xff) }, as: UTF8.self)
    }
}
