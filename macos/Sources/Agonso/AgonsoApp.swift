import AppKit
import SwiftUI

/// Process entry point: runs the self-test when asked (`--self-test`), otherwise the app.
@main
@MainActor
enum Main {
    static func main() {
        let arguments = CommandLine.arguments
        if arguments.contains("--self-test") {
            let sessionAdapter = arguments.firstIndex(of: "--session-test").flatMap { index in
                arguments.indices.contains(index + 1) ? arguments[index + 1] : nil
            }
            SelfTest.runAndExit(mutating: arguments.contains("--mutate"), sessionAdapter: sessionAdapter)
        }
        #if DEBUG
        if let index = arguments.firstIndex(of: "--render-panel"), arguments.indices.contains(index + 1) {
            PanelRenderer.runAndExit(directory: arguments[index + 1], dark: arguments.contains("--dark"),
                                     samples: arguments.contains("--samples"))
        }
        #endif
        AgonsoApp.main()
    }
}

/// The menu bar app. It has no Dock icon or windows (`LSUIElement`); everything lives
/// in the `MenuBarExtra` panel.
struct AgonsoApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        MenuBarExtra {
            MenuPanel()
                .environment(delegate.model)
        } label: {
            MenuBarIcon(model: delegate.model)
        }
        .menuBarExtraStyle(.window)
    }
}

/// The status item icon; hollow while the daemon is unreachable.
private struct MenuBarIcon: View {
    let model: AppModel

    var body: some View {
        Image(systemName: model.connection == .connected ? "circle.hexagongrid.fill" : "circle.hexagongrid")
    }
}

/// Starts the model at launch and stops an app-owned daemon before quitting.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let model = AppModel()
    private var terminating = false
    private var terminationReplied = false

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Also covers running the bare executable during development (no Info.plist).
        NSApp.setActivationPolicy(.accessory)
        model.start()
    }

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard !terminating else { return .terminateLater }
        terminating = true
        Task {
            await model.prepareForTermination()
            finishTermination()
        }
        // Quit anyway if the cleanup can't finish (a daemon that doesn't answer, or the main
        // actor unavailable). The timer runs in the modal mode `terminateLater` waits in.
        let fallback = Timer(timeInterval: 8, repeats: false) { [weak self] _ in
            MainActor.assumeIsolated { self?.finishTermination() }
        }
        RunLoop.main.add(fallback, forMode: .common)
        return .terminateLater
    }

    private func finishTermination() {
        guard !terminationReplied else { return }
        terminationReplied = true
        NSApp.reply(toApplicationShouldTerminate: true)
    }
}
