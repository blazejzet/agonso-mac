// Codable mirrors of the control API types for connecting the agents installed on this Mac to
// Agonso (`GET`/`POST /v1/integrations`) and for opening folders in VS Code on any Mac
// (`POST /v1/vscode/open`); see `Models.swift` for conventions. Optional fields decode with
// defaults, and both routes are missing (HTTP 404) on older daemons.

import Foundation

// MARK: - Agent integrations

/// One coding agent whose configuration Agonso can register itself in (Rust
/// `integrations::IntegrationView`; renamed so it does not read like a SwiftUI view).
struct AgentIntegration: Decodable, Sendable, Hashable, Identifiable {
    /// Where the agent stands (Rust `IntegrationState`, flattened into the object: `state` and
    /// `reason` are top-level keys).
    enum State: Sendable, Hashable {
        /// Agonso is registered (and up to date).
        case connected
        /// Installed, Agonso not registered (yet).
        case notConnected
        /// The user has their own `agonso` entry, which Agonso leaves alone.
        case manual
        /// Can't be changed safely, e.g. a configuration file with comments.
        case unsupported(reason: String)
        /// A state this app does not know (a newer daemon).
        case unknown(String)
    }

    /// Stable id: `claude-code`, `codex`, `opencode`, `gemini-cli`, `cursor`, `vscode`, ...
    var id: String
    var name: String
    /// The agent seems installed for this user.
    var detected: Bool
    /// The user wants it connected (the master switch is on and this agent is not switched off).
    var enabled: Bool
    var state: State
    /// The configuration file Agonso edits.
    var configPath: String
    /// The agent's global instruction file, if it has one.
    var instructionsFile: String?

    private enum CodingKeys: String, CodingKey {
        case id, name, detected, enabled, state, reason, configPath, instructionsFile
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        name = try c.decodeIfPresent(String.self, forKey: .name) ?? id
        detected = try c.decodeIfPresent(Bool.self, forKey: .detected) ?? false
        enabled = try c.decodeIfPresent(Bool.self, forKey: .enabled) ?? false
        configPath = try c.decodeIfPresent(String.self, forKey: .configPath) ?? ""
        instructionsFile = try c.decodeIfPresent(String.self, forKey: .instructionsFile)
        switch try c.decodeIfPresent(String.self, forKey: .state) ?? "" {
        case "connected": state = .connected
        case "not_connected": state = .notConnected
        case "manual": state = .manual
        case "unsupported": state = .unsupported(reason: try c.decodeIfPresent(String.self, forKey: .reason) ?? "")
        case let other: state = .unknown(other)
        }
    }

    /// The per-agent switch can change something (Agonso does not touch manual or unsupported setups).
    var isSwitchable: Bool {
        switch state {
        case .connected, .notConnected: true
        case .manual, .unsupported, .unknown: false
        }
    }
}

/// `POST /v1/integrations`: connect or disconnect one agent, or every agent when `id` is `nil`.
struct IntegrationRequest: Encodable, Sendable {
    /// Integration id; `nil` (omitted) means every agent and also sets the master switch.
    var id: String?
    var connect: Bool
}

// MARK: - VS Code

/// `POST /v1/vscode/open`: VS Code for a folder on a machine (it runs where the folder is).
struct VSCodeOpenRequest: Encodable, Sendable {
    /// Machine name, slug or id.
    var machine: String
    /// The folder on that machine.
    var path: String
}

/// Response of `POST /v1/vscode/open` (Rust `VsCodeOpened`). For another Mac, `url` is a local
/// browser URL of the VS Code web server started there; for this Mac the daemon already opened
/// the desktop app (`localPort` is `nil`).
struct VSCodeOpened: Decodable, Sendable, Hashable {
    var url: String
    /// The local port the remote VS Code is forwarded to (`nil` for this Mac).
    var localPort: UInt16?
    var machine: Machine
    /// The folder, resolved on that machine.
    var path: String

    /// The URL to open in the browser here, when VS Code runs on another Mac.
    /// Only a page on this Mac (the forwarded port) is opened.
    var browserURL: URL? {
        guard localPort != nil, let parsed = URL(string: url), parsed.scheme == "http",
              let host = parsed.host?.lowercased(),
              host == "127.0.0.1" || host == "localhost" || host.hasSuffix(".localhost") else { return nil }
        return parsed
    }
}
