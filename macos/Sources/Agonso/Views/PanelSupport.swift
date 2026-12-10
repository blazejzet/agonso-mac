import AppKit
import SwiftUI

/// Errors stay until dismissed; notices go away by themselves.
struct PanelMessages: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        VStack(spacing: DS.Space.s) {
            if let notice = model.notice {
                MessageCard(tone: .accent, systemImage: "info.circle.fill", text: notice.message,
                            copyable: notice.copyable) { model.notice = nil }
                    .task(id: notice) {
                        try? await Task.sleep(for: MenuPanel.noticeDuration)
                        if model.notice == notice { model.notice = nil }
                    }
            }
            if let error = model.errorMessage {
                MessageCard(tone: .warning, systemImage: "exclamationmark.triangle.fill", text: error,
                            copyable: nil) { model.errorMessage = nil }
            }
        }
        .padding(DS.Space.m)
        .animation(DS.animation, value: model.notice)
        .animation(DS.animation, value: model.errorMessage)
    }
}

/// A dismissable message floating over the bottom of the section area.
private struct MessageCard: View {
    let tone: Tone
    let systemImage: String
    let text: String
    let copyable: String?
    let dismiss: () -> Void

    var body: some View {
        HStack(alignment: .top, spacing: DS.Space.m) {
            Image(systemName: systemImage)
                .foregroundStyle(tone.color)
                .accessibilityHidden(true)
            Text(text)
                .font(.dsBody)
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
                .lineLimit(6)
            Spacer(minLength: 0)
            if let copyable { CopyButton(text: copyable) }
            IconButton(systemImage: "xmark", help: "Dismiss", action: dismiss)
        }
        .padding(.horizontal, DS.Space.l)
        .padding(.vertical, DS.Space.m)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: DS.Radius.card, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: DS.Radius.card, style: .continuous).strokeBorder(tone.stroke))
        .shadow(color: .black.opacity(0.14), radius: 8, y: 2)
        .transition(.move(edge: .bottom).combined(with: .opacity))
        .accessibilityElement(children: .contain)
    }
}

/// Shown when the daemon cannot be reached or started.
struct DisconnectedView: View {
    @Environment(AppModel.self) private var model
    let message: String

    var body: some View {
        VStack(spacing: DS.Space.l) {
            Image(systemName: "bolt.horizontal.circle")
                .font(.system(size: 40, weight: .light))
                .foregroundStyle(.secondary)
                .accessibilityHidden(true)
            VStack(spacing: DS.Space.xs) {
                Text("Agonso is not running").font(.title3.weight(.semibold))
                Text("The app couldn't reach the Agonso daemon on this Mac.")
                    .font(.dsBody)
                    .foregroundStyle(.secondary)
            }
            Text(message)
                .font(.dsDetail)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .textSelection(.enabled)
                .frame(maxWidth: .infinity)
                .dsWell()
            HStack {
                Button("Try Again") { Task { await model.refresh() } }
                    .dsButton(.primary, size: .regular)
                    .keyboardShortcut(.defaultAction)
                Button("Show Log") { SystemActions.open(model.daemon.home.daemonLog) }
                    .dsButton(.secondary, size: .regular)
            }
        }
        .frame(maxWidth: .infinity)
        .padding(.top, DS.Space.xxl)
    }
}

/// Reports whether the hosting window is on screen, so polling can follow the panel.
/// (`onAppear`/`onDisappear` are not reliable for `MenuBarExtra` windows.)
struct WindowVisibilityObserver: NSViewRepresentable {
    let onChange: @MainActor (Bool) -> Void

    func makeNSView(context: Context) -> ObserverView {
        let view = ObserverView()
        view.onChange = onChange
        return view
    }

    func updateNSView(_ nsView: ObserverView, context: Context) {
        nsView.onChange = onChange
    }

    final class ObserverView: NSView {
        var onChange: (@MainActor (Bool) -> Void)?
        private var observers: [NSObjectProtocol] = []

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            observers.forEach(NotificationCenter.default.removeObserver)
            observers = []
            guard let window else { return }
            let names: [Notification.Name] = [
                NSWindow.didChangeOcclusionStateNotification,
                NSWindow.didBecomeKeyNotification,
                NSWindow.willCloseNotification,
            ]
            for name in names {
                observers.append(NotificationCenter.default.addObserver(forName: name, object: window, queue: .main) {
                    [weak self] notification in
                    let closing = notification.name == NSWindow.willCloseNotification
                    MainActor.assumeIsolated { self?.report(closing: closing) }
                })
            }
            report(closing: false)
        }

        private func report(closing: Bool) {
            guard let window else { return }
            onChange?(!closing && window.isVisible && window.occlusionState.contains(.visible))
        }
        // Observers are removed in `viewDidMoveToWindow` when the view leaves its window.
    }
}
