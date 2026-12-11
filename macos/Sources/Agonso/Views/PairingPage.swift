import SwiftUI

/// Full-panel form for both pairing directions, with a step indicator:
/// * Join a circle: shows this Mac's one-time code until the controller accepts it.
/// * Add a Mac: takes the code another Mac shows, then asks to confirm that machine.
struct PairingPage: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if let flow = model.pairing {
            VStack(alignment: .leading, spacing: DS.Space.l) {
                PageHeader(title: flow.role == .join ? "Join a Circle" : "Add a Mac") {
                    Task { await model.endPairing() }
                }
                StepIndicator(steps: flow.role == .join ? ["Get a code", "Type it there", "Joined"]
                                                        : ["Enter the code", "Confirm the Mac", "Added"],
                              current: step(flow), failed: failed(flow))
                switch flow.role {
                case .join: JoinContent(flow: flow)
                case .add: AddContent(flow: flow)
                }
                if let error = flow.error, !flow.isFinished {
                    Banner(tone: .warning, systemImage: "exclamationmark.triangle.fill",
                           title: "Having trouble reaching the daemon", message: error)
                }
            }
        }
    }

    /// 0-based index of the current step.
    private func step(_ flow: PairingFlow) -> Int {
        switch flow.state {
        case nil, .connecting: return 0
        case .showingCode: return flow.role == .join ? 1 : 0
        case .awaitingConfirmation: return 1
        case .done: return 3
        case .failed, .cancelled, .unknown: return flow.role == .join ? 1 : (flow.job == nil ? 0 : 1)
        }
    }

    private func failed(_ flow: PairingFlow) -> Bool {
        switch flow.state {
        case .failed, .cancelled, .unknown: true
        default: false
        }
    }
}

/// Numbered steps with the current one highlighted (a checkmark for finished steps).
private struct StepIndicator: View {
    let steps: [String]
    let current: Int
    let failed: Bool

    var body: some View {
        HStack(spacing: DS.Space.s) {
            ForEach(Array(steps.enumerated()), id: \.offset) { index, title in
                if index > 0 {
                    Rectangle()
                        .fill(index <= current ? Color.accentColor.opacity(0.6) : Color.dsWell)
                        .frame(height: 2)
                        .frame(maxWidth: 28)
                }
                HStack(spacing: DS.Space.xs) {
                    ZStack {
                        Circle().fill(fill(index)).frame(width: 18, height: 18)
                        if index < current {
                            Image(systemName: "checkmark").font(.system(size: 9, weight: .bold))
                        } else if index == current && failed {
                            Image(systemName: "xmark").font(.system(size: 9, weight: .bold))
                        } else {
                            Text("\(index + 1)").font(.system(size: 10, weight: .semibold))
                        }
                    }
                    .foregroundStyle(index <= current ? Color.white : Color.secondary)
                    Text(title)
                        .font(.dsDetail.weight(index == current ? .semibold : .regular))
                        .foregroundStyle(index == current ? Color.primary : Color.secondary)
                        .lineLimit(1)
                }
            }
        }
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("Step \(min(current, steps.count - 1) + 1) of \(steps.count): \(steps[min(current, steps.count - 1)])")
    }

    private func fill(_ index: Int) -> Color {
        if index == current && failed { return Tone.danger.color }
        return index <= current ? Color.accentColor : Color.dsWell
    }
}

/// Host side: show the code.
private struct JoinContent: View {
    @Environment(AppModel.self) private var model
    let flow: PairingFlow

    var body: some View {
        switch flow.state {
        case nil, .connecting:
            ProgressLine(text: "Creating a one-time code…").frame(maxWidth: .infinity).padding(.vertical, DS.Space.xl)
        case let .showingCode(code, expiresAt):
            VStack(alignment: .leading, spacing: DS.Space.l) {
                Text("On a Mac that is already in your circle, open Agonso, choose **Add a Mac** and type this code:")
                    .font(.dsBody)
                    .fixedSize(horizontal: false, vertical: true)
                HStack {
                    Text(code)
                        .font(.dsCode)
                        .textSelection(.enabled)
                        .accessibilityLabel("Code \(code)")
                    Spacer()
                    CopyButton(text: code, help: "Copy the code")
                }
                .dsWell(padding: DS.Space.l)
                Text("Or run `agonso add \(code)` there. The code works once and expires at \(TimeFormat.clock(expiresAt)).")
                    .dsDetail()
                HStack {
                    ProgressLine(text: "Waiting for the other Mac…")
                    Spacer()
                    Button("Cancel") { Task { await model.endPairing() } }
                        .dsButton(.secondary, size: .regular)
                }
            }
        case let .done(circleName, machineName):
            ResultView(success: true, title: "You're in “\(circleName)”",
                       text: "This Mac joined the circle; \(machineName) is its controller.", role: .join)
        default:
            FinalStateView(flow: flow)
        }
    }
}

/// Guest side: enter the code, then confirm.
private struct AddContent: View {
    @Environment(AppModel.self) private var model
    @Bindable var flow: PairingFlow

    var body: some View {
        switch flow.state {
        case nil:
            VStack(alignment: .leading, spacing: DS.Space.l) {
                Text("On the Mac you want to add, open Agonso and choose **Join a Circle** (or run `agonso pair`). Type the code it shows:")
                    .font(.dsBody)
                    .fixedSize(horizontal: false, vertical: true)
                TextField("Code", text: $flow.typedCode, prompt: Text("e.g. 482193-amber-tiger-maple"))
                    .textFieldStyle(.roundedBorder)
                    .font(.system(.title3, design: .monospaced))
                    .onSubmit { Task { await flow.start() } }
                    .accessibilityLabel("Pairing code")
                HStack {
                    Spacer()
                    Button("Cancel") { Task { await model.endPairing() } }
                        .dsButton(.secondary, size: .regular)
                    Button("Continue") { Task { await flow.start() } }
                        .dsButton(.primary, size: .regular)
                        .keyboardShortcut(.defaultAction)
                        .disabled(flow.typedCode.trimmingCharacters(in: .whitespaces).isEmpty || flow.isBusy)
                }
            }
        case .connecting, .showingCode:
            ProgressLine(text: "Connecting to the other Mac…").frame(maxWidth: .infinity).padding(.vertical, DS.Space.xl)
        case let .awaitingConfirmation(request):
            VStack(alignment: .leading, spacing: DS.Space.l) {
                Text("Add this Mac to your circle?").font(.dsPageTitle)
                Grid(alignment: .leading, horizontalSpacing: DS.Space.l, verticalSpacing: DS.Space.xs) {
                    GridRow { Text("Name").foregroundStyle(.secondary); Text(request.name).bold() }
                    GridRow { Text("Platform").foregroundStyle(.secondary); Text(request.platform) }
                    GridRow { Text("Version").foregroundStyle(.secondary); Text(request.version) }
                    GridRow {
                        Text("ID").foregroundStyle(.secondary)
                        Text("\(request.shortID)…").font(.dsMonoBody).textSelection(.enabled)
                    }
                }
                .font(.dsBody)
                .frame(maxWidth: .infinity, alignment: .leading)
                .dsWell(padding: DS.Space.l)
                Label("Only confirm if this is the Mac you are pairing right now.", systemImage: "lock.shield")
                    .font(.dsDetail)
                    .foregroundStyle(.secondary)
                HStack {
                    Spacer()
                    Button("Decline") { Task { await flow.confirm(false) } }
                        .dsButton(.secondary, size: .regular)
                    Button("Add \(request.name)") { Task { await flow.confirm(true) } }
                        .dsButton(.primary, size: .regular)
                        .keyboardShortcut(.defaultAction)
                }
                .disabled(flow.isBusy)
            }
        case let .done(circleName, machineName):
            ResultView(success: true, title: "\(machineName) is in your circle",
                       text: "It was added to “\(circleName)” and shows up in Circle in a moment.", role: .add)
        default:
            FinalStateView(flow: flow)
        }
    }
}

/// Failed, cancelled or unknown states.
private struct FinalStateView: View {
    let flow: PairingFlow

    var body: some View {
        switch flow.state {
        case let .failed(error):
            ResultView(success: false, title: "Pairing didn't work", text: Self.friendly(error), detail: error, role: flow.role)
        case .cancelled:
            ResultView(success: false, title: flow.role == .add ? "The Mac was not added" : "Pairing was cancelled",
                       text: "Nothing changed. You can start again at any time.", role: flow.role)
        case let .unknown(state):
            ResultView(success: false, title: "Something unexpected happened",
                       text: "The daemon reported the pairing state “\(state)”. Update Agonso on both Macs and try again.",
                       role: flow.role)
        default: EmptyView()
        }
    }

    /// A plain-language hint for common failures; the original text is shown below it.
    static func friendly(_ error: String) -> String {
        let lower = error.lowercased()
        if lower.contains("expired") || lower.contains("not found") || lower.contains("unknown code") || lower.contains("invalid code") {
            return "The code was mistyped, already used or expired. Get a new code on the other Mac and try again."
        }
        if lower.contains("timed out") || lower.contains("timeout") || lower.contains("unreachable") || lower.contains("connect") {
            return "The two Macs couldn't reach each other. Check that both are online and try again."
        }
        if lower.contains("declined") || lower.contains("rejected") {
            return "The other Mac declined the request."
        }
        return "Try again with a new code. If it keeps failing, run Diagnostics in Settings."
    }
}

private struct ResultView: View {
    @Environment(AppModel.self) private var model
    let success: Bool
    let title: String
    let text: String
    var detail: String?
    let role: PairingFlow.Role

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.l) {
            HStack(alignment: .top, spacing: DS.Space.m) {
                Image(systemName: success ? "checkmark.circle.fill" : "xmark.octagon.fill")
                    .font(.system(size: 30))
                    .foregroundStyle(success ? Tone.success.color : Tone.danger.color)
                    .accessibilityHidden(true)
                VStack(alignment: .leading, spacing: DS.Space.xs) {
                    Text(title).font(.title3.weight(.semibold))
                    Text(text).font(.dsBody).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
                    if let detail {
                        Text(detail).font(.dsMono).foregroundStyle(.secondary).textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            .accessibilityElement(children: .combine)
            HStack {
                Spacer()
                if !success {
                    Button("Try Again") { model.beginPairing(role) }
                        .dsButton(.secondary, size: .regular)
                }
                Button("Done") { Task { await model.endPairing() } }
                    .dsButton(success ? .primary : .secondary, size: .regular)
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(DS.Space.l)
        .dsCard(success ? .success : .danger)
    }
}
