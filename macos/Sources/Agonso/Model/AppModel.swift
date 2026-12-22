import AppKit
import Foundation
import Observation
import os

/// Sections of the menu bar panel, in tab bar order (⌘1…⌘7).
enum PanelTab: String, CaseIterable, Identifiable, Sendable {
    case circle, agents, projects, services, models, workshop, settings

    var id: String { rawValue }
    var title: String { rawValue.capitalized }

    /// SF Symbol of the tab bar item.
    var systemImage: String {
        switch self {
        case .circle: "circle.hexagongrid"
        case .agents: "sparkles.rectangle.stack"
        case .projects: "folder"
        case .services: "network"
        case .models: "cpu"
        case .workshop: "hammer"
        case .settings: "gearshape"
        }
    }

    /// The digit of its keyboard shortcut (⌘1…).
    var shortcut: Character {
        Character(String((PanelTab.allCases.firstIndex(of: self) ?? 0) + 1))
    }
}

/// A full-panel form shown on top of the tabs.
enum PanelPage: Hashable, Sendable {
    case addMac
    case joinCircle
    case exposeService
    case shareModel(DetectedServer)
    case linkWorkshop
    case newSession
    case sendInput(SessionRef)
    case externalSession(ExternalRef)
}

/// Identifies an agent session on a machine.
struct SessionRef: Hashable, Sendable {
    var machine: Machine
    var session: SessionInfo

    var key: String { "\(machine.id)/\(session.id)" }
}

/// Whether the app can talk to the daemon.
enum ConnectionState: Equatable, Sendable {
    case connecting
    case connected
    case failed(String)
}

/// A short informational message with optional copyable text (e.g. a forwarded address).
struct Notice: Equatable, Sendable {
    var message: String
    var copyable: String?
}

/// Who may use something being shared: the whole circle or chosen machines.
struct VisibilityDraft: Sendable, Hashable {
    /// `false`: whole circle; `true`: only `allowed`.
    var restricted = false
    var allowed: Set<MachineID> = []

    /// The `allow` list of the API (empty = whole circle).
    var allowList: [String] { restricted ? allowed.sorted() : [] }
    var isValid: Bool { !restricted || !allowed.isEmpty }
}

/// Draft of the "Expose a port" form.
struct ExposeDraft: Sendable {
    var name = ""
    var port = ""
    var protocolID = ServiceProtocol.defaultID
    var description = ""
    var visibility = VisibilityDraft()
}

/// Draft of the "New session" form.
struct NewSessionDraft: Sendable {
    var machineID: MachineID?
    var adapterID: String?
    var runtime: String?
    var cwd = "~"
    /// Initial task for the agent (optional).
    var task = ""
    var openViewer = true
}

/// Draft of the "Link agents to workshop" form.
struct LinkWorkshopDraft: Sendable {
    var global = true
    var projectDir = ""
}

/// The app's state and actions, shared by all views.
///
/// It owns the `DaemonManager`, keeps the latest snapshot of each API resource,
/// polls (fast while the panel is open, lightly in the background), turns user
/// actions into API calls and posts notifications for changes it observes.
/// Errors are surfaced through `errorMessage` and never thrown at views.
@MainActor
@Observable
final class AppModel {
    @ObservationIgnored let daemon: DaemonManager
    @ObservationIgnored let notifier = Notifier()
    @ObservationIgnored let relauncher = AppRelauncher()

    private(set) var connection: ConnectionState = .connecting
    private(set) var status: DaemonStatus?
    private(set) var services: ServicesSnapshot?
    private(set) var candidates: [ServiceInfo]?
    private(set) var models: ModelsSnapshot?
    private(set) var workshop: WorkshopSnapshot?
    /// The vault's contents (Workshop tab); nil from daemons without it.
    var vault: VaultSnapshot?
    /// The export of the vault under way or just finished.
    var vaultExport: VaultExportPhase?
    private(set) var agents: AgentsSnapshot?
    /// Agent sessions started outside Agonso (Agents tab).
    private(set) var external: ExternalSnapshot?
    private(set) var config: DaemonConfig?
    /// Whose automation settings the Settings tab shows (controller: any member, or all).
    private(set) var settingsTarget: SettingsTarget = .thisMac
    /// Members' settings, loaded when picked as `settingsTarget`.
    private(set) var remoteConfigs: [MachineID: DaemonConfig] = [:]
    private(set) var desktop: DesktopStatus?
    private(set) var doctor: DoctorReport?
    private(set) var linkResult: WorkshopLinkResult?
    private(set) var approvals: ApprovalsSnapshot?
    /// Shared projects, mounts and moved work (set by `AppModel+Projects`).
    var projects: ProjectsSnapshot?
    /// The daemon has no projects API (an older version); set by `AppModel+Projects`.
    var projectsUnsupported = false
    /// Moves in progress: row key (see `AppModel+Projects`) → target machine name.
    var activeMoves: [String: String] = [:]
    /// Agents Agonso can connect on this Mac (set by `AppModel+Integrations`).
    var integrations: [AgentIntegration]?
    /// The daemon has no integrations API (an older version); set by `AppModel+Integrations`.
    var integrationsUnsupported = false
    /// VS Code windows being opened on other Macs: row key (see `AppModel+VSCode`) → machine name.
    var openingVSCode: [String: String] = [:]
    /// The daemon answered `/v1/vscode/open` with HTTP 404 (set by `AppModel+VSCode`).
    var vsCodeUnsupported = false
    /// The circle's relay usage and plan (set by `AppModel+Usage`).
    var usage: UsageSnapshot?
    /// The daemon has no usage API (an older version); set by `AppModel+Usage`.
    var usageUnsupported = false
    /// The usage card shows the per-machine breakdown.
    var usageExpanded = false
    /// Bumped when the usage banner is dismissed (the dismissal itself is in `UserDefaults`).
    var usageBannerDismissals = 0
    /// When `GET /v1/usage` was last fetched.
    @ObservationIgnored var lastUsageFetch: Date = .distantPast
    /// The VS Code extension prompt was answered or dismissed in this app session (see `AppModel+VSCodeExtension`).
    var vsCodePromptHandled = false
    /// The updater's state (from `status.update`, or the latest update action).
    private(set) var update: UpdateStatus?
    /// The version whose "available" banner the user dismissed.
    private(set) var dismissedUpdateVersion: String? = UserDefaults.standard.string(forKey: AppModel.dismissedUpdateKey)
    /// The user asked to install this version in this app session (shows its progress and failures).
    private(set) var requestedUpdateVersion: String?
    private(set) var isPanelVisible = false

    /// The visible tab; switching refreshes its data right away.
    var tab: PanelTab = .circle {
        didSet { if tab != oldValue { Task { await refresh() } } }
    }
    /// A form shown instead of the tab content.
    var page: PanelPage?
    /// The pairing in progress, if any.
    private(set) var pairing: PairingFlow?

    var exposeDraft = ExposeDraft()
    var shareModelDraft = VisibilityDraft()
    var sessionDraft = NewSessionDraft()
    var linkDraft = LinkWorkshopDraft()
    var inputDraft = ""
    /// Sessions whose output preview is expanded in the Agents tab.
    var expandedPeeks: Set<String> = []

    /// Last error, shown inline until dismissed or replaced.
    var errorMessage: String?
    /// Last informational message.
    var notice: Notice?
    /// Keys of actions in progress (used to disable their buttons).
    private(set) var busy: Set<String> = []

    @ObservationIgnored private var client: APIClient?
    @ObservationIgnored private var pollTask: Task<Void, Never>?
    @ObservationIgnored private var detector = ChangeDetector()
    @ObservationIgnored private var lastBackgroundFetch: Date = .distantPast
    @ObservationIgnored private var lastCandidatesFetch: Date = .distantPast
    @ObservationIgnored private var lastAgentsFetch: Date = .distantPast
    @ObservationIgnored private var lastExternalFetch: Date = .distantPast
    /// When `GET /v1/integrations` was last fetched (it reads every agent's configuration).
    @ObservationIgnored var lastIntegrationsFetch: Date = .distantPast
    @ObservationIgnored private var peekCache: [String: (date: Date, peek: SessionPeek)] = [:]
    /// The app is quitting to relaunch its updated bundle (the daemon must keep running).
    @ObservationIgnored private var relaunching = false
    /// Starting the relaunch helper failed once; keep running this version.
    @ObservationIgnored private var relaunchFailed = false
    @ObservationIgnored private let logger = Logger(subsystem: "com.simplito.agonso", category: "app")

    /// Status poll while the panel is open (plus the visible tab's resource).
    static let visibleInterval: Duration = .seconds(2)
    /// Status poll while the panel is closed.
    static let hiddenInterval: Duration = .seconds(15)
    /// Agents and workshop are fetched at least this often (for notifications).
    static let backgroundInterval: TimeInterval = 15
    /// Service candidates probe Docker; fetch them at most this often.
    static let candidatesInterval: TimeInterval = 10
    /// While the panel is open, agents are refreshed at least this often for "Needs you".
    static let attentionInterval: TimeInterval = 6
    /// Outside sessions (which asks every machine) are fetched at most this often.
    static let externalInterval: TimeInterval = 5
    /// Minimum time between two peeks of the same session.
    static let peekInterval: TimeInterval = 2

    init(daemon: DaemonManager = DaemonManager()) {
        self.daemon = daemon
        notifier.onOpenSession = { [weak self] machine, session in
            Task { await self?.openSession(machineID: machine, sessionID: session) }
        }
    }

    // MARK: Lifecycle

    /// Connect (launching the daemon if needed) and start polling.
    func start() {
        notifier.install()
        guard pollTask == nil else { return }
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                await self.refresh()
                try? await Task.sleep(for: self.isPanelVisible ? Self.visibleInterval : Self.hiddenInterval)
            }
        }
    }

    /// Called when the panel opens or closes; polling is faster while it is open.
    func setPanelVisible(_ visible: Bool) {
        guard visible != isPanelVisible else { return }
        isPanelVisible = visible
        if visible {
            lastUsageFetch = .distantPast // usage is refreshed whenever the panel opens
            // Restart the loop so the panel shows fresh data immediately.
            pollTask?.cancel()
            pollTask = nil
            start()
        }
    }

    /// Called on quit. An app-owned daemon is stopped only when that cannot hurt:
    /// never with "Open at login" on, and never while sessions run on this Mac
    /// (sessions are PTYs owned by the daemon and would be killed).
    func prepareForTermination() async {
        pollTask?.cancel()
        await pairing?.cancel()
        guard daemon.startedByApp else { return }
        if relaunching {
            record("Leaving the daemon running: the app is relaunching after an update.")
            daemon.handOverOwnership()
            return
        }
        if LoginItem.isEnabled {
            record("Leaving the daemon running on quit: Open at login is on.")
            return
        }
        if let client, let agents = try? await client.agents() {
            let running = agents.machines.first { $0.machine.isSelf }?.sessions.filter(\.status.isRunning).count ?? 0
            if running > 0 {
                record("Leaving the daemon running on quit: \(running) agent session(s) are running on this Mac.")
                return
            }
        }
        await daemon.shutdownIfOwned()
    }

    private func record(_ message: String) {
        logger.notice("\(message, privacy: .public)")
        daemon.log(message)
    }

    // MARK: Data

    /// Fetch the status, the visible tab's resource (panel open) and, when due,
    /// the agents and workshop snapshots used for notifications.
    func refresh() async {
        do {
            let api = try await api()
            let status = try await api.status()
            self.status = status
            connection = .connected
            handle(detector.status(status))
            update = status.update
            if let update = status.update { notifyAboutUpdate(update) }
            relaunchIfAppUpdated()
            if isPanelVisible {
                try await refreshTab(api)
                // Keep "Needs you" fresh on every tab without polling agents every 2 s.
                if tab != .agents, Date.now.timeIntervalSince(lastAgentsFetch) >= Self.attentionInterval,
                   let agents = try? await api.agents() {
                    apply(agents: agents)
                }
            }
            await backgroundRefreshIfDue(api)
            await refreshUsageIfDue(api)
            if isPanelVisible { await loadPromptDataIfNeeded(api) }
        } catch is CancellationError {
            // The poll loop was restarted; the next iteration refreshes again.
        } catch {
            handleConnectionError(error)
        }
    }

    private func refreshTab(_ api: APIClient) async throws {
        switch tab {
        case .circle:
            services = try await api.services() // tells which members share their screen
        case .services:
            services = try await api.services()
            if Date.now.timeIntervalSince(lastCandidatesFetch) >= Self.candidatesInterval {
                lastCandidatesFetch = .now
                candidates = try? await api.serviceCandidates()
            }
        case .projects:
            try await refreshProjects(api)
        case .models:
            models = try await api.models()
        case .workshop:
            apply(workshop: try await api.workshop())
            approvals = try? await api.approvals()
            vault = try? await api.vault()
        case .agents:
            apply(agents: try await api.agents())
            if Date.now.timeIntervalSince(lastExternalFetch) >= Self.externalInterval {
                lastExternalFetch = .now
                external = try? await api.external()
            }
            // Port chips of remote sessions started here open their automatic forwards.
            if hasRemoteSessionPorts, let services = try? await api.services() { self.services = services }
        case .settings:
            config = try await api.config()
            desktop = try? await api.desktop()
            try await refreshIntegrationsIfDue(api)
        }
    }

    /// The VS Code extension prompt (top of the panel, any tab) needs the configuration and the
    /// integrations, which are otherwise only loaded by the Settings tab.
    private func loadPromptDataIfNeeded(_ api: APIClient) async {
        if config == nil { config = try? await api.config() }
        if integrations == nil, !integrationsUnsupported, config?.vscodeExtensionAuto == .unset {
            try? await refreshIntegrationsIfDue(api)
        }
    }

    private func backgroundRefreshIfDue(_ api: APIClient) async {
        guard Date.now.timeIntervalSince(lastBackgroundFetch) >= Self.backgroundInterval else { return }
        lastBackgroundFetch = .now
        if Date.now.timeIntervalSince(lastAgentsFetch) >= Self.backgroundInterval, let agents = try? await api.agents() {
            apply(agents: agents)
        }
        // The menu bar icon shows where agents are working, also outside Agonso.
        if !(isPanelVisible && tab == .agents), let external = try? await api.external() {
            self.external = external
            lastExternalFetch = .now
        }
        if !(isPanelVisible && tab == .workshop), let workshop = try? await api.workshop() { apply(workshop: workshop) }
    }

    private func apply(agents snapshot: AgentsSnapshot) {
        agents = snapshot
        lastAgentsFetch = .now
        handle(detector.agents(snapshot))
    }

    private func apply(workshop snapshot: WorkshopSnapshot) {
        workshop = snapshot
        handle(detector.workshop(snapshot))
    }

    private func api() async throws -> APIClient {
        if let client { return client }
        if case .failed = connection {} else { connection = .connecting }
        let client = try await daemon.connect()
        self.client = client
        return client
    }

    private func handleConnectionError(_ error: Error) {
        if let error = error as? APIError, error.isStaleToken {
            // The daemon restarted with a new token: the next poll reconnects.
            client = nil
            connection = .connecting
            return
        }
        if case APIError.daemon = error {
            errorMessage = error.localizedDescription
            return
        }
        // Unreachable or broken: forget the client so the next poll reconnects (or relaunches).
        client = nil
        // A daemon restarting into a new version is briefly unreachable; that is not a failure.
        connection = daemon.isRestarting ? .connecting : .failed(error.localizedDescription)
    }

    /// Run an API action: tracks `busy`, reports errors inline and refreshes afterwards.
    @discardableResult
    func perform(_ key: String, _ action: @MainActor (APIClient) async throws -> Void) async -> Bool {
        busy.insert(key)
        defer { busy.remove(key) }
        do {
            do {
                try await action(try await api())
            } catch let error as APIError where error.isStaleToken {
                // The daemon restarted with a new token: reconnect and retry once.
                client = nil
                try await action(try await api())
            }
            errorMessage = nil
            await refresh()
            return true
        } catch is CancellationError {
            return false
        } catch {
            errorMessage = error.localizedDescription
            if case APIError.unreachable = error { client = nil }
            return false
        }
    }

    func isBusy(_ key: String) -> Bool { busy.contains(key) }

    // MARK: Notifications

    private func handle(_ events: [ChangeDetector.Event]) {
        for event in events {
            switch event {
            case let .sessionFinished(ref, code):
                let exit = code.map { " (exit \($0))" } ?? ""
                notifier.post(identifier: "session-\(ref.key)",
                              title: "Agent finished",
                              body: "\(ref.session.title) finished on \(ref.machine.name)\(exit)",
                              userInfo: [Notifier.machineKey: ref.machine.id, Notifier.sessionKey: ref.session.id])
            case let .needsAttention(ref, attention):
                notifier.post(identifier: "attention-\(ref.key)",
                              title: "\(ref.session.adapterName) on \(ref.machine.name) needs you",
                              body: attention.prompt,
                              userInfo: [Notifier.machineKey: ref.machine.id, Notifier.sessionKey: ref.session.id])
            case let .needsApproval(entry):
                notifier.post(identifier: "approve-\(entry.path)",
                              title: "Workshop file needs approval",
                              body: "\(entry.path) from \(entry.authorName) needs approval")
            case let .memberConnectivity(machine, online):
                notifier.post(identifier: "member-\(machine.id)",
                              title: online ? "\(machine.name) is online" : "\(machine.name) went offline",
                              body: online ? "It is reachable again." : "Last seen \(TimeFormat.relative(machine.lastSeen)).")
            }
        }
    }

    private func notifyPairingFinished(_ state: PairingState) {
        switch state {
        case let .done(circleName, machineName):
            notifier.post(identifier: "pairing", title: "Pairing complete",
                          body: pairing?.role == .add ? "Added \(machineName) to “\(circleName)”."
                                                      : "Joined “\(circleName)” (controller: \(machineName)).")
        case let .failed(error):
            notifier.post(identifier: "pairing", title: "Pairing failed", body: error)
        default:
            break
        }
    }

    // MARK: Derived data

    var me: Machine? { status?.me }
    var circle: CircleInfo? { status?.circle }
    /// Circle members other than this machine.
    var otherMembers: [Machine] { circle?.members.filter { !$0.isSelf } ?? [] }
    var proxyPort: UInt16 { services?.proxyPort ?? status?.proxyPort ?? 0 }

    /// Running sessions anywhere in the circle that wait for the human.
    var sessionsNeedingAttention: [(ref: SessionRef, attention: Attention)] {
        agents?.machines.flatMap { machine in
            machine.sessions.compactMap { session in
                guard session.status.isRunning, let attention = session.attention else { return nil }
                return (SessionRef(machine: machine.machine, session: session), attention)
            }
        } ?? []
    }

    /// Answer a waiting agent with one of its choices.
    func answer(_ ref: SessionRef, with choice: AttentionChoice) async {
        await perform("answer-\(ref.key)") { api in
            try await api.sendInput(machine: ref.machine.id, session: ref.session.id, text: choice.key, enter: choice.enter)
            self.apply(agents: try await api.agents())
        }
    }

    // MARK: Circle

    /// Open the "Join a circle" or "Add a Mac" form with a fresh pairing flow.
    func beginPairing(_ role: PairingFlow.Role) {
        pairing?.stop()
        let flow = PairingFlow(role: role, client: { [unowned self] in try await self.api() },
                               onFinished: { [weak self] state in
                                   self?.notifyPairingFinished(state)
                                   Task { await self?.refresh() }
                               })
        pairing = flow
        page = role == .join ? .joinCircle : .addMac
        if role == .join { Task { await flow.start() } }
    }

    /// Close the pairing form, cancelling the job if it is still open.
    func endPairing() async {
        await pairing?.cancel()
        pairing = nil
        page = nil
    }

    func removeMember(_ machine: Machine) async {
        await perform("remove-\(machine.id)") { try await $0.removeMember(machine.id) }
    }

    func leaveCircle() async {
        await perform("leave") { try await $0.leaveCircle() }
    }

    /// The member shares SSH with this Mac (offers the `ssh` service).
    func sharesSSH(_ machine: Machine) -> Bool {
        services?.remote.first { $0.machine.id == machine.id }?.services
            .contains { $0.name == "ssh" } ?? false
    }

    /// Open Terminal with an SSH session to the member (keys and `~/.ssh` entries are set up by
    /// the daemon: `ssh <slug>.agonso`).
    func openSSH(_ machine: Machine) {
        do {
            try SystemActions.runInTerminal("ssh \(SystemActions.shellQuote(machine.slug + ".agonso"))")
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// The member shares its screen with this Mac (offers the `screen` service).
    func sharesScreen(_ machine: Machine) -> Bool {
        services?.remote.first { $0.machine.id == machine.id }?.services
            .contains { $0.name == DesktopStatus.serviceName } ?? false
    }

    /// Ask the daemon to forward the member's screen and open Screen Sharing.
    func openScreen(_ machine: Machine) async {
        await perform("screen-\(machine.id)") { api in
            let opened = try await api.openDesktop(machine: machine.id)
            if opened.machine.connection == "relay" {
                // Relays cap bandwidth; a screen stream over one is slow and can stall.
                self.notice = Notice(message: "No direct connection to \(machine.name): the picture goes "
                                         + "through the relay and will be slower.")
            }
        }
    }

    // MARK: Services

    func expose() async {
        let draft = exposeDraft
        let name = draft.name.trimmingCharacters(in: .whitespaces).lowercased()
        guard !name.isEmpty else { errorMessage = "Enter a service name."; return }
        guard let port = UInt16(draft.port.trimmingCharacters(in: .whitespaces)), port > 0 else {
            errorMessage = "Enter a port between 1 and 65535."
            return
        }
        guard draft.visibility.isValid else {
            errorMessage = "Choose at least one machine, or share with the whole circle."
            return
        }
        let description = draft.description.trimmingCharacters(in: .whitespaces)
        let request = ExposeRequest(name: name, port: port, host: nil, protocol: draft.protocolID,
                                    description: description.isEmpty ? nil : description,
                                    allow: draft.visibility.allowList)
        let ok = await perform("expose") { _ = try await $0.expose(request) }
        if ok {
            exposeDraft = ExposeDraft()
            page = nil
        }
    }

    /// One-click expose of a suggestion to the whole circle. Model servers go through
    /// `/v1/models/share` so they get the right protocol and description.
    func expose(candidate: ServiceInfo) async {
        await perform("candidate-\(candidate.name)") { api in
            if candidate.serviceProtocol.id == "openai" {
                _ = try await api.shareModelServer(candidate.name)
            } else {
                _ = try await api.expose(ExposeRequest(name: candidate.name, port: candidate.port, host: candidate.host,
                                                       protocol: candidate.protocolName,
                                                       description: candidate.description))
            }
            self.candidates?.removeAll { $0.name == candidate.name }
        }
    }

    func unexpose(_ service: ServiceInfo) async {
        await perform("unexpose-\(service.name)") { try await $0.unexpose(service.name) }
    }

    func forward(_ service: ServiceInfo, on machine: Machine) async {
        await perform("forward-\(machine.id)-\(service.name)") { api in
            _ = try await api.forward(ForwardRequest(machine: machine.id, service: service.name))
        }
    }

    func unforward(_ forward: Forward) async {
        await perform("unforward-\(forward.localPort)") { try await $0.unforward(localPort: forward.localPort) }
    }

    /// The by-name proxy URL of a web service, if the proxy is enabled.
    func browserURL(for service: ServiceInfo, on machine: Machine) -> URL? {
        guard service.serviceProtocol.isWeb, proxyPort != 0 else { return nil }
        // Names come from other machines: only DNS labels may become a host name.
        let host = "\(service.name).\(machine.slug).localhost"
        let allowed = CharacterSet(charactersIn: "abcdefghijklmnopqrstuvwxyz0123456789-.")
        guard host.unicodeScalars.allSatisfy(allowed.contains), !host.contains("..") else { return nil }
        guard let url = URL(string: "http://\(host):\(proxyPort)/"), url.host == host else { return nil }
        return url
    }

    /// The active forward for a remote service, if any.
    func forward(for service: ServiceInfo, on machine: Machine) -> Forward? {
        services?.forwards.first { $0.machine.id == machine.id && $0.service == service.name }
    }

    // MARK: Models

    func beginShareModel(_ server: DetectedServer) {
        shareModelDraft = VisibilityDraft()
        page = .shareModel(server)
    }

    func shareModel(_ server: DetectedServer) async {
        let draft = shareModelDraft
        guard draft.isValid else {
            errorMessage = "Choose at least one machine, or share with the whole circle."
            return
        }
        let ok = await perform("share-\(server.id)") { api in
            _ = try await api.shareModelServer(server.id, allow: draft.allowList)
            self.models = try await api.models()
        }
        if ok { page = nil }
    }

    func unshareModel(_ server: DetectedServer) async {
        await perform("unshare-\(server.id)") { api in
            try await api.unshareModelServer(server.id)
            self.models = try await api.models()
        }
    }

    /// Ask DeepFellow Local MLX for an API key (the user approves it there).
    func registerModelServer(_ server: DetectedServer) async {
        await perform("register-\(server.id)") { api in
            _ = try await api.registerModelServer(server.id)
            self.models = try await api.models()
        }
    }

    // MARK: Workshop

    func approve(_ entry: WorkshopEntry) async {
        await perform("approve-\(entry.path)") { self.apply(workshop: try await $0.approveWorkshopFile(entry.path, hash: entry.hash)) }
    }

    func syncWorkshop() async {
        await perform("sync") { self.apply(workshop: try await $0.syncWorkshop()) }
    }

    /// Store the workshop in a git repository too (`remote` nil disconnects).
    func setWorkshopGit(remote: String?, branch: String?) async {
        await perform("workshop-git") {
            self.apply(workshop: try await $0.workshopGit(remote: remote, branch: branch))
        }
    }

    /// Earlier versions of a file; errors are reported inline and yield an empty list.
    func history(of entry: WorkshopEntry) async -> [WorkshopHistoryEntry] {
        do {
            return try await api().workshopHistory(path: entry.path)
        } catch {
            errorMessage = error.localizedDescription
            return []
        }
    }

    func restore(_ entry: WorkshopEntry, version: WorkshopHistoryEntry) async {
        await perform("restore-\(entry.path)") { api in
            try await api.restoreWorkshopFile(path: entry.path, id: version.id)
        }
    }

    /// Approve a file waiting anywhere in the circle: exactly the content that was read
    /// (`reviewed`), or the one listed.
    func approve(_ item: ApprovalItem, reviewed: FileContent? = nil) async {
        await perform("approve-\(item.id)") { api in
            self.approvals = try await api.approve(path: item.path, hash: reviewed?.hash ?? item.hash, on: item.machine.id)
        }
    }

    /// Text of a waiting file; errors are reported inline.
    func content(of item: ApprovalItem) async -> FileContent? {
        do {
            return try await api().approvalContent(path: item.path, on: item.machine.id)
        } catch {
            errorMessage = error.localizedDescription
            return nil
        }
    }

    func beginLinkWorkshop() {
        linkResult = nil
        page = .linkWorkshop
    }

    func linkWorkshop() async {
        let draft = linkDraft
        let project = draft.projectDir.trimmingCharacters(in: .whitespaces)
        guard draft.global || !project.isEmpty else {
            errorMessage = "Choose a project folder or link globally."
            return
        }
        await perform("link") { api in
            self.linkResult = try await api.linkWorkshop(projectDir: project.isEmpty ? nil : project, global: draft.global)
        }
    }

    // MARK: Agents

    /// Machines where a new session may be started from here.
    var startableMachines: [MachineAgents] {
        agents?.machines.filter { $0.canStartSessions && !$0.availableAdapters.isEmpty } ?? []
    }

    func beginNewSession() {
        if sessionDraft.machineID == nil || !startableMachines.contains(where: { $0.id == sessionDraft.machineID }) {
            sessionDraft = NewSessionDraft(machineID: startableMachines.first?.id)
        }
        page = .newSession
    }

    func startSession() async {
        let draft = sessionDraft
        guard let machine = startableMachines.first(where: { $0.id == draft.machineID }) else {
            errorMessage = "Choose a machine."
            return
        }
        guard let adapterID = draft.adapterID ?? machine.availableAdapters.first?.id else {
            errorMessage = "Choose an agent."
            return
        }
        let cwd = draft.cwd.trimmingCharacters(in: .whitespaces)
        let task = draft.task.trimmingCharacters(in: .whitespacesAndNewlines)
        let request = StartAgentRequest(machine: machine.machine.isSelf ? nil : machine.machine.id,
                                        adapter: adapterID, runtime: draft.runtime,
                                        cwd: cwd.isEmpty ? nil : cwd, prompt: task.isEmpty ? nil : task,
                                        cols: 120, rows: 36)
        var started: StartedAgent?
        let ok = await perform("start-session") { started = try await $0.startAgent(request) }
        guard ok, let started else { return }
        page = nil
        if draft.openViewer {
            await openViewer(SessionRef(machine: started.machine, session: started.session))
        }
    }

    /// Continue an outside session in an Agonso session on its machine and open it.
    /// `fork`: `nil` lets the daemon decide (a copy while the original is still open).
    func resumeExternal(_ ref: ExternalRef, fork: Bool? = nil) async {
        let request = ExternalResumeRequest(machine: ref.machine.isSelf ? nil : ref.machine.id,
                                            id: ref.session.id, agent: ref.session.agent, fork: fork,
                                            cols: 120, rows: 36)
        var started: StartedAgent?
        let ok = await perform("resume-\(ref.key)") { started = try await $0.resumeExternal(request) }
        guard ok, let started else { return }
        lastExternalFetch = .distantPast
        if case .externalSession = page { page = nil }
        await openViewer(SessionRef(machine: started.machine, session: started.session))
    }

    /// The recent messages of an outside session.
    func externalTranscript(_ ref: ExternalRef) async throws -> ExternalTranscript {
        try await api().externalTranscript(machine: ref.machine.id, session: ref.session)
    }

    /// Open the embedded terminal window for a session.
    func openViewer(_ ref: SessionRef) async {
        do {
            let api = try await api()
            SessionWindowManager.shared.open(ref, client: api) { [weak self] ref in self?.openInTerminal(ref) }
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Open the viewer for a session identified by ids (from a notification click), if it still exists.
    func openSession(machineID: MachineID, sessionID: String) async {
        if let snapshot = try? await api().agents() { apply(agents: snapshot) }
        guard let machine = agents?.machines.first(where: { $0.machine.id == machineID }),
              let session = machine.sessions.first(where: { $0.id == sessionID }) else { return }
        await openViewer(SessionRef(machine: machine.machine, session: session))
    }

    /// Attach to a session in a new Terminal window using the `agonso` CLI.
    func openInTerminal(_ ref: SessionRef) {
        guard let binary = daemon.binaryURL ?? BinaryLocator.locate() else {
            errorMessage = DaemonError.binaryNotFound.localizedDescription
            return
        }
        let env = daemon.childEnvironment.map { "\($0.key)=\(SystemActions.shellQuote($0.value)) " }.joined()
        let target = "\(ref.machine.id)/\(ref.session.id)"
        let command = "\(env)\(SystemActions.shellQuote(binary.path)) agent attach \(SystemActions.shellQuote(target))"
        do {
            try SystemActions.runInTerminal(command)
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    /// Recent output of a session, at most once per `peekInterval` per session (cached otherwise).
    func peek(_ ref: SessionRef) async -> SessionPeek? {
        if let cached = peekCache[ref.key], Date.now.timeIntervalSince(cached.date) < Self.peekInterval {
            return cached.peek
        }
        guard let peek = try? await api().peekSession(machine: ref.machine.id, session: ref.session.id) else {
            return peekCache[ref.key]?.peek
        }
        peekCache[ref.key] = (.now, peek)
        return peek
    }

    func beginSendInput(_ ref: SessionRef) {
        inputDraft = ""
        page = .sendInput(ref)
    }

    func sendInput(to ref: SessionRef) async {
        let text = inputDraft
        let ok = await perform("send-\(ref.session.id)") {
            try await $0.sendInput(machine: ref.machine.id, session: ref.session.id, text: text)
        }
        if ok {
            inputDraft = ""
            page = nil
        }
    }

    func stop(_ ref: SessionRef) async {
        await perform("stop-\(ref.session.id)") { try await $0.stopSession(machine: ref.machine.id, session: ref.session.id) }
    }

    // MARK: Updates

    static let dismissedUpdateKey = "dismissedUpdateBanner"
    static let notifiedUpdateKey = "lastUpdateNotification"

    /// Show the compact update banner at the top of the panel: a restart is pending, or a newer
    /// version needs the user (not installed automatically), or an install the user started is running or failed.
    var showsUpdateBanner: Bool {
        guard let update, update.enabled else { return false }
        if update.restartPending { return true }
        let version = update.latest?.version
        switch update.state {
        case .available:
            return update.hasNewerRelease && !update.installsAutomatically && dismissedUpdateVersion != version
        case .downloading, .installing:
            return requestedUpdateVersion != nil
        case .failed:
            return requestedUpdateVersion != nil && update.hasNewerRelease && dismissedUpdateVersion != version
        default:
            return false
        }
    }

    func checkForUpdate() async {
        await perform("update-check") { self.update = try await $0.checkForUpdate() }
    }

    /// Start installing the latest release; progress arrives with the status polls.
    func installUpdate() async {
        requestedUpdateVersion = update?.latest?.version
        await perform("update-install") { self.update = try await $0.installUpdate() }
    }

    /// Restart the daemon into the installed version (forcing it, which stops running sessions,
    /// when there are any; the UI confirms that first) and wait for the new daemon to answer.
    func restartForUpdate() async {
        let force = (update?.runningSessions ?? 0) > 0
        let previous = daemon.home.readControlInfo()
        await perform("update-restart") { api in
            try await api.restartDaemon(force: force)
            self.record(force ? "Restarting the daemon to finish the update (stopping running sessions)."
                              : "Restarting the daemon to finish the update.")
            self.client = nil
            self.connection = .connecting
            if let restarted = await self.daemon.waitForRestart(from: previous) { self.client = restarted }
        }
    }

    func setAutoUpdate(_ enabled: Bool) async {
        update?.autoUpdate = enabled // optimistic; the next status confirms it
        await perform("update-auto") { self.config = try await $0.patchConfig(ConfigPatch(autoUpdate: enabled)) }
    }

    /// Open the manual download page (when Agonso cannot update itself).
    func openDownloadPage() {
        SystemActions.open(update?.downloadPageURL ?? Edition.downloadPage)
    }

    /// Hide the "available" banner until a newer version appears.
    func dismissUpdateBanner() {
        dismissedUpdateVersion = update?.latest?.version
        requestedUpdateVersion = nil
        UserDefaults.standard.set(dismissedUpdateVersion, forKey: Self.dismissedUpdateKey)
    }

    /// One notification per version and situation: a version the user has to install, or an
    /// installed version that waits for running sessions to end.
    private func notifyAboutUpdate(_ update: UpdateStatus) {
        let note: (key: String, title: String, body: String)
        if update.restartPending, update.runningSessions > 0, let version = update.installedVersion {
            let sessions = UpdateStatus.sessions(update.runningSessions, definite: true)
            note = ("installed-\(version)", "Agonso \(version) is installed",
                    "It takes effect when \(sessions) \(update.runningSessions == 1 ? "ends" : "end"), "
                        + "or restart now from the Agonso menu.")
        } else if update.state == .available, update.hasNewerRelease, !update.installsAutomatically,
                  let version = update.latest?.version {
            note = ("available-\(version)", "Agonso \(version) is available",
                    update.install.canInstall ? "Install it from the Agonso menu."
                                              : update.install.reason ?? "Download it from \(Edition.downloadPage.host() ?? "the download page").")
        } else {
            return
        }
        let defaults = UserDefaults.standard
        guard defaults.string(forKey: Self.notifiedUpdateKey) != note.key else { return }
        defaults.set(note.key, forKey: Self.notifiedUpdateKey)
        notifier.post(identifier: "update", title: note.title, body: note.body)
    }

    /// Relaunch when the updater replaced the app bundle with another version. Postponed while
    /// the user is using the app (panel open, session viewers, a pairing in progress).
    private func relaunchIfAppUpdated() {
        guard !relaunching, !relaunchFailed, let newVersion = relauncher.updatedVersionOnDisk else { return }
        let pairingActive = pairing.map { $0.job != nil && !$0.isFinished } ?? false
        guard !isPanelVisible, !SessionWindowManager.shared.hasOpenWindows, !pairingActive else { return }
        record("The app was updated on disk (\(relauncher.runningVersion ?? "?") → \(newVersion)); relaunching.")
        relaunching = true
        if !relauncher.relaunch() {
            relaunching = false
            relaunchFailed = true
            record("Could not start the relaunch helper; keep running the old app version.")
        }
    }

    // MARK: Settings

    #if DEBUG
    /// Lets the panel renderer show fixture settings (see `PanelRenderer`).
    func setConfigForRendering(_ config: DaemonConfig) { self.config = config }
    #endif

    /// Re-read the configuration after an action that changes it on the daemon's side
    /// (removing the VS Code extension sets `vscode_extension_auto` to false).
    func refreshConfigAfterIntegrationChange() async {
        if let config = try? await api().config() { self.config = config }
    }

    func updateConfig(_ patch: ConfigPatch, key: String) async {
        await perform(key) { self.config = try await $0.patchConfig(patch) }
    }

    /// The settings of `settingsTarget` (for "all Macs": this Mac's, as the starting point).
    var targetConfig: DaemonConfig? {
        switch settingsTarget {
        case .thisMac, .allMacs: config
        case let .machine(id): remoteConfigs[id]
        }
    }

    /// Show (and load) another machine's settings, or all machines'.
    func selectSettingsTarget(_ target: SettingsTarget) async {
        settingsTarget = target
        if case let .machine(id) = target {
            await perform("settings-load") { self.remoteConfigs[id] = try await $0.machineConfig(id) }
        }
    }

    /// Change a setting on `settingsTarget`. `applied` tells whether another Mac's answer holds
    /// the change (an older Agonso there ignores settings it doesn't know).
    func updateSettings(_ patch: ConfigPatch, key: String,
                        applied: ((DaemonConfig) -> Bool)? = nil) async {
        let tooOld = "not changed (its Agonso is too old for this; update it first)"
        switch settingsTarget {
        case .thisMac:
            await updateConfig(patch, key: key)
        case let .machine(id):
            await perform(key) { api in
                let config = try await api.patchMachineConfig(id, patch)
                self.remoteConfigs[id] = config
                if applied?(config) == false { self.errorMessage = "That Mac: \(tooOld)" }
            }
        case .allMacs:
            var failed: [String] = []
            await perform(key) { api in
                for result in try await api.patchCircleConfig(patch) {
                    if let config = result.config {
                        if result.machine.isSelf { self.config = config } else { self.remoteConfigs[result.machine.id] = config }
                        if applied?(config) == false { failed.append("\(result.machine.name): \(tooOld)") }
                    }
                    if let error = result.error { failed.append("\(result.machine.name): \(error)") }
                }
            }
            if !failed.isEmpty { errorMessage = "Not changed on " + failed.joined(separator: "; ") }
        }
    }

    /// Point `settingsTarget` at another relay. Each Mac checks that the relay answers there and
    /// then restarts by itself to switch, once no agent session runs.
    func setRelay(_ mode: RelayMode, url: String? = nil) async {
        guard let value = mode.settingValue(url: url) else { return }
        await updateSettings(ConfigPatch(relay: value), key: "relay") { mode.matches($0, url: value) }
    }

    /// Restart now to switch relays (stopping running sessions, which the UI confirms first).
    func restartToSwitchRelays() async {
        let force = (update?.runningSessions ?? 0) > 0
        let previous = daemon.home.readControlInfo()
        await perform("relay-restart") { api in
            try await api.restartDaemon(force: force)
            self.record(force ? "Restarting the daemon to switch relays (stopping running sessions)."
                              : "Restarting the daemon to switch relays.")
            self.client = nil
            self.connection = .connecting
            if let restarted = await self.daemon.waitForRestart(from: previous) { self.client = restarted }
        }
    }

    func setScreenShared(_ shared: Bool) async {
        await perform("desktop") { api in
            self.desktop = shared ? try await api.shareDesktop() : try await api.unshareDesktop()
        }
    }

    func runDiagnostics() async {
        await perform("doctor") { self.doctor = try await $0.doctor() }
    }

    func setOpenAtLogin(_ enabled: Bool) {
        do {
            try LoginItem.setEnabled(enabled)
            if enabled && LoginItem.requiresApproval {
                notice = Notice(message: "Approve Agonso in System Settings → General → Login Items.")
            }
        } catch {
            errorMessage = "Open at login: \(error.localizedDescription)"
        }
    }
}
