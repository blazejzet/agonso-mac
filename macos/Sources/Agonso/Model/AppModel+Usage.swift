import Foundation

/// Relay usage and plans: polled at a relaxed rate (and whenever the panel opens), shown as a
/// card in the Circle tab and as a banner at the top of the panel when the circle nears or passes
/// its monthly relay limit. Plans are bought in the Agonso iPhone app.
extension AppModel {
    /// How often `GET /v1/usage` is fetched (it only reads the daemon's last report).
    static let usageInterval: TimeInterval = 60
    /// Where plans are explained (they are bought in the iPhone app).
    static let plansURL = Edition.plansURL
    /// The iPhone app on the App Store.
    static let appStoreURL = Edition.appStoreURL
    static let dismissedUsageBannerKey = "dismissedUsageBanner"
    static let notifiedUsageKey = "lastUsageNotification"

    /// Fetch the usage when due; an older daemon without the route marks it as unsupported.
    func refreshUsageIfDue(_ api: APIClient) async {
        guard !usageUnsupported, Date.now.timeIntervalSince(lastUsageFetch) >= Self.usageInterval else { return }
        lastUsageFetch = .now
        do {
            apply(usage: try await api.usage())
        } catch APIError.http(404), APIError.daemon(404, _) {
            usageUnsupported = true
        } catch {
            // Keep the last snapshot; the card shows its age.
        }
    }

    /// The card's refresh button: ask the daemon to report to the Worker now.
    /// `force` (renderer, tests) only re-reads the daemon's state instead.
    func refreshUsage(force: Bool = false) async {
        if force {
            lastUsageFetch = .distantPast
            if let api = try? await daemon.connect(launchIfNeeded: false) { await refreshUsageIfDue(api) }
            return
        }
        await perform("usage-refresh") { api in
            self.apply(usage: try await api.refreshUsage())
            self.lastUsageFetch = .now
        }
    }

    private func apply(usage snapshot: UsageSnapshot) {
        usage = snapshot
        usageUnsupported = false
        notifyAboutUsage(snapshot)
    }

    /// The circle status, when the daemon has one.
    var circleUsage: CircleUsage? { usage?.status }

    /// The key of the current banner situation: the daemon's `notice.key` (month and threshold),
    /// or one derived from the status, so a dismissal lasts until the next threshold or month.
    private var usageBannerKey: String? {
        guard let status = circleUsage, status.level != .ok else { return nil }
        return Self.usageKey(usage, status)
    }

    private static func usageKey(_ snapshot: UsageSnapshot?, _ status: CircleUsage) -> String {
        snapshot?.notice?.key ?? "\(status.month ?? "?"):\(status.level.rawValue)"
    }

    /// Show the usage banner: warning or over, and not dismissed for this month and level.
    var showsUsageBanner: Bool {
        _ = usageBannerDismissals
        guard let key = usageBannerKey else { return false }
        return UserDefaults.standard.string(forKey: Self.dismissedUsageBannerKey) != key
    }

    func dismissUsageBanner() {
        UserDefaults.standard.set(usageBannerKey, forKey: Self.dismissedUsageBannerKey)
        usageBannerDismissals += 1 // `UserDefaults` is not observed
    }

    /// "Details" in the banner: the Circle tab with the usage card expanded.
    func showUsageDetails() {
        page = nil
        tab = .circle
        usageExpanded = true
    }

    /// One notification per `notice.key` (month and threshold); the last key shown is kept.
    private func notifyAboutUsage(_ snapshot: UsageSnapshot) {
        guard let status = snapshot.status, status.level != .ok || snapshot.notice != nil else { return }
        let key = Self.usageKey(snapshot, status)
        let defaults = UserDefaults.standard
        guard defaults.string(forKey: Self.notifiedUsageKey) != key else { return }
        defaults.set(key, forKey: Self.notifiedUsageKey)
        let title: String
        let body: String
        switch status.level {
        case .over:
            title = "Relay limit reached"
            body = status.isThrottled
                ? "Relayed traffic is slowed to \(UsageFormat.speed(bytesPerSecond: status.throttleBps ?? 0))"
                    + (status.resetAt.map { " until \(TimeFormat.day($0))" } ?? "")
                    + ". Direct connections stay at full speed."
                : "\(status.summary) (\(status.planName)). Upgrade in the Agonso iPhone app."
        default:
            title = "Relay usage at \(Int(((status.fraction ?? 0) * 100).rounded())) %"
            body = "\(status.summary) (\(status.planName)). Only relayed traffic counts; direct connections are unlimited."
        }
        notifier.post(identifier: "usage", title: title, body: body)
    }
}
