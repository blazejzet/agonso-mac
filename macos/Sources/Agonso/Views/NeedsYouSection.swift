import SwiftUI

/// Sessions anywhere in the circle whose agent waits for the human (e.g. a permission
/// prompt), shown above every tab with one button per accepted answer.
struct NeedsYouSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let waiting = model.sessionsNeedingAttention
        if !waiting.isEmpty {
            PanelSection("Needs you", tone: .warning, accessory: { Badge("\(waiting.count) waiting", tone: .warning) }) {
                ForEach(Array(waiting.enumerated()), id: \.element.ref.key) { index, item in
                    PanelRow(showsDivider: index < waiting.count - 1) {
                        AttentionRow(ref: item.ref, attention: item.attention)
                    }
                }
            }
        }
    }
}

/// One waiting session: who asks, the question, and the answers.
private struct AttentionRow: View {
    @Environment(AppModel.self) private var model
    let ref: SessionRef
    let attention: Attention

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.s) {
            HStack(spacing: DS.Space.s) {
                Image(systemName: "hand.raised.fill")
                    .foregroundStyle(Tone.warning.color)
                    .accessibilityHidden(true)
                Text("\(ref.session.adapterName) on \(ref.machine.name)").font(.dsBody.weight(.semibold))
                Spacer()
                IconButton(systemImage: "macwindow", help: "Open the session window") {
                    Task { await model.openViewer(ref) }
                }
            }
            Text(attention.prompt)
                .font(.dsBody)
                .lineLimit(4)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
            Text((ref.session.cwd as NSString).abbreviatingWithTildeInPath)
                .font(.dsMono)
                .foregroundStyle(.secondary)
                .lineLimit(1)
                .truncationMode(.middle)
            if !attention.choices.isEmpty {
                FlowButtons(choices: attention.choices, disabled: model.isBusy("answer-\(ref.key)")) { choice in
                    Task { await model.answer(ref, with: choice) }
                }
            }
        }
    }
}

/// Answer buttons; the first one is prominent. Wraps onto a second row if needed.
private struct FlowButtons: View {
    let choices: [AttentionChoice]
    let disabled: Bool
    let action: (AttentionChoice) -> Void

    var body: some View {
        ViewThatFits(in: .horizontal) {
            HStack(spacing: DS.Space.s) { buttons }
            VStack(alignment: .leading, spacing: DS.Space.xs) { buttons }
        }
        .disabled(disabled)
    }

    @ViewBuilder private var buttons: some View {
        ForEach(Array(choices.enumerated()), id: \.element.id) { index, choice in
            if index == 0 {
                Button(choice.label) { action(choice) }
                    .dsButton(.primary)
                    .help("Types “\(choice.key)”\(choice.enter ? " and Enter" : "")")
            } else {
                Button(choice.label) { action(choice) }
                    .dsButton()
                    .help("Types “\(choice.key)”\(choice.enter ? " and Enter" : "")")
            }
        }
    }
}
