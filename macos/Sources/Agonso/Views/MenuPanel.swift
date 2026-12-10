import AppKit
import SwiftUI

/// The root view of the menu bar window: header, tab bar, then a scrolling area with whatever
/// needs the user (waiting agents, relay limit, updates, the VS Code extension question) above
/// the selected tab (or a full-panel form), a footer, and error/notice messages.
///
/// The panel has a fixed size and messages float over the section area: a `MenuBarExtra`
/// window that shrinks while open leaves drawing artifacts behind, so it never resizes itself.
struct MenuPanel: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(spacing: 0) {
            PanelHeader()
                .padding(.horizontal, DS.Space.panelInset)
                .padding(.top, DS.Space.l)
                .padding(.bottom, DS.Space.m)

            if model.page == nil, model.status != nil {
                PanelTabBar()
                    .padding(.horizontal, DS.Space.l)
                    .padding(.bottom, DS.Space.s)
            }

            Divider()

            ScrollView {
                VStack(alignment: .leading, spacing: DS.Space.section) {
                    content
                }
                .padding(.horizontal, DS.Space.panelInset)
                .padding(.vertical, DS.Space.l)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(maxHeight: .infinity)
            .overlay(alignment: .bottom) { PanelMessages() }

            Divider()
            PanelFooter()
                .padding(.horizontal, DS.Space.panelInset)
                .padding(.vertical, DS.Space.s)
        }
        .frame(width: Self.size.width, height: Self.size.height)
        .background(WindowVisibilityObserver { model.setPanelVisible($0) })
    }

    /// Size of the panel (fixed; see the type's documentation).
    static let size = CGSize(width: 500, height: 640)
    /// How long an informational notice stays up.
    static let noticeDuration: Duration = .seconds(6)

    @ViewBuilder private var content: some View {
        if case let .failed(message) = model.connection, model.status == nil {
            DisconnectedView(message: message)
        } else if model.status == nil {
            VStack(spacing: DS.Space.m) {
                ProgressView()
                Text("Starting Agonso…").font(.dsBody).foregroundStyle(.secondary)
            }
            .frame(maxWidth: .infinity)
            .padding(.top, 80)
        } else if let page = model.page {
            pageView(page)
        } else {
            PanelTabContent()
        }
    }

    @ViewBuilder private func pageView(_ page: PanelPage) -> some View {
        switch page {
        case .addMac, .joinCircle: PairingPage()
        case .exposeService: ExposeServicePage()
        case let .shareModel(server): ShareModelPage(server: server)
        case .linkWorkshop: LinkWorkshopPage()
        case .newSession: NewSessionPage()
        case let .sendInput(ref): SendInputPage(ref: ref)
        case let .externalSession(ref): ExternalSessionPage(ref: ref)
        }
    }
}

/// What needs the user, then the selected tab.
struct PanelTabContent: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        AttentionStack()
        switch model.tab {
        case .circle: CircleSection()
        case .agents: AgentsSection()
        case .projects: ProjectsSection()
        case .services: ServicesSection()
        case .models: ModelsSection()
        case .workshop: WorkshopSection()
        case .settings: SettingsSection()
        }
    }
}

/// Everything that needs the user, shown above every tab, most urgent first: agents waiting for
/// an answer, the relay limit, an update to finish or install, and the VS Code extension question.
struct AttentionStack: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let waiting = !model.sessionsNeedingAttention.isEmpty
        let usage = model.showsUsageBanner ? model.circleUsage : nil
        let update = model.showsUpdateBanner ? model.update : nil
        let vsCode = model.showsVSCodeExtensionPrompt
        if waiting || usage != nil || update != nil || vsCode {
            VStack(alignment: .leading, spacing: DS.Space.m) {
                if waiting { NeedsYouSection() }
                if let usage { UsageBanner(usage: usage) }
                if let update { UpdateBanner(update: update) }
                if vsCode { VSCodeExtensionPrompt() }
            }
            .animation(DS.animation, value: vsCode)
        }
    }
}
