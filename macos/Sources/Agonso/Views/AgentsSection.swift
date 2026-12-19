import SwiftUI

/// The "Agents" tab: per machine, the detected agent CLIs and the running sessions, then
/// sessions started in other apps.
struct AgentsSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let agents = model.agents {
            HStack(alignment: .center, spacing: DS.Space.m) {
                Text("Start a coding agent on any Mac that allows it, then watch and type into it here.")
                    .dsDetail()
                Spacer(minLength: DS.Space.s)
                Button {
                    model.beginNewSession()
                } label: {
                    Label("New Session", systemImage: "plus")
                }
                .dsButton(.primary, size: .regular)
                .keyboardShortcut("n", modifiers: .command)
                .disabled(model.startableMachines.isEmpty)
                .help(model.startableMachines.isEmpty
                      ? "No agent CLI is installed on a machine that accepts sessions."
                      : "Start a new agent session (⌘N)")
            }
            ForEach(ordered(agents.machines)) { machine in
                MachineAgentsView(machine: machine)
            }
            ExternalSessionsSection()
        } else {
            ProgressLine(text: "Looking for agents on your Macs…")
                .frame(maxWidth: .infinity)
                .padding(.top, 40)
        }
    }

    /// This Mac first, then machines with sessions, then online ones, then the rest.
    private func ordered(_ machines: [MachineAgents]) -> [MachineAgents] {
        machines.sorted { a, b in
            if a.machine.isSelf != b.machine.isSelf { return a.machine.isSelf }
            if a.sessions.isEmpty != b.sessions.isEmpty { return !a.sessions.isEmpty }
            if a.machine.online != b.machine.online { return a.machine.online }
            return a.machine.name.localizedStandardCompare(b.machine.name) == .orderedAscending
        }
    }
}

/// One machine: its agents (as chips) and sessions.
private struct MachineAgentsView: View {
    @Environment(AppModel.self) private var model
    let machine: MachineAgents
    @State private var showEnded = false

    var body: some View {
        // Running sessions, and ended ones for a few minutes; older ended ones behind a button.
        let now = Date.now.timeIntervalSince1970
        let shown = machine.sessions.filter { showEnded || !$0.endedLongAgo(now: now) }
        let hidden = machine.sessions.count - shown.count
        let canHide = showEnded && machine.sessions.contains { $0.endedLongAgo(now: now) }
        PanelSection(machine.machine.isSelf ? "\(machine.machine.name) (this Mac)" : machine.machine.name, accessory: {
            HStack(spacing: DS.Space.s) {
                if !machine.machine.isSelf {
                    Badge(machine.acceptsRemoteAgents ? "Accepts sessions" : "Local only",
                          tone: machine.acceptsRemoteAgents ? .success : .neutral)
                        .help(machine.acceptsRemoteAgents
                              ? "You can start agents on \(machine.machine.name) from here."
                              : "\(machine.machine.name) doesn't accept sessions started elsewhere (its Settings).")
                }
                StatusPill(status: machine.machine.online ? .online : .offline)
            }
        }) {
            PanelRow(showsDivider: !shown.isEmpty || hidden > 0 || canHide) {
                adapters
            }
            ForEach(Array(shown.enumerated()), id: \.element.id) { index, session in
                PanelRow(showsDivider: index < shown.count - 1 || hidden > 0 || canHide) {
                    SessionRow(ref: SessionRef(machine: machine.machine, session: session))
                }
            }
            if hidden > 0 || canHide {
                PanelRow(showsDivider: false) {
                    Button(showEnded ? "Hide Ended Sessions" : "Show \(hidden) Ended") { showEnded.toggle() }
                        .dsButton(.link)
                }
            }
        }
    }

    @ViewBuilder private var adapters: some View {
        let available = machine.availableAdapters
        if available.isEmpty {
            Label("No coding agent installed", systemImage: "cpu")
                .font(.dsBody)
                .foregroundStyle(.secondary)
        } else {
            FlowLayout(spacing: DS.Space.xs) {
                ForEach(available) { adapter in
                    HStack(spacing: DS.Space.xs) {
                        Text(adapter.name).font(.dsDetail.weight(.medium))
                        if adapter.runtimes != ["native"] {
                            Text(adapter.runtimes.joined(separator: ", "))
                                .font(.dsMicro)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.horizontal, DS.Space.s)
                    .padding(.vertical, 3)
                    .background(Color.dsWell, in: Capsule())
                    .help("\(adapter.name): \(adapter.path ?? adapter.program) (\(adapter.runtimes.joined(separator: ", ")))")
                    .accessibilityElement(children: .combine)
                }
            }
        }
    }
}

extension SessionInfo {
    /// An ended session stays in the list this long (from its last output), then it is hidden.
    static let endedShownFor: TimeInterval = 10 * 60

    /// Ended more than `endedShownFor` ago.
    func endedLongAgo(now: TimeInterval) -> Bool {
        guard !status.isRunning else { return false }
        return now - TimeInterval(lastOutputAt ?? startedAt) > Self.endedShownFor
    }

    /// Waiting for the human, producing output right now, idle, or ended.
    var presence: PresenceStatus {
        guard status.isRunning else { return .offline }
        if attention != nil { return .waiting }
        if let last = lastOutputAt, Date.now.timeIntervalSince1970 - TimeInterval(last) < 10 { return .working }
        return .idle
    }
}

/// One session with Open / Terminal / Send / VS Code / Move / Stop actions, its dev server ports
/// and an output preview. VS Code opens the session's folder on its machine.
private struct SessionRow: View {
    @Environment(AppModel.self) private var model
    let ref: SessionRef

    var body: some View {
        let running = ref.session.status.isRunning
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            HStack(spacing: DS.Space.m) {
                VStack(alignment: .leading, spacing: DS.Space.xxs) {
                    HStack(spacing: DS.Space.s) {
                        Text(ref.session.title).font(.dsRowTitleStrong).lineLimit(1).help(ref.session.title)
                        StatusPill(status: ref.session.presence, text: running ? nil : stateText)
                    }
                    Text("\(ref.session.adapterName) · \((ref.session.cwd as NSString).abbreviatingWithTildeInPath) · \(ref.session.runtime)")
                        .font(.dsDetail)
                        .foregroundStyle(.secondary)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(ref.session.cwd)
                }
                .accessibilityElement(children: .combine)
                Spacer(minLength: DS.Space.s)
                if ref.session.viewers > 0 {
                    Label("\(ref.session.viewers)", systemImage: "eye")
                        .font(.dsDetail)
                        .foregroundStyle(.secondary)
                        .help("\(ref.session.viewers) viewer(s) attached")
                }
                actions(running: running)
            }
            if running, !ref.session.ports.isEmpty {
                SessionPortChips(ref: ref)
            }
            if let target = model.moveInProgress(ref.key) {
                MoveProgressLine(target: target)
            }
            VSCodeProgressLine(path: ref.session.cwd, machine: ref.machine.id)
            if running {
                DisclosureGroup("Recent output", isExpanded: expanded) {
                    SessionPeekView(ref: ref)
                }
                .font(.dsDetail)
            }
        }
    }

    @ViewBuilder private func actions(running: Bool) -> some View {
        HStack(spacing: 0) {
            if running {
                IconButton(systemImage: "macwindow", help: "Open the session window") {
                    Task { await model.openViewer(ref) }
                }
                IconButton(systemImage: "terminal", help: "Open in Terminal") { model.openInTerminal(ref) }
                IconButton(systemImage: "text.bubble", help: "Send a line…") { model.beginSendInput(ref) }
            }
            VSCodeButton(path: ref.session.cwd, machine: ref.machine.id, compact: true, online: ref.machine.online)
            if running {
                SessionMoveMenu(ref: ref)
                IconButton(systemImage: "stop.circle", help: "Stop the session", role: .destructive,
                           disabled: model.isBusy("stop-\(ref.session.id)")) {
                    Task { await model.stop(ref) }
                }
                .foregroundStyle(Tone.danger.color)
            }
        }
    }

    private var expanded: Binding<Bool> {
        Binding(
            get: { model.expandedPeeks.contains(ref.key) },
            set: { open in
                if open { model.expandedPeeks.insert(ref.key) } else { model.expandedPeeks.remove(ref.key) }
            }
        )
    }

    private var stateText: String {
        switch ref.session.status {
        case .running: "Running"
        case let .exited(code): code.map { "Exited (\($0))" } ?? "Exited"
        case let .unknown(state): state.capitalized
        }
    }
}

/// The last lines of a session's output, refreshed while visible (throttled by `AppModel.peek`).
private struct SessionPeekView: View {
    @Environment(AppModel.self) private var model
    let ref: SessionRef
    @State private var text: String?

    static let maxLines = 12

    var body: some View {
        Group {
            if let text {
                Text(text.isEmpty ? "(no output yet)" : text)
                    .font(.system(.caption2, design: .monospaced))
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .dsWell(padding: DS.Space.s)
                    .onTapGesture(count: 2) { Task { await model.openViewer(ref) } }
                    .help("Double-click to open the session window")
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .task(id: ref.key) {
            while !Task.isCancelled {
                if model.isPanelVisible, let peek = await model.peek(ref) {
                    text = Self.lastLines(of: peek.text)
                }
                try? await Task.sleep(for: .seconds(AppModel.peekInterval))
            }
        }
    }

    static func lastLines(of text: String) -> String {
        let lines = text.split(separator: "\n", omittingEmptySubsequences: false)
            .map { String($0.reversed().drop(while: \.isWhitespace).reversed()) } // keep indentation
        var trimmed = Array(lines.drop { $0.isEmpty }.reversed().drop { $0.isEmpty }.reversed())
        if trimmed.count > maxLines { trimmed = Array(trimmed.suffix(maxLines)) }
        return trimmed.joined(separator: "\n")
    }
}
