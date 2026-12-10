import Foundation

/// Where the Agonso extension for VS Code stands on this Mac.
enum VSCodeExtensionStatus: Equatable, Sendable {
    /// VS Code is not installed (or the daemon doesn't report the integration).
    case noVSCode
    case notInstalled
    /// An older version is installed (the daemon installs the one bundled with this Agonso).
    case outdated(version: String)
    case installed
    /// This Agonso build can't install it, e.g. a build without the bundled extension.
    case unavailable(reason: String)
}

/// The Agonso extension for VS Code: install / update / remove (the `vscode-extension`
/// integration of `POST /v1/integrations`), the `vscode_extension_auto` setting, and the one-time
/// "Install the extension?" prompt at the top of the panel.
extension AppModel {
    static let vsCodeExtensionID = "vscode-extension"
    /// App version whose prompt was dismissed with "Not now" (it asks again after the next update).
    static let vsCodePromptDismissedKey = "vscodeExtensionPromptDismissedVersion"
    /// Marketplace id of the extension; its folders in ~/.vscode/extensions are `<id>-<version>`.
    nonisolated static let vsCodeExtensionFolderPrefix = "simplito.agonso-"

    var vsCodeExtension: AgentIntegration? {
        integrations?.first { $0.id == Self.vsCodeExtensionID }
    }

    var vsCodeExtensionStatus: VSCodeExtensionStatus {
        guard let integration = vsCodeExtension, integration.detected else { return .noVSCode }
        switch integration.state {
        case .connected:
            return .installed
        case let .unsupported(reason):
            return .unavailable(reason: reason.isEmpty ? "This Agonso build can't install it." : reason)
        case .notConnected, .manual, .unknown:
            if let version = Self.installedVSCodeExtensionVersions().max(by: { $0.compare($1, options: .numeric) == .orderedAscending }) {
                return .outdated(version: version)
            }
            return .notInstalled
        }
    }

    /// Versions of the extension in ~/.vscode/extensions (the daemon reports only "current or not").
    nonisolated static func installedVSCodeExtensionVersions() -> [String] {
        let folder = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent(".vscode/extensions")
        let names = (try? FileManager.default.contentsOfDirectory(atPath: folder.path)) ?? []
        return names.compactMap { name in
            guard name.hasPrefix(vsCodeExtensionFolderPrefix) else { return nil }
            let version = String(name.dropFirst(vsCodeExtensionFolderPrefix.count))
            // Strip a platform suffix such as "-darwin-arm64".
            return version.split(separator: "-").first.map(String.init)
        }
    }

    /// `vscode_extension_auto` of this Mac (`.unsupported` before the config is loaded).
    var vsCodeExtensionAuto: OptionalSetting<Bool> { config?.vscodeExtensionAuto ?? .unsupported }

    static let vsCodeExtensionKey = AppModel.integrationKey(AppModel.vsCodeExtensionID)

    /// Install (or update to the bundled version).
    func installVSCodeExtension() async {
        await setIntegration(Self.vsCodeExtensionID, connect: true)
    }

    /// Remove the extension from VS Code (the daemon also sets `vscode_extension_auto` to false,
    /// so it is not installed again by itself).
    func removeVSCodeExtension() async {
        await setIntegration(Self.vsCodeExtensionID, connect: false)
        if vsCodeExtensionAuto.isSupported { await refreshConfigAfterIntegrationChange() }
    }

    /// The "Install and update automatically" switch. Turning it on makes the daemon install the
    /// extension right away; the integrations are re-read so the row shows it.
    func setVSCodeExtensionAuto(_ enabled: Bool) async {
        vsCodePromptHandled = true
        await updateConfig(ConfigPatch(vscodeExtensionAuto: enabled), key: "vscode-auto")
        lastIntegrationsFetch = .distantPast
        if let api = try? await daemon.connect(launchIfNeeded: false) { try? await refreshIntegrationsIfDue(api) }
    }

    /// The version of this app (the prompt's "Not now" lasts until it changes).
    var appVersion: String {
        Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String
            ?? status?.version ?? "dev"
    }

    /// Ask once: VS Code is installed, the user has not decided (`null`), the extension can be
    /// installed, and "Not now" was not chosen in this app version.
    var showsVSCodeExtensionPrompt: Bool {
        guard !vsCodePromptHandled, vsCodeExtensionAuto == .unset else { return false }
        switch vsCodeExtensionStatus {
        case .noVSCode, .unavailable: return false
        case .notInstalled, .outdated, .installed: break
        }
        return UserDefaults.standard.string(forKey: Self.vsCodePromptDismissedKey) != appVersion
    }

    /// "Install and keep updated".
    func acceptVSCodeExtensionPrompt() async {
        vsCodePromptHandled = true
        await setVSCodeExtensionAuto(true)
    }

    /// "Not now": hide until the next app update.
    func postponeVSCodeExtensionPrompt() {
        vsCodePromptHandled = true
        UserDefaults.standard.set(appVersion, forKey: Self.vsCodePromptDismissedKey)
    }

    /// "Never": never install automatically (the buttons in Settings still work).
    func declineVSCodeExtensionPrompt() async {
        vsCodePromptHandled = true
        await updateConfig(ConfigPatch(vscodeExtensionAuto: false), key: "vscode-auto")
    }
}
