import Foundation

/// A daemon setting that can be undecided: the key is missing (an older daemon that doesn't
/// know it), `null` (known, not decided yet) or a value. Plain optionals cannot tell the first two
/// apart, because synthesized decoding treats a missing key and `null` alike.
///
/// Used as a non-optional property of a synthesized `Codable` type; the `KeyedDecodingContainer`
/// overload below is picked by the synthesized code (it is more specific than the generic
/// `decode`), so a missing key decodes as `.unsupported` instead of failing.
enum OptionalSetting<Value: Codable & Sendable & Hashable>: Codable, Sendable, Hashable {
    /// The daemon doesn't report the setting (an older version).
    case unsupported
    /// The setting exists but has no value yet (`null`).
    case unset
    case value(Value)

    init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        self = container.decodeNil() ? .unset : .value(try container.decode(Value.self))
    }

    func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .unsupported, .unset: try container.encodeNil()
        case let .value(value): try container.encode(value)
        }
    }

    /// The value, if one is set.
    var value: Value? {
        if case let .value(value) = self { return value }
        return nil
    }

    var isSupported: Bool { self != .unsupported }
}

extension KeyedDecodingContainer {
    func decode<Value>(_ type: OptionalSetting<Value>.Type, forKey key: Key) throws -> OptionalSetting<Value> {
        guard contains(key) else { return .unsupported }
        if try decodeNil(forKey: key) { return .unset }
        return .value(try decode(Value.self, forKey: key))
    }
}

extension KeyedEncodingContainer {
    mutating func encode<Value>(_ value: OptionalSetting<Value>, forKey key: Key) throws {
        switch value {
        case .unsupported: break // leave the key out, as the daemon did
        case .unset: try encodeNil(forKey: key)
        case let .value(inner): try encode(inner, forKey: key)
        }
    }
}
