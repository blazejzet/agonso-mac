import AppKit
import SwiftUI

/// The panel header: app mark, this Mac and its circle, and the connection to the daemon.
struct PanelHeader: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: DS.Space.m) {
            Image(systemName: "circle.hexagongrid.fill")
                .font(.system(size: 17, weight: .semibold))
                .foregroundStyle(.white)
                .frame(width: 30, height: 30)
                .background(
                    LinearGradient(colors: [Color.accentColor, Color.accentColor.opacity(0.75)],
                                   startPoint: .top, endPoint: .bottom),
                    in: RoundedRectangle(cornerRadius: DS.Radius.control, style: .continuous)
                )
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                Text("Agonso").font(.headline)
                Text(subtitle)
                    .font(.dsDetail)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .help(subtitle)
            }
            Spacer(minLength: DS.Space.m)
            connectionPill
        }
        .accessibilityElement(children: .combine)
    }

    private var subtitle: String {
        guard let status = model.status else { return "Not connected" }
        if let circle = status.circle {
            let online = circle.members.filter(\.online).count
            return "\(status.me.name) · \(circle.name) · \(online) of \(circle.members.count) online"
        }
        return "\(status.me.name) · not in a circle yet"
    }

    @ViewBuilder private var connectionPill: some View {
        switch model.connection {
        case .connecting:
            StatusPill(status: .connecting).help("Connecting to the Agonso daemon…")
        case .connected:
            StatusPill(status: .online, text: "Connected").help("Connected to the Agonso daemon")
        case let .failed(message):
            StatusPill(status: .failed).help(message)
        }
    }
}

/// The tab bar: an icon and a short label per tab, a count badge where something waits
/// (agents asking, files to approve), ⌘1…⌘7 to switch.
struct PanelTabBar: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: DS.Space.xxs) {
            ForEach(PanelTab.allCases) { tab in
                PanelTabButton(tab: tab, selected: model.tab == tab, badge: badge(for: tab)) {
                    model.tab = tab
                }
            }
        }
        .padding(DS.Space.xxs)
        .background(Color.dsWell, in: RoundedRectangle(cornerRadius: DS.Radius.card, style: .continuous))
    }

    private func badge(for tab: PanelTab) -> TabBadge? {
        switch tab {
        case .agents:
            let count = model.sessionsNeedingAttention.count
            return count > 0 ? TabBadge(text: "\(count)", tone: .warning, label: "\(count) waiting") : nil
        case .workshop:
            let count = max(model.workshop?.entries.filter(\.needsApproval).count ?? 0, model.approvals?.items.count ?? 0)
            return count > 0 ? TabBadge(text: "\(count)", tone: .warning, label: "\(count) to approve") : nil
        case .circle:
            guard let level = model.circleUsage?.level, level != .ok else { return nil }
            return TabBadge(text: nil, tone: level == .over ? .danger : .warning, label: "relay limit")
        case .settings:
            return model.update?.hasNewerRelease == true || model.update?.restartPending == true
                ? TabBadge(text: nil, tone: .accent, label: "update available") : nil
        default:
            return nil
        }
    }
}

/// A count (or a dot when `text` is nil) on a tab bar item.
struct TabBadge: Equatable {
    var text: String?
    var tone: Tone
    /// Spoken by VoiceOver after the tab's title.
    var label: String
}

private struct PanelTabButton: View {
    let tab: PanelTab
    let selected: Bool
    let badge: TabBadge?
    let action: () -> Void
    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            VStack(spacing: 3) {
                Image(systemName: tab.systemImage)
                    .font(.system(size: 14, weight: selected ? .semibold : .regular))
                    .frame(height: 17)
                    .overlay(alignment: .topTrailing) { badgeView.offset(x: 10, y: -5) }
                Text(tab.title)
                    .font(.system(size: 10.5, weight: selected ? .semibold : .medium))
                    .lineLimit(1)
                    .minimumScaleFactor(0.85)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 5)
            .foregroundStyle(selected ? Color.accentColor : Color.secondary)
            .background {
                RoundedRectangle(cornerRadius: DS.Radius.control, style: .continuous)
                    .fill(selected ? Color.dsCard : (hovering ? Color.dsWell : .clear))
                    .shadow(color: .black.opacity(selected ? 0.08 : 0), radius: 1, y: 0.5)
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .keyboardShortcut(KeyEquivalent(tab.shortcut), modifiers: .command)
        .help("\(tab.title) (⌘\(String(tab.shortcut)))")
        .accessibilityLabel(badge.map { "\(tab.title), \($0.label)" } ?? tab.title)
        .accessibilityAddTraits(selected ? [.isSelected] : [])
    }

    @ViewBuilder private var badgeView: some View {
        if let badge {
            if let text = badge.text {
                Text(text)
                    .font(.system(size: 9, weight: .bold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 4)
                    .frame(minWidth: 15, minHeight: 15)
                    .background(badge.tone.color, in: Capsule())
            } else {
                Circle().fill(badge.tone.color).frame(width: 7, height: 7)
            }
        }
    }
}

/// The footer: version, the daemon's log and Quit (⌘Q).
struct PanelFooter: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        HStack(spacing: DS.Space.m) {
            Text(model.status.map { "Agonso \($0.version)" } ?? "Agonso")
                .font(.dsDetail)
                .foregroundStyle(.tertiary)
            Spacer()
            IconButton(systemImage: "doc.text.magnifyingglass", help: "Show the daemon log") {
                SystemActions.open(model.daemon.home.daemonLog)
            }
            .foregroundStyle(.secondary)
            Button("Quit") { NSApp.terminate(nil) }
                .dsButton()
                .keyboardShortcut("q")
                .help("Quit Agonso (⌘Q)")
        }
    }
}
