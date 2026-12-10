import Foundation

/// The Agonso home directory and the files the app reads from it
/// (mirrors `Paths` in `core/crates/agonso-core/src/config.rs`).
struct AgonsoHome: Sendable {
    /// The directory itself.
    let url: URL
    /// `AGONSO_HOME` was set explicitly (child processes must inherit it).
    let isOverridden: Bool

    /// `$AGONSO_HOME`, or `~/Library/Application Support/Agonso`.
    static func resolve(environment: [String: String] = ProcessInfo.processInfo.environment) -> AgonsoHome {
        if let custom = environment["AGONSO_HOME"], !custom.isEmpty {
            return AgonsoHome(url: URL(fileURLWithPath: (custom as NSString).expandingTildeInPath), isOverridden: true)
        }
        let home = FileManager.default.homeDirectoryForCurrentUser
        return AgonsoHome(url: home.appendingPathComponent("Library/Application Support/Agonso"), isOverridden: false)
    }

    var controlFile: URL { url.appendingPathComponent("control.json") }
    var daemonLog: URL { url.appendingPathComponent("daemon.log") }
    /// Written by a daemon that restarts itself (contents: Unix seconds) and deleted by the new one.
    var restartMarker: URL { url.appendingPathComponent("restart.marker") }

    /// Seconds since the daemon announced a self-restart, if `restart.marker` exists.
    /// Uses the timestamp inside the file, or its modification date if that does not parse.
    func restartMarkerAge(now: Date = .now) -> TimeInterval? {
        let fm = FileManager.default
        guard fm.fileExists(atPath: restartMarker.path) else { return nil }
        if let data = try? Data(contentsOf: restartMarker),
           let seconds = TimeInterval(String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)) {
            return now.timeIntervalSince1970 - seconds
        }
        let modified = (try? fm.attributesOfItem(atPath: restartMarker.path)[.modificationDate]) as? Date
        return modified.map { now.timeIntervalSince($0) }
    }

    /// The current `control.json`, if a daemon has written one.
    func readControlInfo() -> ControlInfo? {
        guard let data = try? Data(contentsOf: controlFile) else { return nil }
        return try? JSONDecoder().decode(ControlInfo.self, from: data)
    }
}
