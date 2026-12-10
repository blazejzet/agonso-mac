import Foundation
import Observation

/// Drives one pairing job: either joining a circle (host: show a code) or adding
/// another Mac (guest: type its code, then confirm). Polls the daemon until the
/// job reaches a final state.
@MainActor
@Observable
final class PairingFlow {
    enum Role: Sendable {
        /// This Mac joins a circle and shows a one-time code.
        case join
        /// This Mac adds another Mac using the code that Mac shows.
        case add
    }

    let role: Role
    /// The latest job state from the daemon (`nil` before the job is created).
    private(set) var job: PairingJob?
    /// Code typed by the user (add flow).
    var typedCode = ""
    private(set) var isBusy = false
    private(set) var error: String?

    @ObservationIgnored private var client: @MainActor () async throws -> APIClient
    @ObservationIgnored private var pollTask: Task<Void, Never>?
    @ObservationIgnored private let onFinished: @MainActor (PairingState) -> Void

    init(role: Role, client: @escaping @MainActor () async throws -> APIClient, onFinished: @escaping @MainActor (PairingState) -> Void) {
        self.role = role
        self.client = client
        self.onFinished = onFinished
    }

    var state: PairingState? { job?.state }
    var isFinished: Bool { state?.isFinal ?? false }

    /// Join flow: create the job right away. Add flow: submit `typedCode`.
    func start() async {
        let code = typedCode.trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: " ", with: "-")
        if role == .add && code.isEmpty { return }
        await run {
            let api = try await self.client()
            self.job = switch self.role {
            case .join: try await api.pairHost()
            case .add: try await api.pairGuest(code: code)
            }
            self.startPolling()
        }
    }

    /// Answer the confirmation question of the add flow.
    func confirm(_ accept: Bool) async {
        guard let id = job?.id else { return }
        await run {
            let job = try await self.client().confirmPairing(id: id, accept: accept)
            self.job = job
            if job.state.isFinal { self.onFinished(job.state) }
        }
    }

    /// Cancel the job on the daemon (if still open) and stop polling.
    func cancel() async {
        pollTask?.cancel()
        pollTask = nil
        guard let id = job?.id, !isFinished else { return }
        try? await client().cancelPairing(id: id)
    }

    /// Stop polling without touching the daemon (e.g. the view went away after completion).
    func stop() {
        pollTask?.cancel()
        pollTask = nil
    }

    // MARK: Private

    private func startPolling() {
        pollTask?.cancel()
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(700))
                guard let self, !Task.isCancelled, let id = self.job?.id else { return }
                do {
                    let job = try await self.client().pairing(id: id)
                    self.job = job
                    self.error = nil
                    if job.state.isFinal {
                        self.onFinished(job.state)
                        return
                    }
                } catch {
                    self.error = error.localizedDescription
                }
            }
        }
    }

    private func run(_ operation: @MainActor () async throws -> Void) async {
        isBusy = true
        error = nil
        defer { isBusy = false }
        do {
            try await operation()
        } catch {
            self.error = error.localizedDescription
        }
    }
}
