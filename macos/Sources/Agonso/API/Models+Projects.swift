// Codable mirrors of the control API types for shared projects, mounts, moving work between
// machines and automatic session ports (`GET /v1/projects`, `POST /v1/projects/{share,unshare,
// mount,unmount,move}`; see `Models.swift` for conventions). Every field a daemon may omit
// decodes with a default, so the app keeps working against older daemons.

import Foundation

// MARK: - Projects

/// One end of a handoff: a project folder on a machine (Rust `projects::ProjectOrigin`).
struct ProjectOrigin: Codable, Sendable, Hashable {
    var machine: MachineID
    var path: String
    /// Project name on that machine.
    var project: String
    /// Unix seconds.
    var at: UInt64
}

/// A folder this machine shares, or a record of work moved away (Rust `projects::ProjectInfo`).
struct ProjectInfo: Codable, Sendable, Hashable, Identifiable {
    /// DNS-label style name, unique per machine.
    var name: String
    /// Absolute path of the folder.
    var path: String
    var visibility: Visibility
    /// Other machines may read but not change files.
    var readOnly: Bool
    var description: String?
    /// Set on copies created by a move: where the project came from.
    var origin: ProjectOrigin?
    /// Set on originals whose work moved to another machine.
    var movedTo: ProjectOrigin?

    var id: String { name }

    private enum CodingKeys: String, CodingKey {
        case name, path, visibility, readOnly, description, origin, movedTo
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        path = try c.decode(String.self, forKey: .path)
        visibility = try c.decodeIfPresent(Visibility.self, forKey: .visibility) ?? .circle
        readOnly = try c.decodeIfPresent(Bool.self, forKey: .readOnly) ?? false
        description = try c.decodeIfPresent(String.self, forKey: .description)
        origin = try c.decodeIfPresent(ProjectOrigin.self, forKey: .origin)
        movedTo = try c.decodeIfPresent(ProjectOrigin.self, forKey: .movedTo)
    }

    /// Only a record of moved work, not shared with anyone (`visibility = machines []`).
    var isMovedRecord: Bool { movedTo != nil && visibility == .machines([]) }
}

/// What other machines see of a shared project (Rust `projects::ProjectSummary`).
struct ProjectSummary: Codable, Sendable, Hashable, Identifiable {
    var name: String
    var path: String
    var readOnly: Bool
    var description: String?
    var origin: ProjectOrigin?
    var movedTo: ProjectOrigin?

    var id: String { name }

    private enum CodingKeys: String, CodingKey { case name, path, readOnly, description, origin, movedTo }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        path = try c.decode(String.self, forKey: .path)
        readOnly = try c.decodeIfPresent(Bool.self, forKey: .readOnly) ?? false
        description = try c.decodeIfPresent(String.self, forKey: .description)
        origin = try c.decodeIfPresent(ProjectOrigin.self, forKey: .origin)
        movedTo = try c.decodeIfPresent(ProjectOrigin.self, forKey: .movedTo)
    }
}

/// Projects one remote machine shares with us (Rust `RemoteProjects`).
struct RemoteProjects: Codable, Sendable, Hashable, Identifiable {
    var machine: Machine
    var projects: [ProjectSummary]

    var id: MachineID { machine.id }
}

/// A remote project mounted as a local folder (Rust `MountView`).
struct ProjectMount: Codable, Sendable, Hashable, Identifiable {
    var machine: Machine
    var project: String
    /// Local folder, `<mounts_dir>/<machine-slug>/<project>`.
    var path: String
    var readOnly: Bool

    var id: String { "\(machine.id)/\(project)" }

    private enum CodingKeys: String, CodingKey { case machine, project, path, readOnly }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        machine = try c.decode(Machine.self, forKey: .machine)
        project = try c.decode(String.self, forKey: .project)
        path = try c.decode(String.self, forKey: .path)
        readOnly = try c.decodeIfPresent(Bool.self, forKey: .readOnly) ?? false
    }
}

/// Response of `GET /v1/projects` (Rust `ProjectsView`).
struct ProjectsSnapshot: Codable, Sendable, Hashable {
    /// Folders this machine shares, and records of moved work.
    var local: [ProjectInfo]
    /// Projects other machines share with this one.
    var remote: [RemoteProjects]
    /// Remote projects mounted here.
    var mounts: [ProjectMount]
    /// This machine can mount projects (macOS).
    var mountsSupported: Bool
    var mountsDir: String

    private enum CodingKeys: String, CodingKey { case local, remote, mounts, mountsSupported, mountsDir }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        local = try c.decodeIfPresent([ProjectInfo].self, forKey: .local) ?? []
        remote = try c.decodeIfPresent([RemoteProjects].self, forKey: .remote) ?? []
        mounts = try c.decodeIfPresent([ProjectMount].self, forKey: .mounts) ?? []
        mountsSupported = try c.decodeIfPresent(Bool.self, forKey: .mountsSupported) ?? false
        mountsDir = try c.decodeIfPresent(String.self, forKey: .mountsDir) ?? ""
    }

    /// Folders actually shared (not only records of moved work).
    var shared: [ProjectInfo] { local.filter { !$0.isMovedRecord } }
    /// Local projects whose work moved to another machine.
    var movedAway: [ProjectInfo] { local.filter { $0.movedTo != nil } }

    /// The mount of a remote project, if it is mounted here.
    func mount(of project: String, on machine: MachineID) -> ProjectMount? {
        mounts.first { $0.machine.id == machine && $0.project == project }
    }

    /// Mounts whose project is not (or no longer) listed as shared, e.g. while its Mac is offline.
    var orphanMounts: [ProjectMount] {
        mounts.filter { mount in
            !remote.contains { $0.machine.id == mount.machine.id && $0.projects.contains { $0.name == mount.project } }
        }
    }
}

// MARK: - Moving work

/// What arrived on the target machine (Rust `projects::handoff::HandoffResult`).
struct HandoffResult: Codable, Sendable, Hashable {
    /// The target machine.
    var machine: MachineID
    /// Project name on the target.
    var project: String
    var path: String
    var files: Int
    var bytes: UInt64
    /// The agent session started (or resumed) there.
    var session: SessionInfo?
    /// The agent resumed its conversation (vs. starting fresh).
    var resumed: Bool

    private enum CodingKeys: String, CodingKey { case machine, project, path, files, bytes, session, resumed }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        machine = try c.decode(MachineID.self, forKey: .machine)
        project = try c.decode(String.self, forKey: .project)
        path = try c.decode(String.self, forKey: .path)
        files = try c.decodeIfPresent(Int.self, forKey: .files) ?? 0
        bytes = try c.decodeIfPresent(UInt64.self, forKey: .bytes) ?? 0
        session = try c.decodeIfPresent(SessionInfo.self, forKey: .session)
        resumed = try c.decodeIfPresent(Bool.self, forKey: .resumed) ?? false
    }
}

/// Response of `POST /v1/projects/move` (Rust `MoveView`).
struct MoveResult: Codable, Sendable, Hashable {
    var from: Machine
    var to: Machine
    var result: HandoffResult
    /// The moved project mounted on this Mac, when requested and supported.
    var mount: ProjectMount?
}

extension MoveResult {
    /// A sentence for the user, e.g. "Claude Code resumed its conversation on Mac Studio.
    /// The project is mounted at ~/Agonso/Mounts/studio/shop."
    var summary: String {
        var text: String
        if let session = result.session {
            text = result.resumed ? "\(session.adapterName) resumed its conversation on \(to.name)."
                                  : "\(session.adapterName) started on \(to.name) (the conversation could not be resumed)."
        } else {
            let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: result.bytes), countStyle: .file)
            text = "\(result.project) moved to \(to.name) (\(result.files) files, \(size))."
        }
        if let mount {
            text += " The project is mounted at \((mount.path as NSString).abbreviatingWithTildeInPath)."
        } else {
            text += " It is in \(result.path) on \(to.name)."
        }
        return text
    }
}

// MARK: - Automation

extension ServiceInfo {
    /// Provider of services created for dev servers of agent sessions.
    static let sessionProvider = "session"
    /// Provider of automatically exposed Docker containers.
    static let dockerAutoProvider = "docker-auto"
    /// Prefix of session port services (`port-5173`).
    static let sessionPortPrefix = "port-"

    /// Created by Agonso itself (session dev server or auto-exposed container), not by the user.
    var isAutomatic: Bool { provider == Self.sessionProvider || provider == Self.dockerAutoProvider }

    /// The service name Agonso uses for a session's dev server on `port`.
    static func sessionPortName(_ port: UInt16) -> String { "\(sessionPortPrefix)\(port)" }
}

// MARK: - Requests

/// `POST /v1/projects/share`. An empty `allow` means the whole circle.
struct ShareProjectRequest: Encodable, Sendable {
    var path: String
    /// Defaults to the folder name.
    var name: String?
    /// Machine names/ids allowed to mount it.
    var allow: [String] = []
    var readOnly = false
    var description: String?
}

/// `POST /v1/projects/unshare`.
struct UnshareProjectRequest: Encodable, Sendable { var name: String }

/// `POST /v1/projects/mount` and `/unmount`.
struct MountRequest: Encodable, Sendable {
    /// Machine name, slug or id.
    var machine: String
    var project: String
}

/// `POST /v1/projects/move`: continue a session's (or a folder's) work on another machine.
struct MoveRequest: Encodable, Sendable {
    /// Machine the work is on now; `nil` means this one.
    var machine: String?
    /// Agent session to move (its folder moves with it).
    var session: String?
    /// ... or a folder (path, or a shared project's name).
    var path: String?
    /// Target machine.
    var to: String
    /// Agent to start on the target when moving a folder.
    var adapter: String?
    /// Extra instruction for the agent.
    var prompt: String?
    /// Mount the moved project here afterwards (the daemon defaults to `true`).
    var mount: Bool?
}

/// `{"removed": bool}` returned by unshare and unmount.
struct RemovedResponse: Decodable, Sendable {
    var removed: Bool
}
