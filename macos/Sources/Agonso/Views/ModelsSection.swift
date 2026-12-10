import SwiftUI

/// The "Models" tab: the local OpenAI-compatible gateway, model servers on this Mac
/// (share/unshare) and every model reachable through the gateway.
struct ModelsSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            if let models = model.models {
                gatewaySection(models.gatewayUrl)
                serversSection(models.servers)
                modelsSection(models.models)
            } else {
                ProgressLine(text: "Loading models…").frame(maxWidth: .infinity).padding(.top, 40)
            }
        }
    }

    // MARK: Sections

    private func gatewaySection(_ url: String?) -> some View {
        PanelSection("Gateway") {
            PanelRow(showsDivider: false) {
                if let url {
                    VStack(alignment: .leading, spacing: DS.Space.xs) {
                        HStack {
                            Text(url).font(.dsMonoBody).textSelection(.enabled)
                            Spacer()
                            CopyButton(text: url)
                        }
                        Text("Point any OpenAI-compatible client here; use a model's alias to pick the machine.")
                            .dsDetail()
                    }
                } else {
                    Text("The model gateway is disabled on this Mac.")
                        .font(.dsBody)
                        .foregroundStyle(.secondary)
                }
            }
        }
    }

    private func serversSection(_ servers: [DetectedServer]) -> some View {
        PanelSection("Model servers on this Mac") {
            if servers.isEmpty {
                EmptyRow("No model server is running here (e.g. LM Studio or Ollama).", systemImage: "cpu")
            }
            ForEach(Array(servers.enumerated()), id: \.element.id) { index, server in
                PanelRow(showsDivider: index < servers.count - 1) {
                    HStack(spacing: DS.Space.m) {
                        VStack(alignment: .leading, spacing: DS.Space.xxs) {
                            HStack(spacing: DS.Space.xs) {
                                Text(server.name).font(.dsRowTitleStrong)
                                if server.shared { Badge("Shared", tone: .success) }
                            }
                            Text("port \(String(server.port)) · \(server.models.count) model(s)")
                                .dsDetail()
                            if !server.models.isEmpty {
                                Text(server.models.prefix(4).joined(separator: ", ") + (server.models.count > 4 ? ", …" : ""))
                                    .dsDetail()
                                    .lineLimit(1)
                                    .help(server.models.joined(separator: "\n"))
                            }
                            if let access = server.access {
                                accessLine(access)
                            }
                        }
                        Spacer()
                        if let access = server.access, access.canAsk {
                            Button("Ask for Access") { Task { await model.registerModelServer(server) } }
                                .dsButton()
                                .help("Ask DeepFellow Local MLX for a key for Agonso; approve it in its menu bar app.")
                                .busyOverlay(model.isBusy("register-\(server.id)"))
                        }
                        if server.shared {
                            Button("Unshare") { Task { await model.unshareModel(server) } }
                                .dsButton()
                                .busyOverlay(model.isBusy("unshare-\(server.id)"))
                        } else {
                            Button("Share…") { model.beginShareModel(server) }
                                .dsButton()
                        }
                    }
                }
            }
        }
    }

    /// Agonso's key for DeepFellow Local MLX.
    private func accessLine(_ access: ServerAccess) -> some View {
        let text: String
        let color: Color
        switch access.state {
        case "approved": (text, color) = ("Agonso has its own key", .secondary)
        case "pending": (text, color) = ("Approve “Agonso” in the DeepFellow Local MLX menu bar app", Tone.warning.text)
        case "denied": (text, color) = ("Access denied" + (access.message.map { ": \($0)" } ?? ""), .secondary)
        case "revoked": (text, color) = ("Agonso’s key was revoked", Tone.warning.text)
        case "expired": (text, color) = ("Nobody answered Agonso’s access request", .secondary)
        default: (text, color) = ("No key for Agonso" + (access.message.map { " (\($0))" } ?? ""), .secondary)
        }
        let needsKey = access.keyRequired && access.state != "approved"
        return Text(needsKey ? text + " · its models need a key" : text)
            .font(.dsDetail)
            .foregroundStyle(needsKey ? Tone.warning.text : color)
            .fixedSize(horizontal: false, vertical: true)
    }

    private func modelsSection(_ routes: [ModelRoute]) -> some View {
        PanelSection("Reachable models") {
            if routes.isEmpty {
                EmptyRow("No models yet. Run a model server here or on a Mac that shares one.",
                         systemImage: "square.stack.3d.up.slash")
            }
            ForEach(Array(routes.enumerated()), id: \.offset) { index, route in
                PanelRow(showsDivider: index < routes.count - 1) {
                    HStack(spacing: DS.Space.m) {
                        Image(systemName: route.backend.isLocal ? "laptopcomputer" : "network")
                            .foregroundStyle(.secondary)
                            .frame(width: 16)
                        VStack(alignment: .leading, spacing: DS.Space.xxs) {
                            Text(route.id).lineLimit(1).truncationMode(.middle)
                            Text("\(route.machine) · \(route.alias)")
                                .font(.dsMono)
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                                .textSelection(.enabled)
                        }
                        Spacer()
                        CopyButton(text: route.alias)
                    }
                }
            }
        }
    }
}

/// Full-panel form: share a local model server with the circle or chosen Macs.
struct ShareModelPage: View {
    @Environment(AppModel.self) private var model
    let server: DetectedServer

    var body: some View {
        @Bindable var model = model
        VStack(alignment: .leading, spacing: DS.Space.l) {
            PageHeader(title: "Share \(server.name)") { model.page = nil }
            Text("Other Macs can then use its \(server.models.count) model(s) through their own Agonso gateway.")
                .font(.dsBody)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            VisibilityPicker(draft: $model.shareModelDraft, machines: model.otherMembers)
            HStack {
                Spacer()
                Button("Cancel") { model.page = nil }
                Button("Share") { Task { await model.shareModel(server) } }
                    .dsButton(.primary, size: .regular)
                    .keyboardShortcut(.defaultAction)
                    .busyOverlay(model.isBusy("share-\(server.id)"))
            }
        }
    }
}
