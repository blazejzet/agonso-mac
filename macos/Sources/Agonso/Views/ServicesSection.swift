import SwiftUI

/// The "Services" tab: ports this Mac exposes, services on other Macs, and active forwards.
struct ServicesSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            if let services = model.services {
                localSection(services.local)
                if let candidates = model.candidates, !candidates.isEmpty {
                    candidatesSection(candidates)
                }
                remoteSection(services.remote)
                forwardsSection(services.forwards)
                if services.proxyPort == 0 {
                    Label("The by-name HTTP proxy is disabled, so services can only be reached through forwards.",
                          systemImage: "info.circle")
                        .dsDetail()
                }
            } else {
                ProgressLine(text: "Loading services…").frame(maxWidth: .infinity).padding(.top, 40)
            }
        }
    }

    // MARK: Sections

    private func localSection(_ local: [ServiceInfo]) -> some View {
        PanelSection("Shared from this Mac", accessory: {
            if !local.isEmpty {
                Button {
                    model.page = .exposeService
                } label: {
                    Label("Expose a Port", systemImage: "plus")
                }
                .dsButton()
                .help("Share a local port with the circle by name")
            }
        }) {
            if local.isEmpty {
                EmptyState(systemImage: "network", message: "Nothing shared yet. Expose a local port so your Macs reach it by name.",
                           actionTitle: "Expose a Port…") { model.page = .exposeService }
            }
            ForEach(Array(local.enumerated()), id: \.element.id) { index, service in
                PanelRow(showsDivider: index < local.count - 1) {
                    HStack(spacing: DS.Space.m) {
                        VStack(alignment: .leading, spacing: DS.Space.xxs) {
                            HStack(spacing: DS.Space.xs) {
                                Text(service.name).font(.dsRowTitleStrong)
                                Badge(service.serviceProtocol.title)
                                if service.isAutomatic { AutoBadge(provider: service.provider) }
                            }
                            Text("\(service.host):\(String(service.port)) · \(model.audience(of: service.visibility))")
                                .dsDetail()
                                .lineLimit(2)
                            if let description = service.description {
                                Text(description).dsDetail().lineLimit(2)
                            }
                        }
                        Spacer()
                        if !service.isAutomatic {
                            Button("Unexpose") { Task { await model.unexpose(service) } }
                                .dsButton()
                                .busyOverlay(model.isBusy("unexpose-\(service.name)"))
                        }
                    }
                }
            }
        }
    }

    private func candidatesSection(_ candidates: [ServiceInfo]) -> some View {
        PanelSection("Suggestions", footer: "Running on this Mac and not shared yet.") {
            ForEach(Array(candidates.enumerated()), id: \.element.id) { index, candidate in
                PanelRow(showsDivider: index < candidates.count - 1) {
                    HStack(spacing: DS.Space.m) {
                        VStack(alignment: .leading, spacing: DS.Space.xxs) {
                            HStack(spacing: DS.Space.xs) {
                                Text(candidate.name).font(.dsRowTitleStrong)
                                Badge(candidate.serviceProtocol.title)
                                Badge(candidate.provider, tone: .accent)
                            }
                            Text([("\(candidate.host):\(candidate.port)"), candidate.description].compactMap { $0 }
                                    .joined(separator: " · "))
                                .dsDetail()
                                .lineLimit(2)
                        }
                        Spacer()
                        Button("Expose") { Task { await model.expose(candidate: candidate) } }
                            .dsButton()
                            .help("Share with the whole circle")
                            .busyOverlay(model.isBusy("candidate-\(candidate.name)"))
                    }
                }
            }
        }
    }

    @ViewBuilder private func remoteSection(_ remote: [RemoteServices]) -> some View {
        let machines = remote.filter { !$0.services.isEmpty }
        PanelSection("On other Macs") {
            if machines.isEmpty {
                EmptyRow(model.circle == nil ? "Join a circle to use services on other Macs."
                                             : "No other Mac shares services with this one.",
                         systemImage: "point.3.connected.trianglepath.dotted")
            }
            ForEach(machines) { group in
                VStack(alignment: .leading, spacing: 0) {
                    GroupHeader(machine: group.machine)
                    ForEach(group.services) { service in
                        PanelRow(showsDivider: service.id != group.services.last?.id || group.id != machines.last?.id) {
                            RemoteServiceRow(service: service, machine: group.machine)
                        }
                    }
                }
            }
        }
    }

    private func forwardsSection(_ forwards: [Forward]) -> some View {
        PanelSection("Forwards") {
            if forwards.isEmpty {
                EmptyRow("No forwards. Use Forward on a service to reach it on a local port.",
                         systemImage: "arrow.left.arrow.right")
            }
            ForEach(Array(forwards.enumerated()), id: \.element.id) { index, forward in
                PanelRow(showsDivider: index < forwards.count - 1) {
                    ForwardRow(forward: forward)
                }
            }
        }
    }
}

/// A service on another machine with Open and Forward actions.
private struct RemoteServiceRow: View {
    @Environment(AppModel.self) private var model
    let service: ServiceInfo
    let machine: Machine

    var body: some View {
        HStack(spacing: DS.Space.m) {
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                HStack(spacing: DS.Space.xs) {
                    Text(service.name).font(.dsRowTitleStrong)
                    Badge(service.serviceProtocol.title)
                    if service.isAutomatic { AutoBadge(provider: service.provider) }
                }
                Text(subtitle).dsDetail().lineLimit(2)
            }
            Spacer()
            if service.name == DesktopStatus.serviceName {
                Button("Open Screen") { Task { await model.openScreen(machine) } }
                    .dsButton()
                    .disabled(!machine.online)
                    .busyOverlay(model.isBusy("screen-\(machine.id)"))
            } else if let url = model.browserURL(for: service, on: machine) {
                Button("Open") { SystemActions.open(url) }
                    .dsButton()
                    .help(url.absoluteString)
            }
            if let forward = model.forward(for: service, on: machine) {
                Text(forward.url).font(.dsMono)
                CopyButton(text: forward.url)
            } else {
                Button("Forward") { Task { await model.forward(service, on: machine) } }
                    .dsButton()
                    .disabled(!machine.online)
                    .busyOverlay(model.isBusy("forward-\(machine.id)-\(service.name)"))
            }
        }
    }

    private var subtitle: String {
        var text = "\(service.name).\(machine.slug)"
        if let description = service.description { text += " · \(description)" }
        return text
    }
}

/// Full-panel form: expose a local port as a named service.
struct ExposeServicePage: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        let protocols = ServiceProtocol.choices(including: model.services?.local ?? [])
        VStack(alignment: .leading, spacing: DS.Space.l) {
            PageHeader(title: "Expose a Port") { model.page = nil }

            Form {
                TextField("Name", text: $model.exposeDraft.name, prompt: Text("web"))
                TextField("Local port", text: $model.exposeDraft.port, prompt: Text("3000"))
                Picker("Protocol", selection: $model.exposeDraft.protocolID) {
                    ForEach(protocols) { proto in
                        Text(proto.title).tag(proto.id)
                    }
                }
                TextField("Description", text: $model.exposeDraft.description, prompt: Text("Optional"))
            }

            VisibilityPicker(draft: $model.exposeDraft.visibility, machines: model.otherMembers)

            Text("Names use a-z, 0-9 and “-”. Other Macs reach it as **\(previewName)** (port \(model.exposeDraft.port.isEmpty ? "…" : model.exposeDraft.port) stays on 127.0.0.1 here).")
                .dsDetail()

            HStack {
                Spacer()
                Button("Cancel") { model.page = nil }
                Button("Expose") { Task { await model.expose() } }
                    .dsButton(.primary, size: .regular)
                    .keyboardShortcut(.defaultAction)
                    .busyOverlay(model.isBusy("expose"))
            }
        }
    }

    private var previewName: String {
        let name = model.exposeDraft.name.isEmpty ? "name" : model.exposeDraft.name.lowercased()
        return "\(name).\(model.me?.slug ?? "this-mac")"
    }
}
