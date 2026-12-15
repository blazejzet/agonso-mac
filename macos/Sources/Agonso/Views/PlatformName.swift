/// How a machine's platform, as it reports it (`macos`, `ios`, `tvos`...), is shown.
enum PlatformName {
    static func symbol(_ platform: String?) -> String {
        switch platform {
        case "ios": "iphone"
        case "tvos": "appletv"
        default: "laptopcomputer"
        }
    }

    static func text(_ platform: String) -> String {
        switch platform {
        case "ios": "iOS"
        case "tvos": "tvOS"
        case "macos": "macOS"
        default: platform
        }
    }
}
