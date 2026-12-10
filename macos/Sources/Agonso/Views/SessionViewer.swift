import AppKit
import SwiftTerm
import SwiftUI

/// Content of a session window: the live terminal and a small status bar.
struct SessionViewer: View {
    let controller: SessionTerminalController
    let openInTerminal: @MainActor (SessionRef) -> Void

    var body: some View {
        VStack(spacing: 0) {
            TerminalRepresentable(controller: controller)
                .frame(minWidth: 480, minHeight: 260)
            Divider()
            HStack(spacing: DS.Space.m) {
                statusLabel
                Spacer()
                if case .disconnected = controller.phase {
                    Button("Reconnect") { controller.reconnect() }
                        .dsButton()
                }
                Button("Open in Terminal") { openInTerminal(controller.ref) }
                    .dsButton()
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 5)
        }
    }

    @ViewBuilder private var statusLabel: some View {
        switch controller.phase {
        case .connecting:
            HStack(spacing: DS.Space.s) { ProgressView().controlSize(.small); Text("Connecting…") }
                .dsDetail()
        case .attached:
            Label(controller.programTitle ?? "Attached · \(controller.ref.session.cwd)", systemImage: "circle.fill")
                .dsDetail()
                .lineLimit(1)
                .symbolRenderingMode(.multicolor)
        case let .ended(code):
            Label(code.map { "Session ended (exit code \($0))" } ?? "Session ended", systemImage: "stop.circle")
                .dsDetail()
        case let .disconnected(error):
            Label("Disconnected: \(error)", systemImage: "exclamationmark.triangle.fill")
                .font(.dsDetail).foregroundStyle(Tone.warning.text).lineLimit(1)
        }
    }
}

/// Wraps SwiftTerm's AppKit `TerminalView` for SwiftUI.
struct TerminalRepresentable: NSViewRepresentable {
    let controller: SessionTerminalController

    func makeNSView(context: Context) -> TerminalView {
        // A realistic initial frame gives the first attach a sensible size.
        let view = TerminalView(frame: NSRect(x: 0, y: 0, width: 900, height: 520),
                                font: NSFont.monospacedSystemFont(ofSize: 12, weight: .regular))
        view.optionAsMetaKey = true
        controller.attach(to: view)
        DispatchQueue.main.async { view.window?.makeFirstResponder(view) }
        return view
    }

    func updateNSView(_ nsView: TerminalView, context: Context) {}
}
