import Foundation

/// Frames of the session attach WebSocket (`GET /v1/agents/{machine}/{id}/attach`,
/// see `docs/CONTROL_API.md`). Every binary message starts with a kind byte.
enum AttachProtocol {
    /// Server → client.
    enum ServerMessage: Sendable, Equatable {
        /// Terminal output (`0x01` + bytes). The first frames carry the scrollback.
        case output(Data)
        /// The session ended (`0x02` + exit code as ASCII, possibly empty).
        case exit(code: Int32?)
        /// A kind this app does not know; ignored.
        case unknown(kind: UInt8)
    }

    /// Client → server.
    enum ClientMessage: Sendable, Equatable {
        /// Keyboard input (`0x01` + bytes).
        case input(Data)
        /// Terminal size (`0x02` + cols `u16` BE + rows `u16` BE).
        case resize(cols: UInt16, rows: UInt16)
        /// Stop viewing without stopping the session (`0x03`).
        case detach

        var encoded: Data {
            switch self {
            case let .input(bytes):
                return Data([0x01]) + bytes
            case let .resize(cols, rows):
                return Data([0x02, UInt8(cols >> 8), UInt8(cols & 0xff), UInt8(rows >> 8), UInt8(rows & 0xff)])
            case .detach:
                return Data([0x03])
            }
        }
    }

    /// Decodes one server frame; `nil` for an empty message.
    static func decode(_ frame: Data) -> ServerMessage? {
        guard let kind = frame.first else { return nil }
        let payload = frame.dropFirst()
        switch kind {
        case 0x01:
            return .output(Data(payload))
        case 0x02:
            let text = String(decoding: payload, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            return .exit(code: Int32(text))
        default:
            return .unknown(kind: kind)
        }
    }
}

/// One WebSocket connection to a session. Callbacks are delivered on the main actor.
@MainActor
final class AttachConnection {
    private let url: URL
    private let onMessage: @MainActor (AttachProtocol.ServerMessage) -> Void
    private let onClose: @MainActor (_ error: String?) -> Void
    private let session: URLSession
    private var task: URLSessionWebSocketTask?
    private var receiveLoop: Task<Void, Never>?
    private var closedByUs = false

    init(url: URL,
         onMessage: @escaping @MainActor (AttachProtocol.ServerMessage) -> Void,
         onClose: @escaping @MainActor (_ error: String?) -> Void) {
        self.url = url
        self.onMessage = onMessage
        self.onClose = onClose
        let configuration = URLSessionConfiguration.ephemeral
        configuration.connectionProxyDictionary = [:]
        configuration.timeoutIntervalForRequest = 3600 // idle sessions are normal
        session = URLSession(configuration: configuration)
    }

    func start() {
        let task = session.webSocketTask(with: url)
        task.maximumMessageSize = 16 * 1024 * 1024 // the first frame carries the scrollback
        self.task = task
        task.resume()
        receiveLoop = Task { [weak self] in
            while !Task.isCancelled {
                do {
                    let message = try await task.receive()
                    guard let self else { return }
                    switch message {
                    case let .data(data):
                        if let decoded = AttachProtocol.decode(data) { self.onMessage(decoded) }
                    case let .string(text):
                        // Not part of the protocol, but show it rather than drop it.
                        self.onMessage(.output(Data(text.utf8)))
                    @unknown default:
                        break
                    }
                } catch {
                    guard let self else { return }
                    if !self.closedByUs { self.onClose(error.localizedDescription) }
                    return
                }
            }
        }
    }

    func send(_ message: AttachProtocol.ClientMessage) {
        guard let task else { return }
        task.send(.data(message.encoded)) { _ in }
    }

    /// Detach politely and close the socket.
    func close() {
        guard !closedByUs else { return }
        closedByUs = true
        if let task {
            task.send(.data(AttachProtocol.ClientMessage.detach.encoded)) { _ in
                task.cancel(with: .normalClosure, reason: nil)
            }
        }
        receiveLoop?.cancel()
        session.finishTasksAndInvalidate()
    }
}
