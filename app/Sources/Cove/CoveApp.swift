import SwiftUI

final class AppDelegate: NSObject, NSApplicationDelegate {
    func applicationDidFinishLaunching(_ notification: Notification) {
        MainActor.assumeIsolated { QuietLaunch.begin() }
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
                .frame(minWidth: 900, minHeight: 540)
        }
        .defaultSize(width: 1120, height: 700)
        .windowToolbarStyle(.unified)
        .commands {
            CommandGroup(replacing: .newItem) {}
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
            MenuBarView().environmentObject(model).environmentObject(model.monitor)
        } label: {
            Image(systemName: model.engine == .running ? "water.waves" : "water.waves.slash")
        }
        .menuBarExtraStyle(.window)
    }
}
