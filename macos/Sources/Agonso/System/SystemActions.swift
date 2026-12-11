import AppKit

/// Small wrappers around macOS facilities (pasteboard, Finder, browser, Terminal).
@MainActor
enum SystemActions {
    static func copy(_ text: String) {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(text, forType: .string)
    }

    static func revealInFinder(path: String) {
        let url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
        NSWorkspace.shared.open(url)
    }

    /// Selects a file in a Finder window (its folder when the file does not exist yet).
    static func selectInFinder(path: String) {
        var url = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
        if !FileManager.default.fileExists(atPath: url.path) { url = url.deletingLastPathComponent() }
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    static func open(_ url: URL) {
        NSWorkspace.shared.open(url)
    }

    /// Bundle id of Visual Studio Code.
    static let vsCodeBundleID = "com.microsoft.VSCode"

    /// Whether VS Code is installed on this Mac.
    static var hasVSCode: Bool {
        NSWorkspace.shared.urlForApplication(withBundleIdentifier: vsCodeBundleID) != nil
    }

    /// Opens a local folder in VS Code; returns `false` when VS Code is not installed.
    @discardableResult
    static func openInVSCode(path: String) -> Bool {
        guard let app = NSWorkspace.shared.urlForApplication(withBundleIdentifier: vsCodeBundleID) else { return false }
        let folder = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
        NSWorkspace.shared.open([folder], withApplicationAt: app, configuration: NSWorkspace.OpenConfiguration(),
                                completionHandler: nil)
        return true
    }

    /// Lets the user pick a folder; returns its path.
    static func chooseFolder(startingAt path: String?) -> String? {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.prompt = "Choose"
        if let path {
            panel.directoryURL = URL(fileURLWithPath: (path as NSString).expandingTildeInPath)
        }
        NSApp.activate(ignoringOtherApps: true)
        return panel.runModal() == .OK ? panel.url?.path : nil
    }

    /// Runs `command` (a complete shell command line) in a new Terminal.app window.
    static func runInTerminal(_ command: String) throws {
        // Terminal types the text into a shell: a control character (kill-line,
        // newline, escape) would act before any quoting is read.
        guard !command.unicodeScalars.contains(where: { $0.properties.generalCategory == .control }) else {
            throw TerminalError("The command contains control characters and was not run.")
        }
        let escaped = command
            .replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "\"", with: "\\\"")
        let source = """
        tell application "Terminal"
            activate
            do script "\(escaped)"
        end tell
        """
        guard let script = NSAppleScript(source: source) else {
            throw TerminalError("Could not prepare the AppleScript for Terminal.")
        }
        var error: NSDictionary?
        script.executeAndReturnError(&error)
        if let error {
            let message = error[NSAppleScript.errorMessage] as? String ?? "unknown error"
            throw TerminalError("Terminal could not be opened: \(message)")
        }
    }

    /// Quotes a string for a POSIX shell.
    static func shellQuote(_ value: String) -> String {
        "'" + value.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }
}

/// A failure to drive Terminal.app.
struct TerminalError: LocalizedError {
    let message: String
    init(_ message: String) { self.message = message }
    var errorDescription: String? { message }
}
