import SwiftUI

struct CoveApp: App {
    @StateObject private var model = AppModel()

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
