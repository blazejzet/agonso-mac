// Codable mirrors of relay usage and plans (`GET /v1/usage`, `POST /v1/usage/refresh`; contract in
// docs/USAGE_AND_LICENSES.md). Every field is optional so a partial or newer object still decodes;
// both routes are missing (HTTP 404) on older daemons.

import Foundation

/// Response of `GET /v1/usage`: the circle status last reported by the Worker plus this
/// machine's own counters.
struct UsageSnapshot: Decodable, Sendable, Hashable {
    /// Circle id (32 hex chars).
    var circle: String?
    /// The circle status from the Worker; `nil` before the first successful report.
    var status: CircleUsage?
    var thisMachine: MachineTraffic?
    /// This daemon is currently limiting what it sends over the relay.
    var throttled: Bool?
    /// Last successful report (unix seconds).
    var updatedAt: UInt64?
    /// Text of the last report error.
    var error: String?
    /// The threshold the circle crossed this month (warn once per `key`), if any.
    var notice: UsageNotice?
}

/// The latest threshold crossing; clients warn once per `key` (e.g. `"2026-12:warning"`).
struct UsageNotice: Decodable, Sendable, Hashable {
    var key: String?
    /// `warning` or `over`.
    var threshold: String?
    var month: String?
    var usedBytes: UInt64?
    var limitBytes: UInt64?
    var ratio: Double?
    /// When it was crossed (unix seconds).
    var at: UInt64?
}

/// The circle status (same object the Worker returns everywhere).
struct CircleUsage: Decodable, Sendable, Hashable {
    var circle: String?
    /// `"2026-12"`.
    var month: String?
    var plan: UsagePlan?
    /// Relayed bytes of all machines this month.
    var usedBytes: UInt64?
    /// Effective limit (an admin override wins over the plan's).
    var limitBytes: UInt64?
    var ratio: Double?
    /// `ok`, `warning` or `over`.
    var state: String?
    /// `warn`, `throttle` or `block`.
    var policy: String?
    /// Bytes per second relayed sends are limited to (only when over and not `warn`).
    var throttleBps: UInt64?
    var warningRatio: Double?
    /// Start of the next month (unix seconds), when the counters reset.
    var resetAt: UInt64?
    var machines: [MachineUsage]?
}

/// The circle's plan.
struct UsagePlan: Decodable, Sendable, Hashable {
    /// `free`, `tier1`, `tier3`.
    var id: String?
    var name: String?
    var limitBytes: UInt64?
    var expiresAt: UInt64?
    /// `appstore`, `admin` or `none`.
    var source: String?
    var productId: String?
    var willRenew: Bool?
}

/// One machine's relayed bytes this month.
struct MachineUsage: Decodable, Sendable, Hashable, Identifiable {
    var machine: String?
    var name: String?
    var platform: String?
    var relayTx: UInt64?
    var lastSeen: UInt64?

    var id: String { machine ?? name ?? "?" }
}

/// This machine's counters for the month.
struct MachineTraffic: Decodable, Sendable, Hashable {
    var relayTx: UInt64?
    var relayRx: UInt64?
    var directTx: UInt64?
    var directRx: UInt64?
    var month: String?
}

/// `ok` (< warning ratio), `warning` or `over` the limit.
enum UsageLevel: String, Sendable, Hashable {
    case ok, warning, over
}

extension CircleUsage {
    /// The Worker's state, or one derived from the ratio for an unknown/missing state.
    var level: UsageLevel {
        if let state, let level = UsageLevel(rawValue: state) { return level }
        guard let fraction else { return .ok }
        if fraction >= 1 { return .over }
        return fraction >= (warningRatio ?? 0.8) ? .warning : .ok
    }

    var effectiveLimit: UInt64? { limitBytes ?? plan?.limitBytes }

    /// Used / limit (from `ratio`, or computed).
    var fraction: Double? {
        if let ratio { return ratio }
        guard let used = usedBytes, let limit = effectiveLimit, limit > 0 else { return nil }
        return Double(used) / Double(limit)
    }

    /// "Free", "Tier 1", "Tier 3".
    var planName: String {
        if let name = plan?.name, !name.isEmpty { return name }
        switch plan?.id {
        case "tier1": return "Tier 1"
        case "tier3": return "Tier 3"
        case "free", nil: return "Free"
        case let other?: return other.capitalized
        }
    }

    /// "8.1 GB of 10 GB this month".
    var summary: String {
        let used = UsageFormat.bytes(usedBytes ?? 0)
        guard let limit = effectiveLimit else { return "\(used) relayed this month" }
        return "\(used) of \(UsageFormat.bytes(limit)) this month"
    }

    /// Relayed sends are being slowed (over the limit with a throttling policy).
    var isThrottled: Bool { level == .over && policy != "warn" && throttleBps != nil }
}

/// Formatting of byte counts and speeds (GB = 10^9 bytes, as in the contract).
enum UsageFormat {
    static func bytes(_ value: UInt64) -> String {
        let formatter = ByteCountFormatter()
        formatter.countStyle = .decimal
        formatter.allowsNonnumericFormatting = false
        return formatter.string(fromByteCount: Int64(clamping: value))
    }

    /// Bytes per second as bits: 125 000 B/s → "1 Mb/s".
    static func speed(bytesPerSecond: UInt64) -> String {
        let bits = Double(bytesPerSecond) * 8
        let (value, unit): (Double, String) = switch bits {
        case 1_000_000_000...: (bits / 1_000_000_000, "Gb/s")
        case 1_000_000...: (bits / 1_000_000, "Mb/s")
        case 1_000...: (bits / 1_000, "kb/s")
        default: (bits, "b/s")
        }
        let rounded = value >= 10 || value == value.rounded() ? String(format: "%.0f", value) : String(format: "%.1f", value)
        return "\(rounded) \(unit)"
    }
}

/// Response of the Worker's `GET /v1/plans`: every plan with its current monthly allowance.
struct PublishedPlans: Decodable, Sendable, Hashable {
    struct Plan: Decodable, Sendable, Hashable {
        var id: String
        var name: String?
        var limitBytes: UInt64?
    }

    var plans: [Plan]

    /// Allowances as shown when the Worker cannot be reached (its defaults).
    static let fallback = PublishedPlans(plans: [
        Plan(id: "free", name: "Free", limitBytes: 10_000_000_000),
        Plan(id: "tier1", name: "Tier 1", limitBytes: 100_000_000_000),
        Plan(id: "tier3", name: "Tier 3", limitBytes: 1_000_000_000_000),
    ])
}

/// Fetches `GET /v1/plans` from Agonso's Worker, at most every few minutes, so the app shows
/// the limits the Worker enforces instead of numbers compiled in.
actor PlansFeed {
    static let shared = PlansFeed()

    private var cached: (plans: PublishedPlans, at: Date)?
    private let maxAge: TimeInterval = 600

    /// The current plans, or `nil` when they cannot be loaded (or the edition has none).
    func load() async -> PublishedPlans? {
        if let cached, Date().timeIntervalSince(cached.at) < maxAge { return cached.plans }
        guard let url = Edition.plansAPI else { return nil }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 10)
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        do {
            let (data, response) = try await URLSession.shared.data(for: request)
            guard (response as? HTTPURLResponse)?.statusCode == 200 else { return cached?.plans }
            let decoder = JSONDecoder()
            decoder.keyDecodingStrategy = .convertFromSnakeCase
            let plans = try decoder.decode(PublishedPlans.self, from: data)
            guard !plans.plans.isEmpty else { return cached?.plans }
            cached = (plans, Date())
            return plans
        } catch {
            return cached?.plans
        }
    }
}
