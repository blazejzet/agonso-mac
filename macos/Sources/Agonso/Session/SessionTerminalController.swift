import AppKit
import Observation
import SwiftTerm

/// Connects a SwiftTerm `TerminalView` to a session's attach WebSocket:
/// output is fed into the terminal, keystrokes and size changes are sent back.
@MainActor
@Observable
final class SessionTerminalController {
    /// Connection state shown in the viewer's status bar.
    enum Phase: Equatable {
        case connecting
        case attached
        case ended(code: Int32?)
        case disconnected(String)
    }

    let ref: SessionRef
    private(set) var phase: Phase = .connecting
    /// Title set by the program in the terminal (OSC 0/2), if any.
    private(set) var programTitle: String?

    @ObservationIgnored private let client: APIClient
    @ObservationIgnored private weak var terminal: TerminalView?
    @ObservationIgnored private var connection: AttachConnection?
    @ObservationIgnored private var delegate: Delegate?

    init(ref: SessionRef, client: APIClient) {
        self.ref = ref
        self.client = client
    }

    /// Called once the terminal view exists; starts the connection.
    func attach(to view: TerminalView) {
        terminal = view
        let delegate = Delegate(owner: self)
        self.delegate = delegate
        view.terminalDelegate = delegate
        connect()
    }

    /// Drop the current connection (if any) and attach again from a clean screen.
    func reconnect() {
        connection?.close()
        connection = nil
        terminal?.feed(text: "\u{1b}c") // full reset; the server resends the scrollback
        connect()
    }

    /// Stop viewing (the session keeps running). Called when the window closes.
    func detach() {
        connection?.close()
        connection = nil
    }

    // MARK: Private

    private func connect() {
        let size = terminal?.terminalDimensions
        guard let url = client.attachURL(machine: ref.machine.id, session: ref.session.id,
                                         cols: size?.cols ?? 120, rows: size?.rows ?? 36) else {
            phase = .disconnected("Invalid attach URL.")
            return
        }
        phase = .connecting
        let connection = AttachConnection(
            url: url,
            onMessage: { [weak self] message in self?.handle(message) },
            onClose: { [weak self] error in self?.handleClose(error) }
        )
        self.connection = connection
        connection.start()
    }

    private func handle(_ message: AttachProtocol.ServerMessage) {
        switch message {
        case let .output(data):
            if phase == .connecting { phase = .attached }
            terminal?.feed(byteArray: ArraySlice([UInt8](data)))
        case let .exit(code):
            phase = .ended(code: code)
            let suffix = code.map { " (exit code \($0))" } ?? ""
            terminal?.feed(text: "\r\n\u{1b}[2m[session ended\(suffix)]\u{1b}[0m\r\n")
            connection?.close()
            connection = nil
        case .unknown:
            break
        }
    }

    private func handleClose(_ error: String?) {
        if case .ended = phase { return }
        phase = .disconnected(error ?? "The connection was closed.")
        terminal?.feed(text: "\r\n\u{1b}[2m[disconnected]\u{1b}[0m\r\n")
        connection = nil
    }

    fileprivate func send(_ bytes: ArraySlice<UInt8>) {
        connection?.send(.input(Data(bytes)))
    }

    fileprivate func resized(cols: Int, rows: Int) {
        guard cols > 0, rows > 0 else { return }
        connection?.send(.resize(cols: UInt16(clamping: cols), rows: UInt16(clamping: rows)))
    }

    fileprivate func titleChanged(_ title: String) {
        programTitle = title.isEmpty ? nil : title
    }

    /// SwiftTerm delegate, kept separate so the controller's API stays small.
    private final class Delegate: TerminalViewDelegate {
        weak var owner: SessionTerminalController?
        init(owner: SessionTerminalController) { self.owner = owner }

        func sizeChanged(source: TerminalView, newCols: Int, newRows: Int) {
            owner?.resized(cols: newCols, rows: newRows)
        }
        func setTerminalTitle(source: TerminalView, title: String) { owner?.titleChanged(title) }
        func hostCurrentDirectoryUpdate(source: TerminalView, directory: String?) {}
        func send(source: TerminalView, data: ArraySlice<UInt8>) { owner?.send(data) }
        func scrolled(source: TerminalView, position: Double) {}
        func rangeChanged(source: TerminalView, startY: Int, endY: Int) {}
    }
}
