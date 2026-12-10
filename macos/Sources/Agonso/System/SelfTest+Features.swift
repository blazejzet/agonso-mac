import Foundation

/// Self-test checks for models, desktops, diagnostics, peeking, workshop history/linking,
/// the attach protocol and change detection (see `SelfTest`).
extension SelfTest {
    static func checkFeatureEndpoints(_ api: APIClient) async {
        if let models = await check("GET /v1/models", { try await api.models() }) {
            print("      gateway=\(models.gatewayUrl ?? "disabled") servers=\(models.servers.count) models=\(models.models.count)")
        }
        if let candidates = await check("GET /v1/services/candidates", { try await api.serviceCandidates() }) {
            print("      candidates=\(candidates.map { "\($0.name)[\($0.provider)/\($0.protocolName)]" }.joined(separator: " "))")
        }
        if let desktop = await check("GET /v1/desktop", { try await api.desktop() }) {
            print("      screen_sharing_enabled=\(desktop.screenSharingEnabled) shared=\(desktop.shared)")
        }
        if let report = await check("GET /v1/doctor", { try await api.doctor() }) {
            for item in report.checks { print("      [\(item.status)] \(item.name): \(item.detail)") }
        }
        if let status = try? await api.status() {
            print("      relay_url=\(status.relayUrl ?? "none") models_port=\(status.modelsPort.map(String.init) ?? "n/a")")
        }
        if let approvals = await check("GET /v1/approvals", { try await api.approvals() }) {
            print("      items=\(approvals.items.map { "\($0.path)@\($0.machine.slug)[\($0.canApprove ? "can" : "cannot") approve]" })")
        }
        await check("GET /v1/approvals/content (unknown file → daemon error)") {
            do {
                let content = try await api.approvalContent(path: "no-such-file.sh", on: "self")
                print("      text=\(content.text.count) chars truncated=\(content.truncated)")
            } catch let APIError.daemon(_, message) {
                print("      HTTP 400: \(message)")
            }
        }
        await check("GET /v1/workshop/history (unknown file)") {
            let history = try await api.workshopHistory(path: "no such/file.txt")
            print("      entries=\(history.count)")
        }
        if let agents = try? await api.agents() {
            for machine in agents.machines where machine.machine.isSelf {
                for session in machine.sessions where session.status.isRunning {
                    await check("GET peek \(session.id)") {
                        let peek = try await api.peekSession(machine: machine.machine.id, session: session.id, bytes: 512)
                        print("      \(peek.text.count) chars")
                    }
                }
            }
        }
    }

    /// Writes a workshop file twice (so there is history), restores it and links a temporary project.
    static func checkWorkshopHistoryAndLink(_ api: APIClient) async {
        guard let workshop = try? await api.workshop() else { return }
        let path = "selftest/history.txt"
        let file = URL(fileURLWithPath: workshop.dir).appendingPathComponent(path)
        await check("workshop history + restore") {
            try FileManager.default.createDirectory(at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
            try Data("version 1\n".utf8).write(to: file)
            _ = try await api.syncWorkshop()
            try await Task.sleep(for: .milliseconds(1100)) // distinct mtimes
            try Data("version 2\n".utf8).write(to: file)
            _ = try await api.syncWorkshop()
            let history = try await api.workshopHistory(path: path)
            print("      history entries=\(history.map { "\($0.label)@\($0.savedAt)" })")
            // Newest first; the oldest entry is "version 1".
            guard let oldest = history.last, history.count >= 2 else {
                throw APIError.decoding(path: "/v1/workshop/history", detail: "expected 2 versions, got \(history.count)")
            }
            try await api.restoreWorkshopFile(path: path, id: oldest.id)
            let content = ((try? String(contentsOf: file, encoding: .utf8)) ?? "").trimmingCharacters(in: .whitespacesAndNewlines)
            print("      after restoring \(oldest.label): \(content)")
            guard content == "version 1" else {
                throw APIError.decoding(path: "/v1/workshop/restore", detail: "content is '\(content)'")
            }
        }
        await check("POST /v1/workshop/link (temporary project, not global)") {
            let project = FileManager.default.temporaryDirectory.appendingPathComponent("agonso-selftest-\(UUID().uuidString)")
            try FileManager.default.createDirectory(at: project, withIntermediateDirectories: true)
            defer { try? FileManager.default.removeItem(at: project) }
            let result = try await api.linkWorkshop(projectDir: project.path, global: false)
            print("      files=\(result.files.map { ($0 as NSString).lastPathComponent }) mcp_hint=\(result.mcpHint)")
            guard !result.files.isEmpty else { throw APIError.decoding(path: "/v1/workshop/link", detail: "no files updated") }
        }
    }

    /// Start a real session, attach over the WebSocket, peek, then stop it.
    static func runSessionTest(_ api: APIClient, adapter: String) async {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("agonso-session-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        guard let started = await check("POST /v1/agents (\(adapter))", {
            try await api.startAgent(StartAgentRequest(adapter: adapter, cwd: folder.path, cols: 100, rows: 30))
        }) else { return }
        let ref = SessionRef(machine: started.machine, session: started.session)

        let probe = AttachProbe()
        await check("attach WebSocket receives output") {
            guard let url = api.attachURL(machine: ref.machine.id, session: ref.session.id, cols: 100, rows: 30) else {
                throw APIError.unreachable("no attach URL")
            }
            let connection = AttachConnection(url: url,
                                              onMessage: { probe.messages.append($0) },
                                              onClose: { probe.closeError = $0 ?? "closed" })
            probe.connection = connection
            connection.start()
            for _ in 0..<50 where probe.outputBytes == 0 {
                try await Task.sleep(for: .milliseconds(200))
            }
            connection.send(.resize(cols: 90, rows: 28))
            connection.send(.input(Data()))
            print("      output bytes=\(probe.outputBytes) close=\(probe.closeError ?? "open")")
            guard probe.outputBytes > 0 else { throw APIError.decoding(path: "attach", detail: "no output within 10 s") }
        }
        await check("GET peek (live session)") {
            let peek = try await api.peekSession(machine: ref.machine.id, session: ref.session.id, bytes: 1024)
            print("      \(peek.text.count) chars, exited=\(peek.exited) code=\(peek.exitCode.map(String.init) ?? "null")")
        }
        await check("stop + exit frame") {
            try await api.stopSession(machine: ref.machine.id, session: ref.session.id)
            for _ in 0..<50 where !probe.sawExit && probe.closeError == nil {
                try await Task.sleep(for: .milliseconds(200))
            }
            print("      exit frame=\(probe.sawExit) close=\(probe.closeError ?? "open")")
            probe.connection?.close()
            guard probe.sawExit || probe.closeError != nil else {
                throw APIError.decoding(path: "attach", detail: "no exit frame after stop")
            }
        }
    }

    /// Collects attach messages for the session test.
    @MainActor
    final class AttachProbe {
        var messages: [AttachProtocol.ServerMessage] = []
        var closeError: String?
        var connection: AttachConnection?

        var outputBytes: Int {
            messages.reduce(0) { total, message in
                if case let .output(data) = message { return total + data.count }
                return total
            }
        }

        var sawExit: Bool {
            messages.contains { if case .exit = $0 { true } else { false } }
        }
    }

    // MARK: Offline checks

    static func checkFeatureFixtures() {
        let id = String(repeating: "cd", count: 32)
        let fixtures: [(String, String, (Data) throws -> Void)] = [
            ("models view", """
            {"gateway_url":"http://127.0.0.1:7781/v1",
             "servers":[{"id":"lmstudio","name":"LM Studio","port":1234,"models":["qwen3-8b"],"shared":true}],
             "models":[{"id":"qwen3-8b","alias":"qwen3-8b@studio","machine":"Studio","backend":{"type":"remote","machine":"\(id)","machine_slug":"studio","service":"lmstudio"}},
                       {"id":"llama","alias":"llama@air","machine":"Air","backend":{"type":"local","port":11434,"label":"Ollama"}}]}
            """, { data in
                let models = try decode(ModelsSnapshot.self, data)
                guard models.servers.first?.shared == true,
                      models.models.first?.backend == .remote(machine: id, machineSlug: "studio", service: "lmstudio"),
                      models.models.last?.backend.isLocal == true else { throw fixtureError(models) }
            }),
            ("models view (gateway disabled)", #"{"gateway_url":null,"servers":[],"models":[]}"#, { data in
                let models = try decode(ModelsSnapshot.self, data)
                guard models.gatewayUrl == nil else { throw fixtureError(models) }
            }),
            ("desktop opened", """
            {"machine":{"id":"\(id)","name":"Studio","slug":"studio","is_self":false,"is_controller":true,"online":true,"last_seen":1,"platform":"macos","version":"0.1.0","connection":"direct","last_error":null,"latency_ms":12},
             "url":"vnc://127.0.0.1:45900","local_port":45900}
            """, { data in
                let opened = try decode(DesktopOpened.self, data)
                guard opened.localPort == 45900, opened.machine.latencyMs == 12 else { throw fixtureError(opened) }
            }),
            ("doctor report", #"{"checks":[{"name":"rendezvous","status":"ok","detail":"200"},{"name":"relay","status":"warn","detail":"slow"},{"name":"x","status":"fail","detail":"no"}]}"#, { data in
                let report = try decode(DoctorReport.self, data)
                guard report.checks.map(\.level) == [.ok, .warn, .fail] else { throw fixtureError(report) }
            }),
            ("session peek", #"{"text":"hello\nworld","exited":null}"#, { data in
                let peek = try decode(SessionPeek.self, data)
                guard !peek.exited, peek.text.contains("world") else { throw fixtureError(peek) }
            }),
            ("session peek exited", #"{"text":"","exited":true,"exit_code":3}"#, { data in
                let peek = try decode(SessionPeek.self, data)
                guard peek.exited, peek.exitCode == 3 else { throw fixtureError(peek) }
            }),
            ("workshop history", #"[{"id":"1700000000-v2-abcd","saved_at":1700000000,"label":"v2-abcd","size":12}]"#, { data in
                let history = try decode([WorkshopHistoryEntry].self, data)
                guard history.first?.label == "v2-abcd" else { throw fixtureError(history) }
            }),
            ("session with attention", """
            {"id":"s","adapter":"claude-code","adapter_name":"Claude Code","runtime":"native","cwd":"/","title":"Claude Code · app",
             "started_at":1,"started_by":"\(id)","status":{"state":"running"},"viewers":0,"last_output_at":1700000000,
             "attention":{"prompt":"Do you want to proceed?","choices":[{"key":"1","label":"Yes","enter":false},{"key":"\\u001b","label":"No","enter":false}]}}
            """, { data in
                let session = try decode(SessionInfo.self, data)
                guard session.attention?.choices.count == 2, session.attention?.choices.last?.key == "\u{1b}",
                      session.lastOutputAt == 1700000000 else { throw fixtureError(session) }
            }),
            ("session without attention", """
            {"id":"s","adapter":"codex","adapter_name":"Codex","runtime":"native","cwd":"/","title":"Codex","started_at":1,
             "started_by":"\(id)","status":{"state":"running"},"viewers":0,"attention":null,"last_output_at":null}
            """, { data in
                let session = try decode(SessionInfo.self, data)
                guard session.attention == nil else { throw fixtureError(session) }
            }),
            ("approvals view", """
            {"items":[{"machine":{"id":"\(id)","name":"Studio","slug":"studio","is_self":false,"is_controller":false,"online":true,"last_seen":1,"platform":"macos","version":"0.1.0","connection":"relay","last_error":null},
              "path":"tools/deploy.sh","author":"\(id)","author_name":"Air","version":3,"size":120,"can_approve":true}]}
            """, { data in
                let approvals = try decode(ApprovalsSnapshot.self, data)
                guard approvals.items.first?.canApprove == true, approvals.items.first?.id == "\(id)/tools/deploy.sh" else {
                    throw fixtureError(approvals)
                }
            }),
            ("file content", ##"{"path":"tools/deploy.sh","text":"#!/bin/sh\necho hi\n","truncated":false}"##, { data in
                let content = try decode(FileContent.self, data)
                guard content.text.hasPrefix("#!/bin/sh"), !content.truncated else { throw fixtureError(content) }
            }),
            ("workshop link result", #"{"files":["/tmp/p/CLAUDE.md"],"mcp_hint":"claude mcp add --scope user agonso -- agonso mcp"}"#, { data in
                let result = try decode(WorkshopLinkResult.self, data)
                guard result.files.count == 1 else { throw fixtureError(result) }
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
        let share = (try? APIClient.encoder().encode(ShareModelRequest(server: "ollama", allow: ["m"])))
            .map { String(decoding: $0, as: UTF8.self) } ?? ""
        let link = (try? APIClient.encoder().encode(WorkshopLinkRequest(projectDir: "/p", global: false)))
            .map { String(decoding: $0, as: UTF8.self) } ?? ""
        expect(share.contains("\"server\":\"ollama\"") && share.contains("\"allow\":[\"m\"]"), "encode ShareModelRequest \(share)")
        expect(link.contains("\"project_dir\":\"\\/p\"") || link.contains("\"project_dir\":\"/p\""), "encode WorkshopLinkRequest \(link)")
        expect("a b/c&d".queryValueEncoded == "a%20b/c%26d", "query encoding \("a b/c&d".queryValueEncoded)")
        let start = (try? APIClient.encoder().encode(StartAgentRequest(adapter: "claude-code", prompt: "fix the build")))
            .map { String(decoding: $0, as: UTF8.self) } ?? ""
        let approve = (try? APIClient.encoder().encode(ApproveOnRequest(machine: "studio", path: "a.sh")))
            .map { String(decoding: $0, as: UTF8.self) } ?? ""
        expect(start.contains("\"prompt\":\"fix the build\""), "encode StartAgentRequest.prompt \(start)")
        expect(approve.contains("\"machine\":\"studio\"") && approve.contains("\"path\":\"a.sh\""), "encode ApproveOnRequest \(approve)")
    }

    static func checkAttachProtocol() {
        expect(AttachProtocol.ClientMessage.resize(cols: 300, rows: 40).encoded == Data([0x02, 0x01, 0x2c, 0x00, 0x28]),
               "attach: encode resize (big endian)")
        expect(AttachProtocol.ClientMessage.input(Data("ls\r".utf8)).encoded == Data([0x01]) + Data("ls\r".utf8),
               "attach: encode input")
        expect(AttachProtocol.ClientMessage.detach.encoded == Data([0x03]), "attach: encode detach")
        expect(AttachProtocol.decode(Data([0x01, 0x41])) == .output(Data([0x41])), "attach: decode output")
        expect(AttachProtocol.decode(Data([0x02]) + Data("0".utf8)) == .exit(code: 0), "attach: decode exit 0")
        expect(AttachProtocol.decode(Data([0x02])) == .exit(code: nil), "attach: decode exit without code")
        expect(AttachProtocol.decode(Data()) == nil, "attach: ignore empty frame")
    }

    static func checkChangeDetector() {
        func machine(_ online: Bool) -> Machine {
            Machine(id: "m1", name: "Studio", slug: "studio", isSelf: false, isController: false, online: online,
                    lastSeen: nil, platform: nil, version: nil, connection: nil, lastError: nil, latencyMs: nil)
        }
        func session(_ status: SessionStatus) -> SessionInfo {
            SessionInfo(id: "s1", adapter: "a", adapterName: "A", runtime: "native", cwd: "/", title: "A · x",
                        startedAt: 0, startedBy: "m1", status: status, viewers: 0)
        }
        func agents(_ status: SessionStatus) -> AgentsSnapshot {
            AgentsSnapshot(machines: [MachineAgents(machine: machine(true), acceptsRemoteAgents: true,
                                                    adapters: [], sessions: [session(status)])])
        }
        var detector = ChangeDetector()
        let baseline = detector.agents(agents(.running)).count
        let finished = detector.agents(agents(.exited(code: 0)))
        let again = detector.agents(agents(.exited(code: 0))).count
        expect(baseline == 0 && finished.count == 1 && again == 0, "change detector: session finished once")

        func waiting(_ prompt: String?) -> AgentsSnapshot {
            var info = session(.running)
            info.attention = prompt.map { Attention(prompt: $0, choices: [AttentionChoice(key: "1", label: "Yes", enter: false)]) }
            return AgentsSnapshot(machines: [MachineAgents(machine: machine(true), acceptsRemoteAgents: true,
                                                           adapters: [], sessions: [info])])
        }
        var attention = ChangeDetector()
        let a0 = attention.agents(waiting(nil)).count
        let a1 = attention.agents(waiting("Proceed?")).count
        let a2 = attention.agents(waiting("Proceed?")).count
        let a3 = attention.agents(waiting("Overwrite file?")).count
        let a4 = attention.agents(waiting(nil)).count
        expect([a0, a1, a2, a3, a4] == [0, 1, 0, 1, 0], "change detector: attention reported per new prompt \([a0, a1, a2, a3, a4])")

        let me = Machine(id: "me", name: "Air", slug: "air", isSelf: true, isController: true, online: true, lastSeen: nil,
                         platform: nil, version: nil, connection: nil, lastError: nil, latencyMs: nil)
        func status(_ online: Bool) -> DaemonStatus {
            DaemonStatus(version: "0", me: me,
                         circle: CircleInfo(id: "c", name: "Home", controller: "me", isController: true, members: [me, machine(online)]),
                         rendezvousUrl: "", workshopDir: "", proxyPort: 0, allowRemoteAgents: false, relayUrl: nil, modelsPort: nil)
        }
        let t0 = Date(timeIntervalSince1970: 1000)
        var members = ChangeDetector()
        let e0 = members.status(status(true), now: t0).count
        let e1 = members.status(status(false), now: t0.addingTimeInterval(1)).count
        let e2 = members.status(status(false), now: t0.addingTimeInterval(20)).count
        let e3 = members.status(status(false), now: t0.addingTimeInterval(32)).count
        let e4 = members.status(status(true), now: t0.addingTimeInterval(40)).count // flap back: debounced
        let e5 = members.status(status(false), now: t0.addingTimeInterval(45)).count
        expect([e0, e1, e2, e3, e4, e5] == [0, 0, 0, 1, 0, 0], "change detector: member offline debounced \([e0, e1, e2, e3, e4, e5])")

        var workshop = ChangeDetector()
        func snapshot(_ paths: [String]) -> WorkshopSnapshot {
            WorkshopSnapshot(dir: "/", digest: "", entries: paths.map {
                WorkshopEntry(path: $0, size: 1, version: 1, author: "m1", authorName: "Studio", exec: true,
                              updated: 0, trusted: false, needsApproval: true)
            }, blocked: [])
        }
        let w0 = workshop.workshop(snapshot(["a.sh"])).count
        let w1 = workshop.workshop(snapshot(["a.sh", "b.sh"])).count
        expect(w0 == 0 && w1 == 1, "change detector: new approval reported once")
    }

    private static func expect(_ condition: Bool, _ name: String) {
        if condition { print("OK    \(name)") } else { fail(name) }
    }
}
