import Foundation

/// Typed wrappers for every control API route (see `control/server.rs`).
extension APIClient {
    // MARK: Status and circle

    func status() async throws -> DaemonStatus { try await get("/v1/status") }

    /// Start joining a circle: the daemon opens a pairing and returns the code to show.
    func pairHost() async throws -> PairingJob { try await asking.post("/v1/circle/pair/host") }

    /// Start adding another machine with the code it shows.
    func pairGuest(code: String) async throws -> PairingJob {
        try await post("/v1/circle/pair/guest", body: GuestPairRequest(code: code))
    }

    func pairing(id: String) async throws -> PairingJob {
        try await get("/v1/circle/pair/\(id.pathSegmentEncoded)")
    }

    func cancelPairing(id: String) async throws {
        _ = try await delete("/v1/circle/pair/\(id.pathSegmentEncoded)", as: IgnoredResponse.self)
    }

    func confirmPairing(id: String, accept: Bool) async throws -> PairingJob {
        try await asking.post("/v1/circle/pair/\(id.pathSegmentEncoded)/confirm", body: ConfirmRequest(accept: accept))
    }

    /// Remove a member (controller only).
    func removeMember(_ machine: MachineID) async throws {
        _ = try await delete("/v1/circle/members/\(machine.pathSegmentEncoded)", as: IgnoredResponse.self)
    }

    func leaveCircle() async throws {
        _ = try await post("/v1/circle/leave", as: IgnoredResponse.self)
    }

    // MARK: Services

    func services() async throws -> ServicesSnapshot { try await get("/v1/services") }

    func expose(_ request: ExposeRequest) async throws -> ServiceInfo {
        try await asking.post("/v1/services", body: request)
    }

    func unexpose(_ name: String) async throws {
        _ = try await delete("/v1/services/\(name.pathSegmentEncoded)", as: IgnoredResponse.self)
    }

    func forward(_ request: ForwardRequest) async throws -> Forward {
        try await post("/v1/forwards", body: request)
    }

    func unforward(localPort: UInt16) async throws {
        _ = try await delete("/v1/forwards/\(localPort)", as: IgnoredResponse.self)
    }

    /// Services worth exposing that are not exposed yet (Docker containers, model servers).
    func serviceCandidates() async throws -> [ServiceInfo] { try await get("/v1/services/candidates") }

    // MARK: Projects

    func projects() async throws -> ProjectsSnapshot { try await get("/v1/projects") }

    /// Share a folder; an empty `allow` shares it with the whole circle.
    func shareProject(_ request: ShareProjectRequest) async throws -> ProjectInfo {
        try await post("/v1/projects/share", body: request)
    }

    @discardableResult
    func unshareProject(_ name: String) async throws -> Bool {
        try await post("/v1/projects/unshare", body: UnshareProjectRequest(name: name), as: RemovedResponse.self).removed
    }

    /// Mount a remote project as a local folder (`<mounts_dir>/<machine-slug>/<project>`).
    func mountProject(machine: String, project: String) async throws -> ProjectMount {
        try await post("/v1/projects/mount", body: MountRequest(machine: machine, project: project))
    }

    @discardableResult
    func unmountProject(machine: String, project: String) async throws -> Bool {
        try await post("/v1/projects/unmount", body: MountRequest(machine: machine, project: project),
                       as: RemovedResponse.self).removed
    }

    /// How long a move may take: it packs and transfers a whole repository.
    static let moveTimeout: TimeInterval = 30 * 60

    /// Move a session (or a folder) with its files, git state and conversation to another machine.
    /// Returns when the agent runs there, which can take minutes (uses `moveTimeout`).
    func move(_ request: MoveRequest) async throws -> MoveResult {
        try await withTimeout(Self.moveTimeout).post("/v1/projects/move", body: request)
    }

    // MARK: Models

    func models() async throws -> ModelsSnapshot { try await get("/v1/models") }

    /// Share a local model server (by server id) as an `openai` service.
    func shareModelServer(_ server: String, allow: [String] = []) async throws -> ServiceInfo {
        try await post("/v1/models/share", body: ShareModelRequest(server: server, allow: allow))
    }

    func unshareModelServer(_ server: String) async throws {
        _ = try await delete("/v1/models/share/\(server.pathSegmentEncoded)", as: IgnoredResponse.self)
    }

    func registerModelServer(_ server: String) async throws -> ServerAccess {
        try await post("/v1/models/register/\(server.pathSegmentEncoded)", body: [String: String]())
    }

    // MARK: Desktop

    func desktop() async throws -> DesktopStatus { try await get("/v1/desktop") }

    func shareDesktop(allow: [String] = []) async throws -> DesktopStatus {
        try await asking.post("/v1/desktop/share", body: DesktopShareRequest(allow: allow))
    }

    func unshareDesktop() async throws -> DesktopStatus { try await delete("/v1/desktop/share") }

    /// Forward a machine's screen and open it in Screen Sharing (done by the daemon).
    func openDesktop(machine: MachineID) async throws -> DesktopOpened {
        try await post("/v1/desktop/open", body: DesktopOpenRequest(machine: machine))
    }

    // MARK: Agent integrations

    /// Agents Agonso can register itself in on this Mac, installed or not.
    func integrations() async throws -> [AgentIntegration] { try await get("/v1/integrations") }

    /// Connect or disconnect one agent (or every agent when `id` is `nil`); returns the new list.
    func setIntegration(_ request: IntegrationRequest) async throws -> [AgentIntegration] {
        try await post("/v1/integrations", body: request)
    }

    // MARK: VS Code

    /// How long opening VS Code may take: the first time on another Mac it installs and starts
    /// VS Code's web server there.
    static let vsCodeTimeout: TimeInterval = 5 * 60

    /// Open a folder in VS Code on the machine that has it (uses `vsCodeTimeout`).
    func openVSCode(machine: MachineID, path: String) async throws -> VSCodeOpened {
        try await withTimeout(Self.vsCodeTimeout).post("/v1/vscode/open",
                                                       body: VSCodeOpenRequest(machine: machine, path: path))
    }

    // MARK: Diagnostics

    func doctor() async throws -> DoctorReport { try await get("/v1/doctor") }

    // MARK: Workshop

    func workshop() async throws -> WorkshopSnapshot { try await get("/v1/workshop") }

    func approveWorkshopFile(_ path: String, hash: String?) async throws -> WorkshopSnapshot {
        try await asking.post("/v1/workshop/approve", body: ApproveRequest(path: path, hash: hash))
    }

    func syncWorkshop() async throws -> WorkshopSnapshot { try await post("/v1/workshop/sync") }

    // MARK: Vault

    func vault() async throws -> VaultSnapshot { try await get("/v1/vault") }

    /// Ask the phones for every secret at once (one approval there).
    func exportVault() async throws -> VaultRequestState { try await post("/v1/vault/export") }

    /// Wait up to `wait` seconds for the answer to request `id`.
    func vaultRequest(_ id: String, wait: Int) async throws -> VaultRequestState {
        try await withTimeout(TimeInterval(wait + 15)).get("/v1/vault/request/\(id.queryValueEncoded)?wait=\(wait)")
    }

    /// Connect the workshop to a git repository (`remote` nil disconnects).
    func workshopGit(remote: String?, branch: String?) async throws -> WorkshopSnapshot {
        try await asking.post("/v1/workshop/git", body: WorkshopGitRequest(remote: remote, branch: branch))
    }

    /// Earlier versions of a workshop file, newest first.
    func workshopHistory(path: String) async throws -> [WorkshopHistoryEntry] {
        try await get("/v1/workshop/history?path=\(path.queryValueEncoded)")
    }

    func restoreWorkshopFile(path: String, id: String) async throws {
        _ = try await post("/v1/workshop/restore", body: WorkshopRestoreRequest(path: path, id: id),
                           as: IgnoredResponse.self)
    }

    /// Workshop files waiting for approval anywhere in the circle.
    func approvals() async throws -> ApprovalsSnapshot { try await get("/v1/approvals") }

    /// Approve a file on a machine (this Mac or one that accepts approvals from it).
    func approve(path: String, hash: String?, on machine: MachineID) async throws -> ApprovalsSnapshot {
        try await asking.post("/v1/approvals", body: ApproveOnRequest(machine: machine, path: path, hash: hash))
    }

    /// Text of a waiting file, for a preview before approving.
    func approvalContent(path: String, on machine: MachineID) async throws -> FileContent {
        try await get("/v1/approvals/content?machine=\(machine.queryValueEncoded)&path=\(path.queryValueEncoded)")
    }

    /// Point agents (globally and/or in one project) at the workshop.
    func linkWorkshop(projectDir: String?, global: Bool) async throws -> WorkshopLinkResult {
        try await post("/v1/workshop/link", body: WorkshopLinkRequest(projectDir: projectDir, global: global))
    }

    // MARK: Agents

    func agents() async throws -> AgentsSnapshot { try await get("/v1/agents") }

    /// Agent sessions started outside Agonso, on this Mac and on machines showing theirs to it.
    func external() async throws -> ExternalSnapshot { try await get("/v1/external") }

    func externalTranscript(machine: MachineID, session: ExternalSession, limit: Int = 200) async throws -> ExternalTranscript {
        try await get("/v1/external/\(machine.pathSegmentEncoded)/\(session.id.pathSegmentEncoded)"
            + "?agent=\(session.agent.queryValueEncoded)&limit=\(limit)")
    }

    func resumeExternal(_ request: ExternalResumeRequest) async throws -> StartedAgent {
        try await post("/v1/external/resume", body: request)
    }

    func startAgent(_ request: StartAgentRequest) async throws -> StartedAgent {
        try await post("/v1/agents", body: request)
    }

    func sendInput(machine: MachineID, session: String, text: String, enter: Bool = true) async throws {
        _ = try await post("/v1/agents/\(machine.pathSegmentEncoded)/\(session.pathSegmentEncoded)/input",
                           body: InputRequest(text: text, enter: enter), as: IgnoredResponse.self)
    }

    /// Recent output of a session (ANSI stripped), without attaching.
    func peekSession(machine: MachineID, session: String, bytes: Int = 4096) async throws -> SessionPeek {
        try await get("/v1/agents/\(machine.pathSegmentEncoded)/\(session.pathSegmentEncoded)/peek?bytes=\(bytes)")
    }

    /// WebSocket URL for attaching to a session (`?token=` because WebSockets cannot set headers here).
    func attachURL(machine: MachineID, session: String, cols: Int, rows: Int) -> URL? {
        var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)
        components?.scheme = "ws"
        components?.percentEncodedPath = "/v1/agents/\(machine.pathSegmentEncoded)/\(session.pathSegmentEncoded)/attach"
        components?.queryItems = [
            URLQueryItem(name: "cols", value: String(cols)),
            URLQueryItem(name: "rows", value: String(rows)),
            URLQueryItem(name: "token", value: token),
        ]
        return components?.url
    }

    func stopSession(machine: MachineID, session: String) async throws {
        _ = try await post("/v1/agents/\(machine.pathSegmentEncoded)/\(session.pathSegmentEncoded)/stop",
                           as: IgnoredResponse.self)
    }

    // MARK: Updates

    /// The updater's state (also embedded in `status().update`).
    func update() async throws -> UpdateStatus { try await get("/v1/update") }

    /// Check the feed now; returns after the check.
    func checkForUpdate() async throws -> UpdateStatus { try await post("/v1/update/check") }

    /// Start downloading and installing the latest release; it continues in the background (poll the status).
    func installUpdate() async throws -> UpdateStatus { try await post("/v1/update/install") }

    /// Restart the daemon into the installed version within about a second. Without `force` the daemon
    /// refuses while sessions run on this Mac (restarting stops them).
    func restartDaemon(force: Bool) async throws {
        _ = try await post("/v1/update/restart", body: UpdateRestartRequest(force: force), as: IgnoredResponse.self)
    }

    // MARK: Configuration and lifecycle

    func config() async throws -> DaemonConfig { try await get("/v1/config") }

    func patchConfig(_ patch: ConfigPatch) async throws -> DaemonConfig {
        try await asking.patch("/v1/config", body: patch)
    }

    /// Another machine's settings (the circle's controller only).
    func machineConfig(_ machine: MachineID) async throws -> DaemonConfig {
        try await get("/v1/machines/\(machine)/config")
    }

    func patchMachineConfig(_ machine: MachineID, _ patch: ConfigPatch) async throws -> DaemonConfig {
        try await asking.patch("/v1/machines/\(machine)/config", body: patch)
    }

    /// The same change on every machine of the circle (controller only).
    func patchCircleConfig(_ patch: ConfigPatch) async throws -> [MachineConfigResult] {
        try await asking.patch("/v1/circle/config", body: patch)
    }

    /// Ask the daemon to exit.
    func shutdown() async throws {
        _ = try await post("/v1/shutdown", as: IgnoredResponse.self)
    }
}

// MARK: - Relay usage

extension APIClient {
    /// The circle's relay usage and plan as last reported by the Worker (HTTP 404 on older daemons).
    func usage() async throws -> UsageSnapshot { try await get("/v1/usage") }

    /// Report to the Worker now and return the fresh usage.
    func refreshUsage() async throws -> UsageSnapshot { try await post("/v1/usage/refresh") }
}
