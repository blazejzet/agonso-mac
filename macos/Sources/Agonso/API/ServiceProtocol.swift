import Foundation

/// Describes a service protocol hint (`ServiceInfo.protocol`) for the user interface.
///
/// The daemon treats the protocol as a free-form hint, so the app must cope with
/// values it has never seen: `lookup(_:)` returns a generic descriptor for those.
/// To support a new protocol, add a descriptor to `known`; protocols that appear in
/// API responses are offered in the "Expose" form automatically (`choices(including:)`).
struct ServiceProtocol: Sendable, Hashable, Identifiable {
    /// The wire value, e.g. `http`.
    let id: String
    /// Human-readable name.
    let title: String
    /// Speaks HTTP, so it can be opened in a browser through the by-name proxy.
    let isWeb: Bool

    /// Protocols the daemon documents today (`http`, `https`, `tcp`, `openai`, and `vnc` for
    /// shared screens). `https`: a server that speaks TLS; the by-name proxy still serves it as
    /// http://<name>.<machine>.localhost and speaks TLS to it.
    static let known: [ServiceProtocol] = [
        ServiceProtocol(id: "http", title: "HTTP", isWeb: true),
        ServiceProtocol(id: "https", title: "HTTPS", isWeb: true),
        ServiceProtocol(id: "tcp", title: "TCP", isWeb: false),
        ServiceProtocol(id: "openai", title: "OpenAI API", isWeb: true),
        ServiceProtocol(id: "vnc", title: "Screen Sharing", isWeb: false),
    ]

    /// The default for new services.
    static let defaultID = "http"

    /// Descriptor for a wire value; unknown values are shown as-is and treated as non-web.
    static func lookup(_ id: String) -> ServiceProtocol {
        known.first { $0.id == id } ?? ServiceProtocol(id: id, title: id.uppercased(), isWeb: false)
    }

    /// Known protocols plus any others seen in `services`, in a stable order.
    static func choices(including services: [ServiceInfo]) -> [ServiceProtocol] {
        var result = known
        for service in services where !result.contains(where: { $0.id == service.protocolName }) {
            result.append(lookup(service.protocolName))
        }
        return result
    }
}
