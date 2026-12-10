import AppKit
import SwiftUI

/// Opens one window per attached session (an embedded terminal) and detaches when it closes.
@MainActor
final class SessionWindowManager {
    static let shared = SessionWindowManager()

    private var windows: [String: Entry] = [:]

    /// At least one session viewer is open (used to postpone an app relaunch).
    var hasOpenWindows: Bool { !windows.isEmpty }

    private struct Entry {
        let window: NSWindow
        let controller: SessionTerminalController
        let delegate: WindowDelegate
    }

    /// Show the session's window, creating it (and attaching) if needed.
    /// `openInTerminal` is offered in the viewer as a secondary action.
    func open(_ ref: SessionRef, client: APIClient, openInTerminal: @escaping @MainActor (SessionRef) -> Void) {
        let key = "\(ref.machine.id)/\(ref.session.id)"
        if let entry = windows[key] {
            if case .disconnected = entry.controller.phase { entry.controller.reconnect() }
            show(entry.window)
            return
        }

        let controller = SessionTerminalController(ref: ref, client: client)
        let hosting = NSHostingController(rootView: SessionViewer(controller: controller, openInTerminal: openInTerminal))
        hosting.sizingOptions = [] // the window decides the size; the terminal follows

        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 560),
                              styleMask: [.titled, .closable, .miniaturizable, .resizable],
                              backing: .buffered, defer: false)
        window.contentViewController = hosting
        window.setContentSize(NSSize(width: 900, height: 560))
        window.title = ref.session.title
        window.subtitle = ref.machine.isSelf ? "\(ref.machine.name) (this Mac)" : ref.machine.name
        window.isReleasedWhenClosed = false
        window.center()

        let delegate = WindowDelegate { [weak self] in
            controller.detach()
            self?.windows[key] = nil
        }
        window.delegate = delegate
        windows[key] = Entry(window: window, controller: controller, delegate: delegate)
        show(window)
    }

    private func show(_ window: NSWindow) {
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
    }

    private final class WindowDelegate: NSObject, NSWindowDelegate {
        let onClose: @MainActor () -> Void
        init(onClose: @escaping @MainActor () -> Void) { self.onClose = onClose }

        func windowWillClose(_ notification: Notification) {
            MainActor.assumeIsolated { onClose() }
        }
    }
}
