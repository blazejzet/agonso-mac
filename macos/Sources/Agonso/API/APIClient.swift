import Foundation

/// Errors produced by `APIClient`.
enum APIError: LocalizedError, Sendable {
    /// The daemon answered with `{"error": "..."}` (usually HTTP 400).
    case daemon(status: Int, message: String)
    /// The daemon could not be reached (not running, wrong port, ...).
    case unreachable(String)
    /// The response was not the expected JSON.
    case decoding(path: String, detail: String)
    /// An HTTP error without an error body.
    case http(status: Int)

    /// The daemon rejected our token: it restarted (new token in
    /// `control.json`), so reconnect instead of reporting an error.
    var isStaleToken: Bool {
        if case .daemon(status: 401, _) = self { return true }
        return false
    }

    var errorDescription: String? {
        switch self {
        case let .daemon(_, message): message
        case let .unreachable(detail): "The Agonso daemon is not reachable (\(detail))."
        case let .decoding(path, detail): "Unexpected response from \(path): \(detail)"
        case let .http(status): "The daemon returned HTTP \(status)."
        }
    }
}

/// A small async client for the daemon's local control API.
///
/// It only knows how to send JSON and decode JSON; the typed endpoints live in
/// `APIClient+Endpoints.swift`. Requests carry `Authorization: Bearer <token>`.
struct APIClient: Sendable {
    let baseURL: URL
    let token: String
    private let session: URLSession

    init(baseURL: URL, token: String, timeout: TimeInterval = 15) {
        self.baseURL = baseURL
        self.token = token
        let configuration = URLSessionConfiguration.ephemeral
        configuration.timeoutIntervalForRequest = timeout
        configuration.connectionProxyDictionary = [:] // never route 127.0.0.1 through a proxy
        session = URLSession(configuration: configuration)
    }

    init(control: ControlInfo) {
        self.init(baseURL: control.baseURL, token: control.token)
    }

    /// The same client with another request timeout, for the few calls that legitimately take
    /// longer than the default (e.g. moving a project, which packs and transfers a repository).
    func withTimeout(_ timeout: TimeInterval) -> APIClient {
        APIClient(baseURL: baseURL, token: token, timeout: timeout)
    }

    /// For requests the daemon may first ask about on this Mac's screen (joining a circle,
    /// adding a machine, approving a script, loosening a setting): its dialog waits 90 s.
    var asking: APIClient { withTimeout(120) }

    // MARK: Verbs

    func get<Response: Decodable>(_ path: String, as type: Response.Type = Response.self) async throws -> Response {
        try await send("GET", path, body: Optional<EmptyBody>.none)
    }

    func post<Response: Decodable>(_ path: String, body: some Encodable = EmptyBody(),
                                   as type: Response.Type = Response.self) async throws -> Response {
        try await send("POST", path, body: body)
    }

    func patch<Response: Decodable>(_ path: String, body: some Encodable,
                                    as type: Response.Type = Response.self) async throws -> Response {
        try await send("PATCH", path, body: body)
    }

    func delete<Response: Decodable>(_ path: String, as type: Response.Type = Response.self) async throws -> Response {
        try await send("DELETE", path, body: Optional<EmptyBody>.none)
    }

    // MARK: Transport

    private func send<Body: Encodable, Response: Decodable>(_ method: String, _ path: String, body: Body?) async throws -> Response {
        guard let url = URL(string: path, relativeTo: baseURL) else {
            throw APIError.unreachable("invalid path \(path)")
        }
        var request = URLRequest(url: url)
        request.httpMethod = method
        request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        request.setValue("application/json", forHTTPHeaderField: "Accept")
        if let body {
            request.setValue("application/json", forHTTPHeaderField: "Content-Type")
            request.httpBody = try Self.encoder().encode(body)
        }

        let data: Data
        let response: URLResponse
        do {
            (data, response) = try await session.data(for: request)
        } catch let error as URLError where error.code == .cancelled {
            throw CancellationError()
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            throw APIError.unreachable(error.localizedDescription)
        }

        let status = (response as? HTTPURLResponse)?.statusCode ?? 0
        guard (200..<300).contains(status) else {
            if let body = try? Self.decoder().decode(ErrorBody.self, from: data) {
                throw APIError.daemon(status: status, message: body.error)
            }
            throw APIError.http(status: status)
        }
        do {
            return try Self.decoder().decode(Response.self, from: data)
        } catch {
            throw APIError.decoding(path: path, detail: Self.describe(error))
        }
    }

    static func decoder() -> JSONDecoder {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return decoder
    }

    static func encoder() -> JSONEncoder {
        let encoder = JSONEncoder()
        encoder.keyEncodingStrategy = .convertToSnakeCase
        return encoder
    }

    /// A readable one-line description of a `DecodingError`.
    static func describe(_ error: Error) -> String {
        func path(_ context: DecodingError.Context) -> String {
            context.codingPath.map { $0.intValue.map(String.init) ?? $0.stringValue }.joined(separator: ".")
        }
        switch error {
        case let DecodingError.keyNotFound(key, context): return "missing '\(key.stringValue)' at '\(path(context))'"
        case let DecodingError.typeMismatch(_, context): return "type mismatch at '\(path(context))': \(context.debugDescription)"
        case let DecodingError.valueNotFound(_, context): return "null value at '\(path(context))'"
        case let DecodingError.dataCorrupted(context): return "corrupted data at '\(path(context))': \(context.debugDescription)"
        default: return error.localizedDescription
        }
    }
}

extension String {
    /// Percent-encodes the string for use as a single URL path segment.
    var pathSegmentEncoded: String {
        var allowed = CharacterSet.urlPathAllowed
        allowed.remove(charactersIn: "/?#")
        return addingPercentEncoding(withAllowedCharacters: allowed) ?? self
    }

    /// Percent-encodes the string for use as a query parameter value.
    var queryValueEncoded: String {
        var allowed = CharacterSet.urlQueryAllowed
        allowed.remove(charactersIn: "&+=?#")
        return addingPercentEncoding(withAllowedCharacters: allowed) ?? self
    }
}
