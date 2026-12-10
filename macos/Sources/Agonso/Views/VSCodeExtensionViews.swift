import SwiftUI

/// The Agonso extension for VS Code: its state with Install / Update / Remove, and (when the
/// daemon knows `vscode_extension_auto`) the "Install and update automatically" switch. Shown in
/// Settings → Agents on this Mac. Hidden when VS Code is not installed.
struct VSCodeExtensionControl: View {
    @Environment(AppModel.self) private var model
    /// The "Connect agents to Agonso" master switch. Older daemons install nothing while it is
    /// off; newer ones (which know `vscode_extension_auto`) install the extension regardless.
    let masterOn: Bool

    /// Install / Update can work: a newer daemon, or the master switch is on.
    private var canInstall: Bool { masterOn || model.vsCodeExtensionAuto.isSupported }

    var body: some View {
        let status = model.vsCodeExtensionStatus
        if status != .noVSCode {
            VStack(alignment: .leading, spacing: DS.Space.m) {
                HStack(alignment: .center, spacing: DS.Space.m) {
                    Image(systemName: VSCodeButton.icon)
                        .font(.title3)
                        .foregroundStyle(Color.accentColor)
                        .frame(width: 28, height: 28)
                        .background(Tone.accent.fill, in: RoundedRectangle(cornerRadius: DS.Radius.control))
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: DS.Space.xxs) {
                        Text("Agonso extension for VS Code").font(.dsRowTitleStrong)
                        Text(stateText(status))
                            .font(.dsDetail)
                            .foregroundStyle(stateTone(status).text)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: DS.Space.s)
                    actions(status)
                }
                .accessibilityElement(children: .contain)
                if model.vsCodeExtensionAuto.isSupported { autoToggle }
                if !canInstall, status != .installed {
                    Text("Turn on “Connect agents to Agonso” above to install it.").dsDetail()
                }
            }
        }
    }

    @ViewBuilder private func actions(_ status: VSCodeExtensionStatus) -> some View {
        let busy = model.isBusy(AppModel.vsCodeExtensionKey) || model.isChangingIntegrations
        switch status {
        case .installed:
            HStack(spacing: DS.Space.s) {
                // Remove also switches automatic installs off (the daemon does that).
                Label("Installed", systemImage: "checkmark.circle.fill")
                    .labelStyle(.titleAndIcon)
                    .font(.dsDetail.weight(.medium))
                    .foregroundStyle(Tone.success.text)
                ConfirmButton(title: "Remove", confirmTitle: "Remove", disabled: busy) {
                    Task { await model.removeVSCodeExtension() }
                }
            }
        case .notInstalled:
            Button("Install") { Task { await model.installVSCodeExtension() } }
                .dsButton(.primary)
                .disabled(!canInstall)
                .busyOverlay(busy)
                .help("Install the extension into VS Code")
        case .outdated:
            Button("Update") { Task { await model.installVSCodeExtension() } }
                .dsButton(.primary)
                .disabled(!canInstall)
                .busyOverlay(busy)
                .help("Install the version that comes with this Agonso")
        case .unavailable, .noVSCode:
            EmptyView()
        }
    }

    private var autoToggle: some View {
        SettingToggle(
            title: "Install and update automatically",
            detail: model.vsCodeExtensionAuto == .unset
                ? "Not decided yet. On: Agonso installs the extension and keeps it up to date with each update."
                : "Agonso installs the extension and keeps it up to date with each update.",
            isOn: Binding(
                get: { model.vsCodeExtensionAuto.value ?? false },
                set: { value in Task { await model.setVSCodeExtensionAuto(value) } }
            ),
            disabled: model.isBusy("vscode-auto")
        )
    }

    private func stateText(_ status: VSCodeExtensionStatus) -> String {
        switch status {
        case .installed: "Macs, sessions, projects and services right inside VS Code."
        case .notInstalled: "Shows your Macs, sessions (as terminals), projects and services inside VS Code."
        case let .outdated(version): "Version \(version) is installed; this Agonso brings a newer one."
        case let .unavailable(reason): "Can't be installed: \(reason)"
        case .noVSCode: ""
        }
    }

    private func stateTone(_ status: VSCodeExtensionStatus) -> Tone {
        switch status {
        case .outdated: .warning
        case .unavailable: .warning
        default: .neutral
        }
    }
}

/// One-time question at the top of the panel when VS Code is installed and the user has not
/// decided about the extension yet (`vscode_extension_auto` is `null`).
struct VSCodeExtensionPrompt: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let installed = model.vsCodeExtensionStatus == .installed
        Banner(tone: .accent, systemImage: VSCodeButton.icon,
               title: installed ? "Keep the Agonso extension for VS Code updated?"
                                : "Install the Agonso extension for VS Code?",
               message: "See your Macs, agent sessions (as terminals), projects and services right inside VS Code.") {
            Button(installed ? "Keep Updated" : "Install and Keep Updated") {
                Task { await model.acceptVSCodeExtensionPrompt() }
            }
            .dsButton(.primary)
            .busyOverlay(model.isBusy("vscode-auto") || model.isBusy(AppModel.vsCodeExtensionKey))
            Button("Not Now") { model.postponeVSCodeExtensionPrompt() }
                .dsButton()
                .help("Ask again after the next Agonso update")
            Button("Never") { Task { await model.declineVSCodeExtensionPrompt() } }
                .dsButton(.link)
                .help("Don't install it automatically (you can still install it in Settings)")
        }
        .transition(.opacity.combined(with: .move(edge: .top)))
    }
}
