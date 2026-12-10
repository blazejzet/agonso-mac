import Foundation

/// Compares successive API snapshots and reports changes worth a notification.
///
/// The first snapshot of each kind only establishes a baseline, so nothing is
/// reported for state that existed before the app started.
struct ChangeDetector {
    enum Event: Sendable {
        /// A session went from running to exited.
        case sessionFinished(SessionRef, code: Int32?)
        /// A workshop file newly needs approval.
        case needsApproval(WorkshopEntry)
        /// An agent started waiting for the human (new prompt).
        case needsAttention(SessionRef, Attention)
        /// A circle member came online or went offline (debounced).
        case memberConnectivity(Machine, online: Bool)
    }

    /// How long a member must stay in its new state before it is reported.
    var memberDebounce: TimeInterval = 30

    private var runningSessions: Set<String>?
    /// `session key → prompt` of sessions currently waiting for the human.
    private var waiting: [String: String]?
    private var pendingApprovals: Set<String>?
    private var members: [MachineID: MemberState] = [:]

    private struct MemberState {
        var online: Bool
        var changedSince: Date?
    }

    mutating func agents(_ snapshot: AgentsSnapshot) -> [Event] {
        var running = Set<String>()
        var nowWaiting: [String: String] = [:]
        var events: [Event] = []
        for machine in snapshot.machines {
            for session in machine.sessions {
                let key = "\(machine.machine.id)/\(session.id)"
                if session.status.isRunning {
                    running.insert(key)
                    if let attention = session.attention {
                        nowWaiting[key] = attention.prompt
                        if let known = waiting, known[key] != attention.prompt {
                            events.append(.needsAttention(SessionRef(machine: machine.machine, session: session), attention))
                        }
                    }
                } else if runningSessions?.contains(key) == true, case let .exited(code) = session.status {
                    events.append(.sessionFinished(SessionRef(machine: machine.machine, session: session), code: code))
                }
            }
        }
        runningSessions = running
        waiting = nowWaiting
        return events
    }

    mutating func workshop(_ snapshot: WorkshopSnapshot) -> [Event] {
        let pending = snapshot.entries.filter(\.needsApproval)
        let events = pendingApprovals.map { known in
            pending.filter { !known.contains($0.path) }.map(Event.needsApproval)
        } ?? []
        pendingApprovals = Set(pending.map(\.path))
        return events
    }

    mutating func status(_ status: DaemonStatus, now: Date = .now) -> [Event] {
        var events: [Event] = []
        let others = status.circle?.members.filter { !$0.isSelf } ?? []
        for member in others {
            guard var state = members[member.id] else {
                members[member.id] = MemberState(online: member.online)
                continue
            }
            if member.online == state.online {
                state.changedSince = nil
            } else if let since = state.changedSince {
                if now.timeIntervalSince(since) >= memberDebounce {
                    state.online = member.online
                    state.changedSince = nil
                    events.append(.memberConnectivity(member, online: member.online))
                }
            } else {
                state.changedSince = now
            }
            members[member.id] = state
        }
        // Forget machines that left the circle.
        let ids = Set(others.map(\.id))
        members = members.filter { ids.contains($0.key) }
        return events
    }
}
