import SwiftUI

/// Which relay carries connections between Macs that can't connect directly.
enum RelayMode: String, CaseIterable, Identifiable, Sendable {
    /// The edition's relay (`relay_url` unset).
    case standard
    /// The public n0 relays.
    case n0
    /// Your own iroh-relay.
    case own
    /// Direct connections only.
    case off

    var id: String { rawValue }

    /// The choices this edition offers.
    static var available: [RelayMode] {
        allCases.filter { mode in
            switch mode {
            case .standard: Edition.defaultRelayName != nil
            case .n0: Edition.publicN0Relays
            case .own, .off: true
            }
        }
    }

    /// What `config` is set to.
    static func of(_ config: DaemonConfig) -> RelayMode {
        if config.disableRelay == true { return .off }
        switch config.relayUrl?.trimmingCharacters(in: .whitespaces).lowercased() {
        case nil, "": return Edition.defaultRelayName == nil ? .off : .standard
        case "n0": return .n0
        default: return .own
        }
    }

    var title: String {
        switch self {
        case .standard: Edition.defaultRelayName ?? "Default"
        case .n0: "Public relays (n0)"
        case .own: "My own relay"
        case .off: "No relay (direct connections only)"
        }
    }

    var detail: String {
        switch self {
        case .standard: "Run by Agonso; part of your plan."
        case .n0: "Free public relays run by the makers of iroh, with tight rate limits."
        case .own: "An iroh-relay on a server of yours. Each Mac checks that it answers before switching."
        case .off: "Macs that can't reach each other directly (different networks, strict NAT) stay apart."
        }
    }

    /// The daemon's `relay` setting for this mode; `nil` for `.own` without an address.
    func settingValue(url: String?) -> String? {
        switch self {
        case .standard: "default"
        case .n0: "n0"
        case .off: "off"
        case .own:
            url.map { $0.trimmingCharacters(in: .whitespaces) }.flatMap { $0.isEmpty ? nil : $0 }
        }
    }

    /// Whether `config` holds this mode (with `url`, as given, for `.own`).
    func matches(_ config: DaemonConfig, url: String) -> Bool {
        guard RelayMode.of(config) == self else { return false }
        guard self == .own else { return true }
        let given = url.contains("://") ? url : "https://\(url)"
        func plain(_ s: String) -> String {
            s.trimmingCharacters(in: CharacterSet(charactersIn: "/ ")).lowercased()
        }
        return plain(config.relayUrl ?? "") == plain(given)
    }
}

/// Settings → Relay. Follows the controller's "Settings of" choice, so one change can point every
/// Mac of the circle at your own relay.
struct RelaySection: View {
    @Environment(AppModel.self) private var model
    let config: DaemonConfig
    @State private var ownURL = ""
    /// "My own relay" picked, address not saved yet.
    @State private var choosingOwn = false

    private var mode: RelayMode { RelayMode.of(config) }
    private var shownMode: RelayMode { choosingOwn ? .own : mode }

    var body: some View {
        PanelSection("Relay", footer: Edition.relayFooter) {
            PanelRow(showsDivider: shownMode == .own || model.settingsTarget == .thisMac) {
                VStack(alignment: .leading, spacing: DS.Space.s) {
                    // A closure, not `set: select`: Swift 6.3.3 (Command Line Tools) crashes on that thunk in release builds.
                    Picker("Relay", selection: Binding(get: { shownMode }, set: { select($0) })) {
                        ForEach(RelayMode.available) { Text($0.title).tag($0) }
                    }
                    .pickerStyle(.radioGroup)
                    .labelsHidden()
                    .disabled(model.isBusy("relay"))
                    Text(shownMode.detail).dsDetail().fixedSize(horizontal: false, vertical: true)
                }
            }
            if shownMode == .own {
                PanelRow(showsDivider: model.settingsTarget == .thisMac) { ownRelayField }
            }
            if model.settingsTarget == .thisMac, let status = model.status {
                PanelRow(showsDivider: false) { stateLine(status) }
            }
        }
        .onAppear { load(config) }
        .onChange(of: config) { _, newValue in load(newValue) }
        .onChange(of: model.settingsTarget) { choosingOwn = false }
    }

    private var ownRelayField: some View {
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            HStack {
                TextField("Relay address", text: $ownURL, prompt: Text("https://relay.example.com"))
                    .textFieldStyle(.roundedBorder)
                    .font(.dsMonoBody)
                    .onSubmit(saveOwn)
                    .accessibilityLabel("Relay address")
                Button(model.settingsTarget == .allMacs ? "Use on All Macs" : "Use", action: saveOwn)
                    .dsButton(.primary)
                    .disabled(!canSaveOwn)
                    .busyOverlay(model.isBusy("relay"))
            }
            Link("How to run your own relay (one script on a small server)", destination: Edition.relayGuideURL)
                .font(.dsDetail)
        }
    }

    @ViewBuilder private func stateLine(_ status: DaemonStatus) -> some View {
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            InfoRow(label: "In use", value: status.relayUrl ?? "none (direct connections only)", monospaced: true)
            if status.relayRestartPending {
                HStack(alignment: .firstTextBaseline) {
                    Label(restartText, systemImage: "arrow.triangle.2.circlepath")
                        .font(.dsDetail)
                        .foregroundStyle(Tone.warning.text)
                        .fixedSize(horizontal: false, vertical: true)
                    Spacer()
                    restartButton.busyOverlay(model.isBusy("relay-restart"))
                }
            }
        }
    }

    private var runningSessions: Int { model.update?.runningSessions ?? 0 }

    private var restartText: String {
        runningSessions > 0
            ? "Switches when \(UpdateStatus.sessions(runningSessions, definite: true)) \(runningSessions == 1 ? "ends" : "end")."
            : "Switching now…"
    }

    @ViewBuilder private var restartButton: some View {
        if runningSessions > 0 {
            ConfirmButton(title: "Restart Now", confirmTitle: "Restart",
                          question: "Stops \(UpdateStatus.sessions(runningSessions)).") {
                Task { await model.restartToSwitchRelays() }
            }
        }
    }

    private var canSaveOwn: Bool {
        let url = ownURL.trimmingCharacters(in: .whitespaces)
        return !url.isEmpty && !(mode == .own && RelayMode.own.matches(config, url: url))
    }

    private func select(_ newMode: RelayMode) {
        if newMode == .own {
            choosingOwn = true
            return
        }
        choosingOwn = false
        guard newMode != mode else { return }
        Task { await model.setRelay(newMode) }
    }

    private func saveOwn() {
        guard canSaveOwn else { return }
        Task {
            await model.setRelay(.own, url: ownURL)
            if mode == .own { choosingOwn = false }
        }
    }

    private func load(_ config: DaemonConfig) {
        if RelayMode.of(config) == .own, let url = config.relayUrl { ownURL = url }
    }
}
