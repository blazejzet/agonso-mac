import AppKit
import SwiftUI

/// The app's small design system: spacing, radii, typography roles, semantic colors and button
/// roles. Views use these instead of literal paddings, fonts and colors so the panel stays
/// consistent; the reusable building blocks (sections, rows, pills, banners, empty states, bars)
/// live in `Components.swift` and `StatusViews.swift`.
enum DS {
    /// Spacing scale (points).
    enum Space {
        static let xxs: CGFloat = 2
        static let xs: CGFloat = 4
        static let s: CGFloat = 6
        static let m: CGFloat = 8
        static let l: CGFloat = 12
        static let xl: CGFloat = 16
        static let xxl: CGFloat = 24
        /// Between sections of a tab.
        static let section: CGFloat = 18
        /// Horizontal inset of the panel's content.
        static let panelInset: CGFloat = 16
    }

    /// Corner radii.
    enum Radius {
        static let small: CGFloat = 5
        static let control: CGFloat = 7
        static let card: CGFloat = 10
    }

    /// Fixed widths that keep columns aligned.
    enum Size {
        /// Leading icon column of rows.
        static let icon: CGFloat = 18
        /// Square icon buttons.
        static let iconButton: CGFloat = 22
        static let dot: CGFloat = 8
    }

    /// Default animation for small state changes.
    static let animation: Animation = .easeOut(duration: 0.18)
}

// MARK: - Typography

/// Typography roles; all are text styles, so they follow the system's text size.
extension Font {
    /// Title of a full-panel page.
    static let dsPageTitle = Font.headline
    /// Header of a section.
    static let dsSectionTitle = Font.subheadline.weight(.semibold)
    /// Header of a group inside a section (e.g. a machine).
    static let dsGroupTitle = Font.callout.weight(.semibold)
    /// Main line of a row.
    static let dsRowTitle = Font.body
    /// Main line of a row that names a thing (service, project, file).
    static let dsRowTitleStrong = Font.body.weight(.medium)
    /// Explanations and body text inside rows and banners.
    static let dsBody = Font.callout
    /// Secondary lines (details, hints).
    static let dsDetail = Font.caption
    /// The smallest text (state lines, chips).
    static let dsMicro = Font.caption2
    /// Identifiers: slugs, paths, addresses.
    static let dsMono = Font.caption.monospaced()
    /// Identifiers shown at row-title size.
    static let dsMonoBody = Font.callout.monospaced()
    /// Large one-time codes.
    static let dsCode = Font.system(.title, design: .monospaced).weight(.semibold)
}

extension View {
    /// A secondary detail line: small, secondary color, wraps instead of truncating.
    func dsDetail() -> some View {
        font(.dsDetail)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
    }
}

// MARK: - Semantic colors

/// A semantic tone used by pills, badges, banners, bars and status icons. `text` is darker in
/// light mode than `color` so small colored text keeps enough contrast.
enum Tone: Sendable, Hashable {
    case neutral, accent, success, warning, danger, automatic

    /// Symbols, dots, bars.
    var color: Color {
        switch self {
        case .neutral: Color.secondary
        case .accent: Color.accentColor
        case .success: Color(nsColor: .systemGreen)
        case .warning: Color(nsColor: .systemOrange)
        case .danger: Color(nsColor: .systemRed)
        case .automatic: Color(nsColor: .systemPurple)
        }
    }

    /// Readable colored text on the panel's backgrounds.
    var text: Color {
        switch self {
        case .neutral: Color.secondary
        case .accent: Color.accentColor
        case .success: .dynamic(light: NSColor(srgbRed: 0.10, green: 0.50, blue: 0.20, alpha: 1), dark: .systemGreen)
        case .warning: .dynamic(light: NSColor(srgbRed: 0.68, green: 0.36, blue: 0.00, alpha: 1), dark: .systemOrange)
        case .danger: .dynamic(light: NSColor(srgbRed: 0.76, green: 0.12, blue: 0.12, alpha: 1), dark: .systemRed)
        case .automatic: .dynamic(light: NSColor(srgbRed: 0.48, green: 0.24, blue: 0.72, alpha: 1), dark: .systemPurple)
        }
    }

    /// Tinted background (pills, banners).
    var fill: Color { color.opacity(self == .neutral ? 0.12 : 0.13) }

    /// Border of tinted cards.
    var stroke: Color { color.opacity(0.30) }
}

extension Color {
    /// A color that differs between light and dark appearance.
    static func dynamic(light: NSColor, dark: NSColor) -> Color {
        Color(nsColor: NSColor(name: nil) { appearance in
            appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua ? dark : light
        })
    }

    /// Background of cards (grouped sections).
    static let dsCard = Color.dynamic(light: NSColor.white.withAlphaComponent(0.78),
                                      dark: NSColor.white.withAlphaComponent(0.06))
    /// Border of cards.
    static let dsCardStroke = Color.dynamic(light: NSColor.black.withAlphaComponent(0.08),
                                            dark: NSColor.white.withAlphaComponent(0.10))
    /// Background of inset wells (code, previews, key/value grids).
    static let dsWell = Color.dynamic(light: NSColor.black.withAlphaComponent(0.045),
                                      dark: NSColor.white.withAlphaComponent(0.07))
}

extension View {
    /// The card look of sections: rounded, filled, hairline border. A `tone` tints it (banners).
    func dsCard(_ tone: Tone? = nil, radius: CGFloat = DS.Radius.card) -> some View {
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        return background(tone?.fill ?? Color.dsCard, in: shape)
            .overlay(shape.strokeBorder(tone?.stroke ?? Color.dsCardStroke, lineWidth: 1))
    }

    /// An inset well (one-time codes, previews, key/value grids).
    func dsWell(padding: CGFloat = DS.Space.m) -> some View {
        self.padding(padding)
            .background(Color.dsWell, in: RoundedRectangle(cornerRadius: DS.Radius.control, style: .continuous))
    }
}

// MARK: - Buttons

/// Button roles. Primary: the one main action of a place (prominent). Secondary: everything
/// else. Destructive: removes or stops something (red label). Link: inline text actions.
enum ButtonRoleStyle {
    case primary, secondary, destructive, link
}

extension View {
    /// Applies a button role and size consistently.
    @ViewBuilder
    func dsButton(_ role: ButtonRoleStyle = .secondary, size: ControlSize = .small) -> some View {
        switch role {
        case .primary: buttonStyle(.borderedProminent).controlSize(size)
        case .secondary: buttonStyle(.bordered).controlSize(size)
        case .destructive: buttonStyle(.bordered).tint(.red).controlSize(size)
        case .link: buttonStyle(.link).controlSize(size)
        }
    }
}
