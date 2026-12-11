import Foundation

/// `Agonso --self-test [--mutate]`: exercises the API client and models against a real
/// daemon without the GUI, then exits (0 = all checks passed).
///
/// * Connects like the app does (launching the daemon if needed, and stopping it
///   afterwards if the test started it).
/// * Decodes every read endpoint, plus offline fixtures for shapes a fresh daemon
///   cannot produce (pairing states, sessions, remote services, forwards, update states,
///   projects, mounts, moves, agent integrations, VS Code and relay usage).
/// * With `--mutate` (use a throwaway `AGONSO_HOME`!) it also exposes and unexposes a
///   service, patches the configuration, restores a workshop file, links a temporary project and
///   shares/unshares a temporary folder.
/// * With `--session-test <adapter>` it starts a real session of that agent CLI in a temporary
///   folder, attaches over the WebSocket (output, resize, input), peeks, stops it and waits for
///   the exit frame.
@MainActor
enum SelfTest {
    static func runAndExit(mutating: Bool, sessionAdapter: String?) -> Never {
        Task { @MainActor in
            let ok = await run(mutating: mutating, sessionAdapter: sessionAdapter)
            exit(ok ? 0 : 1)
        }
        dispatchMain()
    }

    private static var failures = 0

    /// Record a failed check.
    static func fail(_ message: String) {
        failures += 1
        print("FAIL  \(message)")
    }

    @discardableResult
    static func check<T>(_ name: String, _ body: () async throws -> T) async -> T? {
        do {
            let value = try await body()
            print("OK    \(name)")
            return value
        } catch {
            failures += 1
            print("FAIL  \(name): \(error.localizedDescription)")
            return nil
        }
    }

    static func run(mutating: Bool, sessionAdapter: String? = nil) async -> Bool {
        checkFixtures()
        checkFeatureFixtures()
        checkUpdateFixtures()
        checkProjectsFixtures()
        checkIntegrationsFixtures()
        checkUsageFixtures()
        checkAttachProtocol()
        checkChangeDetector()

        let daemon = DaemonManager()
        print("home: \(daemon.home.url.path)")
        print("binary: \(daemon.binaryURL?.path ?? "not found")")
        guard let api = await check("connect", { try await daemon.connect() }) else { return false }
        print("daemon started by self-test: \(daemon.startedByApp)")

        if let status = await check("GET /v1/status", { try await api.status() }) {
            print("      me=\(status.me.name) (\(status.me.slug)) circle=\(status.circle?.name ?? "none") proxy=\(status.proxyPort)")
        }
        if let services = await check("GET /v1/services", { try await api.services() }) {
            print("      local=\(services.local.count) remote=\(services.remote.count) forwards=\(services.forwards.count)")
        }
        if let workshop = await check("GET /v1/workshop", { try await api.workshop() }) {
            print("      dir=\(workshop.dir) entries=\(workshop.entries.count) blocked=\(workshop.blocked.count)")
        }
        if let agents = await check("GET /v1/agents", { try await api.agents() }) {
            for machine in agents.machines {
                let adapters = machine.adapters.map { "\($0.id)[\($0.runtimes.joined(separator: ","))]" }
                print("      \(machine.machine.name): \(adapters.joined(separator: " ")) sessions=\(machine.sessions.count)")
            }
        }
        if let config = await check("GET /v1/config", { try await api.config() }) {
            print("      machine_name=\(config.machineName) allow_remote_agents=\(config.allowRemoteAgents)")
        }
        await check("daemon error body is decoded") {
            do {
                _ = try await api.pairing(id: "does-not-exist")
                throw APIError.decoding(path: "pairing", detail: "expected an error")
            } catch let APIError.daemon(status, message) {
                print("      HTTP \(status): \(message)")
            }
        }

        await checkFeatureEndpoints(api)
        await checkUpdateEndpoints(api)
        await checkProjectsEndpoints(api)
        await checkIntegrationsEndpoints(api)
        await checkUsageEndpoints(api)
        if mutating { await runMutations(api) }
        if let sessionAdapter { await runSessionTest(api, adapter: sessionAdapter) }

        if daemon.startedByApp {
            await daemon.shutdownIfOwned()
            print("stopped the daemon started by the self-test")
        }
        print(failures == 0 ? "SELF-TEST PASSED" : "SELF-TEST FAILED (\(failures))")
        return failures == 0
    }

    private static func runMutations(_ api: APIClient) async {
        guard let status = try? await api.status() else { return }
        await check("POST /v1/services (restricted)") {
            let service = try await api.expose(ExposeRequest(name: "selftest", port: 65000, host: nil, protocol: "http",
                                                             description: "self-test", allow: [status.me.id]))
            guard service.visibility == .machines([status.me.id]), service.protocolName == "http" else {
                throw APIError.decoding(path: "/v1/services", detail: "unexpected \(service)")
            }
        }
        await check("GET /v1/services lists it") {
            let services = try await api.services()
            guard services.local.contains(where: { $0.name == "selftest" }) else {
                throw APIError.decoding(path: "/v1/services", detail: "selftest missing")
            }
        }
        await check("DELETE /v1/services/selftest") { try await api.unexpose("selftest") }
        await check("PATCH /v1/config") {
            let before = try await api.config()
            let after = try await api.patchConfig(ConfigPatch(allowRemoteAgents: !before.allowRemoteAgents))
            guard after.allowRemoteAgents != before.allowRemoteAgents else {
                throw APIError.decoding(path: "/v1/config", detail: "value not changed")
            }
            _ = try await api.patchConfig(ConfigPatch(allowRemoteAgents: before.allowRemoteAgents))
        }
        await check("POST /v1/workshop/sync") { _ = try await api.syncWorkshop() }
        await checkWorkshopHistoryAndLink(api)
        await checkProjectMutations(api)
        await checkIntegrationMutations(api)
    }

    /// Decodes JSON in the exact shapes serde produces for types a fresh daemon rarely returns.
    private static func checkFixtures() {
        let id = String(repeating: "ab", count: 32)
        let machine = """
        {"id":"\(id)","name":"Studio","slug":"studio","is_self":false,"is_controller":false,"online":true,
         "last_seen":1700000000,"platform":"macos","version":"0.1.0","connection":"direct","last_error":null}
        """
        let session = """
        {"id":"1a2b3c4d","adapter":"claude-code","adapter_name":"Claude Code","runtime":"native","cwd":"/Users/x",
         "title":"Claude Code · x","started_at":1700000000,"started_by":"\(id)","status":{"state":"exited","code":null},"viewers":1}
        """
        let fixtures: [(String, String, (Data) throws -> Void)] = [
            ("pairing showing_code", #"{"id":"j1","role":"host","state":"showing_code","code":"482193-amber-tiger","expires_at":1700000600}"#, { data in
                let job = try decode(PairingJob.self, data)
                guard case .showingCode("482193-amber-tiger", 1700000600) = job.state else { throw fixtureError(job) }
            }),
            ("pairing awaiting_confirmation", #"{"id":"j2","role":"guest","state":"awaiting_confirmation","request":{"id":"\#(id)","name":"Air","platform":"macos","version":"0.1.0","addr":{"id":"x","addrs":[]}}}"#, { data in
                let job = try decode(PairingJob.self, data)
                guard case let .awaitingConfirmation(request) = job.state, request.name == "Air" else { throw fixtureError(job) }
            }),
            ("pairing done", #"{"id":"j3","role":"guest","state":"done","circle_name":"Home","machine_name":"Air"}"#, { data in
                let job = try decode(PairingJob.self, data)
                guard case .done("Home", "Air") = job.state else { throw fixtureError(job) }
            }),
            ("pairing failed", #"{"id":"j4","role":"host","state":"failed","error":"expired"}"#, { data in
                let job = try decode(PairingJob.self, data)
                guard case .failed("expired") = job.state else { throw fixtureError(job) }
            }),
            ("pairing cancelled", #"{"id":"j5","role":"host","state":"cancelled"}"#, { data in
                let job = try decode(PairingJob.self, data)
                guard case .cancelled = job.state else { throw fixtureError(job) }
            }),
            ("services with remote + forward", """
            {"local":[{"name":"web","host":"127.0.0.1","port":3000,"visibility":{"type":"machines","ids":["\(id)"]},"provider":"manual","protocol":"http","description":null}],
             "remote":[{"machine":\(machine),"services":[{"name":"llm","host":"127.0.0.1","port":1234,"visibility":{"type":"circle"},"provider":"manual","protocol":"openai"}]}],
             "forwards":[{"machine":\(machine),"service":"llm","local_port":40001,"url":"127.0.0.1:40001"}],"proxy_port":7780}
            """, { data in
                let services = try decode(ServicesSnapshot.self, data)
                guard services.local.first?.visibility == .machines([id]),
                      services.remote.first?.services.first?.serviceProtocol.isWeb == true,
                      services.forwards.first?.localPort == 40001 else { throw fixtureError(services) }
            }),
            ("agents with session", """
            {"machines":[{"machine":\(machine),"accepts_remote_agents":true,
              "adapters":[{"id":"claude-code","name":"Claude Code","program":"claude","path":null,"installed":true,"runtimes":["native","container"]},
                          {"id":"codex","name":"Codex","program":"codex","path":null,"installed":false,"runtimes":[]}],
              "sessions":[\(session)]}]}
            """, { data in
                let agents = try decode(AgentsSnapshot.self, data)
                guard let m = agents.machines.first, m.availableAdapters.count == 1,
                      m.sessions.first?.status == .exited(code: nil) else { throw fixtureError(agents) }
            }),
            ("workshop entries", """
            {"dir":"/tmp/w","digest":"d","entries":[{"path":"bin/x.sh","size":10,"version":2,"author":"\(id)","exec":true,"updated":1700000000,"trusted":false,"needs_approval":true,"author_name":"Studio"}],
             "blocked":[{"path":".env","reason":"looks like a secret"}]}
            """, { data in
                let workshop = try decode(WorkshopSnapshot.self, data)
                guard workshop.entries.first?.needsApproval == true, workshop.blocked.count == 1 else { throw fixtureError(workshop) }
            }),
        ]
        for (name, json, verify) in fixtures {
            do {
                try verify(Data(json.utf8))
                print("OK    fixture: \(name)")
            } catch {
                failures += 1
                print("FAIL  fixture: \(name): \(APIClient.describe(error))")
            }
        }

        // Requests must serialize to the field names serde expects.
        let request = StartAgentRequest(machine: nil, adapter: "codex", runtime: "native", cwd: "~", cols: 80)
        let json = (try? APIClient.encoder().encode(request)).map { String(decoding: $0, as: UTF8.self) } ?? ""
        if json.contains("\"cols\":80") && json.contains("\"args\":[]") && !json.contains("machine") {
            print("OK    encode StartAgentRequest \(json)")
        } else {
            failures += 1
            print("FAIL  encode StartAgentRequest \(json)")
        }
        let forward = (try? APIClient.encoder().encode(ForwardRequest(machine: "m", service: "s", localPort: 9000)))
            .map { String(decoding: $0, as: UTF8.self) } ?? ""
        if forward.contains("\"local_port\":9000") {
            print("OK    encode ForwardRequest \(forward)")
        } else {
            failures += 1
            print("FAIL  encode ForwardRequest \(forward)")
        }
    }

    static func decode<T: Decodable>(_ type: T.Type, _ data: Data) throws -> T {
        try APIClient.decoder().decode(type, from: data)
    }

    static func fixtureError(_ value: Any) -> Error {
        APIError.decoding(path: "fixture", detail: "unexpected value \(value)")
    }
}
