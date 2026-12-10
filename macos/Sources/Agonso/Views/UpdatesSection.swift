import SwiftUI

/// The "Updates" group of the Settings tab: version and channel, what the updater is doing,
/// release notes, the main action and the "install automatically" switch.
struct UpdatesSection: View {
    @Environment(AppModel.self) private var model
    let update: UpdateStatus

    var body: some View {
        PanelSection("Updates", accessory: {
            Button("Check Now") { Task { await model.checkForUpdate() } }
                .dsButton()
                .disabled(!update.enabled || update.isBusy || update.restartPending)
                .busyOverlay(model.isBusy("update-check"))
        }) {
            PanelRow {
                VStack(alignment: .leading, spacing: DS.Space.s) {
                    HStack(alignment: .firstTextBaseline, spacing: DS.Space.s) {
                        Text("Agonso \(update.currentVersion)").font(.dsBody.weight(.medium))
                        Badge(update.channel)
                        Spacer()
                    }
                    UpdateStateLine(update: update)
                    if case .downloading = update.state {
                        if let progress = update.state.progress {
                            ProgressView(value: progress)
                        } else {
                            ProgressView().progressViewStyle(.linear)
                        }
                    }
                    if update.canOfferInstall || update.restartPending {
                        HStack {
                            Spacer()
                            UpdateActions(update: update)
                        }
                    }
                    if update.hasNewerRelease, !update.install.canInstall, let reason = update.install.reason {
                        Text(reason)
                            .dsDetail()
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
            }
            if update.hasNewerRelease, let latest = update.latest, latest.notes?.isEmpty == false || latest.notesUrl != nil {
                PanelRow {
                    ReleaseNotes(release: latest)
                }
            }
            PanelRow(showsDivider: false) {
                Toggle(isOn: Binding(
                    get: { update.autoUpdate },
                    set: { value in Task { await model.setAutoUpdate(value) } }
                )) {
                    VStack(alignment: .leading, spacing: DS.Space.xxs) {
                        Text("Install updates automatically")
                        Text(update.install.canInstall
                             ? "Agonso restarts by itself once no agent sessions run on this Mac."
                             : update.install.reason ?? "This installation cannot update itself.")
                            .dsDetail()
                    }
                }
                .toggleStyle(.switch)
                .disabled(model.isBusy("update-auto") || !update.enabled || !update.install.canInstall)
            }
        }
    }
}

/// Icon and one-line summary of the update state.
private struct UpdateStateLine: View {
    let update: UpdateStatus

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: DS.Space.s) {
            icon
            Text(update.summary)
                .font(.dsBody)
                .foregroundStyle(isFailure ? AnyShapeStyle(Tone.warning.text) : AnyShapeStyle(.secondary))
                .textSelection(.enabled)
                .fixedSize(horizontal: false, vertical: true)
        }
    }

    private var isFailure: Bool { if case .failed = update.state { true } else { false } }

    @ViewBuilder private var icon: some View {
        if update.restartPending {
            Image(systemName: "arrow.clockwise.circle.fill").foregroundStyle(.tint)
        } else {
            switch update.state {
            case .checking, .downloading, .installing:
                ProgressView().controlSize(.mini)
            case .upToDate:
                Image(systemName: "checkmark.circle.fill").foregroundStyle(Tone.success.color)
            case .available:
                Image(systemName: "arrow.down.circle.fill").foregroundStyle(.tint)
            case .installed:
                Image(systemName: "checkmark.seal.fill").foregroundStyle(Tone.success.color)
            case .failed:
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Tone.warning.text)
            case .idle, .unknown:
                Image(systemName: "clock").foregroundStyle(.secondary)
            }
        }
    }
}

/// The main update action: "Restart Now" when a restart is pending (confirmed inline when it
/// would stop sessions), otherwise "Install <version>" or, when Agonso cannot update itself,
/// a "Download" link to the download page.
struct UpdateActions: View {
    @Environment(AppModel.self) private var model
    let update: UpdateStatus

    var body: some View {
        if update.restartPending {
            Group {
                if update.runningSessions > 0 {
                    ConfirmButton(title: "Restart Now", confirmTitle: "Restart",
                                  question: "Stops \(UpdateStatus.sessions(update.runningSessions)).") {
                        Task { await model.restartForUpdate() }
                    }
                } else {
                    Button("Restart Now") { Task { await model.restartForUpdate() } }
                        .dsButton()
                }
            }
            .busyOverlay(model.isBusy("update-restart"))
        } else if update.canOfferInstall, let version = update.latest?.version {
            if update.install.canInstall {
                Button("Install \(version)") { Task { await model.installUpdate() } }
                    .dsButton(.primary)
                    .busyOverlay(model.isBusy("update-install"))
            } else {
                Button("Download") { model.openDownloadPage() }
                    .dsButton(.link)
                    .help(update.install.reason ?? "Open the download page")
            }
        }
    }
}

/// Release notes, collapsed to a few lines, with a link to the full notes when there is one.
private struct ReleaseNotes: View {
    let release: ReleaseInfo
    @State private var expanded = false

    private static let collapsedLines = 3

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            Text("What's new in \(release.version)").font(.dsDetail.weight(.semibold))
            if let notes = release.notes, !notes.isEmpty {
                Text(Self.render(notes))
                    .dsDetail()
                    .lineLimit(expanded ? nil : Self.collapsedLines)
                    .textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack(spacing: DS.Space.l) {
                if let notes = release.notes, Self.isLong(notes) {
                    Button(expanded ? "Show Less" : "Show More") { expanded.toggle() }
                }
                if let link = release.notesUrl.flatMap(URL.init(string:)) {
                    Button("Full Release Notes") { SystemActions.open(link) }
                }
            }
            .buttonStyle(.link)
            .font(.dsDetail)
        }
    }

    private static func isLong(_ notes: String) -> Bool {
        notes.split(separator: "\n", omittingEmptySubsequences: true).count > collapsedLines || notes.count > 240
    }

    /// Light Markdown: headings become bold lines, list markers bullets; inline syntax
    /// (bold, code, links) is rendered and line breaks are kept.
    static func render(_ notes: String) -> AttributedString {
        let lines = notes.components(separatedBy: .newlines).map { line -> String in
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            if trimmed.hasPrefix("#") {
                let title = trimmed.drop { $0 == "#" }.trimmingCharacters(in: .whitespaces)
                return title.isEmpty ? "" : "**\(title)**"
            }
            if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") {
                return "• " + trimmed.dropFirst(2)
            }
            return line
        }
        let text = lines.joined(separator: "\n").trimmingCharacters(in: .whitespacesAndNewlines)
        let options = AttributedString.MarkdownParsingOptions(interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
    }
}

/// A compact banner at the top of the panel when an update needs the user: a version to
/// install (when not installed automatically) or a restart to finish an installed one.
struct UpdateBanner: View {
    @Environment(AppModel.self) private var model
    let update: UpdateStatus

    var body: some View {
        let failed: Bool = if case .failed = update.state { true } else { false }
        Banner(tone: failed ? .warning : .accent,
               systemImage: update.restartPending ? "arrow.clockwise.circle.fill"
                                                  : failed ? "exclamationmark.triangle.fill" : "arrow.down.circle.fill",
               title: text,
               message: update.install.canInstall ? nil : update.install.reason,
               dismissHelp: "Hide until the next version",
               dismiss: isDismissable ? { model.dismissUpdateBanner() } : nil) {
            UpdateActions(update: update)
        }
    }

    private var isDismissable: Bool {
        if update.restartPending { return false }
        if case .available = update.state { return true }
        if case .failed = update.state { return true }
        return false
    }

    private var text: String {
        let version = update.installedVersion ?? update.latest?.version ?? "A new version"
        if update.restartPending {
            let count = update.runningSessions
            return count > 0
                ? "Agonso \(version) is installed. It finishes when \(UpdateStatus.sessions(count, definite: true)) \(count == 1 ? "ends" : "end")."
                : "Finishing the update to \(version)…"
        }
        if case .available = update.state { return "Agonso \(version) is available." }
        return update.summary
    }
}
