import Foundation

/// Self-test checks for shared projects, mounts, moving work and session ports: decoding of the
/// new models (and of the older shapes without the new fields), request encoding and the
/// read endpoint (see `SelfTest`).
extension SelfTest {
    /// `GET /v1/projects` against the running daemon; older daemons without the route are reported, not failed.
    static func checkProjectsEndpoints(_ api: APIClient) async {
        let supported = await check("GET /v1/projects (or not supported by this daemon)") { () -> Bool in
            do {
                let projects = try await api.projects()
                print("      local=\(projects.local.count) remote=\(projects.remote.count) mounts=\(projects.mounts.count) "
                      + "mounts_supported=\(projects.mountsSupported) mounts_dir=\(projects.mountsDir)")
                return true
            } catch APIError.http(404) {
                print("      not supported (HTTP 404)")
            } catch let APIError.daemon(404, message) {
                print("      not supported: \(message)")
            }
            return false
        }
        if supported == true {
            // Goes through the long-timeout client; an unknown target fails before anything moves.
            await check("POST /v1/projects/move (unknown target → daemon error)") {
                do {
                    let moved = try await api.move(MoveRequest(path: "selftest-no-such-project", to: "selftest-no-such-machine"))
                    throw APIError.decoding(path: "/v1/projects/move", detail: "expected an error, got \(moved)")
                } catch let APIError.daemon(status, message) {
                    print("      HTTP \(status): \(message)")
                }
            }
        }
        if let status = try? await api.status() {
            print("      auto_forward_session_ports=\(status.autoForwardSessionPorts) auto_expose_docker=\(status.autoExposeDocker)")
        }
    }

    /// With `--mutate`: share a temporary folder, find it in the list, unshare it.
    static func checkProjectMutations(_ api: APIClient) async {
        guard (try? await api.projects()) != nil else {
            print("      projects not supported by this daemon; skipping project mutations")
            return
        }
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("agonso-selftest-\(UUID().uuidString)")
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        await check("POST /v1/projects/share + unshare (temporary folder)") {
            let project = try await api.shareProject(ShareProjectRequest(path: folder.path, name: "selftest-project",
                                                                         readOnly: true))
            guard project.readOnly, project.visibility == .circle,
                  try await api.projects().shared.contains(where: { $0.name == project.name }) else {
                throw APIError.decoding(path: "/v1/projects/share", detail: "unexpected \(project)")
            }
            guard try await api.unshareProject(project.name) else {
                throw APIError.decoding(path: "/v1/projects/unshare", detail: "not removed")
            }
        }
    }

    // MARK: Offline checks

    static func checkProjectsFixtures() {
        let me = String(repeating: "ef", count: 32)
        let studio = String(repeating: "ab", count: 32)
        func machine(_ id: String, _ name: String, _ slug: String, isSelf: Bool) -> String {
            """
            {"id":"\(id)","name":"\(name)","slug":"\(slug)","is_self":\(isSelf),"is_controller":false,"online":true,
             "last_seen":null,"platform":"macos","version":"0.4.0","connection":"direct","last_error":null}
            """
        }
        let studioJSON = machine(studio, "Mac Studio", "mac-studio", isSelf: false)
        let session = """
        {"id":"s9","adapter":"claude-code","adapter_name":"Claude Code","runtime":"native","cwd":"/Users/x/shop",
         "title":"Claude Code · shop","started_at":1764000000,"started_by":"\(me)","status":{"state":"running"},"viewers":0
        """
        let fixtures: [(String, String, (Data) throws -> Void)] = [
            ("projects: shared, moved record, remote, mount", """
            {"local":[
               {"name":"site","path":"/Users/x/site","visibility":{"type":"circle"},"read_only":true,"description":"docs",
                "origin":{"machine":"\(studio)","path":"/Users/y/site","project":"site","at":1764000000}},
               {"name":"shop","path":"/Users/x/shop","visibility":{"type":"machines","ids":[]},"read_only":false,
                "moved_to":{"machine":"\(studio)","path":"/Users/y/Agonso/Moved/shop","project":"shop","at":1764000100}}],
             "remote":[{"machine":\(studioJSON),"projects":[
               {"name":"api","path":"/Users/y/api","read_only":false},
               {"name":"shop","path":"/Users/y/Agonso/Moved/shop","read_only":false,"description":null,
                "origin":{"machine":"\(me)","path":"/Users/x/shop","project":"shop","at":1764000100}}]}],
             "mounts":[{"machine":\(studioJSON),"project":"shop","path":"/Users/x/Agonso/Mounts/mac-studio/shop","read_only":false},
                       {"machine":\(studioJSON),"project":"gone","path":"/Users/x/Agonso/Mounts/mac-studio/gone","read_only":true}],
             "mounts_supported":true,"mounts_dir":"/Users/x/Agonso/Mounts"}
            """, { data in
                let p = try decode(ProjectsSnapshot.self, data)
                guard p.shared.map(\.name) == ["site"], p.movedAway.map(\.name) == ["shop"],
                      p.local[0].origin?.machine == studio, p.local[0].readOnly, p.local[1].isMovedRecord,
                      p.local[1].movedTo?.project == "shop", p.remote.first?.projects.count == 2,
                      p.mount(of: "shop", on: studio)?.path.hasSuffix("mac-studio/shop") == true,
                      p.mount(of: "api", on: studio) == nil, p.orphanMounts.map(\.project) == ["gone"],
                      p.mountsSupported, p.mountsDir == "/Users/x/Agonso/Mounts" else { throw fixtureError(p) }
            }),
            ("projects: minimal shapes (optional fields missing)", """
            {"local":[{"name":"a","path":"/a"}],"remote":[{"machine":\(studioJSON),"projects":[{"name":"b","path":"/b"}]}],
             "mounts":[]}
            """, { data in
                let p = try decode(ProjectsSnapshot.self, data)
                guard p.local.first?.visibility == .circle, p.local.first?.readOnly == false, p.local.first?.isMovedRecord == false,
                      p.remote.first?.projects.first?.readOnly == false, !p.mountsSupported, p.mountsDir.isEmpty else {
                    throw fixtureError(p)
                }
            }),
            ("move result with resumed session and mount", """
            {"from":\(machine(me, "Air", "air", isSelf: true)),"to":\(studioJSON),
             "result":{"machine":"\(studio)","project":"shop","path":"/Users/y/Agonso/Moved/shop","files":120,"bytes":3456789,
                       "session":\(session),"ports":[5173]},"resumed":true},
             "mount":{"machine":\(studioJSON),"project":"shop","path":"/Users/x/Agonso/Mounts/mac-studio/shop","read_only":false}}
            """, { data in
                let m = try decode(MoveResult.self, data)
                guard m.result.resumed, m.result.session?.ports == [5173], m.result.files == 120, m.mount?.project == "shop",
                      m.summary.hasPrefix("Claude Code resumed its conversation on Mac Studio."),
                      m.summary.contains("Agonso/Mounts/mac-studio/shop") else { throw fixtureError(m.summary) }
            }),
            ("move result of a folder without session or mount", """
            {"from":\(studioJSON),"to":\(machine(me, "Air", "air", isSelf: true)),
             "result":{"machine":"\(me)","project":"shop","path":"/Users/x/shop","files":3,"bytes":2048}}
            """, { data in
                let m = try decode(MoveResult.self, data)
                guard m.result.session == nil, !m.result.resumed, m.mount == nil,
                      m.summary.hasPrefix("shop moved to Air (3 files"), m.summary.hasSuffix("It is in /Users/x/shop on Air.") else {
                    throw fixtureError(m.summary)
                }
            }),
            ("session with ports", "\(session),\"ports\":[3000,5173]}", { data in
                let s = try decode(SessionInfo.self, data)
                guard s.ports == [3000, 5173], s.status.isRunning else { throw fixtureError(s) }
            }),
            ("session without ports (older daemon)", "\(session)}", { data in
                let s = try decode(SessionInfo.self, data)
                guard s.ports.isEmpty, s.attention == nil else { throw fixtureError(s) }
            }),
            ("services: automatic session service + auto forward, manual forward from an older daemon", """
            {"local":[{"name":"port-8080","host":"127.0.0.1","port":8080,"visibility":{"type":"machines","ids":["\(studio)"]},
                       "provider":"session","protocol":"http","description":"Claude Code session in shop (s1)"},
                      {"name":"db","port":5432,"provider":"docker-auto","protocol":"tcp"},
                      {"name":"web","port":3000}],
             "remote":[{"machine":\(studioJSON),"services":[{"name":"port-5173","port":5173,"provider":"session","protocol":"http"}]}],
             "forwards":[{"machine":\(studioJSON),"service":"port-5173","local_port":5174,"url":"127.0.0.1:5174","auto":true},
                         {"machine":\(studioJSON),"service":"llm","local_port":40001,"url":"127.0.0.1:40001"}],
             "proxy_port":7780}
            """, { data in
                let s = try decode(ServicesSnapshot.self, data)
                guard s.local.map(\.isAutomatic) == [true, true, false], s.remote.first?.services.first?.isAutomatic == true,
                      s.forwards.map(\.auto) == [true, false],
                      s.forwards.first?.service == ServiceInfo.sessionPortName(5173) else { throw fixtureError(s) }
            }),
            ("status with automation flags", statusJSON(me, extra: #","auto_forward_session_ports":true,"auto_expose_docker":true"#), { data in
                let s = try decode(DaemonStatus.self, data)
                guard s.autoForwardSessionPorts, s.autoExposeDocker else { throw fixtureError(s) }
            }),
            ("status without automation flags (older daemon)", statusJSON(me, extra: ""), { data in
                let s = try decode(DaemonStatus.self, data)
                guard !s.autoForwardSessionPorts, !s.autoExposeDocker, s.me.name == "Air" else { throw fixtureError(s) }
            }),
            ("config with automation fields", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":true,
             "mounts_dir":"/Users/x/Agonso/Mounts","auto_forward_session_ports":true,"auto_expose_docker":false}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.autoForwardSessionPorts == true, c.autoExposeDocker == false,
                      c.mountsDir == "/Users/x/Agonso/Mounts" else { throw fixtureError(c) }
            }),
            ("config without automation fields (older daemon)", """
            {"machine_name":"Air","rendezvous_url":"https://rendezvous.example.com","allow_remote_agents":false}
            """, { data in
                let c = try decode(DaemonConfig.self, data)
                guard c.autoForwardSessionPorts == nil, c.autoExposeDocker == nil, c.mountsDir == nil else { throw fixtureError(c) }
            }),
            ("unshare/unmount response", #"{"removed":true}"#, { data in
                guard try decode(RemovedResponse.self, data).removed else { throw fixtureError("removed=false") }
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
        checkProjectRequestEncoding()
    }

    /// Requests must serialize to the field names serde expects, omitting unset options.
    private static func checkProjectRequestEncoding() {
        func encoded(_ value: some Encodable) -> String {
            (try? APIClient.encoder().encode(value)).map { String(decoding: $0, as: UTF8.self) } ?? ""
        }
        let share = encoded(ShareProjectRequest(path: "/Users/x/shop", readOnly: true))
        projectsExpect(share.contains(#""path":"\/Users\/x\/shop""#) && share.contains(#""read_only":true"#)
                       && share.contains(#""allow":[]"#) && !share.contains("name"), "encode ShareProjectRequest \(share)")
        let move = encoded(MoveRequest(machine: "m1", session: "s9", to: "m2"))
        projectsExpect(move.contains(#""machine":"m1""#) && move.contains(#""session":"s9""#) && move.contains(#""to":"m2""#)
                       && !move.contains("path") && !move.contains("adapter") && !move.contains("mount"),
                       "encode MoveRequest (session) \(move)")
        let back = encoded(MoveRequest(machine: "m2", path: "shop", to: "me", adapter: "claude-code"))
        projectsExpect(back.contains(#""path":"shop""#) && back.contains(#""adapter":"claude-code""#) && !back.contains("session"),
                       "encode MoveRequest (move back) \(back)")
        let mount = encoded(MountRequest(machine: "mac-studio", project: "shop"))
        projectsExpect(mount.contains(#""machine":"mac-studio""#) && mount.contains(#""project":"shop""#), "encode MountRequest \(mount)")
        let patch = encoded(ConfigPatch(autoForwardSessionPorts: false, autoExposeDocker: true))
        projectsExpect(patch.contains(#""auto_forward_session_ports":false"#) && patch.contains(#""auto_expose_docker":true"#)
                       && !patch.contains("machine_name"), "encode ConfigPatch automation fields \(patch)")
    }

    private static func statusJSON(_ id: String, extra: String) -> String {
        """
        {"version":"0.4.0","me":{"id":"\(id)","name":"Air","slug":"air","is_self":true,"is_controller":true,"online":true,
         "last_seen":null,"platform":"macos","version":"0.4.0","connection":null,"last_error":null},"circle":null,
         "rendezvous_url":"https://rendezvous.example.com","workshop_dir":"/tmp/w","proxy_port":7780,"allow_remote_agents":false\(extra)}
        """
    }

    private static func projectsExpect(_ condition: Bool, _ name: String) {
        if condition { print("OK    \(name)") } else { fail(name) }
    }
}
