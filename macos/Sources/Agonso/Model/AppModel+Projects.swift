import Foundation

/// Shared projects, mounts, moving work between Macs and the dev servers of agent sessions.
extension AppModel {
    // MARK: Data

    /// Fetch `GET /v1/projects`; an older daemon without the route marks projects as unsupported.
    func refreshProjects(_ api: APIClient) async throws {
        do {
            projects = try await api.projects()
            projectsUnsupported = false
        } catch APIError.http(404), APIError.daemon(404, _) {
            projectsUnsupported = true
        }
    }

    /// Name of a circle member (or this Mac) by id, for display.
    func machineName(_ id: MachineID) -> String {
        if id == me?.id { return me?.name ?? "this Mac" }
        return circle?.members.first { $0.id == id }?.name ?? String(id.prefix(8))
    }

    /// The circle member with this id, if known.
    func member(_ id: MachineID) -> Machine? {
        circle?.members.first { $0.id == id }
    }

    /// Who may use something shared: "whole circle", "Studio, Air" or "nobody".
    func audience(of visibility: Visibility) -> String {
        switch visibility {
        case .circle:
            return "whole circle"
        case let .machines(ids):
            return ids.isEmpty ? "nobody" : ids.map { machineName($0) }.joined(separator: ", ")
        }
    }

    // MARK: Sharing and mounting

    /// Ask for a folder and share it with the whole circle.
    func shareFolder() async {
        guard let path = SystemActions.chooseFolder(startingAt: "~") else { return }
        await perform("project-share") { api in
            _ = try await api.shareProject(ShareProjectRequest(path: path))
        }
    }

    func unshare(_ project: ProjectInfo) async {
        await perform("project-unshare-\(project.name)") { try await $0.unshareProject(project.name) }
    }

    func mount(_ project: ProjectSummary, on machine: Machine) async {
        await perform(Self.mountKey(project.name, on: machine.id)) { api in
            _ = try await api.mountProject(machine: machine.id, project: project.name)
        }
    }

    func unmount(_ mount: ProjectMount) async {
        await perform(Self.mountKey(mount.project, on: mount.machine.id)) {
            try await $0.unmountProject(machine: mount.machine.id, project: mount.project)
        }
    }

    static func mountKey(_ project: String, on machine: MachineID) -> String { "mount-\(machine)/\(project)" }

    /// Open a folder in a new Terminal window.
    func openTerminal(at path: String) {
        do {
            try SystemActions.runInTerminal("cd \(SystemActions.shellQuote(path))")
        } catch {
            errorMessage = error.localizedDescription
        }
    }

    // MARK: Moving work

    /// Machines a session could move to: online, other than its own, and accepting sessions from
    /// here. Whether each has the session's agent is up to the caller (see `canRun`).
    func moveTargets(for ref: SessionRef) -> [MachineAgents] {
        agents?.machines.filter { candidate in
            candidate.machine.id != ref.machine.id && candidate.machine.online
                && (candidate.machine.isSelf || candidate.acceptsRemoteAgents)
        } ?? []
    }

    /// Agent CLIs that can be started on this Mac (e.g. to resume moved-back work).
    var localAdapters: [AdapterInfo] {
        agents?.machines.first { $0.machine.isSelf }?.availableAdapters ?? []
    }

    /// Move a running session, with its project and conversation, to another machine.
    func move(_ ref: SessionRef, to target: Machine) async {
        let request = MoveRequest(machine: ref.machine.isSelf ? nil : ref.machine.id, session: ref.session.id,
                                  to: target.id)
        await runMove(key: ref.key, target: target, what: ref.session.title, request: request)
    }

    /// Bring moved work back: the project's files on the other machine are mirrored into the
    /// original folder here, optionally starting an agent on it.
    func moveBack(_ project: ProjectInfo, startingAgent adapter: String? = nil) async {
        guard let movedTo = project.movedTo, let me else { return }
        let request = MoveRequest(machine: movedTo.machine, path: movedTo.project, to: me.id, adapter: adapter)
        await runMove(key: Self.moveBackKey(project), target: me, what: project.name, request: request)
    }

    static func moveBackKey(_ project: ProjectInfo) -> String { "back-\(project.name)" }

    /// The machine a move started from this row is heading to, while it runs.
    func moveInProgress(_ key: String) -> String? { activeMoves[key] }

    /// Runs a move (it can take minutes), then reports the result inline and as a notification,
    /// since the panel is likely closed by then. Clicking the notification opens the moved session.
    private func runMove(key: String, target: Machine, what: String, request: MoveRequest) async {
        activeMoves[key] = target.name
        defer { activeMoves[key] = nil }
        var moved: MoveResult?
        let ok = await perform("move-\(key)") { moved = try await $0.move(request) }
        if ok, let moved {
            var info: [String: String] = [:]
            if let session = moved.result.session {
                info = [Notifier.machineKey: moved.to.id, Notifier.sessionKey: session.id]
            }
            notifier.post(identifier: "move-\(key)", title: "Moved to \(moved.to.name)", body: moved.summary,
                          userInfo: info)
        } else if !ok, let error = errorMessage {
            notifier.post(identifier: "move-\(key)", title: "Could not move \(what)", body: error)
        }
    }

    // MARK: Session dev servers

    /// The automatic forward of a remote session's dev server on `port`, if there is one.
    func autoForward(forPort port: UInt16, of ref: SessionRef) -> Forward? {
        services?.forwards.first {
            $0.auto && $0.machine.id == ref.machine.id && $0.service == ServiceInfo.sessionPortName(port)
        }
    }

    /// Where a session's dev server on `port` opens from this Mac: directly for local sessions,
    /// through the automatic forward for remote sessions started here.
    func url(forPort port: UInt16, of ref: SessionRef) -> URL? {
        if ref.machine.isSelf {
            // An HTTPS dev server here answers on its own port with its own certificate.
            let https = services?.local.first { $0.name == ServiceInfo.sessionPortName(port) }?.protocolName == "https"
            return URL(string: "\(https ? "https" : "http")://localhost:\(port)")
        }
        guard let forward = autoForward(forPort: port, of: ref) else { return nil }
        return openURL(for: forward, service: service(for: forward))
    }

    /// Where a forwarded web service opens: its local port, or for an HTTPS one the by-name
    /// proxy (which speaks TLS to it, so the browser sees no certificate of another machine).
    func openURL(for forward: Forward, service: ServiceInfo?) -> URL? {
        if let service, service.protocolName == "https" {
            return browserURL(for: service, on: forward.machine)
        }
        return URL(string: "http://localhost:\(forward.localPort)")
    }

    /// Some running session on another machine, started from this Mac, listens on ports.
    var hasRemoteSessionPorts: Bool {
        guard let me else { return false }
        return agents?.machines.contains { machine in
            !machine.machine.isSelf && machine.sessions.contains {
                $0.status.isRunning && !$0.ports.isEmpty && $0.startedBy == me.id
            }
        } ?? false
    }

    /// The remote service an automatic forward points at (its description names the session).
    func service(for forward: Forward) -> ServiceInfo? {
        services?.remote.first { $0.machine.id == forward.machine.id }?.services.first { $0.name == forward.service }
    }
}
