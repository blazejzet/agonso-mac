// Codable mirrors of the control API types added for models, desktops, diagnostics,
// session peeking and workshop history/linking (see `Models.swift` for conventions).

import Foundation

// MARK: - Models

/// A model server found running on this machine (Rust `models::DetectedServer`).
struct DetectedServer: Codable, Sendable, Hashable, Identifiable {
    /// Server id, e.g. `lmstudio` or `ollama`; also the service name when shared.
    var id: String
    var name: String
    var port: UInt16
    var models: [String]
    /// Currently shared with the circle as an `openai` service.
    var shared: Bool
    /// local-mlx's version when this is DeepFellow Local MLX.
    var localMlxVersion: String? = nil
    /// Agonso's own key for the server (DeepFellow Local MLX only).
    var access: ServerAccess? = nil
}

/// Where Agonso's API key for a model server stands (Rust `models::ServerAccess`).
struct ServerAccess: Codable, Sendable, Hashable {
    /// `none`, `pending`, `approved`, `denied`, `expired` or `revoked`.
    var state: String
    /// The server refuses requests without a key.
    var keyRequired: Bool = false
    var message: String? = nil

    var canAsk: Bool { state != "approved" && state != "pending" }
}

/// Where a model is served (Rust `models::gateway::Backend`, tagged by `type`).
enum ModelBackend: Sendable, Hashable {
    /// A server on this machine.
    case local(port: UInt16, label: String)
    /// A server another machine shares as an `openai` service.
    case remote(machine: MachineID, machineSlug: String, service: String)
    case unknown(String)
}

extension ModelBackend: Codable {
    private enum CodingKeys: String, CodingKey { case type, port, label, machine, machineSlug, service }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "local":
            self = .local(port: try c.decode(UInt16.self, forKey: .port),
                          label: try c.decodeIfPresent(String.self, forKey: .label) ?? "")
        case "remote":
            self = .remote(machine: try c.decode(MachineID.self, forKey: .machine),
                           machineSlug: try c.decodeIfPresent(String.self, forKey: .machineSlug) ?? "",
                           service: try c.decodeIfPresent(String.self, forKey: .service) ?? "")
        case let other:
            self = .unknown(other)
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .local(port, label):
            try c.encode("local", forKey: .type)
            try c.encode(port, forKey: .port)
            try c.encode(label, forKey: .label)
        case let .remote(machine, machineSlug, service):
            try c.encode("remote", forKey: .type)
            try c.encode(machine, forKey: .machine)
            try c.encode(machineSlug, forKey: .machineSlug)
            try c.encode(service, forKey: .service)
        case let .unknown(type):
            try c.encode(type, forKey: .type)
        }
    }

    var isLocal: Bool { if case .local = self { true } else { false } }
}

/// A model reachable through the gateway (Rust `models::gateway::ModelRoute`).
struct ModelRoute: Codable, Sendable, Hashable, Identifiable {
    /// The model id as the server reports it.
    var id: String
    /// Unambiguous name to use with the gateway (includes the machine).
    var alias: String
    /// Name of the machine serving it.
    var machine: String
    var backend: ModelBackend
}

/// Response of `GET /v1/models` (Rust `ModelsView`).
struct ModelsSnapshot: Codable, Sendable, Hashable {
    /// `http://127.0.0.1:<port>/v1`, or `nil` when the gateway is disabled.
    var gatewayUrl: String?
    /// Model servers running on this machine.
    var servers: [DetectedServer]
    /// Every model reachable from here.
    var models: [ModelRoute]
}

/// `POST /v1/models/share`. An empty `allow` means the whole circle.
struct ShareModelRequest: Encodable, Sendable {
    var server: String
    var allow: [String] = []
}

// MARK: - Desktop

/// Response of `GET /v1/desktop` (Rust `DesktopShareView`).
struct DesktopStatus: Codable, Sendable, Hashable {
    /// macOS Screen Sharing answers on this machine.
    var screenSharingEnabled: Bool
    /// This Mac's screen is shared with the circle (as the `screen` service).
    var shared: Bool

    /// Name of the service through which a machine shares its screen.
    static let serviceName = "screen"
}

/// `POST /v1/desktop/share`. An empty `allow` means the whole circle.
struct DesktopShareRequest: Encodable, Sendable { var allow: [String] = [] }

/// `POST /v1/desktop/open`.
struct DesktopOpenRequest: Encodable, Sendable { var machine: String }

/// Response of `POST /v1/desktop/open` (Rust `DesktopOpened`); the daemon opens Screen Sharing itself.
struct DesktopOpened: Codable, Sendable, Hashable {
    var machine: Machine
    var url: String
    var localPort: UInt16
}

// MARK: - Diagnostics

/// One check of `GET /v1/doctor` (Rust `DoctorCheck`).
struct DoctorCheck: Codable, Sendable, Hashable, Identifiable {
    var name: String
    /// `ok`, `warn` or `fail`.
    var status: String
    var detail: String

    var id: String { name }

    /// Severity of a check.
    enum Level: Sendable { case ok, warn, fail, unknown }

    var level: Level {
        switch status {
        case "ok": .ok
        case "warn": .warn
        case "fail": .fail
        default: .unknown
        }
    }
}

/// Response of `GET /v1/doctor` (Rust `DoctorReport`).
struct DoctorReport: Codable, Sendable, Hashable {
    var checks: [DoctorCheck]
}

// MARK: - Sessions

/// Recent output of a session without attaching (Rust `SessionPeek`).
struct SessionPeek: Codable, Sendable, Hashable {
    /// Output with terminal escape sequences removed.
    var text: String
    /// The session has ended.
    var exited: Bool
    /// Its exit code, when it ended with one.
    var exitCode: Int32?

    /// `APIClient` converts snake_case keys, so `exit_code` arrives as `exitCode`.
    enum CodingKeys: String, CodingKey {
        case text, exited, exitCode
    }

    init(text: String, exited: Bool = false, exitCode: Int32? = nil) {
        self.text = text
        self.exited = exited
        self.exitCode = exitCode
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        text = try c.decode(String.self, forKey: .text)
        exited = try c.decodeIfPresent(Bool.self, forKey: .exited) ?? false
        exitCode = try c.decodeIfPresent(Int32.self, forKey: .exitCode)
    }
}

// MARK: - Workshop history and linking

/// An earlier version of a workshop file (Rust `workshop::HistoryEntry`).
struct WorkshopHistoryEntry: Codable, Sendable, Hashable, Identifiable {
    /// Opaque id used to restore it.
    var id: String
    var savedAt: UInt64
    /// `v<version>-<hash prefix>` of the replaced version, or `local`.
    var label: String
    var size: UInt64
}

/// `POST /v1/workshop/restore`.
struct WorkshopRestoreRequest: Encodable, Sendable {
    var path: String
    var id: String
}

/// `POST /v1/workshop/link`.
struct WorkshopLinkRequest: Encodable, Sendable {
    /// Project directory to add CLAUDE.md / AGENTS.md instructions to.
    var projectDir: String?
    /// Also update the agents' global instruction files.
    var global: Bool
}

/// Response of `POST /v1/workshop/link` (Rust `WorkshopLinkResult`).
struct WorkshopLinkResult: Codable, Sendable, Hashable {
    /// Files that were created or updated.
    var files: [String]
    /// Command to also register the MCP server with Claude Code.
    var mcpHint: String
}

// MARK: - Circle-wide approvals

/// A workshop file somewhere in the circle that waits for approval (Rust `ApprovalItem`).
struct ApprovalItem: Codable, Sendable, Hashable, Identifiable {
    /// The machine where the file waits (approval is per machine).
    var machine: Machine
    var path: String
    var author: MachineID
    var authorName: String
    var version: UInt64
    var size: UInt64
    /// SHA-256 of the waiting content (`nil` from older daemons).
    var hash: String?
    /// This Mac may approve it (always for itself; for others when they accept approvals from us).
    var canApprove: Bool

    var id: String { "\(machine.id)/\(path)" }
}

/// Response of `GET /v1/approvals` (Rust `ApprovalsView`).
struct ApprovalsSnapshot: Codable, Sendable, Hashable {
    var items: [ApprovalItem]
}

/// `POST /v1/approvals`.
struct ApproveOnRequest: Encodable, Sendable {
    /// Machine name/id; `nil` means this machine.
    var machine: String?
    var path: String
    /// The content being approved: what was read, not whatever is there by now.
    var hash: String?
}

/// Response of `GET /v1/approvals/content` (Rust `FileContent`).
struct FileContent: Codable, Sendable, Hashable {
    var path: String
    var text: String
    var truncated: Bool
    /// SHA-256 of the whole file this text was read from.
    var hash: String?
}
