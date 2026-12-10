import Darwin
import Foundation

/// Errors from starting or finding the daemon.
enum DaemonError: LocalizedError {
    case binaryNotFound
    case launchFailed(String)
    case startTimedOut(log: URL)

    var errorDescription: String? {
        switch self {
        case .binaryNotFound:
            "The agonso binary was not found (looked in the app bundle, PATH, /opt/homebrew/bin, ~/.cargo/bin)."
        case let .launchFailed(detail):
            "Could not start the Agonso daemon: \(detail)"
        case let .startTimedOut(log):
            "The Agonso daemon did not start in time; see \(log.path)."
        }
    }
}

/// Owns the connection to the daemon and its lifecycle.
///
/// `connect()` reuses a running daemon (found through `control.json`) or launches
/// `agonso daemon` in the background and waits until it answers. A daemon the app
/// started is stopped again by `shutdownIfOwned()` when the app quits; a daemon that
/// was already running is left alone.
///
/// The daemon is started as its own responsible process (see `DaemonSpawner`), so macOS asks
/// for and remembers its Local Network permission once, however it is started.
///
/// Two update-related cases are handled: a daemon restarting itself into a new version
/// (announced by `restart.marker`) is waited for instead of replaced, and an app instance
/// relaunching after its own update hands ownership of its daemon to the next instance.
@MainActor
final class DaemonManager {
    let home: AgonsoHome
    private let environment: [String: String]

    /// The daemon was launched by this app instance.
    private(set) var startedByApp = false
    /// The binary used to launch the daemon (and to attach to sessions).
    private(set) var binaryURL: URL?
    /// Process id of the daemon this app launched (a child of the app).
    private var daemonPID: pid_t?
    private var connecting: Task<APIClient, Error>?

    init(environment: [String: String] = ProcessInfo.processInfo.environment) {
        self.environment = environment
        self.home = AgonsoHome.resolve(environment: environment)
        self.binaryURL = BinaryLocator.locate(environment: environment)
    }

    /// Environment variables child processes (daemon, Terminal sessions) must inherit.
    var childEnvironment: [String: String] {
        home.isOverridden ? ["AGONSO_HOME": home.url.path] : [:]
    }

    /// A client for a running daemon, starting one if necessary. Concurrent callers share one attempt.
    func connect(launchIfNeeded: Bool = true) async throws -> APIClient {
        if let connecting { return try await connecting.value }
        let task = Task { try await self.establish(launchIfNeeded: launchIfNeeded) }
        connecting = task
        defer { connecting = nil }
        return try await task.value
    }

    /// A client for the daemon described by `control.json`, if it answers.
    func reachableClient() async -> APIClient? {
        guard let control = home.readControlInfo() else { return nil }
        let client = APIClient(control: control)
        return (try? await client.status()) != nil ? client : nil
    }

    /// A self-restart announced by `restart.marker` is at most this old (seconds).
    static let restartGrace: TimeInterval = 30
    /// How long to wait for a restarting daemon to answer again.
    static let restartWait: Duration = .seconds(20)
    /// A handover written by a relaunching app instance is honoured for this long (seconds).
    static let handoverValidity: TimeInterval = 60
    private static let handoverKey = "daemonHandoverAt"

    /// The daemon announced a self-restart less than `restartGrace` seconds ago.
    var isRestarting: Bool {
        guard let age = home.restartMarkerAge() else { return false }
        return age > -5 && age < Self.restartGrace // tolerate a little clock skew
    }

    /// Wait until a daemon other than `previous` (different `control.json`) answers, e.g. after
    /// asking the daemon to restart. Returns `nil` after `restartWait` without a new daemon.
    func waitForRestart(from previous: ControlInfo?) async -> APIClient? {
        let deadline = ContinuousClock.now + Self.restartWait
        while ContinuousClock.now < deadline {
            try? await Task.sleep(for: .milliseconds(300))
            guard let control = home.readControlInfo(), control != previous else { continue }
            if let client = await reachableClient() { return client }
        }
        return nil
    }

    /// Called before the app relaunches itself: the next instance adopts the daemon this one
    /// started (so it is still stopped on quit) instead of treating it as "already running".
    func handOverOwnership() {
        guard startedByApp else { return }
        UserDefaults.standard.set(Date.now.timeIntervalSince1970, forKey: Self.handoverKey)
    }

    /// Stop the daemon if this app started it. If the process this app launched is
    /// still alive a few seconds after `/v1/shutdown`, it gets SIGINT (the daemon's
    /// graceful-exit signal) so it cannot linger.
    func shutdownIfOwned() async {
        guard startedByApp else { return }
        if let client = await reachableClient() {
            try? await client.shutdown()
            for _ in 0..<25 where launchedDaemonRunning {
                try? await Task.sleep(for: .milliseconds(200))
            }
            if launchedDaemonRunning, let daemonPID {
                log("The daemon was still running 5 s after the shutdown request; sending SIGINT.")
                kill(daemonPID, SIGINT)
            }
        } else if launchedDaemonRunning, let daemonPID {
            kill(daemonPID, SIGINT)
        }
        startedByApp = false
        daemonPID = nil
    }

    /// Append an app-side line to `daemon.log` (e.g. why the daemon was left running).
    func log(_ message: String) {
        let line = "\(Date().ISO8601Format()) [app] \(message)\n"
        guard let handle = try? FileHandle(forWritingTo: home.daemonLog) else { return }
        handle.seekToEndOfFile()
        handle.write(Data(line.utf8))
        try? handle.close()
    }

    // MARK: Private

    private func establish(launchIfNeeded: Bool) async throws -> APIClient {
        if let client = await reachableClient() { return adopting(client) }
        guard launchIfNeeded else { throw APIError.unreachable("no running daemon") }
        // The daemon is restarting into a new version: wait for it instead of launching a second one.
        if isRestarting {
            let deadline = ContinuousClock.now + Self.restartWait
            while ContinuousClock.now < deadline {
                try await Task.sleep(for: .milliseconds(250))
                if let client = await reachableClient() { return adopting(client) }
            }
            log("The daemon announced a restart but did not answer within 20 s; starting it.")
        }
        // If our own daemon is still starting, wait for it rather than launching another.
        if !launchedDaemonRunning {
            try launch()
        }
        for _ in 0..<75 { // up to ~15 s
            try await Task.sleep(for: .milliseconds(200))
            if let client = await reachableClient() { return client }
            if !launchedDaemonRunning { break }
        }
        throw DaemonError.startTimedOut(log: home.daemonLog)
    }

    /// Takes over ownership of `client`'s daemon if the previous app instance handed it over.
    private func adopting(_ client: APIClient) -> APIClient {
        let defaults = UserDefaults.standard
        let handedOverAt = defaults.double(forKey: Self.handoverKey)
        guard handedOverAt > 0 else { return client }
        defaults.removeObject(forKey: Self.handoverKey)
        if Date.now.timeIntervalSince1970 - handedOverAt < Self.handoverValidity {
            startedByApp = true
        }
        return client
    }

    private func launch() throws {
        guard let binary = binaryURL ?? BinaryLocator.locate(environment: environment) else {
            throw DaemonError.binaryNotFound
        }
        binaryURL = binary
        let fm = FileManager.default
        try? fm.createDirectory(at: home.url, withIntermediateDirectories: true)
        if !fm.fileExists(atPath: home.daemonLog.path) {
            fm.createFile(atPath: home.daemonLog.path, contents: nil)
        }
        do {
            daemonPID = try DaemonSpawner.spawn(binary: binary, arguments: ["daemon"],
                                                environment: environment.merging(childEnvironment) { _, new in new },
                                                log: home.daemonLog)
        } catch {
            throw DaemonError.launchFailed(error.localizedDescription)
        }
        startedByApp = true
    }

    /// The daemon this app launched is still running (reaps it once it has exited).
    private var launchedDaemonRunning: Bool {
        guard let pid = daemonPID else { return false }
        var status: Int32 = 0
        switch waitpid(pid, &status, WNOHANG) {
        case 0:
            return true
        case pid:
            daemonPID = nil
            return false
        default: // not our child any more
            if kill(pid, 0) == 0 { return true }
            daemonPID = nil
            return false
        }
    }
}
