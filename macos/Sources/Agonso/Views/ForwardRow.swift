import SwiftUI

/// A local forward in the Services tab. Automatic forwards (dev servers of sessions this Mac
/// started elsewhere) say where they come from and cannot be stopped by hand: Agonso removes
/// them when the dev server stops.
struct ForwardRow: View {
    @Environment(AppModel.self) private var model
    let forward: Forward

    var body: some View {
        let service = model.service(for: forward)
        HStack(spacing: DS.Space.m) {
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                HStack(spacing: DS.Space.xs) {
                    Text("\(forward.service).\(forward.machine.slug)").font(.dsRowTitleStrong)
                    if forward.auto { AutoBadge(provider: ServiceInfo.sessionProvider) }
                }
                Text(forward.url).font(.dsMono).foregroundStyle(.secondary)
                    .textSelection(.enabled)
                if forward.auto {
                    Text("From \(service?.description ?? "an agent session") on \(forward.machine.name)")
                        .dsDetail()
                        .lineLimit(2)
                }
            }
            Spacer()
            if forward.auto, service?.serviceProtocol.isWeb ?? true,
               let url = URL(string: "http://localhost:\(forward.localPort)") {
                Button("Open") { SystemActions.open(url) }
                    .dsButton()
                    .help(url.absoluteString)
            }
            CopyButton(text: forward.url)
            if !forward.auto {
                Button("Stop") { Task { await model.unforward(forward) } }
                    .dsButton()
                    .busyOverlay(model.isBusy("unforward-\(forward.localPort)"))
            }
        }
    }
}

/// "auto" label for services and forwards Agonso created by itself, with an explanation.
struct AutoBadge: View {
    /// Provider of the service (`session` or `docker-auto`).
    let provider: String

    var body: some View {
        Badge("auto", tone: .automatic)
            .help(explanation)
    }

    private var explanation: String {
        switch provider {
        case ServiceInfo.dockerAutoProvider:
            "A Docker container shared with the circle automatically (Settings → Automation)."
        default:
            "A dev server started by an agent session. Only the Mac that started the session can reach it, "
                + "and it appears there on localhost automatically. It goes away when the dev server stops."
        }
    }
}
