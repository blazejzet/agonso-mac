import Foundation

/// Self-test checks for automatic updates: `UpdateStatus` decoding (standalone and inside
/// `DaemonStatus`, with and without `update`), request encoding, the restart marker and the
/// app relaunch detection (see `SelfTest`).
extension SelfTest {
    /// `GET /v1/update` against the running daemon; older daemons without the route are reported, not failed.
    static func checkUpdateEndpoints(_ api: APIClient) async {
        await check("GET /v1/update (or not supported by this daemon)") {
            do {
                let update = try await api.update()
                print("      current=\(update.currentVersion) channel=\(update.channel) install=\(update.install.kind) "
                      + "state=\(update.state) latest=\(update.latest?.version ?? "none") — \(update.summary)")
            } catch APIError.http(404) {
                print("      not supported (HTTP 404)")
            } catch let APIError.daemon(404, message) {
                print("      not supported: \(message)")
            }
        }
        if let status = try? await api.status() {
            print("      status.update=\(status.update.map { "\($0.state)" } ?? "absent")")
        }
    }

    // MARK: Offline checks

    static func checkUpdateFixtures() {
        let id = String(repeating: "ef", count: 32)
        let machine = """
        {"id":"\(id)","name":"Air","slug":"air","is_self":true,"is_controller":true,"online":true,
         "last_seen":null,"platform":"macos","version":"0.3.0","connection":null,"last_error":null}
        """
        let statusFields = """
        "version":"0.3.0","me":\(machine),"circle":null,"rendezvous_url":"https://rendezvous.example.com",
        "workshop_dir":"/tmp/w","proxy_port":7780,"allow_remote_agents":false,"relay_url":null,"models_port":7781
        """
        let update = """
        {"current_version":"0.3.0","channel":"stable","enabled":true,"auto_update":true,
         "feed_url":"https://updates.example.com/stable.json","download_page":"https://example.com/download",
         "install":{"kind":"app","path":"/Applications/Agonso.app","can_install":true,"reason":null},
         "state":{"state":"available"},
         "latest":{"version":"0.3.1","released_at":1764000000,"notes":"## Fixes\\n- faster pairing","notes_url":null},
         "last_checked":1764000000,"restart_pending":false,"running_sessions":0}
        """
        func updateJSON(state: String, restartPending: Bool = false, sessions: Int = 0, latest: Bool = true) -> String {
            """
            {"current_version":"0.3.0","channel":"beta","enabled":true,"auto_update":false,"feed_url":"f","download_page":"d",
             "install":{"kind":"homebrew","path":null,"can_install":false,"reason":"installed with Homebrew — run `brew upgrade agonso`"},
             "state":\(state),"latest":\(latest ? #"{"version":"0.3.1","released_at":null,"notes":null,"notes_url":null}"# : "null"),
             "last_checked":null,"restart_pending":\(restartPending),"running_sessions":\(sessions)}
            """
        }

        let fixtures: [(String, String, (Data) throws -> Void)] = [
            ("status without update (older daemon)", "{\(statusFields)}", { data in
                let status = try decode(DaemonStatus.self, data)
                guard status.update == nil, status.modelsPort == 7781 else { throw fixtureError(status) }
            }),
            ("status with update", "{\(statusFields),\"update\":\(update)}", { data in
                let status = try decode(DaemonStatus.self, data)
                guard let u = status.update, u.state == .available, u.latest?.version == "0.3.1", u.autoUpdate,
                      u.install.knownKind == .app, u.install.canInstall, u.installsAutomatically, u.canOfferInstall,
                      u.summary == "Agonso 0.3.1 is available" else { throw fixtureError(status) }
            }),
            ("status with update: null", "{\(statusFields),\"update\":null}", { data in
                let status = try decode(DaemonStatus.self, data)
                guard status.update == nil else { throw fixtureError(status) }
            }),
            ("status with an undecodable update keeps working", "{\(statusFields),\"update\":{\"current_version\":3}}", { data in
                let status = try decode(DaemonStatus.self, data)
                guard status.update == nil, status.me.name == "Air" else { throw fixtureError(status) }
            }),
            ("update downloading (unknown total)", updateJSON(state: #"{"state":"downloading","received":1048576,"total":null}"#), { data in
                let u = try decode(UpdateStatus.self, data)
                guard u.state == .downloading(received: 1_048_576, total: nil), u.state.progress == nil,
                      u.install.knownKind == .homebrew, !u.canOfferInstall, u.isBusy else { throw fixtureError(u) }
            }),
            ("update downloading 42%", updateJSON(state: #"{"state":"downloading","received":42,"total":100}"#), { data in
                let u = try decode(UpdateStatus.self, data)
                guard u.summary == "Downloading 0.3.1… 42%" else { throw fixtureError(u.summary) }
            }),
            ("update installed, restart pending with sessions",
             updateJSON(state: #"{"state":"installed","version":"0.3.1"}"#, restartPending: true, sessions: 2), { data in
                let u = try decode(UpdateStatus.self, data)
                guard u.installedVersion == "0.3.1",
                      u.summary == "0.3.1 installed — finishes when the 2 running sessions end" else { throw fixtureError(u.summary) }
            }),
            ("update failed (retry offered)", updateJSON(state: #"{"state":"failed","error":"signature mismatch"}"#), { data in
                let u = try decode(UpdateStatus.self, data)
                guard u.state == .failed(error: "signature mismatch"), u.canOfferInstall,
                      u.summary == "Update failed: signature mismatch" else { throw fixtureError(u) }
            }),
            ("update up to date, never checked", updateJSON(state: #"{"state":"up_to_date"}"#, latest: false), { data in
                let u = try decode(UpdateStatus.self, data)
                guard u.state == .upToDate, u.latest == nil, !u.hasNewerRelease, !u.canOfferInstall else { throw fixtureError(u) }
            }),
            ("update unknown state", updateJSON(state: #"{"state":"verifying","step":2}"#), { data in
                let u = try decode(UpdateStatus.self, data)
                guard u.state == .unknown("verifying") else { throw fixtureError(u) }
            }),
            ("update state round trip", #"{"state":"downloading","received":5,"total":10}"#, { data in
                let state = try decode(UpdateState.self, data)
                let again = try decode(UpdateState.self, APIClient.encoder().encode(state))
                guard again == state else { throw fixtureError(again) }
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

        func encoded(_ value: some Encodable) -> String {
            (try? APIClient.encoder().encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
        }
        let patch = encoded(ConfigPatch(autoUpdate: false, updateChannel: "beta"))
        updateExpect(patch.contains("\"auto_update\":false") && patch.contains("\"update_channel\":\"beta\"")
                     && !patch.contains("machine_name"), "encode ConfigPatch update fields \(patch)")
        let restart = encoded(UpdateRestartRequest(force: true))
        updateExpect(restart == #"{"force":true}"#, "encode UpdateRestartRequest \(restart)")

        checkRestartMarker()
        checkRelaunchDetection()
    }

    /// `restart.marker` age from its contents, and absence.
    private static func checkRestartMarker() {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("agonso-selftest-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: dir) }
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let home = AgonsoHome(url: dir, isOverridden: true)
        let none = home.restartMarkerAge()
        let now = Date(timeIntervalSince1970: 1_764_000_010)
        try? Data("1764000000\n".utf8).write(to: home.restartMarker)
        let age = home.restartMarkerAge(now: now)
        updateExpect(none == nil && age == 10, "restart marker age \(String(describing: age))")
    }

    /// A bundle whose Info.plist changes version on disk is detected as updated.
    private static func checkRelaunchDetection() {
        let fm = FileManager.default
        let app = fm.temporaryDirectory.appendingPathComponent("agonso-selftest-\(UUID().uuidString)/Test.app")
        defer { try? fm.removeItem(at: app.deletingLastPathComponent()) }
        let contents = app.appendingPathComponent("Contents")
        try? fm.createDirectory(at: contents, withIntermediateDirectories: true)
        func writePlist(_ version: String) {
            let plist: [String: Any] = ["CFBundleIdentifier": "com.simplito.agonso.selftest",
                                        "CFBundleShortVersionString": version, "CFBundlePackageType": "APPL"]
            let data = try? PropertyListSerialization.data(fromPropertyList: plist, format: .xml, options: 0)
            try? data?.write(to: contents.appendingPathComponent("Info.plist"))
        }
        writePlist("0.3.0")
        guard let bundle = Bundle(url: app) else {
            fail("relaunch detection: could not open the test bundle")
            return
        }
        let relauncher = AppRelauncher(bundle: bundle)
        let before = relauncher.updatedVersionOnDisk
        writePlist("0.3.1")
        let after = relauncher.updatedVersionOnDisk
        updateExpect(relauncher.runningVersion == "0.3.0" && before == nil && after == "0.3.1",
                     "relaunch detection \(String(describing: relauncher.runningVersion)) → \(String(describing: after))")
        let unbundled = AppRelauncher(bundle: Bundle(url: fm.temporaryDirectory) ?? .main)
        updateExpect(unbundled.bundleURL == nil && unbundled.updatedVersionOnDisk == nil,
                     "relaunch detection ignores non-.app bundles")
    }

    private static func updateExpect(_ condition: Bool, _ name: String) {
        if condition { print("OK    \(name)") } else { fail(name) }
    }
}
