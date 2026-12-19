import AppKit

/// Where an export of the vault stands.
enum VaultExportPhase: Equatable, Sendable {
    /// Waiting for the approval on a phone.
    case waiting(until: Date)
    case done(folder: URL, count: Int, missing: [String])
    case failed(String)
}

/// The vault in the Workshop tab: what is in it, and exporting all of it (after an approval on
/// the phone) into a new folder of plain files.
extension AppModel {
    func exportVault() async {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.allowsMultipleSelection = false
        panel.prompt = "Export Here"
        panel.message = "Agonso makes a new folder here with every secret of the vault as a plain file, once you approve on your phone."
        NSApp.activate(ignoringOtherApps: true)
        guard panel.runModal() == .OK, let parent = panel.url else { return }
        let stamp = Date.now.formatted(.iso8601.year().month().day().dateSeparator(.dash).time(includingFractionalSeconds: false).timeSeparator(.omitted))
        let folder = parent.appendingPathComponent("Agonso vault \(stamp)", isDirectory: true)
        vaultExport = nil
        let ok = await perform("vault-export") { api in
            var state = try await api.exportVault()
            let until = Date(timeIntervalSince1970: TimeInterval(state.expiresAt))
            self.vaultExport = .waiting(until: until)
            while state.state == "waiting", Date.now < until.addingTimeInterval(5) {
                try Task.checkCancellation()
                state = try await api.vaultRequest(state.id, wait: 30)
            }
            switch state.state {
            case "answered":
                let export = try VaultExport.decode(state.value ?? "")
                try Self.write(export, into: folder)
                self.vaultExport = .done(folder: folder, count: export.secrets.count, missing: export.missing ?? [])
                NSWorkspace.shared.activateFileViewerSelecting([folder])
            case "declined":
                self.vaultExport = .failed("\(state.by ?? "Your phone") declined the export.")
            default:
                self.vaultExport = .failed("No answer from your phone in time.")
            }
        }
        if !ok, case .waiting = vaultExport { vaultExport = nil }
    }

    /// `folder/<name>` per secret (names with `/` make subfolders), readable by this user only.
    nonisolated static func write(_ export: VaultExport, into folder: URL) throws {
        let files = FileManager.default
        let privateDir: [FileAttributeKey: Any] = [.posixPermissions: 0o700]
        guard !files.fileExists(atPath: folder.path) else {
            throw CocoaError(.fileWriteFileExists, userInfo: [NSFilePathErrorKey: folder.path])
        }
        try files.createDirectory(at: folder, withIntermediateDirectories: true, attributes: privateDir)
        for secret in export.secrets {
            let parts = secret.name.split(separator: "/", omittingEmptySubsequences: false)
            guard !parts.isEmpty, parts.allSatisfy({ !$0.isEmpty && !$0.hasPrefix(".") }),
                  let data = Data(base64Encoded: secret.valueB64) else {
                throw CocoaError(.fileWriteInvalidFileName, userInfo: [NSFilePathErrorKey: secret.name])
            }
            let url = parts.reduce(folder) { $0.appendingPathComponent(String($1)) }
            try files.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true,
                                      attributes: privateDir)
            guard files.createFile(atPath: url.path, contents: data, attributes: [.posixPermissions: 0o600]) else {
                throw CocoaError(.fileWriteUnknown, userInfo: [NSFilePathErrorKey: url.path])
            }
        }
    }
}
