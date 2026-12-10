import Foundation

/// Opening folders in VS Code on the Mac that has them: the desktop app on this Mac, VS Code's
/// web server (opened in the browser here) on another one.
extension AppModel {
    /// The daemon can open VS Code: it reports `integrate_agents` (added with `/v1/vscode/open`)
    /// and has not answered that route with HTTP 404.
    var supportsVSCode: Bool { status?.integrateAgents != nil && !vsCodeUnsupported }

    /// Whether a "VS Code" action for a folder on `machine` makes sense: the daemon supports it,
    /// and for this Mac VS Code is installed (other Macs report a missing VS Code themselves).
    func canOpenVSCode(on machine: MachineID) -> Bool {
        supportsVSCode && (machine != me?.id || SystemActions.hasVSCode)
    }

    static func vsCodeKey(_ path: String, on machine: MachineID) -> String { "vscode-\(machine):\(path)" }

    /// The machine name while VS Code is being started there for this folder (it can take minutes).
    func vsCodeInProgress(_ path: String, on machine: MachineID) -> String? {
        openingVSCode[Self.vsCodeKey(path, on: machine)]
    }

    /// Open `path` (a folder on `machine`) in VS Code. For another Mac the daemon starts VS Code's
    /// web server there, which the first time takes a minute or more, and the returned URL opens
    /// in the browser here; for this Mac the daemon opens the desktop app itself.
    func openInVSCode(_ path: String, on machine: MachineID) async {
        let key = Self.vsCodeKey(path, on: machine)
        let name = machineName(machine)
        let remote = machine != me?.id
        if remote { openingVSCode[key] = name }
        defer { openingVSCode[key] = nil }
        await perform(key) { api in
            let opened: VSCodeOpened
            do {
                opened = try await api.openVSCode(machine: machine, path: path)
            } catch APIError.http(404) {
                self.vsCodeUnsupported = true
                throw FeatureUnavailable("Opening VS Code needs a newer Agonso "
                                         + "(this Mac runs \(self.status?.version ?? "an older version")).")
            }
            if let url = opened.browserURL { SystemActions.open(url) }
        }
    }

    /// Open a folder of this Mac (e.g. a mounted project) in the desktop VS Code here.
    func openInLocalVSCode(_ path: String) {
        if !SystemActions.openInVSCode(path: path) {
            errorMessage = "VS Code is not installed on this Mac."
        }
    }
}

/// A feature the running daemon does not offer (an older version).
struct FeatureUnavailable: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}
