import Foundation

/// Self-test checks for relay usage (`/v1/usage`) and the `vscode_extension_auto` setting:
/// tolerant decoding of full, partial and older shapes, request encoding and the read route,
/// which older daemons answer with HTTP 404 (see `SelfTest`).
extension SelfTest {
    /// A circle over its Free limit with the default throttle (also used by the panel renderer).
    static let usageOverJSON = """
    {"circle":"3f0c0000000000000000000000000000",
     "status":{"circle":"3f0c0000000000000000000000000000","month":"2026-12",
       "plan":{"id":"free","name":"Free","limit_bytes":10000000000,"expires_at":null,"source":"none",
               "product_id":null,"will_renew":null},
       "used_bytes":10412000000,"limit_bytes":10000000000,"ratio":1.0412,"state":"over","policy":"throttle",
       "throttle_bps":125000,"warning_ratio":0.8,"reset_at":1798761600,
       "machines":[{"machine":"a1b2","name":"Mac Studio","platform":"macos","relay_tx":8100000000,"last_seen":1796907528},
                   {"machine":"c3d4","name":"MacBook Air","platform":"macos","relay_tx":2012000000,"last_seen":1796907000},
                   {"machine":"e5f6","name":"iPhone","platform":"ios","relay_tx":300000000,"last_seen":1796900000}]},
     "this_machine":{"relay_tx":2012000000,"relay_rx":1500000000,"direct_tx":55000000000,"direct_rx":44000000000,
                     "month":"2026-12"},
     "throttled":true,"updated_at":1796907528,"error":null,
     "notice":{"key":"2026-12:over","threshold":"over","month":"2026-12","used_bytes":10412000000,
               "limit_bytes":10000000000,"ratio":1.0412,"at":1796900000}}
    """

    static func checkUsageFixtures() {
        let fixtures: [(String, String, (Data) throws -> Void)] = [
            ("usage: over the limit, throttled", usageOverJSON, { data in
                let u = try decode(UsageSnapshot.self, data)
                guard let s = u.status, s.level == .over, s.isThrottled, s.planName == "Free",
                      s.machines?.count == 3, u.thisMachine?.directRx == 44_000_000_000, u.throttled == true,
                      u.notice?.key == "2026-12:over", u.notice?.threshold == "over",
                      s.summary == "10.41 GB of 10 GB this month" || s.summary.hasSuffix("of 10 GB this month")
                else { throw fixtureError(u) }
            }),
            ("usage: warning, tier 1, no state (derived from ratio)", """
            {"status":{"plan":{"id":"tier1"},"used_bytes":81234567890,"limit_bytes":100000000000,"ratio":0.8123},
             "updated_at":null,"error":"rendezvous unreachable"}
            """, { data in
                let u = try decode(UsageSnapshot.self, data)
                guard let s = u.status, s.level == .warning, s.planName == "Tier 1", !s.isThrottled,
                      u.error == "rendezvous unreachable" else { throw fixtureError(u) }
            }),
            ("usage: never reported (status null)", """
            {"circle":null,"status":null,"this_machine":{"relay_tx":0,"relay_rx":0,"direct_tx":0,"direct_rx":0,"month":"2026-12"},
             "throttled":false,"updated_at":null,"error":"relay usage report failed","notice":null}
            """, { data in
                let u = try decode(UsageSnapshot.self, data)
                guard u.status == nil, u.throttled == false, u.updatedAt == nil, u.notice == nil,
                      u.error == "relay usage report failed", u.thisMachine?.month == "2026-12" else { throw fixtureError(u) }
            }),
            ("usage: empty object", "{}", { data in
                let u = try decode(UsageSnapshot.self, data)
                guard u.status == nil, u.circle == nil else { throw fixtureError(u) }
            }),
            ("usage: over with policy warn is not throttled", """
            {"status":{"state":"over","policy":"warn","throttle_bps":null,"used_bytes":11000000000,"limit_bytes":10000000000}}
            """, { data in
                let s = try decode(UsageSnapshot.self, data).status
                guard s?.level == .over, s?.isThrottled == false, s?.fraction ?? 0 > 1 else { throw fixtureError(s as Any) }
            }),
            ("config: vscode_extension_auto missing (older daemon)", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":false}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.vscodeExtensionAuto == .unsupported else { throw fixtureError(c) }
            }),
            ("config: vscode_extension_auto null (ask)", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":false,"vscode_extension_auto":null}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.vscodeExtensionAuto == .unset else { throw fixtureError(c) }
            }),
            ("config: vscode_extension_auto true", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":false,"vscode_extension_auto":true}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.vscodeExtensionAuto == .value(true) else { throw fixtureError(c) }
            }),
        ]
        for (name, json, verify) in fixtures {
            do {
                try verify(Data(json.utf8))
                print("OK    fixture: \(name)")
            } catch {
                fail("fixture: \(name): \(APIClient.describe(error))")
            }
        }
        let patch = (try? APIClient.encoder().encode(ConfigPatch(vscodeExtensionAuto: false)))
            .map { String(decoding: $0, as: UTF8.self) } ?? ""
        usageExpect(patch == #"{"vscode_extension_auto":false}"#, "encode ConfigPatch vscode_extension_auto \(patch)")
        usageExpect(UsageFormat.speed(bytesPerSecond: 125_000) == "1 Mb/s", "throttle speed 125000 B/s = 1 Mb/s")
        usageExpect(UsageFormat.speed(bytesPerSecond: 62_500) == "500 kb/s", "throttle speed 62500 B/s = 500 kb/s")
        usageExpect(UsageFormat.bytes(10_000_000_000) == "10 GB", "10^10 bytes = 10 GB (\(UsageFormat.bytes(10_000_000_000)))")
        let plansJSON = #"{"plans":[{"id":"free","name":"Free","rank":0,"limit_bytes":2000000000,"products":[]},{"id":"tier3","name":"Tier 3","rank":3,"limit_bytes":200000000000,"products":[{"id":"x","price_eur":9.99,"period_months":1}]}],"over_limit_policy":"throttle","throttle_bps":125000,"warning_ratio":0.8}"#
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        let published = try? decoder.decode(PublishedPlans.self, from: Data(plansJSON.utf8))
        usageExpect(published?.plans.map(\.id) == ["free", "tier3"] && published?.plans.last?.limitBytes == 200_000_000_000,
                    "decode GET /v1/plans")
    }

    /// `GET /v1/usage` against the running daemon (read only; the refresh POST reports to the Worker).
    static func checkUsageEndpoints(_ api: APIClient) async {
        await check("GET /v1/usage (or not supported by this daemon)") {
            do {
                let usage = try await api.usage()
                let status = usage.status
                print("      plan=\(status?.planName ?? "n/a") \(status?.summary ?? "not reported") "
                      + "state=\(status.map { $0.level.rawValue } ?? "n/a") error=\(usage.error ?? "none")")
            } catch APIError.http(404) {
                print("      not supported (HTTP 404)")
            } catch let APIError.daemon(404, message) {
                print("      not supported: \(message)")
            }
        }
        if let config = try? await api.config() {
            print("      vscode_extension_auto=\(config.vscodeExtensionAuto)")
        }
    }

    private static func usageExpect(_ condition: Bool, _ name: String) {
        if condition { print("OK    \(name)") } else { fail(name) }
    }
}
