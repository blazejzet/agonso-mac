#if DEBUG
import AppKit
import SwiftUI

/// `Agonso --render-panel <dir> [--dark] [--samples]` (debug builds only): renders the menu bar
/// panel for every tab, plus the full (unscrolled) content of each tab, into PNG files, using the
/// running daemon's data. For checking the design without clicking through the menu bar.
/// Only reads from the daemon. `--samples` adds fixture data for states a daemon rarely shows
/// (relay usage over the limit, the VS Code extension prompt, your own relay).
@MainActor
enum PanelRenderer {
    static func runAndExit(directory: String, dark: Bool, samples: Bool) -> Never {
        _ = NSApplication.shared
        NSApp.setActivationPolicy(.accessory)
        Task { @MainActor in
            await render(to: URL(fileURLWithPath: directory), dark: dark, samples: samples)
            exit(0)
        }
        NSApp.run()
        exit(0)
    }

    private static func render(to directory: URL, dark: Bool, samples: Bool) async {
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        let model = AppModel()
        model.setPanelVisible(true)
        await model.refresh()
        await model.refreshUsage(force: true)
        if samples { model.applyRenderSamples() }
        let suffix = dark ? "-dark" : ""
        for tab in PanelTab.allCases {
            model.tab = tab
            for _ in 0..<3 {
                // The offscreen window reports the panel as hidden after each snapshot.
                model.setPanelVisible(true)
                await model.refresh()
                try? await Task.sleep(for: .milliseconds(400))
            }
            if samples { model.applyRenderSamples() }
            await snapshot(MenuPanel().environment(model), size: MenuPanel.size, dark: dark,
                     to: directory.appendingPathComponent("panel-\(tab.rawValue)\(suffix).png"))
            let full = VStack(alignment: .leading, spacing: DS.Space.section) { PanelTabContent() }
                .padding(DS.Space.l)
                .frame(width: MenuPanel.size.width, alignment: .topLeading)
                .background(Color(nsColor: .windowBackgroundColor))
                .environment(model)
            await snapshot(full, size: nil, dark: dark,
                     to: directory.appendingPathComponent("full-\(tab.rawValue)\(suffix).png"))
        }
        model.tab = .circle
        model.beginPairing(.add)
        await snapshot(MenuPanel().environment(model), size: MenuPanel.size, dark: dark,
                 to: directory.appendingPathComponent("page-add-mac\(suffix).png"))
        await model.endPairing()
        print("rendered into \(directory.path)")
    }

    /// Renders `view` in an offscreen window (so AppKit-backed controls draw) into a PNG.
    private static func snapshot(_ view: some View, size: CGSize?, dark: Bool, to url: URL) async {
        NSApp.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        let host = NSHostingView(rootView: AnyView(view.background(Color(nsColor: .windowBackgroundColor))))
        let fitting = size ?? {
            host.frame = NSRect(x: 0, y: 0, width: MenuPanel.size.width, height: 100)
            return host.fittingSize
        }()
        let frame = NSRect(origin: .zero, size: CGSize(width: fitting.width, height: max(fitting.height, 40)))
        let window = NSWindow(contentRect: frame.offsetBy(dx: -10_000, dy: -10_000), styleMask: [.borderless],
                              backing: .buffered, defer: false)
        window.appearance = NSAppearance(named: dark ? .darkAqua : .aqua)
        window.backgroundColor = .windowBackgroundColor
        window.contentView = host
        host.frame = frame
        window.orderFrontRegardless()
        host.layoutSubtreeIfNeeded()
        try? await Task.sleep(for: .milliseconds(600))
        host.layoutSubtreeIfNeeded()
        guard let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) else { return }
        host.cacheDisplay(in: host.bounds, to: rep)
        try? rep.representation(using: .png, properties: [:])?.write(to: url)
        window.orderOut(nil)
    }
}

extension AppModel {
    /// Fixture states for `--samples`: the circle over its relay limit (throttled) and an
    /// undecided `vscode_extension_auto`, so the banner, the card and the prompt can be seen.
    func applyRenderSamples() {
        if let sample = try? APIClient.decoder().decode(UsageSnapshot.self, from: Data(SelfTest.usageOverJSON.utf8)) {
            usage = sample
            usageUnsupported = false
            usageExpanded = true
        }
        if var config {
            config.vscodeExtensionAuto = .unset
            // Your own relay.
            config.relayUrl = "https://relay.example.com"
            config.disableRelay = false
            setConfigForRendering(config)
        }
        vsCodePromptHandled = false
        UserDefaults.standard.removeObject(forKey: AppModel.vsCodePromptDismissedKey)
        UserDefaults.standard.removeObject(forKey: AppModel.dismissedUsageBannerKey)
    }
}
#endif
