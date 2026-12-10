import SwiftUI

/// A titled group of rows, styled like a native grouped section: a header (title and an
/// optional accessory such as a badge or a button), a card with the rows, and an optional footer.
struct PanelSection<Content: View, Accessory: View>: View {
    let title: String
    var footer: String?
    /// Tints the card (e.g. `.warning` for things that need the user).
    var tone: Tone?
    @ViewBuilder var accessory: Accessory
    @ViewBuilder var content: Content

    init(_ title: String, footer: String? = nil, tone: Tone? = nil,
         @ViewBuilder accessory: () -> Accessory = { EmptyView() }, @ViewBuilder content: () -> Content) {
        self.title = title
        self.footer = footer
        self.tone = tone
        self.accessory = accessory()
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.s) {
            HStack(alignment: .center, spacing: DS.Space.s) {
                Text(title)
                    .font(.dsSectionTitle)
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
                    .accessibilityAddTraits(.isHeader)
                Spacer(minLength: DS.Space.m)
                accessory
            }
            .padding(.horizontal, DS.Space.xs)
            VStack(alignment: .leading, spacing: 0) {
                content
            }
            .padding(.vertical, DS.Space.xxs)
            .padding(.horizontal, DS.Space.l)
            .frame(maxWidth: .infinity, alignment: .leading)
            .dsCard(tone)
            if let footer {
                Text(footer)
                    .dsDetail()
                    .padding(.horizontal, DS.Space.xs)
            }
        }
    }
}

/// One row inside a `PanelSection`, with a divider between rows.
struct PanelRow<Content: View>: View {
    var showsDivider = true
    @ViewBuilder var content: Content

    var body: some View {
        VStack(spacing: 0) {
            content
                .padding(.vertical, DS.Space.m)
                .frame(maxWidth: .infinity, alignment: .leading)
            if showsDivider { Divider().opacity(0.7) }
        }
    }
}

/// Placeholder for an empty section: an SF Symbol and a one-line hint (see `EmptyState` for
/// one with an action).
struct EmptyRow: View {
    let text: String
    var systemImage: String

    init(_ text: String, systemImage: String = "tray") {
        self.text = text
        self.systemImage = systemImage
    }

    var body: some View {
        EmptyState(systemImage: systemImage, message: text)
    }
}

/// A green/grey online indicator.
struct OnlineDot: View {
    let online: Bool

    var body: some View {
        Circle()
            .fill(online ? Tone.success.color : Color.secondary.opacity(0.45))
            .frame(width: DS.Size.dot, height: DS.Size.dot)
            .help(online ? "Online" : "Offline")
            .accessibilityElement()
            .accessibilityLabel(online ? "Online" : "Offline")
    }
}

/// A small capsule label.
struct Badge: View {
    let text: String
    var tone: Tone = .neutral

    init(_ text: String, tone: Tone = .neutral) {
        self.text = text
        self.tone = tone
    }

    var body: some View {
        Text(text)
            .font(.dsMicro.weight(.medium))
            .lineLimit(1)
            .padding(.horizontal, DS.Space.s)
            .padding(.vertical, 1)
            .foregroundStyle(tone.text)
            .background(tone.fill, in: Capsule())
    }
}

/// A borderless icon button with a tooltip, which is also its accessibility label.
struct IconButton: View {
    let systemImage: String
    let help: String
    var role: ButtonRole?
    var disabled = false
    let action: () -> Void

    var body: some View {
        Button(role: role, action: action) {
            Image(systemName: systemImage)
                .frame(width: DS.Size.iconButton, height: DS.Size.iconButton)
                .contentShape(Rectangle())
        }
        .buttonStyle(.borderless)
        .help(help)
        .accessibilityLabel(help)
        .disabled(disabled)
    }
}

/// Copies `text` to the pasteboard and briefly shows a checkmark.
struct CopyButton: View {
    let text: String
    var help = "Copy"
    @State private var copied = false

    var body: some View {
        IconButton(systemImage: copied ? "checkmark" : "doc.on.doc", help: copied ? "Copied" : help) {
            SystemActions.copy(text)
            copied = true
            Task {
                try? await Task.sleep(for: .seconds(1.2))
                copied = false
            }
        }
    }
}

/// A button that asks for confirmation inline ("Remove?" → Cancel / Remove) instead of a modal.
struct ConfirmButton: View {
    let title: String
    let confirmTitle: String
    var question: String?
    var disabled = false
    let action: () -> Void
    @State private var confirming = false

    var body: some View {
        if confirming {
            HStack(spacing: DS.Space.s) {
                if let question { Text(question).font(.dsDetail).foregroundStyle(.secondary) }
                Button("Cancel") { confirming = false }
                    .dsButton()
                    .keyboardShortcut(.cancelAction)
                Button(confirmTitle, role: .destructive) {
                    confirming = false
                    action()
                }
                .tint(.red)
                .dsButton(.primary)
            }
        } else {
            Button(title) { confirming = true }
                .dsButton()
                .disabled(disabled)
        }
    }
}

/// Header of a full-panel page, with a back button (Escape also goes back).
struct PageHeader: View {
    let title: String
    let back: () -> Void

    var body: some View {
        ZStack {
            Text(title)
                .font(.dsPageTitle)
                .lineLimit(1)
                .padding(.horizontal, 70)
                .accessibilityAddTraits(.isHeader)
            HStack {
                Button(action: back) {
                    Label("Back", systemImage: "chevron.left")
                }
                .buttonStyle(.borderless)
                .keyboardShortcut(.cancelAction)
                .help("Back (Esc)")
                Spacer()
            }
        }
        .padding(.bottom, DS.Space.xs)
    }
}

/// Formats Unix timestamps for display.
enum TimeFormat {
    static func relative(_ seconds: UInt64?) -> String {
        guard let seconds else { return "never" }
        let date = Date(timeIntervalSince1970: TimeInterval(seconds))
        if abs(date.timeIntervalSinceNow) < 10 { return "just now" }
        let formatter = RelativeDateTimeFormatter()
        formatter.unitsStyle = .short
        return formatter.localizedString(for: date, relativeTo: .now)
    }

    static func clock(_ seconds: UInt64) -> String {
        Date(timeIntervalSince1970: TimeInterval(seconds)).formatted(date: .omitted, time: .shortened)
    }

    /// A day, e.g. "Jan 1".
    static func day(_ seconds: UInt64) -> String {
        Date(timeIntervalSince1970: TimeInterval(seconds)).formatted(.dateTime.month(.abbreviated).day())
    }
}

extension View {
    /// Shows a spinner over a control while `busy`.
    func busyOverlay(_ busy: Bool) -> some View {
        opacity(busy ? 0.4 : 1)
            .overlay { if busy { ProgressView().controlSize(.small) } }
            .disabled(busy)
    }
}

/// "Whole circle / chosen Macs" selector used wherever something is shared.
struct VisibilityPicker: View {
    @Binding var draft: VisibilityDraft
    /// Machines that can be chosen (usually the other circle members).
    let machines: [Machine]

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.m) {
            Picker("Share with", selection: $draft.restricted) {
                Text("Whole circle").tag(false)
                Text("Chosen Macs").tag(true)
            }
            .pickerStyle(.radioGroup)

            if draft.restricted {
                PanelSection("Allowed Macs") {
                    if machines.isEmpty {
                        EmptyRow("There are no other Macs in the circle yet.", systemImage: "laptopcomputer")
                    }
                    ForEach(machines) { member in
                        Toggle(isOn: Binding(
                            get: { draft.allowed.contains(member.id) },
                            set: { on in
                                if on { draft.allowed.insert(member.id) } else { draft.allowed.remove(member.id) }
                            }
                        )) {
                            HStack(spacing: DS.Space.s) {
                                OnlineDot(online: member.online)
                                MachineLabel(machine: member)
                            }
                        }
                        .padding(.vertical, DS.Space.xs)
                    }
                }
            }
        }
    }
}
