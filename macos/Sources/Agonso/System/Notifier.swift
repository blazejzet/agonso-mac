import AppKit
import UserNotifications

/// Posts user notifications. Authorization is requested lazily on the first post;
/// if it is denied, or the app runs unbundled (development builds have no bundle
/// identifier and `UNUserNotificationCenter` would trap), notifications are skipped silently.
@MainActor
final class Notifier: NSObject {
    /// Called when the user clicks a session notification.
    var onOpenSession: (@MainActor (_ machine: MachineID, _ session: String) -> Void)?

    private enum Authorization { case unknown, granted, denied }
    private var authorization = Authorization.unknown

    nonisolated static let machineKey = "machine"
    nonisolated static let sessionKey = "session"

    /// The notification center, if this process can use one.
    private var center: UNUserNotificationCenter? {
        guard Bundle.main.bundleIdentifier != nil, Bundle.main.bundleURL.pathExtension == "app" else { return nil }
        return UNUserNotificationCenter.current()
    }

    /// Become the center's delegate so clicks reach the app and banners show while it is active.
    func install() {
        center?.delegate = self
    }

    /// Post a notification; `identifier` replaces an earlier one with the same id.
    func post(identifier: String, title: String, body: String, userInfo: [String: String] = [:]) {
        guard let center, authorization != .denied else { return }
        let content = UNMutableNotificationContent()
        content.title = title
        content.body = body
        content.userInfo = userInfo
        let request = UNNotificationRequest(identifier: identifier, content: content, trigger: nil)
        Task {
            guard await self.authorize(center) else { return }
            try? await center.add(request)
        }
    }

    private func authorize(_ center: UNUserNotificationCenter) async -> Bool {
        switch authorization {
        case .granted: return true
        case .denied: return false
        case .unknown:
            let granted = (try? await center.requestAuthorization(options: [.alert, .sound])) ?? false
            authorization = granted ? .granted : .denied
            return granted
        }
    }

    fileprivate func handleClick(machine: String?, session: String?) {
        guard let machine, let session else { return }
        onOpenSession?(machine, session)
    }
}

extension Notifier: UNUserNotificationCenterDelegate {
    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            willPresent notification: UNNotification,
                                            withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .list])
    }

    nonisolated func userNotificationCenter(_ center: UNUserNotificationCenter,
                                            didReceive response: UNNotificationResponse,
                                            withCompletionHandler completionHandler: @escaping () -> Void) {
        let info = response.notification.request.content.userInfo
        let machine = info[Notifier.machineKey] as? String
        let session = info[Notifier.sessionKey] as? String
        completionHandler()
        Task { @MainActor in self.handleClick(machine: machine, session: session) }
    }
}
