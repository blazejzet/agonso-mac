// Codable mirrors of the control API types for automatic updates
// (`GET /v1/update`, `POST /v1/update/{check,install,restart}`; see `Models.swift` for conventions).

import Foundation

/// The updater's view of this installation (Rust `UpdateView`; named `UpdateStatus` here so it is
/// not mistaken for a SwiftUI view). Returned by `GET /v1/update`, `POST /v1/update/check`,
/// `POST /v1/update/install` and embedded in `GET /v1/status` as `update`.
struct UpdateStatus: Codable, Sendable, Hashable {
    /// Version of the running daemon.
    var currentVersion: String
    /// Release channel, e.g. `stable`.
    var channel: String
    /// The updater is active for this installation at all.
    var enabled: Bool
    /// New versions are downloaded and installed without asking.
    var autoUpdate: Bool
    var feedUrl: String?
    /// Web page to download Agonso manually (used when it cannot update itself).
    var downloadPage: String?
    var install: UpdateInstall
    var state: UpdateState
    /// The newest release in the feed, once checked.
    var latest: ReleaseInfo?
    /// When the feed was last checked (Unix seconds).
    var lastChecked: UInt64?
    /// A new version is installed on disk but the daemon still runs the old one. The daemon
    /// restarts itself once `runningSessions` is 0.
    var restartPending: Bool
    /// Agent sessions running on this Mac (a restart would stop them).
    var runningSessions: Int

    /// The version waiting for a restart (or just installed).
    var installedVersion: String? {
        if case let .installed(version) = state { return version }
        return restartPending ? latest?.version : nil
    }

    /// A newer release than the running one is known.
    var hasNewerRelease: Bool {
        guard let latest else { return false }
        return latest.version != currentVersion
    }

    /// The daemon will download and install new versions by itself.
    var installsAutomatically: Bool { enabled && autoUpdate && install.canInstall }

    /// Offer "Install <version>": a newer release is known and nothing is in progress
    /// (also after a failed attempt, as a retry).
    var canOfferInstall: Bool {
        guard enabled, !restartPending, hasNewerRelease else { return false }
        switch state {
        case .available, .failed: return true
        default: return false
        }
    }

    /// Download or install is running.
    var isBusy: Bool {
        switch state {
        case .checking, .downloading, .installing: true
        default: false
        }
    }

    /// The URL of `downloadPage`, if it is a web page (nothing else is opened).
    var downloadPageURL: URL? {
        downloadPage.flatMap(URL.init(string:)).flatMap { $0.scheme == "https" ? $0 : nil }
    }
}

/// How Agonso is installed and whether it can replace itself (Rust `UpdateInstall`).
struct UpdateInstall: Codable, Sendable, Hashable {
    /// `app`, `binary`, `homebrew` or `unsupported`; see `Kind`.
    var kind: String
    /// The installed app bundle or binary.
    var path: String?
    var canInstall: Bool
    /// Why it cannot install (a sentence for the user), when `canInstall` is false.
    var reason: String?

    /// Known installation kinds.
    enum Kind: String, Sendable {
        case app, binary, homebrew, unsupported
    }

    var knownKind: Kind? { Kind(rawValue: kind) }
}

/// A release from the update feed (Rust `ReleaseInfo`).
struct ReleaseInfo: Codable, Sendable, Hashable {
    var version: String
    var releasedAt: UInt64?
    /// Release notes (light Markdown).
    var notes: String?
    /// Full release notes on the web.
    var notesUrl: String?
}

/// What the updater is doing (Rust `UpdateState`, internally tagged by `state`).
enum UpdateState: Sendable, Hashable {
    /// Not checked yet (or nothing to do).
    case idle
    case checking
    case upToDate
    /// `latest` is newer and not being installed.
    case available
    /// Downloading; `total` is unknown when the server sends no length.
    case downloading(received: UInt64, total: UInt64?)
    case installing
    /// `version` was installed on disk.
    case installed(version: String)
    case failed(error: String)
    /// A state this app version does not know yet.
    case unknown(String)

    /// Download progress between 0 and 1, when known.
    var progress: Double? {
        guard case let .downloading(received, total?) = self, total > 0 else { return nil }
        return min(1, Double(received) / Double(total))
    }
}

extension UpdateState: Codable {
    private enum CodingKeys: String, CodingKey { case state, received, total, version, error }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .state) {
        case "idle": self = .idle
        case "checking": self = .checking
        case "up_to_date": self = .upToDate
        case "available": self = .available
        case "downloading":
            self = .downloading(received: try c.decodeIfPresent(UInt64.self, forKey: .received) ?? 0,
                                total: try c.decodeIfPresent(UInt64.self, forKey: .total))
        case "installing": self = .installing
        case "installed": self = .installed(version: try c.decodeIfPresent(String.self, forKey: .version) ?? "")
        case "failed": self = .failed(error: try c.decodeIfPresent(String.self, forKey: .error) ?? "unknown error")
        case let other: self = .unknown(other)
        }
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        switch self {
        case .idle: try c.encode("idle", forKey: .state)
        case .checking: try c.encode("checking", forKey: .state)
        case .upToDate: try c.encode("up_to_date", forKey: .state)
        case .available: try c.encode("available", forKey: .state)
        case let .downloading(received, total):
            try c.encode("downloading", forKey: .state)
            try c.encode(received, forKey: .received)
            try c.encode(total, forKey: .total)
        case .installing: try c.encode("installing", forKey: .state)
        case let .installed(version):
            try c.encode("installed", forKey: .state)
            try c.encode(version, forKey: .version)
        case let .failed(error):
            try c.encode("failed", forKey: .state)
            try c.encode(error, forKey: .error)
        case let .unknown(state):
            try c.encode(state, forKey: .state)
        }
    }
}

/// `POST /v1/update/restart`. Without `force` the daemon refuses while sessions run.
struct UpdateRestartRequest: Encodable, Sendable { var force: Bool }

// MARK: - Display

extension UpdateStatus {
    /// One line describing the update state, e.g. "Up to date — checked 5 min. ago".
    var summary: String {
        let version = latest?.version ?? "the new version"
        if !enabled { return "Automatic updates are turned off for this installation." }
        if restartPending {
            let installed = installedVersion ?? version
            return runningSessions > 0
                ? "\(installed) installed — finishes when \(Self.sessions(runningSessions, definite: true)) "
                    + (runningSessions == 1 ? "ends" : "end")
                : "\(installed) installed — restarting…"
        }
        switch state {
        case .idle:
            return lastChecked == nil ? "Not checked yet" : "Checked \(TimeFormat.relative(lastChecked))"
        case .checking:
            return "Checking for updates…"
        case .upToDate:
            return "Up to date — checked \(TimeFormat.relative(lastChecked))"
        case .available:
            return "Agonso \(version) is available"
        case let .downloading(received, total):
            if let progress = state.progress {
                return "Downloading \(version)… \(Int((progress * 100).rounded(.down)))%"
            }
            let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: received), countStyle: .file)
            return total == nil ? "Downloading \(version)… \(size)" : "Downloading \(version)…"
        case .installing:
            return "Installing \(version)…"
        case let .installed(installed):
            return "Agonso \(installed.isEmpty ? version : installed) installed"
        case let .failed(error):
            return "Update failed: \(error)"
        case let .unknown(state):
            return "Updater: \(state)"
        }
    }

    /// "1 running session" / "the 2 running sessions".
    static func sessions(_ count: Int, definite: Bool = false) -> String {
        if count == 1 { return definite ? "the running session" : "1 running session" }
        return definite ? "the \(count) running sessions" : "\(count) running sessions"
    }
}
