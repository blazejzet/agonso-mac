import Foundation

// The vault (Rust `vault`, `GET /v1/vault`): secrets sealed to keys that never leave the
// user's phones. The Mac lists them; values come out only after an approval on a phone.

/// `GET /v1/vault` (Rust `VaultView`).
struct VaultSnapshot: Codable, Sendable, Hashable {
    /// Why the vault cannot be used here (no paid plan), if so.
    var unavailable: String?
    var ownKeyId: String?
    /// Phones whose keys new secrets are sealed to.
    var phones: [VaultPhone]
    var secrets: [VaultSecret]
    /// This Mac's requests waiting for a phone.
    var requests: [VaultRequest]

    /// A phone of the circle can answer an export.
    var canExport: Bool { phones.contains { $0.exports == true } }
}

struct VaultPhone: Codable, Sendable, Hashable, Identifiable {
    var machine: String
    var name: String
    var keyId: String
    /// It answers export requests (Agonso 0.6.23 or later on the phone).
    var exports: Bool?

    var id: String { machine }
}

struct VaultSecret: Codable, Sendable, Hashable, Identifiable {
    var name: String
    var note: String?
    var createdAt: UInt64
    /// The machine that sealed it.
    var createdBy: String?
    /// Phones that can open it.
    var readableBy: [String]

    var id: String { name }
}

struct VaultRequest: Codable, Sendable, Hashable, Identifiable {
    var id: String
    /// An export of every secret (`name` is `*`).
    var export: Bool?
    var name: String
    var reason: String
    var agent: String?
    var createdAt: UInt64
    var expiresAt: UInt64
    /// `waiting`, `answered` or `declined`.
    var state: String
}

/// A request as its caller sees it (Rust `VaultRequestState`).
struct VaultRequestState: Codable, Sendable, Hashable {
    var id: String
    var name: String
    var state: String
    var expiresAt: UInt64
    var value: String?
    var valueB64: String?
    var by: String?
}

/// The answer to an export (Rust `vault::Export`), the `value` of an answered export request.
struct VaultExport: Codable, Sendable {
    struct Secret: Codable, Sendable {
        var name: String
        var valueB64: String
    }

    var secrets: [Secret]
    /// Secrets the phone could not open (sealed for another phone).
    var missing: [String]?

    static func decode(_ text: String) throws -> VaultExport {
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode(VaultExport.self, from: Data(text.utf8))
    }
}
