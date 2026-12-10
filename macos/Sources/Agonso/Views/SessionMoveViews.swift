import SwiftUI

/// "Move to…" menu of a running session: other online Macs that accept sessions from here.
/// Macs without the session's agent CLI are listed but disabled.
struct SessionMoveMenu: View {
    @Environment(AppModel.self) private var model
    let ref: SessionRef

    var body: some View {
        let targets = model.moveTargets(for: ref)
        Menu {
            Section("Move to") {
                ForEach(targets) { target in
                    let runnable = target.availableAdapters.contains { $0.id == ref.session.adapter }
                    Button(runnable ? label(target.machine) : "\(label(target.machine)) — no \(ref.session.adapterName)") {
                        Task { await model.move(ref, to: target.machine) }
                    }
                    .disabled(!runnable)
                }
            }
        } label: {
            Image(systemName: "arrow.up.forward.app")
        }
        .menuStyle(.borderlessButton)
        .menuIndicator(.hidden)
        .fixedSize()
        .disabled(targets.isEmpty || model.moveInProgress(ref.key) != nil)
        .help(targets.isEmpty
              ? "No other online Mac accepts sessions from this one."
              : "Move to another Mac: the project, its git state and uncommitted changes, and the conversation")
    }

    private func label(_ machine: Machine) -> String {
        machine.isSelf ? "\(machine.name) (this Mac)" : machine.name
    }
}

/// Ports a session listens on (dev servers), as chips that open them in the browser: directly
/// for sessions on this Mac, through the automatic forward for remote sessions started here.
struct SessionPortChips: View {
    @Environment(AppModel.self) private var model
    let ref: SessionRef

    var body: some View {
        HStack(spacing: DS.Space.xs) {
            Image(systemName: "network").font(.dsMicro).foregroundStyle(.secondary)
            ForEach(ref.session.ports, id: \.self) { port in
                chip(port)
            }
        }
    }

    @ViewBuilder private func chip(_ port: UInt16) -> some View {
        let url = model.url(forPort: port, of: ref)
        let forward = ref.machine.isSelf ? nil : model.autoForward(forPort: port, of: ref)
        let title = forward.map { $0.localPort == port ? ":\(port)" : ":\(port) → :\($0.localPort)" } ?? ":\(port)"
        Button {
            if let url { SystemActions.open(url) }
        } label: {
            Text(title)
                .font(.caption2.monospaced().weight(.medium))
                .padding(.horizontal, 6)
                .padding(.vertical, 1)
                .foregroundStyle(url == nil ? Color.secondary : Color.accentColor)
                .background((url == nil ? Color.secondary : Color.accentColor).opacity(0.12), in: Capsule())
        }
        .buttonStyle(.plain)
        .disabled(url == nil)
        .help(url?.absoluteString ?? unavailableReason)
    }

    private var unavailableReason: String {
        guard ref.session.startedBy == model.me?.id else {
            return "Only the Mac that started this session can reach its dev servers."
        }
        return model.status?.autoForwardSessionPorts == false
            ? "Automatic forwarding of dev servers is off (Settings → Automation)."
            : "Waiting for the automatic forward…"
    }
}
