import AppKit
import SwiftUI

/// The "Settings" tab, most used first: this Mac (name, remote agents), updates, agents on this
/// Mac (with the VS Code extension), automation, relay, screen, app, then advanced (rendezvous,
/// diagnostics, daemon). Quit is in the panel's footer.
struct SettingsSection: View {
    @Environment(AppModel.self) private var model
    @State private var machineName = ""
    @State private var rendezvousURL = ""
    @State private var loaded = false
    @State private var openAtLogin = false

    var body: some View {
        if let config = model.config {
            thisMacSection(config)
                .onAppear { load(config) }
                .onChange(of: config) { _, newValue in if !loaded { load(newValue) } }
            if let update = model.update { UpdatesSection(update: update) }
            IntegrationsSection(config: config)
            if let circle = model.circle, circle.isController, circle.members.count > 1 {
                SettingsTargetPicker(members: circle.members)
            }
            if let target = model.targetConfig {
                AutomationSection(config: target)
                RelaySection(config: target)
            } else {
                ProgressLine(text: "Loading that Mac's settings…").frame(maxWidth: .infinity)
            }
            screenSection
            appSection
            pairingSection(config)
            DiagnosticsSection()
            daemonSection
        } else {
            ProgressLine(text: "Loading settings…").frame(maxWidth: .infinity).padding(.top, 40)
        }
    }

    private func thisMacSection(_ config: DaemonConfig) -> some View {
        PanelSection("This Mac") {
            PanelRow {
                VStack(alignment: .leading, spacing: DS.Space.xs) {
                    Text("Name in the circle").dsDetail()
                    HStack {
                        TextField("Machine name", text: $machineName)
                            .textFieldStyle(.roundedBorder)
                            .onSubmit(saveName)
                        Button("Save", action: saveName)
                            .dsButton()
                            .disabled(machineName.trimmingCharacters(in: .whitespaces).isEmpty
                                      || machineName == config.machineName)
                            .busyOverlay(model.isBusy("name"))
                    }
                    if let slug = model.me?.slug {
                        Text("Address name: \(slug) (as in web.\(slug).localhost)").font(.dsMono)
                            .foregroundStyle(.secondary)
                    }
                }
            }
            PanelRow(showsDivider: false) {
                SettingToggle(
                    title: "Allow other Macs to start agents here",
                    detail: "Circle members can then run coding agents on this Mac.",
                    isOn: Binding(
                        get: { config.allowRemoteAgents },
                        set: { value in
                            Task { await model.updateConfig(ConfigPatch(allowRemoteAgents: value), key: "remote") }
                        }
                    ),
                    disabled: model.isBusy("remote")
                )
            }
        }
    }

    @ViewBuilder private var screenSection: some View {
        PanelSection("Screen") {
            PanelRow(showsDivider: false) {
                if let desktop = model.desktop {
                    VStack(alignment: .leading, spacing: DS.Space.s) {
                        SettingToggle(
                            title: "Share this Mac's screen",
                            detail: "Circle members can open it in Screen Sharing.",
                            isOn: Binding(
                                get: { desktop.shared },
                                set: { value in Task { await model.setScreenShared(value) } }
                            ),
                            disabled: model.isBusy("desktop") || (!desktop.screenSharingEnabled && !desktop.shared)
                        )
                        if !desktop.screenSharingEnabled {
                            HStack {
                                Label("macOS Screen Sharing is off. Turn it on first.", systemImage: "exclamationmark.triangle.fill")
                                    .font(.dsDetail)
                                    .foregroundStyle(Tone.warning.text)
                                Spacer()
                                Button("Open System Settings…") {
                                    if let url = URL(string: "x-apple.systempreferences:com.apple.preferences.sharing?Services_ScreenSharing") {
                                        SystemActions.open(url)
                                    }
                                }
                                .dsButton()
                            }
                        }
                    }
                } else {
                    ProgressView().controlSize(.small)
                }
            }
        }
    }

    private var appSection: some View {
        PanelSection("App") {
            PanelRow(showsDivider: false) {
                VStack(alignment: .leading, spacing: DS.Space.s) {
                    SettingToggle(
                        title: "Open at login",
                        detail: "Keeps your circle reachable; the daemon then keeps running when you quit.",
                        isOn: Binding(
                            get: { openAtLogin },
                            set: { value in
                                model.setOpenAtLogin(value)
                                openAtLogin = LoginItem.isEnabled
                            }
                        )
                    )
                    if LoginItem.requiresApproval {
                        Button("Approve in System Settings…") { LoginItem.openSystemSettings() }
                            .dsButton()
                    }
                }
            }
        }
        .onAppear { openAtLogin = LoginItem.isEnabled }
    }

    private func pairingSection(_ config: DaemonConfig) -> some View {
        PanelSection("Pairing server", footer: Edition.pairingFooter) {
            PanelRow(showsDivider: false) {
                HStack {
                    TextField("Rendezvous URL", text: $rendezvousURL, prompt: Text(Edition.rendezvousPlaceholder))
                        .textFieldStyle(.roundedBorder)
                        .font(.dsMonoBody)
                        .onSubmit(saveRendezvous)
                        .accessibilityLabel("Rendezvous URL")
                    Button("Save", action: saveRendezvous)
                        .dsButton()
                        .disabled(rendezvousURL.isEmpty || rendezvousURL == config.rendezvousUrl)
                        .busyOverlay(model.isBusy("rendezvous"))
                }
            }
        }
    }

    private var daemonSection: some View {
        PanelSection("Daemon", accessory: {
            Button("Show Log") { SystemActions.open(model.daemon.home.daemonLog) }
                .dsButton()
        }) {
            PanelRow(showsDivider: false) {
                VStack(alignment: .leading, spacing: DS.Space.xs) {
                    InfoRow(label: "Version", value: model.status?.version ?? "–")
                    InfoRow(label: "Started by", value: model.daemon.startedByApp
                            ? "this app (stops on quit unless agents are running)" : "already running")
                    InfoRow(label: "Home", value: (model.daemon.home.url.path as NSString).abbreviatingWithTildeInPath,
                            monospaced: true)
                    InfoRow(label: "Proxy port", value: model.proxyPort == 0 ? "disabled" : "\(model.proxyPort)")
                    InfoRow(label: "Binary", value: model.daemon.binaryURL
                                .map { ($0.path as NSString).abbreviatingWithTildeInPath } ?? "not found",
                            monospaced: true)
                }
            }
        }
    }

    private func load(_ config: DaemonConfig) {
        machineName = config.machineName
        rendezvousURL = config.rendezvousUrl
        loaded = true
    }

    private func saveName() {
        let name = machineName.trimmingCharacters(in: .whitespaces)
        guard !name.isEmpty else { return }
        Task { await model.updateConfig(ConfigPatch(machineName: name), key: "name") }
    }

    private func saveRendezvous() {
        let url = rendezvousURL.trimmingCharacters(in: .whitespaces)
        guard !url.isEmpty else { return }
        Task { await model.updateConfig(ConfigPatch(rendezvousUrl: url), key: "rendezvous") }
    }
}
