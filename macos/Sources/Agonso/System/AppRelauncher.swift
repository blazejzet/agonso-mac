import AppKit

/// Notices when the app bundle on disk was replaced by a newer version (the daemon's updater
/// installs the whole `Agonso.app`) and relaunches the app from it.
///
/// Only active when running from a real `.app` bundle; development builds run the bare
/// executable and never relaunch.
@MainActor
final class AppRelauncher {
    /// The bundle this process was launched from (`nil` when not running from an `.app`).
    let bundleURL: URL?
    /// `CFBundleShortVersionString` of the running process, captured at launch.
    let runningVersion: String?

    init(bundle: Bundle = .main) {
        if bundle.bundleURL.pathExtension == "app" {
            bundleURL = bundle.bundleURL
            runningVersion = bundle.infoDictionary?["CFBundleShortVersionString"] as? String
        } else {
            bundleURL = nil
            runningVersion = nil
        }
    }

    /// `CFBundleShortVersionString` of the bundle's `Contents/Info.plist` as it is on disk now
    /// (read fresh; `Bundle.infoDictionary` is cached).
    func onDiskVersion() -> String? {
        guard let bundleURL else { return nil }
        let plistURL = bundleURL.appendingPathComponent("Contents/Info.plist")
        guard let data = try? Data(contentsOf: plistURL),
              let plist = try? PropertyListSerialization.propertyList(from: data, format: nil) as? [String: Any]
        else { return nil }
        return plist["CFBundleShortVersionString"] as? String
    }

    /// The bundle on disk has a different version than the running process. Cheap enough to
    /// call on every status refresh (one small file read).
    var updatedVersionOnDisk: String? {
        guard let runningVersion, let onDisk = onDiskVersion(), onDisk != runningVersion else { return nil }
        return onDisk
    }

    /// Start a detached shell that waits for this process to exit and then opens the bundle
    /// again, then quit. Returns `false` (and does not quit) if the helper could not be started.
    @discardableResult
    func relaunch() -> Bool {
        guard let bundleURL else { return false }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/bin/sh")
        // $1 = bundle path, $2 = our pid. Wait (at most ~10 s) for this process to exit so
        // `open` starts a new instance instead of activating the old one.
        process.arguments = [
            "-c",
            #"sleep 1; i=0; while kill -0 "$2" 2>/dev/null && [ $i -lt 45 ]; do sleep 0.2; i=$((i+1)); done; /usr/bin/open "$1""#,
            "agonso-relaunch", bundleURL.path, String(ProcessInfo.processInfo.processIdentifier),
        ]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        do {
            try process.run()
        } catch {
            return false
        }
        // Not `NSApp.terminate(nil)` right here: this runs inside a main-actor task, and
        // `terminate` waits (in a nested run loop) for `applicationShouldTerminate`'s
        // asynchronous reply, which needs the main actor that this task is still holding. The
        // app would hang with a frozen panel. Quit from the run loop instead, once this task
        // has returned.
        NSApp.perform(#selector(NSApplication.terminate(_:)), with: nil, afterDelay: 0)
        return true
    }
}
