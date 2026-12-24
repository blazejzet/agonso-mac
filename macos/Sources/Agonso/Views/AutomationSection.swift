import SwiftUI

/// Settings → Automation: what Agonso shares, mounts and forwards by itself. Options the
/// daemon doesn't report (older versions) are hidden.
struct AutomationSection: View {
    @Environment(AppModel.self) private var model
    let config: DaemonConfig

    /// One automation switch.
    private struct Option: Identifiable {
        let id: String
        let group: Group
        let value: Bool
        let title: String
        let detail: String
        let patch: (Bool) -> ConfigPatch
    }

    private var options: [Option] {
        var list: [Option] = []
        func add(_ value: Bool?, _ id: String, _ title: String, _ detail: String,
                 _ patch: @escaping (Bool) -> ConfigPatch) {
            if let value {
                list.append(Option(id: id, group: Group.of(id), value: value, title: title, detail: detail, patch: patch))
            }
        }
        if model.settingsTarget != .thisMac {
            add(config.allowRemoteAgents, "remote",
                "Allow other machines to start agents there",
                "Circle members can then run coding agents on that Mac.") {
                ConfigPatch(allowRemoteAgents: $0)
            }
        }
        add(config.keepAwake, "keep-awake",
            "Keep the Mac awake for the circle while on power",
            "A sleeping Mac drops out of the circle. The display still turns off; on battery, "
                + "closing the lid or choosing Sleep, the Mac sleeps as usual.") {
            ConfigPatch(keepAwake: $0)
        }
        add(config.workshopAutoApprove, "workshop-auto-approve",
            "Approve workshop tools from my Macs automatically",
            "Scripts your Macs put in the workshop can run here right away, every version included. "
                + "Files with secrets are still blocked.") {
            ConfigPatch(workshopAutoApprove: $0)
        }
        add(config.externalSessions, "external-sessions",
            "Show agent sessions from other apps",
            "Claude Code and Codex sessions started in VS Code, Xcode, Cursor or a terminal appear "
                + "in Agents: read the conversation and continue it in Agonso.") {
            ConfigPatch(externalSessions: $0)
        }
        if config.externalSessions != false {
            add(config.shareExternalWithController, "share-external-controller",
                "Show them to the circle's controller",
                "The controller can see these sessions, read their conversations and continue them here.") {
                ConfigPatch(shareExternalWithController: $0)
            }
            add(config.phonesAnswerExternal, "phones-answer-external",
                "Answer them from my iPhone",
                "Phones you confirmed can read these sessions and answer Claude Code's questions and permission "
                    + "prompts, right where they were asked. Whoever answers first, here or on the phone, decides.") {
                ConfigPatch(phonesAnswerExternal: $0)
            }
            add(config.shareExternalWithCircle, "share-external-circle",
                "Show them to every Mac in the circle",
                "Every member can see these sessions, read their conversations and continue them here.") {
                ConfigPatch(shareExternalWithCircle: $0)
            }
        }
        add(config.autoShareModels, "auto-models",
            "Share AI models running on the Mac with the circle",
            "Model servers such as Ollama or LM Studio are shared as soon as they run. One you stop "
                + "sharing in Models stays unshared.") {
            ConfigPatch(autoShareModels: $0)
        }
        add(config.autoMountProjects, "auto-mount",
            "Mount projects other Macs share with this one",
            "They appear as folders in \(config.mountsDir ?? "~/Agonso/Mounts"). Projects you unmount stay unmounted.") {
            ConfigPatch(autoMountProjects: $0)
        }
        add(config.autoShareSessionFolders, "auto-session-folders",
            "Share the folder of a session started from another Mac with that Mac",
            "So you can see and edit what the agent works on, from the Mac you started it on.") {
            ConfigPatch(autoShareSessionFolders: $0)
        }
        add(config.autoForwardSessionPorts, "auto-forward",
            "Forward dev servers from my agent sessions automatically",
            "When an agent you started on another Mac opens a dev server, it appears on "
                + "localhost here on the same port (or another one if that is taken).") {
            ConfigPatch(autoForwardSessionPorts: $0)
        }
        add(config.autoShareScreen, "auto-screen",
            "Share this Mac's screen while Screen Sharing is on",
            "Circle members can open it right away. Turning screen sharing off in Agonso turns this off too.") {
            ConfigPatch(autoShareScreen: $0)
        }
        add(config.autoShareSsh, "auto-ssh",
            "Share SSH with my Macs while Remote Login is on",
            "Agonso exchanges keys: your other Macs log in with “ssh <this Mac>.agonso” (also scp, rsync, "
                + "git, VS Code Remote-SSH), without a password. Their keys work only through Agonso.") {
            ConfigPatch(autoShareSsh: $0)
        }
        add(config.sshClientConfig, "ssh-config",
            "Set up SSH to my other Macs",
            "Adds “<machine>.agonso” hosts to ~/.ssh for Macs that share SSH with this one.") {
            ConfigPatch(sshClientConfig: $0)
        }
        add(config.sessionMcp, "session-mcp",
            "Let agents use Agonso",
            "Sessions get the Agonso MCP server: agents can share and forward ports, mount projects, "
                + "use the circle's models and the workshop, and tell you what they shared.") {
            ConfigPatch(sessionMcp: $0)
        }
        add(config.autoExposeDocker, "auto-docker",
            "Share Docker containers with the circle automatically",
            "Published ports of running containers are exposed to every Mac in the circle. "
                + "Off: they are only suggested in Services.") {
            ConfigPatch(autoExposeDocker: $0)
        }
        return list
    }

    /// Groups shown inside the card, in this order.
    private enum Group: String, CaseIterable {
        case sessions = "Agent sessions"
        case sharing = "Sharing"
        case remote = "SSH and screen"
        case mac = "This Mac"

        static func of(_ id: String) -> Group {
            switch id {
            case "remote", "external-sessions", "share-external-controller", "share-external-circle",
                 "auto-session-folders", "auto-forward", "session-mcp": .sessions
            case "auto-models", "auto-mount", "auto-docker", "workshop-auto-approve": .sharing
            case "auto-screen", "auto-ssh", "ssh-config": .remote
            default: .mac
            }
        }
    }

    var body: some View {
        let options = options
        if !options.isEmpty {
            PanelSection("Automation", footer: "What Agonso shares, mounts and forwards by itself.") {
                let groups = Group.allCases.filter { group in options.contains { $0.group == group } }
                ForEach(groups, id: \.self) { group in
                    let items = options.filter { $0.group == group }
                    Text(group.rawValue.uppercased())
                        .font(.dsMicro.weight(.semibold))
                        .foregroundStyle(.tertiary)
                        .padding(.top, DS.Space.m)
                        .accessibilityAddTraits(.isHeader)
                    ForEach(items) { option in
                        PanelRow(showsDivider: option.id != items.last?.id || group != groups.last) {
                            toggle(option)
                        }
                    }
                }
            }
        }
    }

    private func toggle(_ option: Option) -> some View {
        SettingToggle(
            title: option.title,
            detail: option.detail,
            isOn: Binding(
                get: { option.value },
                set: { newValue in Task { await model.updateSettings(option.patch(newValue), key: option.id) } }
            ),
            disabled: model.isBusy(option.id)
        )
    }
}
