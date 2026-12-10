import Foundation

/// Self-test checks for agent integrations and opening VS Code: decoding of the new models (and
/// of the older status/config shapes without the new fields), request encoding and the routes,
/// which older daemons answer with HTTP 404 (see `SelfTest`).
extension SelfTest {
    /// `GET /v1/integrations` and safe error paths of the POST routes against the running daemon.
    /// Nothing here changes an agent's configuration: the POSTs name an unknown agent or machine.
    static func checkIntegrationsEndpoints(_ api: APIClient) async {
        let supported = await check("GET /v1/integrations (or not supported by this daemon)") { () -> Bool in
            do {
                let integrations = try await api.integrations()
                for item in integrations {
                    print("      \(item.id): detected=\(item.detected) enabled=\(item.enabled) state=\(item.state)")
                }
                return true
            } catch APIError.http(404) {
                print("      not supported (HTTP 404)")
            } catch let APIError.daemon(404, message) {
                print("      not supported: \(message)")
            }
            return false
        }
        if supported == true {
            await check("POST /v1/integrations (unknown agent → daemon error, nothing changed)") {
                do {
                    let list = try await api.setIntegration(IntegrationRequest(id: "selftest-no-such-agent", connect: false))
                    throw APIError.decoding(path: "/v1/integrations", detail: "expected an error, got \(list.count) items")
                } catch let APIError.daemon(status, message) {
                    print("      HTTP \(status): \(message)")
                }
            }
        }
        // Goes through the long-timeout client; an unknown machine fails before anything starts.
        await check("POST /v1/vscode/open (unknown machine → daemon error, or not supported)") {
            do {
                let opened = try await api.openVSCode(machine: "selftest-no-such-machine", path: "/tmp")
                throw APIError.decoding(path: "/v1/vscode/open", detail: "expected an error, got \(opened)")
            } catch let APIError.daemon(status, message) {
                print("      HTTP \(status): \(message)")
            } catch APIError.http(404) {
                guard supported != true else { throw APIError.http(status: 404) }
                print("      not supported (HTTP 404)")
            }
        }
        if let status = try? await api.status() {
            print("      integrate_agents=\(status.integrateAgents.map(String.init) ?? "n/a (older daemon)")")
        }
    }

    /// With `--mutate`: flip `integrate_agents` in the configuration and restore it. A PATCH only
    /// stores the setting (connecting or disconnecting agents is `POST /v1/integrations`).
    static func checkIntegrationMutations(_ api: APIClient) async {
        guard let before = try? await api.config(), let value = before.integrateAgents else {
            print("      integrations not supported by this daemon; skipping integration mutations")
            return
        }
        await check("PATCH /v1/config integrate_agents + integrations_disabled (restored)") {
            let disabled = before.integrationsDisabled ?? []
            let after = try await api.patchConfig(ConfigPatch(integrateAgents: !value,
                                                              integrationsDisabled: disabled + ["selftest-agent"]))
            let restored = try await api.patchConfig(ConfigPatch(integrateAgents: value, integrationsDisabled: disabled))
            guard after.integrateAgents == !value, after.integrationsDisabled?.contains("selftest-agent") == true else {
                throw APIError.decoding(path: "/v1/config", detail: "not changed: \(after)")
            }
            guard restored.integrateAgents == value, restored.integrationsDisabled == disabled else {
                throw APIError.decoding(path: "/v1/config", detail: "not restored: \(restored)")
            }
        }
    }

    // MARK: Offline checks

    static func checkIntegrationsFixtures() {
        let studio = String(repeating: "ab", count: 32)
        let studioJSON = """
        {"id":"\(studio)","name":"Mac Studio","slug":"mac-studio","is_self":false,"is_controller":false,"online":true,
         "last_seen":null,"platform":"macos","version":"0.6.0","connection":"direct","last_error":null}
        """
        let fixtures: [(String, String, (Data) throws -> Void)] = [
            ("integrations: every state, unsupported with reason, unknown state", """
            [{"id":"claude-code","name":"Claude Code","detected":true,"enabled":true,"state":"connected",
              "config_path":"/Users/x/.claude.json","instructions_file":"/Users/x/.claude/CLAUDE.md"},
             {"id":"codex","name":"Codex","detected":true,"enabled":true,"state":"not_connected",
              "config_path":"/Users/x/.codex/config.toml","instructions_file":null},
             {"id":"cursor","name":"Cursor","detected":true,"enabled":false,"state":"manual","config_path":"/Users/x/.cursor/mcp.json"},
             {"id":"vscode","name":"VS Code","detected":false,"enabled":true,"state":"unsupported",
              "reason":"the configuration has comments","config_path":"/Users/x/Library/Application Support/Code/User/mcp.json"},
             {"id":"future","name":"Future","detected":true,"enabled":true,"state":"pending","config_path":"/f"}]
            """, { data in
                let list = try decode([AgentIntegration].self, data)
                guard list.count == 5, list[0].state == .connected, list[0].instructionsFile == "/Users/x/.claude/CLAUDE.md",
                      list[1].state == .notConnected, list[1].instructionsFile == nil, list[1].isSwitchable,
                      list[2].state == .manual, !list[2].enabled, !list[2].isSwitchable,
                      list[3].state == .unsupported(reason: "the configuration has comments"), !list[3].detected,
                      list[3].configPath.hasSuffix("Code/User/mcp.json"),
                      list[4].state == .unknown("pending"), !list[4].isSwitchable else { throw fixtureError(list) }
            }),
            ("integration: minimal shape (optional fields missing)", #"{"id":"opencode","state":"unsupported"}"#, { data in
                let item = try decode(AgentIntegration.self, data)
                guard item.name == "opencode", !item.detected, !item.enabled, item.configPath.isEmpty,
                      item.state == .unsupported(reason: "") else { throw fixtureError(item) }
            }),
            ("VS Code opened on another Mac (browser URL)", """
            {"url":"http://127.0.0.1:40123/?tkn=abc&folder=%2FUsers%2Fy%2Fshop","local_port":40123,
             "machine":\(studioJSON),"path":"/Users/y/shop"}
            """, { data in
                let opened = try decode(VSCodeOpened.self, data)
                guard opened.localPort == 40123, opened.machine.name == "Mac Studio", opened.path == "/Users/y/shop",
                      opened.browserURL?.port == 40123 else { throw fixtureError(opened) }
            }),
            ("VS Code opened on this Mac (no local port)", """
            {"url":"vscode://file/Users/x/shop","local_port":null,"machine":\(studioJSON),"path":"/Users/x/shop"}
            """, { data in
                let opened = try decode(VSCodeOpened.self, data)
                guard opened.localPort == nil, opened.browserURL == nil else { throw fixtureError(opened) }
            }),
            ("VS Code opened without the local_port key", """
            {"url":"vscode://file/Users/x/shop","machine":\(studioJSON),"path":"/Users/x/shop"}
            """, { data in
                let opened = try decode(VSCodeOpened.self, data)
                guard opened.localPort == nil, opened.browserURL == nil else { throw fixtureError(opened) }
            }),
            ("status with integrate_agents", integrationsStatusJSON(#","integrate_agents":false"#), { data in
                let s = try decode(DaemonStatus.self, data)
                guard s.integrateAgents == false else { throw fixtureError(s) }
            }),
            ("status without integrate_agents (older daemon)", integrationsStatusJSON(""), { data in
                let s = try decode(DaemonStatus.self, data)
                guard s.integrateAgents == nil else { throw fixtureError(s) }
            }),
            ("config with integration fields", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":true,
             "integrate_agents":true,"integrations_disabled":["cursor"]}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.integrateAgents == true, c.integrationsDisabled == ["cursor"] else { throw fixtureError(c) }
            }),
            ("config without integration fields (older daemon)", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":false}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.integrateAgents == nil, c.integrationsDisabled == nil else { throw fixtureError(c) }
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
        checkIntegrationRequestEncoding()
    }

    /// Requests must serialize to the field names serde expects, omitting unset options.
    private static func checkIntegrationRequestEncoding() {
        func encoded(_ value: some Encodable) -> String {
            (try? APIClient.encoder().encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
        }
        let all = encoded(IntegrationRequest(id: nil, connect: true))
        integrationsExpect(all == #"{"connect":true}"#, "encode IntegrationRequest (all) \(all)")
        let one = encoded(IntegrationRequest(id: "codex", connect: false))
        integrationsExpect(one.contains(#""id":"codex""#) && one.contains(#""connect":false"#),
                           "encode IntegrationRequest (one agent) \(one)")
        let open = encoded(VSCodeOpenRequest(machine: "mac-studio", path: "/Users/y/shop"))
        integrationsExpect(open.contains(#""machine":"mac-studio""#) && open.contains(#""path":"\/Users\/y\/shop""#),
                           "encode VSCodeOpenRequest \(open)")
        let patch = encoded(ConfigPatch(integrateAgents: false, integrationsDisabled: ["cursor"]))
        integrationsExpect(patch.contains(#""integrate_agents":false"#) && patch.contains(#""integrations_disabled":["cursor"]"#)
                           && !patch.contains("machine_name"), "encode ConfigPatch integration fields \(patch)")
    }

    private static func integrationsStatusJSON(_ extra: String) -> String {
        let id = String(repeating: "ef", count: 32)
        return """
        {"version":"0.6.0","me":{"id":"\(id)","name":"Air","slug":"air","is_self":true,"is_controller":true,"online":true,
         "last_seen":null,"platform":"macos","version":"0.6.0","connection":null,"last_error":null},"circle":null,
         "rendezvous_url":"https://rendezvous.example.com","workshop_dir":"/tmp/w","proxy_port":7780,"allow_remote_agents":false\(extra)}
        """
    }

    private static func integrationsExpect(_ condition: Bool, _ name: String) {
        if condition { print("OK    \(name)") } else { fail(name) }
    }
}
