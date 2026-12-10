import SwiftUI

/// "VS Code" action for a folder on a machine: VS Code runs on the Mac that has the folder
/// (see `AppModel.openInVSCode`). Hidden when the daemon (or, for this Mac, VS Code) is missing.
struct VSCodeButton: View {
    @Environment(AppModel.self) private var model
    let path: String
    let machine: MachineID
    /// An icon (for rows full of icon buttons) instead of a small "VS Code" button.
    var compact = false
    var online = true

    var body: some View {
        if model.canOpenVSCode(on: machine) {
            let busy = model.isBusy(AppModel.vsCodeKey(path, on: machine))
            Group {
                if compact {
                    IconButton(systemImage: Self.icon, help: help, disabled: !online || busy, action: open)
                } else {
                    Button("VS Code", action: open)
                        .dsButton()
                        .help(help)
                        .disabled(!online)
                        .busyOverlay(busy)
                }
            }
        }
    }

    static let icon = "chevron.left.forwardslash.chevron.right"

    private var help: String {
        let name = model.machineName(machine)
        if !online { return "\(name) is offline" }
        return machine == model.me?.id ? "Open in VS Code" : "Open in VS Code on \(name) (in your browser here)"
    }

    private func open() {
        Task { await model.openInVSCode(path, on: machine) }
    }
}

/// "Starting VS Code on X…" with a spinner, shown while VS Code starts on another Mac.
struct VSCodeProgressLine: View {
    @Environment(AppModel.self) private var model
    let path: String
    let machine: MachineID

    var body: some View {
        if let name = model.vsCodeInProgress(path, on: machine) {
            HStack(spacing: DS.Space.s) {
                ProgressView().controlSize(.small)
                Text("Starting VS Code on \(name)… the first time can take a minute.")
                    .dsDetail()
            }
        }
    }
}
