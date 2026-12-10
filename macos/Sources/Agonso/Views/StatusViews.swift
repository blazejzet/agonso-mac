import SwiftUI

/// States shown as pills: machines (online/offline), agents (waiting/working/idle) and the
/// connection to the daemon.
enum PresenceStatus: Sendable, Hashable {
    case online, offline, waiting, working, idle, connecting, failed

    var title: String {
        switch self {
        case .online: "Online"
        case .offline: "Offline"
        case .waiting: "Waiting"
        case .working: "Working"
        case .idle: "Idle"
        case .connecting: "Connecting"
        case .failed: "Not running"
        }
    }

    var tone: Tone {
        switch self {
        case .online: .success
        case .offline, .idle, .connecting: .neutral
        case .waiting: .warning
        case .working: .accent
        case .failed: .danger
        }
    }
}

/// A capsule with a colored dot and a short state, e.g. "● Online".
struct StatusPill: View {
    let status: PresenceStatus
    /// Replaces the default title (e.g. "Relay · 40 ms").
    var text: String?

    var body: some View {
        HStack(spacing: DS.Space.xs) {
            if status == .connecting {
                ProgressView().controlSize(.mini)
            } else {
                Circle().fill(status.tone.color).frame(width: 6, height: 6)
            }
            Text(text ?? status.title)
                .font(.dsMicro.weight(.medium))
                .lineLimit(1)
        }
        .padding(.horizontal, DS.Space.s)
        .padding(.vertical, 2)
        .foregroundStyle(status.tone.text)
        .background(status.tone.fill, in: Capsule())
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(text ?? status.title)
    }
}

/// An empty state: an SF Symbol, a one-line hint and an optional (primary) action.
struct EmptyState: View {
    let systemImage: String
    let message: String
    var actionTitle: String?
    var action: (() -> Void)?

    var body: some View {
        HStack(alignment: .center, spacing: DS.Space.m) {
            Image(systemName: systemImage)
                .font(.title3)
                .foregroundStyle(.tertiary)
                .frame(width: 26)
                .accessibilityHidden(true)
            Text(message)
                .font(.dsBody)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 0)
            if let actionTitle, let action {
                Button(actionTitle, action: action)
                    .dsButton(.primary)
            }
        }
        .padding(.vertical, DS.Space.m)
        .accessibilityElement(children: .combine)
    }
}

/// A tinted card for things that need the user, shown at the top of the panel: an icon, a
/// title, an optional message, actions and an optional dismiss button.
struct Banner<Actions: View>: View {
    let tone: Tone
    let systemImage: String
    let title: String
    var message: String?
    var dismissHelp = "Dismiss"
    var dismiss: (() -> Void)?
    @ViewBuilder var actions: Actions

    var body: some View {
        HStack(alignment: .top, spacing: DS.Space.m) {
            Image(systemName: systemImage)
                .font(.title3)
                .foregroundStyle(tone.color)
                .frame(width: 22)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: DS.Space.s) {
                VStack(alignment: .leading, spacing: DS.Space.xxs) {
                    Text(title)
                        .font(.dsBody.weight(.semibold))
                        .fixedSize(horizontal: false, vertical: true)
                    if let message {
                        Text(message)
                            .font(.dsDetail)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                            .textSelection(.enabled)
                    }
                }
                .accessibilityElement(children: .combine)
                HStack(spacing: DS.Space.s) { actions }
            }
            Spacer(minLength: 0)
            if let dismiss {
                IconButton(systemImage: "xmark", help: dismissHelp, action: dismiss)
                    .foregroundStyle(.secondary)
            }
        }
        .padding(DS.Space.l)
        .frame(maxWidth: .infinity, alignment: .leading)
        .dsCard(tone)
    }
}

extension Banner where Actions == EmptyView {
    init(tone: Tone, systemImage: String, title: String, message: String? = nil,
         dismissHelp: String = "Dismiss", dismiss: (() -> Void)? = nil) {
        self.init(tone: tone, systemImage: systemImage, title: title, message: message,
                  dismissHelp: dismissHelp, dismiss: dismiss) { EmptyView() }
    }
}

/// A horizontal usage / progress bar colored by tone.
struct UsageBar: View {
    /// 0…1 (values outside are clamped; over 1 fills the bar).
    let fraction: Double
    var tone: Tone = .accent
    var height: CGFloat = 6

    var body: some View {
        GeometryReader { geometry in
            ZStack(alignment: .leading) {
                Capsule().fill(Color.dsWell)
                Capsule()
                    .fill(tone.color)
                    .frame(width: max(height, geometry.size.width * min(max(fraction, 0), 1)))
                    .opacity(fraction <= 0 ? 0 : 1)
            }
        }
        .frame(height: height)
        .animation(DS.animation, value: fraction)
        .accessibilityElement()
        .accessibilityLabel("Usage")
        .accessibilityValue("\(Int((fraction * 100).rounded())) percent")
    }
}

/// A machine's name with its slug as a quieter monospaced suffix: "Mac Studio · mac-studio".
struct MachineLabel: View {
    let name: String
    let slug: String?
    var font: Font = .dsRowTitle

    init(machine: Machine, showsSlug: Bool = true, font: Font = .dsRowTitle) {
        name = machine.name
        slug = showsSlug && machine.slug != machine.name ? machine.slug : nil
        self.font = font
    }

    init(name: String, slug: String?, font: Font = .dsRowTitle) {
        self.name = name
        self.slug = slug
        self.font = font
    }

    var body: some View {
        (Text(name).font(font)
            + Text(slug.map { "  \($0)" } ?? "").font(.dsMono).foregroundStyle(.secondary))
            .lineLimit(1)
            .truncationMode(.tail)
            .help(slug.map { "\(name) · \($0)" } ?? name)
    }
}

/// A group header inside a section (e.g. one machine's services): dot, name and slug.
struct GroupHeader<Accessory: View>: View {
    let machine: Machine
    @ViewBuilder var accessory: Accessory

    init(machine: Machine, @ViewBuilder accessory: () -> Accessory = { EmptyView() }) {
        self.machine = machine
        self.accessory = accessory()
    }

    var body: some View {
        HStack(spacing: DS.Space.s) {
            OnlineDot(online: machine.online)
            MachineLabel(machine: machine, font: .dsGroupTitle)
            Spacer(minLength: DS.Space.s)
            accessory
        }
        .padding(.top, DS.Space.m)
        .padding(.bottom, DS.Space.xxs)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isHeader)
    }
}

/// A spinner with a one-line explanation, for operations that take a while.
struct ProgressLine: View {
    let text: String

    var body: some View {
        HStack(spacing: DS.Space.s) {
            ProgressView().controlSize(.small)
            Text(text).dsDetail()
        }
        .accessibilityElement(children: .combine)
    }
}

/// A label / value line of a key-value list.
struct InfoRow: View {
    let label: String
    let value: String
    var monospaced = false
    var labelWidth: CGFloat = 88

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: DS.Space.m) {
            Text(label).foregroundStyle(.secondary).frame(width: labelWidth, alignment: .leading)
            Text(value)
                .font(monospaced ? .dsMonoBody : .dsBody)
                .textSelection(.enabled)
                .lineLimit(2)
                .truncationMode(.middle)
            Spacer(minLength: 0)
        }
        .font(.dsBody)
        .accessibilityElement(children: .combine)
    }
}

/// A switch with a title and a wrapping explanation, the standard settings row.
struct SettingToggle: View {
    let title: String
    var detail: String?
    let isOn: Binding<Bool>
    var disabled = false

    var body: some View {
        Toggle(isOn: isOn) {
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(title).font(.dsRowTitle).fixedSize(horizontal: false, vertical: true)
                if let detail { Text(detail).dsDetail() }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .toggleStyle(.switch)
        .controlSize(.small)
        .disabled(disabled)
    }
}

/// Lays children out left to right, wrapping onto new lines (chips, badges).
struct FlowLayout: Layout {
    var spacing: CGFloat = DS.Space.xs
    var lineSpacing: CGFloat = DS.Space.xs

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let width = proposal.width ?? .infinity
        var x: CGFloat = 0, y: CGFloat = 0, lineHeight: CGFloat = 0, maxX: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x > 0, x + size.width > width {
                x = 0
                y += lineHeight + lineSpacing
                lineHeight = 0
            }
            x += size.width + spacing
            maxX = max(maxX, x - spacing)
            lineHeight = max(lineHeight, size.height)
        }
        return CGSize(width: min(maxX, width), height: y + lineHeight)
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        var x = bounds.minX, y = bounds.minY, lineHeight: CGFloat = 0
        for subview in subviews {
            let size = subview.sizeThatFits(.unspecified)
            if x > bounds.minX, x + size.width > bounds.maxX {
                x = bounds.minX
                y += lineHeight + lineSpacing
                lineHeight = 0
            }
            subview.place(at: CGPoint(x: x, y: y), proposal: ProposedViewSize(size))
            x += size.width + spacing
            lineHeight = max(lineHeight, size.height)
        }
    }
}
