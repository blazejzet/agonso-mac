// Codable mirrors of the daemon's control API types
// (`core/crates/agonso-core/src/control/types.rs` and the modules it references).
//
// Conventions:
// * JSON keys are snake_case; `APIClient` converts them to/from camelCase.
// * Unknown keys are ignored, so newer daemons with extra fields still decode.
// * Swift names drop the Rust `…View` suffix where it would clash with SwiftUI
//   (e.g. Rust `StatusView` is `DaemonStatus` here). Each type documents its origin.
// * Timestamps are Unix seconds (`u64` in Rust).

import Foundation

/// A machine's identity: its public key as a lowercase hex string (Rust `MachineId`).
typealias MachineID = String

// MARK: - Control file

/// How local clients find and authenticate to the daemon (`control.json`, Rust `ControlInfo`).
struct ControlInfo: Codable, Sendable, Equatable {
    var port: UInt16
    var token: String
    var pid: UInt32
    var version: String

    /// Base URL of the control API.
    var baseURL: URL { URL(string: "http://127.0.0.1:\(port)")! }
}

// MARK: - Machines and circle

/// A machine as seen by this daemon (Rust `MachineView`).
struct Machine: Codable, Sendable, Hashable, Identifiable {
    var id: MachineID
    var name: String
    /// Label used in `service.machine` names and by-name URLs.
    var slug: String
    var isSelf: Bool
    var isController: Bool
    var online: Bool
    var lastSeen: UInt64?
    var platform: String?
    var version: String?
    /// `direct`, `relay` or `mixed`, when connected.
    var connection: String?
    var lastError: String?
    /// Round-trip time of the connection, when known.
    var latencyMs: UInt64?

    /// First characters of the id, for display.
    var shortID: String { String(id.prefix(10)) }
}

/// The circle this machine belongs to (Rust `CircleView`).
struct CircleInfo: Codable, Sendable, Hashable, Identifiable {
    var id: String
    var name: String
    var controller: MachineID
    var isController: Bool
    var members: [Machine]
}

/// Response of `GET /v1/status` (Rust `StatusView`). The opaque `addr` is not modelled.
struct DaemonStatus: Codable, Sendable, Hashable {
    var version: String
    var me: Machine
    var circle: CircleInfo?
    var rendezvousUrl: String
    var workshopDir: String
    var proxyPort: UInt16
    var allowRemoteAgents: Bool
    /// The iroh relay in use, if any.
    var relayUrl: String?
    /// The relay setting changed: the daemon restarts to use it once no agent session runs.
    var relayRestartPending = false
    /// Port of the OpenAI-compatible model gateway (0 = disabled; `nil` from older daemons).
    var modelsPort: UInt16?
    /// The updater's state (`nil` from older daemons, or if it does not decode; see `init(from:)`).
    var update: UpdateStatus?
    /// Dev servers of sessions this Mac started elsewhere appear on its localhost (`false` from older daemons).
    var autoForwardSessionPorts = false
    /// Docker containers are exposed to the circle automatically (`false` from older daemons).
    var autoExposeDocker = false
    /// Agents installed on this Mac are connected to Agonso. `nil` from older daemons, which also
    /// lack `/v1/integrations` and `/v1/vscode/open` (so it doubles as a feature probe).
    var integrateAgents: Bool?

    private enum CodingKeys: String, CodingKey {
        case version, me, circle, rendezvousUrl, workshopDir, proxyPort, allowRemoteAgents, relayUrl, relayRestartPending, modelsPort, update
        case autoForwardSessionPorts, autoExposeDocker, integrateAgents
    }
}

extension DaemonStatus {
    /// Decodes like the synthesized initializer, except that an `update` object this app cannot
    /// decode is dropped instead of failing the whole status (which would look like a dead daemon).
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        version = try c.decode(String.self, forKey: .version)
        me = try c.decode(Machine.self, forKey: .me)
        circle = try c.decodeIfPresent(CircleInfo.self, forKey: .circle)
        rendezvousUrl = try c.decode(String.self, forKey: .rendezvousUrl)
        workshopDir = try c.decode(String.self, forKey: .workshopDir)
        proxyPort = try c.decode(UInt16.self, forKey: .proxyPort)
        allowRemoteAgents = try c.decode(Bool.self, forKey: .allowRemoteAgents)
        relayUrl = try c.decodeIfPresent(String.self, forKey: .relayUrl)
        relayRestartPending = try c.decodeIfPresent(Bool.self, forKey: .relayRestartPending) ?? false
        modelsPort = try c.decodeIfPresent(UInt16.self, forKey: .modelsPort)
        update = try? c.decodeIfPresent(UpdateStatus.self, forKey: .update)
        autoForwardSessionPorts = try c.decodeIfPresent(Bool.self, forKey: .autoForwardSessionPorts) ?? false
        autoExposeDocker = try c.decodeIfPresent(Bool.self, forKey: .autoExposeDocker) ?? false
        integrateAgents = try c.decodeIfPresent(Bool.self, forKey: .integrateAgents)
    }
}

// MARK: - Pairing

/// A machine asking to be added to the circle (Rust `pairing::JoinRequest`).
struct JoinRequest: Codable, Sendable, Hashable {
    var id: MachineID
    var name: String
    var platform: String
    var version: String

    var shortID: String { String(id.prefix(10)) }
}

/// State of a pairing in progress (Rust `PairingState`, internally tagged by `state`).
enum PairingState: Sendable, Hashable {
    /// Host: showing `code`, waiting for the controller to type it in.
    case showingCode(code: String, expiresAt: UInt64)
    /// Guest: connecting with the typed code.
    case connecting
    /// Guest: the code matched; the user must confirm adding this machine.
    case awaitingConfirmation(request: JoinRequest)
    /// Host: joined a circle. Guest: machine added.
    case done(circleName: String, machineName: String)
    case failed(error: String)
    case cancelled
    /// A state this app version does not know yet.
    case unknown(String)

    /// No further changes are expected.
    var isFinal: Bool {
        switch self {
        case .done, .failed, .cancelled: true
        default: false
        }
    }
}

extension PairingState: Codable {
    private enum CodingKeys: String, CodingKey {
        case state, code, expiresAt, request, circleName, machineName, error
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        let state = try c.decode(String.self, forKey: .state)
        switch state {
        case "showing_code":
            self = .showingCode(code: try c.decode(String.self, forKey: .code),
                                expiresAt: try c.decode(UInt64.self, forKey: .expiresAt))
        case "connecting":
            self = .connecting
        case "awaiting_confirmation":
            self = .awaitingConfirmation(request: try c.decode(JoinRequest.self, forKey: .request))
        case "done":
            self = .done(circleName: try c.decode(String.self, forKey: .circleName),
                         machineName: try c.decode(String.self, forKey: .machineName))
        case "failed":
            self = .failed(error: try c.decode(String.self, forKey: .error))
        case "cancelled":
            self = .cancelled
        default:
            self = .unknown(state)
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case let .showingCode(code, expiresAt):
            try c.encode("showing_code", forKey: .state)
            try c.encode(code, forKey: .code)
            try c.encode(expiresAt, forKey: .expiresAt)
        case .connecting:
            try c.encode("connecting", forKey: .state)
        case let .awaitingConfirmation(request):
            try c.encode("awaiting_confirmation", forKey: .state)
            try c.encode(request, forKey: .request)
        case let .done(circleName, machineName):
            try c.encode("done", forKey: .state)
            try c.encode(circleName, forKey: .circleName)
            try c.encode(machineName, forKey: .machineName)
        case let .failed(error):
            try c.encode("failed", forKey: .state)
            try c.encode(error, forKey: .error)
        case .cancelled:
            try c.encode("cancelled", forKey: .state)
        case let .unknown(state):
            try c.encode(state, forKey: .state)
        }
    }
}

/// A pairing job (Rust `PairingView`, which flattens `PairingState` into the same object).
struct PairingJob: Codable, Sendable, Hashable, Identifiable {
    var id: String
    /// `host` (this machine joins) or `guest` (this machine adds another).
    var role: String
    var state: PairingState

    private enum CodingKeys: String, CodingKey { case id, role }

    init(id: String, role: String, state: PairingState) {
        self.id = id
        self.role = role
        self.state = state
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        role = try c.decode(String.self, forKey: .role)
        state = try PairingState(from: decoder)
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(id, forKey: .id)
        try c.encode(role, forKey: .role)
        try state.encode(to: encoder)
    }
}

// MARK: - Services

/// Who may use a service (Rust `services::Visibility`, tagged by `type`).
enum Visibility: Sendable, Hashable {
    /// Every machine in the circle.
    case circle
    /// Only the listed machines.
    case machines([MachineID])
}

extension Visibility: Codable {
    private enum CodingKeys: String, CodingKey { case type, ids }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .type) {
        case "machines": self = .machines(try c.decodeIfPresent([MachineID].self, forKey: .ids) ?? [])
        default: self = .circle
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .circle:
            try c.encode("circle", forKey: .type)
        case let .machines(ids):
            try c.encode("machines", forKey: .type)
            try c.encode(ids, forKey: .ids)
        }
    }
}

/// A service exposed by a machine (Rust `services::ServiceInfo`).
struct ServiceInfo: Codable, Sendable, Hashable, Identifiable {
    /// DNS-label style name, unique per machine.
    var name: String
    var host: String
    var port: UInt16
    var visibility: Visibility
    /// Which provider created it (`manual`, `docker`, ...).
    var provider: String
    /// Protocol hint (`http`, `tcp`, `openai`, ...); see `ServiceProtocol`.
    var protocolName: String
    var description: String?

    var id: String { name }

    private enum CodingKeys: String, CodingKey {
        case name, host, port, visibility, provider, description
        case protocolName = "protocol"
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        host = try c.decodeIfPresent(String.self, forKey: .host) ?? "127.0.0.1"
        port = try c.decode(UInt16.self, forKey: .port)
        visibility = try c.decodeIfPresent(Visibility.self, forKey: .visibility) ?? .circle
        provider = try c.decodeIfPresent(String.self, forKey: .provider) ?? "manual"
        protocolName = try c.decodeIfPresent(String.self, forKey: .protocolName) ?? "tcp"
        description = try c.decodeIfPresent(String.self, forKey: .description)
    }

    /// The protocol as a known descriptor (or a generic one for unknown hints).
    var serviceProtocol: ServiceProtocol { ServiceProtocol.lookup(protocolName) }
}

/// Services one remote machine shares with us (Rust `RemoteServices`).
struct RemoteServices: Codable, Sendable, Hashable, Identifiable {
    var machine: Machine
    var services: [ServiceInfo]

    var id: MachineID { machine.id }
}

/// A local port tunnelled to a remote service (Rust `ForwardView`).
struct Forward: Codable, Sendable, Hashable, Identifiable {
    var machine: Machine
    var service: String
    var localPort: UInt16
    /// `127.0.0.1:<port>`.
    var url: String
    /// Created automatically for a dev server of a session this Mac started elsewhere
    /// (`false` from older daemons).
    var auto = false

    var id: UInt16 { localPort }

    private enum CodingKeys: String, CodingKey { case machine, service, localPort, url, auto }
}

extension Forward {
    /// Decodes like the synthesized initializer, with `auto` defaulting to `false`.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        machine = try c.decode(Machine.self, forKey: .machine)
        service = try c.decode(String.self, forKey: .service)
        localPort = try c.decode(UInt16.self, forKey: .localPort)
        url = try c.decode(String.self, forKey: .url)
        auto = try c.decodeIfPresent(Bool.self, forKey: .auto) ?? false
    }
}

/// Response of `GET /v1/services` (Rust `ServicesView`).
struct ServicesSnapshot: Codable, Sendable, Hashable {
    var local: [ServiceInfo]
    var remote: [RemoteServices]
    var forwards: [Forward]
    var proxyPort: UInt16
}

// MARK: - Workshop

/// A workshop file (Rust `WorkshopEntryView` = flattened `EntryView` + `author_name`).
struct WorkshopEntry: Codable, Sendable, Hashable, Identifiable {
    var path: String
    var size: UInt64
    var version: UInt64
    /// SHA-256 of the content (`nil` from older daemons).
    var hash: String?
    var author: MachineID
    var authorName: String
    var exec: Bool
    var updated: UInt64
    /// Authored on this machine, or approved by the user.
    var trusted: Bool
    /// An executable from another machine that waits for approval.
    var needsApproval: Bool
    /// Every kept version, newest first (`nil` from older daemons).
    var versions: [WorkshopVersion]?

    var id: String { path }
}

/// A kept version of a workshop file, synced to every Mac (Rust `VersionView`).
struct WorkshopVersion: Codable, Sendable, Hashable, Identifiable {
    var version: UInt64
    var author: MachineID
    var updated: UInt64
    /// Absolute path of the copy (`.versions/<path>@v<N>`).
    var file: String
    var current: Bool

    var id: UInt64 { version }
}

/// The external git repository of the workshop (Rust `workshop::git::GitState`).
struct WorkshopGit: Codable, Sendable, Hashable {
    var remote: String
    var branch: String
    var syncedAt: UInt64?
    var commit: String?
    var error: String?
}

/// Body of `POST /v1/workshop/git` (`remote` nil disconnects).
struct WorkshopGitRequest: Codable, Sendable {
    var remote: String?
    var branch: String?
}

/// A file kept local and not shared, with the reason (Rust `BlockedView`).
struct BlockedFile: Codable, Sendable, Hashable, Identifiable {
    var path: String
    var reason: String

    var id: String { path }
}

/// Response of `GET /v1/workshop` (Rust `WorkshopView`).
struct WorkshopSnapshot: Codable, Sendable, Hashable {
    var dir: String
    var digest: String
    var entries: [WorkshopEntry]
    var blocked: [BlockedFile]
    /// Files from circle members are trusted without asking (`nil` from older daemons).
    var autoApprove: Bool?
    var git: WorkshopGit?
}

// MARK: - Agents

/// An agent CLI as detected on a machine (Rust `agents::AdapterInfo`).
struct AdapterInfo: Codable, Sendable, Hashable, Identifiable {
    /// Adapter id, e.g. `claude-code`.
    var id: String
    var name: String
    var program: String
    var path: String?
    var installed: Bool
    /// Runtimes this adapter can be started in on that machine (`native`, `container`, ...).
    var runtimes: [String]

    /// The adapter can be started at all.
    var isAvailable: Bool { !runtimes.isEmpty }
}

/// Whether a session is still running (Rust `SessionStatus`, tagged by `state`).
enum SessionStatus: Sendable, Hashable {
    case running
    case exited(code: Int32?)
    case unknown(String)

    var isRunning: Bool { if case .running = self { true } else { false } }
}

extension SessionStatus: Codable {
    private enum CodingKeys: String, CodingKey { case state, code }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .state) {
        case "running": self = .running
        case "exited": self = .exited(code: try c.decodeIfPresent(Int32.self, forKey: .code))
        case let other: self = .unknown(other)
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .running:
            try c.encode("running", forKey: .state)
        case let .exited(code):
            try c.encode("exited", forKey: .state)
            try c.encode(code, forKey: .code)
        case let .unknown(state):
            try c.encode(state, forKey: .state)
        }
    }
}

/// A running (or recently finished) agent session (Rust `agents::SessionInfo`).
struct SessionInfo: Codable, Sendable, Hashable, Identifiable {
    var id: String
    var adapter: String
    var adapterName: String
    var runtime: String
    var cwd: String
    var title: String
    var startedAt: UInt64
    var startedBy: MachineID
    var status: SessionStatus
    var viewers: Int
    /// Set while the agent waits for the human (e.g. a permission prompt).
    var attention: Attention?
    /// When the session last produced output.
    var lastOutputAt: UInt64?
    /// TCP ports the session's processes listen on, e.g. dev servers (empty from older daemons).
    var ports: [UInt16] = []

    private enum CodingKeys: String, CodingKey {
        case id, adapter, adapterName, runtime, cwd, title, startedAt, startedBy, status, viewers, attention
        case lastOutputAt, ports
    }
}

extension SessionInfo {
    /// Decodes like the synthesized initializer, with `ports` defaulting to empty.
    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        adapter = try c.decode(String.self, forKey: .adapter)
        adapterName = try c.decode(String.self, forKey: .adapterName)
        runtime = try c.decode(String.self, forKey: .runtime)
        cwd = try c.decode(String.self, forKey: .cwd)
        title = try c.decode(String.self, forKey: .title)
        startedAt = try c.decode(UInt64.self, forKey: .startedAt)
        startedBy = try c.decode(MachineID.self, forKey: .startedBy)
        status = try c.decode(SessionStatus.self, forKey: .status)
        viewers = try c.decode(Int.self, forKey: .viewers)
        attention = try c.decodeIfPresent(Attention.self, forKey: .attention)
        lastOutputAt = try c.decodeIfPresent(UInt64.self, forKey: .lastOutputAt)
        ports = try c.decodeIfPresent([UInt16].self, forKey: .ports) ?? []
    }
}

/// What a waiting agent asks, with the answers it accepts (Rust `agents::attention::Attention`).
struct Attention: Codable, Sendable, Hashable {
    var prompt: String
    var choices: [AttentionChoice]
}

/// One possible answer: type `key`, then Enter if `enter` (Rust `agents::attention::Choice`).
struct AttentionChoice: Codable, Sendable, Hashable, Identifiable {
    var key: String
    var label: String
    var enter: Bool

    var id: String { key + "|" + label }
}

/// Agent CLIs and sessions on one machine (Rust `MachineAgents`).
struct MachineAgents: Codable, Sendable, Hashable, Identifiable {
    var machine: Machine
    var acceptsRemoteAgents: Bool
    var adapters: [AdapterInfo]
    var sessions: [SessionInfo]

    var id: MachineID { machine.id }
    /// Adapters that can actually be started (non-empty `runtimes`).
    var availableAdapters: [AdapterInfo] { adapters.filter(\.isAvailable) }
    /// Sessions can be started here from this machine.
    var canStartSessions: Bool { machine.isSelf || (acceptsRemoteAgents && machine.online) }
}

/// Response of `GET /v1/agents` (Rust `AgentsView`).
struct AgentsSnapshot: Codable, Sendable, Hashable {
    var machines: [MachineAgents]
}

/// Response of `POST /v1/agents` (Rust `StartedAgent`).
struct StartedAgent: Codable, Sendable, Hashable {
    var machine: Machine
    var session: SessionInfo
}

// MARK: - Configuration

/// User configuration (`GET /v1/config`, Rust `config::Config`). Only the fields the app uses
/// are required; everything else is optional so config changes do not break decoding.
struct DaemonConfig: Codable, Sendable, Hashable {
    var machineName: String
    var rendezvousUrl: String
    var allowRemoteAgents: Bool
    var controlPort: UInt16?
    var proxyPort: UInt16?
    var workshopDir: String?
    var containerImage: String?
    var disableRelay: Bool?
    /// The relay setting: unset = the edition's relay, `n0` = the public n0 relays, else a URL.
    var relayUrl: String?
    /// Install updates without asking (`nil` from older daemons).
    var autoUpdate: Bool?
    /// Update channel, e.g. `stable` (`nil` from older daemons).
    var updateChannel: String?
    /// Where other machines' projects are mounted (`nil` from older daemons).
    var mountsDir: String?
    /// Forward dev servers of sessions started here on other machines (`nil` from older daemons).
    var autoForwardSessionPorts: Bool?
    /// Expose running Docker containers to the circle (`nil` from older daemons).
    var autoExposeDocker: Bool?
    /// Mount projects other Macs share with this one (`nil` from older daemons).
    var autoMountProjects: Bool?
    /// Share the screen while macOS Screen Sharing is on (`nil` from older daemons).
    var autoShareScreen: Bool?
    /// Share SSH while Remote Login is on, with keys exchanged automatically (`nil` from older daemons).
    var autoShareSsh: Bool?
    /// Add `<machine>.agonso` entries to ~/.ssh (`nil` from older daemons).
    var sshClientConfig: Bool?
    /// Share model servers running on the Mac automatically (`nil` from older daemons).
    var autoShareModels: Bool?
    /// Keep the Mac from sleeping when idle while on AC power (`nil` from older daemons).
    var keepAwake: Bool?
    /// Approve workshop files from circle members automatically (`nil` from older daemons).
    var workshopAutoApprove: Bool?
    /// Whether Agonso is keeping the Mac awake right now (status only).
    var keptAwake: Bool?
    /// Look for agent sessions started outside Agonso (`nil` from older daemons).
    var externalSessions: Bool?
    /// Show them to the circle's controller (`nil` from older daemons).
    var shareExternalWithController: Bool?
    /// Show them to every machine of the circle (`nil` from older daemons).
    var shareExternalWithCircle: Bool?
    var phonesAnswerExternal: Bool?
    /// Share folders of sessions started from other Macs with them (`nil` from older daemons).
    var autoShareSessionFolders: Bool?
    /// Give agent sessions the Agonso MCP server (`nil` from older daemons).
    var sessionMcp: Bool?
    /// Register Agonso in the agents installed on this Mac (`nil` from older daemons).
    var integrateAgents: Bool?
    /// Ids of agents the user switched off individually (`nil` from older daemons).
    var integrationsDisabled: [String]?
    /// Install the VS Code extension and keep it updated automatically: `.unset` (JSON `null`) means
    /// the user has not decided yet (ask), `.unsupported` that the daemon doesn't know the setting.
    var vscodeExtensionAuto: OptionalSetting<Bool> = .unsupported
}

// MARK: - Requests

/// `POST /v1/circle/pair/guest`.
struct GuestPairRequest: Encodable, Sendable { var code: String }

/// `POST /v1/circle/pair/{id}/confirm`.
struct ConfirmRequest: Encodable, Sendable { var accept: Bool }

/// `POST /v1/services`. An empty `allow` means the whole circle.
struct ExposeRequest: Encodable, Sendable {
    var name: String
    var port: UInt16
    var host: String?
    var `protocol`: String?
    var description: String?
    /// Machine names/ids allowed to use the service.
    var allow: [String] = []
}

/// `POST /v1/forwards`.
struct ForwardRequest: Encodable, Sendable {
    /// Machine name, slug or id.
    var machine: String
    var service: String
    var localPort: UInt16?
}

/// `POST /v1/workshop/approve`.
struct ApproveRequest: Encodable, Sendable {
    var path: String
    /// The content being approved.
    var hash: String?
}

/// `POST /v1/agents`.
struct StartAgentRequest: Encodable, Sendable {
    /// Machine name/id; `nil` means this machine.
    var machine: String?
    var adapter: String
    var runtime: String?
    var cwd: String?
    var args: [String] = []
    /// Initial task for the agent.
    var prompt: String?
    var cols: UInt16?
    var rows: UInt16?
}

/// `POST /v1/agents/{machine}/{id}/input`.
struct InputRequest: Encodable, Sendable {
    var text: String
    /// Press Enter after the text.
    var enter: Bool
}

/// `PATCH /v1/config`. `nil` fields are left unchanged (and omitted from the JSON).
struct ConfigPatch: Encodable, Sendable {
    var machineName: String?
    var allowRemoteAgents: Bool?
    var rendezvousUrl: String?
    /// Install updates without asking.
    var autoUpdate: Bool?
    /// Update channel, e.g. `stable`.
    var updateChannel: String?
    /// Forward dev servers of sessions started here on other machines.
    var autoForwardSessionPorts: Bool?
    /// Expose running Docker containers to the circle.
    var autoExposeDocker: Bool?
    var autoMountProjects: Bool?
    var autoShareScreen: Bool?
    var autoShareSsh: Bool?
    var sshClientConfig: Bool?
    var autoShareModels: Bool?
    var keepAwake: Bool?
    var workshopAutoApprove: Bool?
    var externalSessions: Bool?
    var shareExternalWithController: Bool?
    var shareExternalWithCircle: Bool?
    var phonesAnswerExternal: Bool?
    var autoShareSessionFolders: Bool?
    var sessionMcp: Bool?
    /// Register Agonso in the agents installed on this Mac (prefer `POST /v1/integrations`,
    /// which also adds or removes the entries).
    var integrateAgents: Bool?
    /// Ids of agents switched off individually.
    var integrationsDisabled: [String]?
    /// Install the VS Code extension and keep it updated automatically (`false`: never automatically).
    var vscodeExtensionAuto: Bool?
    /// The relay: `default`, `n0`, `off` or the address of your own iroh-relay (see `RelayMode`).
    var relay: String?
}

/// Error payload of every failed request (`{"error": "..."}`).
struct ErrorBody: Decodable, Sendable { var error: String }

/// An empty body sent with POSTs that take no input.
struct EmptyBody: Encodable, Sendable {}

/// Accepts any JSON response whose content the caller does not need (e.g. `{"ok": true}`).
struct IgnoredResponse: Decodable, Sendable {
    init(from decoder: Decoder) throws {}
}

/// One machine's answer to `PATCH /v1/circle/config`.
struct MachineConfigResult: Codable, Sendable {
    var machine: Machine
    var config: DaemonConfig?
    var error: String?
}

/// Whose settings Settings → Automation shows: the circle's controller can change any member's.
enum SettingsTarget: Hashable, Sendable {
    case thisMac
    case machine(MachineID)
    case allMacs
}
