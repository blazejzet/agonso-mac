import Foundation

/// Finds the `agonso` command line binary (which also runs the daemon).
///
/// A released app runs only the binary inside its own bundle (`Contents/Helpers/agonso`, or where
/// older builds had it): that one is covered by the app's signature. Nothing outside the bundle
/// can take its place, whatever the environment or `PATH` says.
///
/// Development builds also look, in this order, at:
/// 1. `$AGONSO_BIN` (explicit override), before the bundle;
/// 2. `$PATH` plus the usual install locations (`/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`);
/// 3. `core/target/{release,debug}/agonso` in a parent directory of the app.
enum BinaryLocator {
    static let binaryName = "agonso"

    /// The first existing executable candidate, or `nil`.
    static func locate(environment: [String: String] = ProcessInfo.processInfo.environment) -> URL? {
        candidates(environment: environment).first(where: isUsable)
    }

    /// All candidate locations, in priority order (existence not checked).
    static func candidates(environment: [String: String]) -> [URL] {
        var result: [URL] = []
        #if DEBUG
        if let explicit = environment["AGONSO_BIN"], !explicit.isEmpty {
            result.append(URL(fileURLWithPath: (explicit as NSString).expandingTildeInPath))
        }
        #endif
        let contents = Bundle.main.bundleURL.appendingPathComponent("Contents")
        result.append(contents.appendingPathComponent("Helpers").appendingPathComponent(binaryName))
        if let resource = Bundle.main.resourceURL {
            result.append(resource.appendingPathComponent(binaryName))
        }
        if let executableDir = Bundle.main.executableURL?.resolvingSymlinksInPath().deletingLastPathComponent() {
            result.append(executableDir.appendingPathComponent(binaryName))
        }

        #if DEBUG
        let home = FileManager.default.homeDirectoryForCurrentUser.path
        var searchPath = (environment["PATH"] ?? "").split(separator: ":").map(String.init)
        searchPath += ["/opt/homebrew/bin", "/usr/local/bin", "\(home)/.cargo/bin"]
        var seen = Set<String>()
        for dir in searchPath where !dir.isEmpty && seen.insert(dir).inserted {
            result.append(URL(fileURLWithPath: dir).appendingPathComponent(binaryName))
        }

        result += developmentCandidates()
        #endif
        return result
    }

    /// The binary is what a shell finds as `agonso` on the user's `PATH`.
    static func isOnPath(_ binary: URL, environment: [String: String] = ProcessInfo.processInfo.environment) -> Bool {
        let target = binary.resolvingSymlinksInPath().path
        return (environment["PATH"] ?? "").split(separator: ":").contains { dir in
            URL(fileURLWithPath: String(dir)).appendingPathComponent(binaryName).resolvingSymlinksInPath().path == target
        }
    }

    #if DEBUG
    /// `core/target/{release,debug}/agonso` in any parent of the executable or the working directory.
    private static func developmentCandidates() -> [URL] {
        var roots: [URL] = []
        if let executable = Bundle.main.executableURL?.resolvingSymlinksInPath() {
            roots.append(executable.deletingLastPathComponent())
        }
        roots.append(URL(fileURLWithPath: FileManager.default.currentDirectoryPath))

        var result: [URL] = []
        for root in roots {
            var dir = root
            for _ in 0..<8 {
                for profile in ["release", "debug"] {
                    result.append(dir.appendingPathComponent("core/target/\(profile)/\(binaryName)"))
                }
                let parent = dir.deletingLastPathComponent()
                if parent.path == dir.path { break }
                dir = parent
            }
        }
        return result
    }
    #endif

    /// An executable file that is not this app's own executable. (On case-insensitive
    /// volumes `Contents/MacOS/agonso` would otherwise resolve to `Agonso` itself.)
    private static func isUsable(_ url: URL) -> Bool {
        let fm = FileManager.default
        var isDirectory: ObjCBool = false
        guard fm.fileExists(atPath: url.path, isDirectory: &isDirectory), !isDirectory.boolValue,
              fm.isExecutableFile(atPath: url.path) else { return false }
        guard let own = Bundle.main.executableURL else { return true }
        return fileIdentity(url) != fileIdentity(own)
    }

    private static func fileIdentity(_ url: URL) -> String? {
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.resolvingSymlinksInPath().path),
              let inode = attributes[.systemFileNumber], let device = attributes[.systemNumber] else { return nil }
        return "\(device):\(inode)"
    }
}
