import SwiftUI

/// Agents tab: Claude Code and Codex sessions started outside Agonso (VS Code, Xcode, a
/// terminal...), on this Mac and on the machines that show theirs to it.
struct ExternalSessionsSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let external = model.external {
            let withSessions = external.machines.filter { !$0.sessions.isEmpty }
            let quiet = external.machines.filter(\.sessions.isEmpty)
            if !external.enabled && external.machines.isEmpty {
                PanelSection("Other apps") {
                    EmptyState(systemImage: "eye.slash",
                               message: "Sessions from other apps are hidden.",
                               actionTitle: "Settings…") { model.tab = .settings }
                }
            }
            ForEach(withSessions) { machine in
                MachineExternalView(machine: machine)
            }
            if !quiet.isEmpty {
                // One line for every machine without outside sessions instead of a card each.
                PanelSection(withSessions.isEmpty ? "Other apps" : "Other apps elsewhere") {
                    EmptyRow("No Claude Code or Codex sessions outside Agonso in the last 24 hours on "
                             + ListFormatter.localizedString(byJoining: quiet.map { $0.machine.isSelf ? "this Mac" : $0.machine.name })
                             + ".", systemImage: "bubble.left.and.text.bubble.right")
                }
            }
        }
    }
}

private struct MachineExternalView: View {
    @Environment(AppModel.self) private var model
    let machine: MachineExternal
    @State private var showAll = false

    /// A closed session stays in the list this long after its last activity, then it is hidden.
    static let closedShownFor: TimeInterval = 10 * 60

    var body: some View {
        let title = machine.machine.isSelf ? "Other apps on this Mac" : "Other apps on \(machine.machine.name)"
        // Open sessions, and closed ones for a few minutes; the rest of the day's behind a button.
        let now = Date.now.timeIntervalSince1970
        let current = machine.sessions.filter { !$0.isClosed || now - TimeInterval($0.updatedAt) < Self.closedShownFor }
        let visible = showAll ? machine.sessions : current
        let hidden = machine.sessions.count - visible.count
        PanelSection(title, accessory: {
            let open = machine.sessions.filter { !$0.isClosed }.count
            if open > 0 { Badge("\(open) open", tone: .success) }
        }) {
            ForEach(Array(visible.enumerated()), id: \.element.id) { index, session in
                PanelRow(showsDivider: index < visible.count - 1 || hidden > 0 || showAll) {
                    ExternalSessionRow(ref: ExternalRef(machine: machine.machine, session: session))
                }
            }
            if hidden > 0 || (showAll && machine.sessions.count > current.count) {
                PanelRow(showsDivider: false) {
                    Button(showAll ? "Hide Closed Sessions" : "Show \(hidden) Closed") { showAll.toggle() }
                        .dsButton(.link)
                }
            }
        }
    }
}

private struct ExternalSessionRow: View {
    @Environment(AppModel.self) private var model
    let ref: ExternalRef

    var body: some View {
        let session = ref.session
        HStack(spacing: DS.Space.m) {
            Image(systemName: session.sourceSymbol)
                .foregroundStyle(session.isClosed ? Color.secondary : Color.primary)
                .frame(width: DS.Size.icon)
                .help("\(session.agentName) in \(session.sourceName)")
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(session.title).font(.dsRowTitle).lineLimit(1).help(session.title)
                Text("\(session.agentName) · \(session.sourceName) · \((session.cwd as NSString).abbreviatingWithTildeInPath)")
                    .font(.dsDetail)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                HStack(spacing: DS.Space.s) {
                    StatusPill(status: presence, text: session.stateText.capitalized)
                    Text(TimeFormat.relative(session.updatedAt)).font(.dsMicro).foregroundStyle(.secondary)
                }
            }
            .accessibilityElement(children: .combine)
            Spacer(minLength: DS.Space.s)
            IconButton(systemImage: "text.bubble", help: "Read the conversation") {
                model.page = .externalSession(ref)
            }
            ExternalContinueButton(ref: ref, compact: true)
        }
        .contentShape(Rectangle())
        .onTapGesture(count: 2) { model.page = .externalSession(ref) }
    }

    private var presence: PresenceStatus {
        switch ref.session.state {
        case "working": .working
        case "ready": .online
        default: .idle
        }
    }
}

/// "Continue in Agonso": resumes the conversation in an Agonso session on its machine (as a
/// copy while the original app still has it open), then opens the session window.
private struct ExternalContinueButton: View {
    @Environment(AppModel.self) private var model
    let ref: ExternalRef
    var compact = false

    var body: some View {
        let busy = model.isBusy("resume-\(ref.key)")
        let disabled = ref.session.isWorking || busy || !ref.machine.online
        if compact {
            IconButton(systemImage: "arrow.right.circle", help: help, disabled: disabled) {
                Task { await model.resumeExternal(ref) }
            }
        } else {
            Menu {
                Button("Continue as a copy (leave the original as it is)") {
                    Task { await model.resumeExternal(ref, fork: true) }
                }
                if ref.session.open {
                    Button("Take over the conversation itself") {
                        Task { await model.resumeExternal(ref, fork: false) }
                    }
                }
            } label: {
                Text(ref.session.open ? "Continue as a Copy in Agonso" : "Continue in Agonso")
            } primaryAction: {
                Task { await model.resumeExternal(ref) }
            }
            .menuStyle(.borderedButton)
            .fixedSize()
            .disabled(disabled)
            .help(help)
            .busyOverlay(busy)
        }
    }

    private var help: String {
        let s = ref.session
        if s.isWorking {
            return "\(s.agentName) is still working in \(s.sourceName). Continue when the turn has finished."
        }
        if s.open {
            return "Continue in Agonso as a copy: \(s.sourceName) still has this conversation open and keeps it."
        }
        return "Continue this conversation in an Agonso session on \(ref.machine.name)."
    }
}

/// Full-panel page: an outside session's conversation, refreshed while open.
struct ExternalSessionPage: View {
    @Environment(AppModel.self) private var model
    let ref: ExternalRef
    @State private var transcript: ExternalTranscript?
    @State private var error: String?

    static let refreshInterval: Duration = .seconds(3)

    var body: some View {
        let session = transcript?.session ?? ref.session
        let live = ExternalRef(machine: ref.machine, session: session)
        VStack(alignment: .leading, spacing: DS.Space.l) {
            PageHeader(title: "Conversation") { model.page = nil }
            VStack(alignment: .leading, spacing: DS.Space.xs) {
                Text(session.title).font(.dsPageTitle).lineLimit(2)
                Text("\(session.agentName) in \(session.sourceName) on \(ref.machine.name) · \(session.stateText)")
                    .dsDetail()
                Text((session.cwd as NSString).abbreviatingWithTildeInPath)
                    .dsDetail()
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
            HStack {
                ExternalContinueButton(ref: live)
                VSCodeButton(path: session.cwd, machine: ref.machine.id, online: ref.machine.online)
                Spacer()
            }
            if session.open && !session.isWorking {
                Text("\(session.sourceName) still has this conversation open, so Agonso continues it as a copy.")
                    .dsDetail()
            }
            Divider()
            if let transcript {
                if transcript.truncated {
                    Text("Earlier messages are not shown.").dsDetail()
                }
                if transcript.messages.isEmpty {
                    Text("No messages yet.").font(.dsBody).foregroundStyle(.secondary)
                }
                ForEach(Array(transcript.messages.enumerated()), id: \.offset) { _, message in
                    TranscriptMessageView(message: message)
                }
            } else if let error {
                Text(error).font(.dsBody).foregroundStyle(Tone.danger.text)
            } else {
                ProgressView().frame(maxWidth: .infinity)
            }
        }
        .task(id: ref.key) {
            while !Task.isCancelled {
                if model.isPanelVisible {
                    do {
                        transcript = try await model.externalTranscript(ref)
                        error = nil
                    } catch {
                        self.error = error.localizedDescription
                    }
                }
                try? await Task.sleep(for: Self.refreshInterval)
            }
        }
    }
}

private struct TranscriptMessageView: View {
    let message: TranscriptMessage

    var body: some View {
        switch message.role {
        case "user":
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text("You").font(.dsDetail.bold()).foregroundStyle(.secondary)
                Text(message.text)
                    .textSelection(.enabled)
                    .padding(DS.Space.m)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(Color.accentColor.opacity(0.12), in: RoundedRectangle(cornerRadius: DS.Radius.control))
            }
        case "assistant":
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text("Agent").font(.dsDetail.bold()).foregroundStyle(.secondary)
                Text(message.text)
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
            }
        case "tool":
            Label(firstLine, systemImage: "gearshape")
                .font(.system(.caption2, design: .monospaced))
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.tail)
                .help(message.text)
        default:
            Text(firstLine)
                .font(.dsMicro)
                .foregroundStyle(.tertiary)
                .lineLimit(1)
                .help(message.text)
        }
    }

    private var firstLine: String {
        message.text.split(separator: "\n", maxSplits: 1).first.map(String.init) ?? message.text
    }
}
