import SwiftUI
import UserNotifications

final class AppDelegate: NSObject, NSApplicationDelegate, UNUserNotificationCenterDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        MainActor.assumeIsolated { QuietLaunch.begin() }
        // notifications need an app bundle (there is none under `swift run`)
        if LoginItem.isAppBundle { UNUserNotificationCenter.current().delegate = self }
    }
    /// The update notification was clicked.
    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                withCompletionHandler done: @escaping () -> Void) {
        DispatchQueue.main.async { MainActor.assumeIsolated { Updater.showApp() } }
        done()
    }
    /// Opened again (Finder, Spotlight, the notification) while only in the
    /// menu bar: come back to the Dock; SwiftUI then opens the main window.
    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        MainActor.assumeIsolated {
            if QuietLaunch.trace { print("launch: reopen visible=\(hasVisibleWindows) policy=\(NSApp.activationPolicy().rawValue)"); fflush(stdout) }
            QuietLaunch.reveal()
        }
        return true
    }
    /// Closing the window keeps Cove in the menu bar.
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }
    /// Docker would leave open terminal shells running in their containers.
    func applicationWillTerminate(_ notification: Notification) { ExecSession.closeAllNow() }
}

struct CoveApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @StateObject private var model = AppModel(autoStart: true)

    var body: some Scene {
        Window("Cove", id: "main") {
            RootView()
                .environmentObject(model)
                .environmentObject(model.monitor)
                .environmentObject(model.updater)
                .frame(minWidth: 900, minHeight: 540)
        }
        .defaultSize(width: 1120, height: 700)
        .windowToolbarStyle(.unified)
        .commands {
            CommandGroup(replacing: .newItem) {}
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { model.updater.check(manual: true) }
                    .disabled(!model.updater.enabled || model.updater.busy)
            }
            CommandMenu("Engine") {
                Button("Start Engine") { model.startEngine() }
                    .disabled(model.engine != .stopped)
                Button("Stop Engine") { model.stopEngine() }
                    .disabled(model.engine != .running)
                Divider()
                Button("Reclaim Memory Now") { model.reclaim() }
                    .disabled(model.engine != .running)
            }
        }

        MenuBarExtra {
            MenuBarView().environmentObject(model).environmentObject(model.monitor).environmentObject(model.updater)
        } label: {
            Image(systemName: model.engine == .running ? "water.waves" : "water.waves.slash")
        }
        .menuBarExtraStyle(.window)
    }
}
