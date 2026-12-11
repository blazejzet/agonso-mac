import AppKit
import SwiftUI

/// What one tile of the menu bar icon shows: one machine of the circle.
enum TrayTile: Hashable {
    /// No machine for this tile, or the machine is offline.
    case idle
    /// The machine is connected and no agent is working on it.
    case online
    /// Agents are working on the machine; `load` runs from 0 (one quiet session) to 1 (several busy ones).
    case working(load: Double)
}

extension AppModel {
    /// The seven tiles of the menu bar icon: this Mac in the middle, the other machines around it
    /// in the circle's order, so a machine keeps its tile. `nil` while the daemon is unreachable.
    var trayTiles: [TrayTile]? {
        guard connection == .connected, let status else { return nil }
        let others = (status.circle?.members ?? []).filter { !$0.isSelf }
        let machines = [status.me] + others
        let now = UInt64(Date.now.timeIntervalSince1970)
        var tiles = machines.prefix(MenuBarIconImage.tileCount).map { machine -> TrayTile in
            guard machine.isSelf || machine.online else { return .idle }
            let work = trayWork(on: machine.id, now: now)
            return work > 0 ? .working(load: min(1, (work - 0.3) / 2.7)) : .online
        }
        tiles += Array(repeating: .idle, count: MenuBarIconImage.tileCount - tiles.count)
        return tiles
    }

    /// How much is going on on a machine: a session that printed something in the last minute or
    /// an outside session that is working counts 1, a session that is open but quiet 0.3.
    private func trayWork(on machine: MachineID, now: UInt64) -> Double {
        var work = 0.0
        for session in agents?.machines.first(where: { $0.id == machine })?.sessions ?? [] where session.status.isRunning {
            let recent = session.lastOutputAt.map { now < $0 + 60 } ?? false
            work += recent ? 1 : 0.3
        }
        for session in external?.machines.first(where: { $0.id == machine })?.sessions ?? [] where session.isWorking {
            work += 1
        }
        return work
    }
}

/// The status item icon: seven tiles, one per machine. Grey: not connected; the menu bar's text
/// color (white on a dark bar): connected; blue, stronger with more work: agents are working there.
/// All tiles are outlines while the daemon is unreachable.
struct MenuBarIcon: View {
    let model: AppModel

    var body: some View {
        Image(nsImage: MenuBarIconImage.image(tiles: model.trayTiles))
            .accessibilityLabel("Agonso")
    }
}

enum MenuBarIconImage {
    static let tileCount = 7
    static let size = NSSize(width: 19, height: 18)

    /// The image is drawn when shown, so its colors follow the menu bar (light or dark).
    static func image(tiles: [TrayTile]?) -> NSImage {
        let image = NSImage(size: size, flipped: false) { rect in
            draw(tiles: tiles, in: rect)
            return true
        }
        image.isTemplate = false
        return image
    }

    static func draw(tiles: [TrayTile]?, in rect: NSRect) {
        // Pointy-top hexagons: one in the middle, six around it.
        let radius = rect.height / 5.2
        let step = radius * 3.0.squareRoot()
        let center = NSPoint(x: rect.midX, y: rect.midY)
        var centers = [center]
        // Clockwise from the upper right.
        for k in 0..<6 {
            let angle = (60.0 - Double(k) * 60.0) * .pi / 180
            centers.append(NSPoint(x: center.x + step * cos(angle), y: center.y + step * sin(angle)))
        }
        for (index, point) in centers.enumerated() {
            let path = hexagon(at: point, radius: radius * (tiles == nil ? 0.78 : 0.88))
            path.lineJoinStyle = .round
            guard let tiles else {
                NSColor.labelColor.withAlphaComponent(0.55).setStroke()
                path.lineWidth = 0.9
                path.stroke()
                continue
            }
            color(of: index < tiles.count ? tiles[index] : .idle).setFill()
            path.fill()
        }
    }

    static func color(of tile: TrayTile) -> NSColor {
        switch tile {
        case .idle:
            return NSColor.labelColor.withAlphaComponent(0.28)
        case .online:
            return NSColor.labelColor
        case .working(let load):
            // From a medium blue to a strong, bright one.
            let t = CGFloat(max(0, min(1, load)))
            let dark = NSAppearance.currentDrawing().bestMatch(from: [.darkAqua, .vibrantDark, .aqua, .vibrantLight])
                .map { $0 == .darkAqua || $0 == .vibrantDark } ?? false
            let from: (CGFloat, CGFloat, CGFloat) = dark ? (0.27, 0.43, 0.72) : (0.42, 0.58, 0.86)
            let to: (CGFloat, CGFloat, CGFloat) = dark ? (0.16, 0.68, 1.00) : (0.00, 0.36, 1.00)
            return NSColor(srgbRed: from.0 + (to.0 - from.0) * t, green: from.1 + (to.1 - from.1) * t,
                           blue: from.2 + (to.2 - from.2) * t, alpha: 1)
        }
    }

    private static func hexagon(at center: NSPoint, radius: CGFloat) -> NSBezierPath {
        let path = NSBezierPath()
        for k in 0..<6 {
            let angle = (90.0 + Double(k) * 60.0) * .pi / 180
            let point = NSPoint(x: center.x + radius * cos(angle), y: center.y + radius * sin(angle))
            if k == 0 { path.move(to: point) } else { path.line(to: point) }
        }
        path.close()
        return path
    }

    #if DEBUG
    /// Writes sample icons (light and dark bar) as PNG files, enlarged, and exits.
    @MainActor
    static func renderSamplesAndExit(directory: String) -> Never {
        let samples: [(String, [TrayTile]?)] = [
            ("unreachable", nil),
            ("alone", [.online, .idle, .idle, .idle, .idle, .idle, .idle]),
            ("four-online", [.online, .online, .online, .idle, .online, .idle, .idle]),
            ("working", [.working(load: 0.1), .online, .working(load: 0.5), .idle, .working(load: 1), .idle, .idle]),
        ]
        let scale: CGFloat = 8
        for dark in [false, true] {
            let width = Int(size.width * scale) * samples.count
            let height = Int(size.height * scale)
            let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width, pixelsHigh: height, bitsPerSample: 8,
                                          samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                          colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: bitmap)
            NSAppearance(named: dark ? .darkAqua : .aqua)!.performAsCurrentDrawingAppearance {
                (dark ? NSColor(white: 0.16, alpha: 1) : NSColor(white: 0.88, alpha: 1)).setFill()
                NSRect(x: 0, y: 0, width: width, height: height).fill()
                let transform = NSAffineTransform()
                transform.scale(by: scale)
                transform.concat()
                for (index, sample) in samples.enumerated() {
                    draw(tiles: sample.1, in: NSRect(x: CGFloat(index) * size.width, y: 0, width: size.width, height: size.height))
                }
            }
            NSGraphicsContext.restoreGraphicsState()
            let url = URL(fileURLWithPath: directory).appendingPathComponent(dark ? "icon-dark.png" : "icon-light.png")
            try? bitmap.representation(using: .png, properties: [:])?.write(to: url)
        }
        exit(0)
    }
    #endif
}
