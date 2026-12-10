import SwiftUI

/// The "Circle" tab: this machine, the circle, its members, relay usage and the pairing entry points.
struct CircleSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let status = model.status {
            thisMacSection(status)
            if let circle = status.circle {
                membersSection(circle)
                UsageCard()
            } else {
                OnboardingCard()
            }
        }
    }

    // MARK: Parts

    private func thisMacSection(_ status: DaemonStatus) -> some View {
        PanelSection("This Mac") {
            PanelRow(showsDivider: false) {
                HStack(spacing: DS.Space.m) {
                    Image(systemName: "laptopcomputer")
                        .font(.title2)
                        .foregroundStyle(.secondary)
                        .frame(width: 32)
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: DS.Space.xxs) {
                        Text(status.me.name).font(.dsRowTitleStrong)
                        Text("\(status.me.slug) · \(status.me.shortID)…")
                            .font(.dsMono)
                            .foregroundStyle(.secondary)
                            .textSelection(.enabled)
                            .help("Machine id: \(status.me.id)")
                        if let relay = status.relayUrl {
                            Text("Relay \(relay)")
                                .font(.dsDetail)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                        }
                    }
                    Spacer(minLength: DS.Space.s)
                    Badge("v\(status.version)")
                }
            }
        }
    }

    private func membersSection(_ circle: CircleInfo) -> some View {
        // Online members first, then by name; this Mac on top.
        let members = circle.members.sorted { a, b in
            if a.isSelf != b.isSelf { return a.isSelf }
            if a.online != b.online { return a.online }
            return a.name.localizedStandardCompare(b.name) == .orderedAscending
        }
        return PanelSection(circle.name, accessory: {
            HStack(spacing: DS.Space.s) {
                Badge(circle.isController ? "You are the controller" : "Member",
                      tone: circle.isController ? .accent : .neutral)
                if circle.isController {
                    Button {
                        model.beginPairing(.add)
                    } label: {
                        Label("Add a Mac", systemImage: "plus")
                    }
                    .dsButton()
                    .keyboardShortcut("n", modifiers: [.command, .shift])
                    .help("Add another Mac to this circle (⇧⌘N)")
                }
            }
        }) {
            ForEach(Array(members.enumerated()), id: \.element.id) { index, member in
                PanelRow(showsDivider: index < members.count - 1) {
                    MemberRow(member: member, canRemove: circle.isController && !member.isSelf)
                }
            }
            if !circle.isController {
                PanelRow(showsDivider: false) {
                    HStack {
                        Text("Only the controller can add or remove Macs.").dsDetail()
                        Spacer()
                        ConfirmButton(title: "Leave Circle", confirmTitle: "Leave",
                                      question: "Leave \(circle.name)?", disabled: model.isBusy("leave")) {
                            Task { await model.leaveCircle() }
                        }
                    }
                }
            }
        }
    }
}

/// First run: this Mac is not in a circle. Two clear paths, each with what happens next.
private struct OnboardingCard: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.l) {
            VStack(alignment: .leading, spacing: DS.Space.xs) {
                Text("Link your Macs").font(.title3.weight(.semibold))
                Text("A circle links your Macs peer to peer with a one-time code: no account, no open ports, no VPN.")
                    .font(.dsBody)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            choice(systemImage: "person.badge.plus", title: "Join an existing circle",
                   detail: "This Mac shows a code; type it on a Mac that is already in your circle.",
                   button: "Join a Circle…", primary: true) { model.beginPairing(.join) }
            choice(systemImage: "plus.circle", title: "Start a new circle",
                   detail: "Add another Mac: it shows a code (Join a Circle), you type it here.",
                   button: "Add a Mac…", primary: false) { model.beginPairing(.add) }
        }
        .padding(DS.Space.l)
        .frame(maxWidth: .infinity, alignment: .leading)
        .dsCard()
    }

    private func choice(systemImage: String, title: String, detail: String, button: String, primary: Bool,
                        action: @escaping () -> Void) -> some View {
        HStack(alignment: .center, spacing: DS.Space.m) {
            Image(systemName: systemImage)
                .font(.title2)
                .foregroundStyle(Color.accentColor)
                .frame(width: 32)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(title).font(.dsRowTitleStrong)
                Text(detail).dsDetail()
            }
            Spacer(minLength: DS.Space.s)
            Button(button, action: action)
                .dsButton(primary ? .primary : .secondary, size: .regular)
        }
        .accessibilityElement(children: .contain)
    }
}

/// One circle member: name and slug, state, connection, and SSH / screen / remove actions.
private struct MemberRow: View {
    @Environment(AppModel.self) private var model
    let member: Machine
    let canRemove: Bool

    var body: some View {
        HStack(alignment: .center, spacing: DS.Space.m) {
            Image(systemName: member.platform == "ios" ? "iphone" : "laptopcomputer")
                .foregroundStyle(member.online ? Color.primary : Color.secondary)
                .frame(width: DS.Size.icon)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                HStack(spacing: DS.Space.xs) {
                    MachineLabel(machine: member)
                    if member.isSelf { Badge("This Mac") }
                    if member.isController { Badge("Controller", tone: .accent) }
                }
                Text(details).dsDetail()
                if let error = member.lastError, !member.online {
                    Text(error)
                        .font(.dsMicro)
                        .foregroundStyle(Tone.warning.text)
                        .lineLimit(2)
                        .help(error)
                }
            }
            .accessibilityElement(children: .combine)
            Spacer(minLength: DS.Space.s)
            if !member.isSelf {
                StatusPill(status: member.online ? .online : .offline)
            }
            if !member.isSelf && model.sharesSSH(member) {
                IconButton(systemImage: "terminal", help: "SSH to \(member.name) (ssh \(member.slug).agonso)",
                           disabled: !member.online) {
                    model.openSSH(member)
                }
            }
            if !member.isSelf && model.sharesScreen(member) {
                IconButton(systemImage: "display", help: "Open the screen of \(member.name)",
                           disabled: !member.online || model.isBusy("screen-\(member.id)")) {
                    Task { await model.openScreen(member) }
                }
            }
            if canRemove {
                Menu {
                    Button("Remove \(member.name) from the Circle…", role: .destructive) { confirmingRemove = true }
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .menuStyle(.borderlessButton)
                .menuIndicator(.hidden)
                .fixedSize()
                .help("More actions for \(member.name)")
                .accessibilityLabel("More actions for \(member.name)")
                .disabled(model.isBusy("remove-\(member.id)"))
            }
        }
        .overlay(alignment: .trailing) {
            if confirmingRemove {
                HStack(spacing: DS.Space.s) {
                    Text("Remove \(member.name)?").font(.dsDetail.weight(.medium))
                    Button("Cancel") { confirmingRemove = false }
                        .dsButton()
                        .keyboardShortcut(.cancelAction)
                    Button("Remove", role: .destructive) {
                        confirmingRemove = false
                        Task { await model.removeMember(member) }
                    }
                    .tint(.red)
                    .dsButton(.primary)
                }
                .padding(.horizontal, DS.Space.s)
                .padding(.vertical, DS.Space.xs)
                .background(.regularMaterial, in: RoundedRectangle(cornerRadius: DS.Radius.control))
            }
        }
    }

    @State private var confirmingRemove = false

    private var details: String {
        var parts: [String] = []
        if member.isSelf {
            parts.append("online")
        } else if member.online {
            parts.append(connectionText)
            if let latency = member.latencyMs { parts.append("\(latency) ms") }
        } else {
            parts.append("last seen \(TimeFormat.relative(member.lastSeen))")
        }
        if let platform = member.platform { parts.append(platform == "ios" ? "iOS" : platform == "macos" ? "macOS" : platform) }
        if let version = member.version { parts.append("v\(version)") }
        return parts.joined(separator: " · ")
    }

    private var connectionText: String {
        switch member.connection {
        case "direct": "direct"
        case "relay": "via relay"
        case "mixed": "direct + relay"
        case let other?: other
        case nil: "connected"
        }
    }
}
