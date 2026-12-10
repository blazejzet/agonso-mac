import SwiftUI

/// Settings → Agents on this Mac: the master switch that registers Agonso in the coding agents
/// installed here, the Agonso extension for VS Code (install / update / remove and automatic
/// updates), and one row per detected agent with its state and its own switch. Agents that are
/// not installed are only counted. Hidden parts follow what the daemon reports; an older daemon
/// without the integrations API gets a short note instead.
struct IntegrationsSection: View {
    @Environment(AppModel.self) private var model
    let config: DaemonConfig

    var body: some View {
        if let master = config.integrateAgents {
            let all = model.integrations ?? []
            let detected = all.filter { $0.detected && $0.id != AppModel.vsCodeExtensionID }
            let showsExtension = model.vsCodeExtensionStatus != .noVSCode
            let missing = all.filter { !$0.detected }
            PanelSection("Agents on this Mac") {
                PanelRow(showsDivider: showsExtension || !detected.isEmpty || model.integrations == nil) {
                    masterToggle(master)
                }
                if model.integrations == nil {
                    PanelRow(showsDivider: false) { ProgressLine(text: "Looking for agents…") }
                }
                if showsExtension {
                    PanelRow(showsDivider: !detected.isEmpty || !missing.isEmpty) {
                        VSCodeExtensionControl(masterOn: master)
                    }
                }
                ForEach(detected) { integration in
                    PanelRow(showsDivider: integration.id != detected.last?.id || !missing.isEmpty) {
                        IntegrationRow(integration: integration, masterOn: master)
                    }
                }
                if model.integrations != nil, !missing.isEmpty {
                    Text(detected.isEmpty
                         ? "None of the \(missing.count) supported agents is installed on this Mac."
                         : "\(missing.count) other supported agent\(missing.count == 1 ? " is" : "s are") not installed on this Mac.")
                        .dsDetail()
                        .padding(.vertical, DS.Space.m)
                        .help(missing.map(\.name).joined(separator: ", "))
                }
            }
        } else if model.integrationsUnsupported {
            PanelSection("Agents on this Mac") {
                EmptyRow("Connecting Claude Code, Codex, Cursor and other agents to Agonso needs a newer Agonso "
                         + "(this Mac runs \(model.status?.version ?? "an older version")).",
                         systemImage: "arrow.down.circle")
            }
        }
    }

    private func masterToggle(_ on: Bool) -> some View {
        SettingToggle(
            title: "Connect agents to Agonso",
            detail: "Registers the Agonso MCP server and instructions in Claude Code, Codex, Cursor, VS Code and "
                + "other agents installed here, so agents started anywhere can share ports, mount projects and "
                + "use the circle's models. Agonso's entries are marked as its own and removed when you turn this off.",
            isOn: Binding(
                get: { on },
                set: { value in Task { await model.setAllIntegrations(connect: value) } }
            ),
            disabled: model.isChangingIntegrations
        )
    }
}

/// One detected agent: name, state, "Show in Finder" for its configuration and its own switch.
private struct IntegrationRow: View {
    @Environment(AppModel.self) private var model
    let integration: AgentIntegration
    /// The master switch is on (the per-agent switches only matter then).
    let masterOn: Bool

    var body: some View {
        HStack(spacing: DS.Space.m) {
            Image(systemName: stateSymbol)
                .foregroundStyle(stateTone.color)
                .frame(width: DS.Size.icon)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(integration.name).font(.dsRowTitle)
                Text(stateText)
                    .font(.dsDetail)
                    .foregroundStyle(stateTone.text)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .accessibilityElement(children: .combine)
            Spacer(minLength: DS.Space.s)
            if !integration.configPath.isEmpty {
                IconButton(systemImage: "folder", help: "Show \(fileName) in Finder") {
                    SystemActions.selectInFinder(path: integration.configPath)
                }
                .foregroundStyle(.secondary)
            }
            Toggle(isOn: Binding(
                get: { integration.enabled },
                set: { value in Task { await model.setIntegration(integration.id, connect: value) } }
            )) {
                Text(integration.name)
            }
            .labelsHidden()
            .toggleStyle(.switch)
            .controlSize(.small)
            .disabled(!masterOn || !integration.isSwitchable || model.isChangingIntegrations
                      || model.isBusy(AppModel.integrationKey(integration.id)))
            .help(switchHelp)
            .accessibilityLabel("Connect \(integration.name)")
        }
    }

    private var fileName: String { (integration.configPath as NSString).lastPathComponent }

    private var stateText: String {
        switch integration.state {
        case .connected: "Connected"
        case .notConnected: integration.enabled ? "Not connected yet" : "Not connected (switched off)"
        case .manual: "Your own “agonso” entry, left alone"
        case let .unsupported(reason): reason.isEmpty ? "Needs manual setup" : "Needs manual setup: \(reason)"
        case let .unknown(state): state
        }
    }

    private var stateSymbol: String {
        switch integration.state {
        case .connected: "checkmark.circle.fill"
        case .unsupported: "exclamationmark.triangle.fill"
        case .manual: "person.crop.circle"
        case .notConnected, .unknown: "circle.dashed"
        }
    }

    private var stateTone: Tone {
        switch integration.state {
        case .connected: .success
        case .unsupported: .warning
        case .notConnected, .manual, .unknown: .neutral
        }
    }

    private var switchHelp: String {
        if !masterOn { return "Turn on “Connect agents to Agonso” first." }
        switch integration.state {
        case .manual: return "Agonso does not change your own “agonso” entry."
        case .unsupported: return "Agonso cannot change this configuration safely; set it up by hand."
        default: return integration.enabled ? "Disconnect \(integration.name) from Agonso"
                                            : "Connect \(integration.name) to Agonso"
        }
    }
}
