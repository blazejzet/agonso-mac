import Foundation

/// Connecting the coding agents installed on this Mac (Claude Code, Codex, Cursor, VS Code, ...)
/// to Agonso: the daemon registers its MCP server and instructions in their configurations.
extension AppModel {
    /// `GET /v1/integrations` reads every agent's configuration; fetch it at most this often.
    static let integrationsInterval: TimeInterval = 10

    /// Fetch the integrations when due; an older daemon without the route marks them as unsupported.
    func refreshIntegrationsIfDue(_ api: APIClient) async throws {
        guard Date.now.timeIntervalSince(lastIntegrationsFetch) >= Self.integrationsInterval else { return }
        lastIntegrationsFetch = .now
        do {
            integrations = try await api.integrations()
            integrationsUnsupported = false
        } catch APIError.http(404), APIError.daemon(404, _) {
            integrationsUnsupported = true
        }
    }

    /// The master switch: connect (or disconnect) every detected agent. Disconnecting removes
    /// Agonso's entries again; turning it on also clears the per-agent switches.
    func setAllIntegrations(connect: Bool) async {
        await setIntegration(nil, connect: connect)
    }

    /// Connect or disconnect one agent (`nil`: every agent).
    func setIntegration(_ id: String?, connect: Bool) async {
        await perform(Self.integrationKey(id)) { api in
            self.integrations = try await api.setIntegration(IntegrationRequest(id: id, connect: connect))
            self.lastIntegrationsFetch = .now
        }
    }

    static func integrationKey(_ id: String?) -> String { "integration-\(id ?? "all")" }

    /// Some integration switch is being changed (the per-agent switches wait for the master one).
    var isChangingIntegrations: Bool { isBusy(Self.integrationKey(nil)) }
}
