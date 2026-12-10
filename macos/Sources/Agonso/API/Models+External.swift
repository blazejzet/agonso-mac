import Foundation

// Agent sessions started outside Agonso (Rust `agents::external`): Claude Code and Codex in
// VS Code, Xcode, a terminal... Agonso lists them, shows their conversations and continues
// them in its own sessions.

/// One session found outside Agonso (Rust `ExternalSession`).
struct ExternalSession: Codable, Sendable, Hashable, Identifiable {
    var id: String
    /// `claude-code` or `codex`.
    var agent: String
    var agentName: String
    /// `vscode`, `xcode`, `cursor`, `jetbrains`, `terminal`, `claude-app`, `codex-app`, `sdk`, `other`.
    var source: String
    var sourceName: String
    var cwd: String
    var title: String
    /// `working`, `ready` or `closed`.
    var state: String
    /// The app that started it still has it open.
    var open: Bool
    var startedAt: UInt64?
    var updatedAt: UInt64
    var lastMessage: String?
    var pid: UInt32?

    var isWorking: Bool { state == "working" }
    var isClosed: Bool { state == "closed" }

    var stateText: String {
        switch state {
        case "working": "working"
        case "ready": "open, waiting for you"
        case "closed": "closed"
        default: state
        }
    }

    /// SF Symbol for the app it runs in.
    var sourceSymbol: String {
        switch source {
        case "vscode", "cursor", "jetbrains": "chevron.left.forwardslash.chevron.right"
        case "xcode": "hammer"
        case "terminal": "terminal"
        case "claude-app", "codex-app": "app"
        default: "questionmark.app"
        }
    }
}

/// The external sessions of one machine (Rust `MachineExternal`).
struct MachineExternal: Codable, Sendable, Hashable, Identifiable {
    var machine: Machine
    var sessions: [ExternalSession]

    var id: MachineID { machine.id }
}

/// Response of `GET /v1/external` (Rust `ExternalView`).
struct ExternalSnapshot: Codable, Sendable, Hashable {
    /// This Mac looks for outside sessions.
    var enabled: Bool
    var machines: [MachineExternal]
}

/// One message of a conversation (Rust `TranscriptMessage`).
struct TranscriptMessage: Codable, Sendable, Hashable {
    /// `user`, `assistant`, `tool` or `event`.
    var role: String
    var text: String
    var at: UInt64?
}

/// Response of `GET /v1/external/{machine}/{id}` (Rust `ExternalTranscript`).
struct ExternalTranscript: Codable, Sendable, Hashable {
    var session: ExternalSession
    var messages: [TranscriptMessage]
    var truncated: Bool
}

/// `POST /v1/external/resume`.
struct ExternalResumeRequest: Encodable, Sendable {
    var machine: MachineID?
    var id: String
    var agent: String?
    /// `nil`: fork only while the original is still open in its app.
    var fork: Bool?
    var cols: UInt16?
    var rows: UInt16?
}

/// Identifies an external session on a machine.
struct ExternalRef: Hashable, Sendable {
    var machine: Machine
    var session: ExternalSession

    var key: String { "\(machine.id)/\(session.agent)/\(session.id)" }
}
