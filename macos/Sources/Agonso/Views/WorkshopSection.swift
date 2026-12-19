import SwiftUI

/// The "Workshop" tab: the shared folder, its files (with approvals) and files kept local.
struct WorkshopSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            if let workshop = model.workshop {
                folderSection(workshop)
                if let vault = model.vault {
                    VaultSection(vault: vault)
                }
                if let approvals = model.approvals, !approvals.items.isEmpty {
                    approvalsSection(approvals.items)
                }
                filesSection(workshop.entries)
                if !workshop.blocked.isEmpty {
                    blockedSection(workshop.blocked)
                }
            } else {
                ProgressLine(text: "Loading the workshop…").frame(maxWidth: .infinity).padding(.top, 40)
            }
        }
    }

    // MARK: Sections

    private func folderSection(_ workshop: WorkshopSnapshot) -> some View {
        PanelSection("Folder") {
            PanelRow {
                HStack(spacing: DS.Space.m) {
                    Image(systemName: "folder")
                    Text(abbreviated(workshop.dir))
                        .font(.dsMonoBody)
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .textSelection(.enabled)
                        .help(workshop.dir)
                    Spacer()
                    Button("Open in Finder") { SystemActions.revealInFinder(path: workshop.dir) }
                        .dsButton()
                    Button("Sync Now") { Task { await model.syncWorkshop() } }
                        .dsButton()
                        .busyOverlay(model.isBusy("sync"))
                }
            }
            if workshop.autoApprove == true {
                PanelRow {
                    Label("Files from your Macs are approved automatically (Settings → Automation).",
                          systemImage: "checkmark.shield")
                        .dsDetail()
                }
            }
            PanelRow {
                WorkshopGitRow(git: workshop.git)
            }
            PanelRow(showsDivider: false) {
                HStack {
                    Text("Tell your agents (CLAUDE.md, AGENTS.md) where the workshop is.")
                        .dsDetail()
                    Spacer()
                    Button("Link Agents…") { model.beginLinkWorkshop() }
                        .dsButton()
                }
            }
        }
    }

    private func filesSection(_ entries: [WorkshopEntry]) -> some View {
        let pending = entries.filter(\.needsApproval).count
        return PanelSection("Files", accessory: {
            if pending > 0 { Badge("\(pending) need approval", tone: .warning) }
        }) {
            if entries.isEmpty {
                EmptyState(systemImage: "hammer", message: "The workshop is empty. Files you put in its folder are shared with your circle.",
                           actionTitle: "Open Folder") { SystemActions.revealInFinder(path: model.workshop?.dir ?? "~/Agonso/Workshop") }
            }
            ForEach(Array(entries.enumerated()), id: \.element.id) { index, entry in
                PanelRow(showsDivider: index < entries.count - 1) {
                    WorkshopFileRow(entry: entry)
                }
            }
        }
    }

    private func approvalsSection(_ items: [ApprovalItem]) -> some View {
        PanelSection("Waiting for approval", accessory: { Badge("\(items.count)", tone: .warning) }) {
            ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                PanelRow(showsDivider: index < items.count - 1) {
                    ApprovalRow(item: item)
                }
            }
        }
    }

    private func blockedSection(_ blocked: [BlockedFile]) -> some View {
        PanelSection("Kept local") {
            ForEach(Array(blocked.enumerated()), id: \.element.id) { index, file in
                PanelRow(showsDivider: index < blocked.count - 1) {
                    HStack(alignment: .top, spacing: DS.Space.m) {
                        Image(systemName: "lock.shield")
                            .foregroundStyle(Tone.warning.text)
                            .frame(width: 16)
                        VStack(alignment: .leading, spacing: DS.Space.xxs) {
                            Text(file.path).font(.dsMonoBody).lineLimit(1).truncationMode(.middle)
                            Text(file.reason).dsDetail()
                                .fixedSize(horizontal: false, vertical: true)
                        }
                    }
                }
            }
        }
    }

    private func abbreviated(_ path: String) -> String {
        (path as NSString).abbreviatingWithTildeInPath
    }
}

/// A file waiting for approval on some machine, with a content preview.
private struct ApprovalRow: View {
    @Environment(AppModel.self) private var model
    let item: ApprovalItem
    @State private var showingPreview = false

    var body: some View {
        HStack(spacing: DS.Space.m) {
            Image(systemName: "terminal").foregroundStyle(Tone.warning.text).frame(width: 16)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(item.path).font(.dsMonoBody).lineLimit(1).truncationMode(.middle)
                Text("on \(item.machine.isSelf ? "this Mac" : item.machine.name) · from \(item.authorName) · v\(item.version) · \(ByteCountFormatter.string(fromByteCount: Int64(item.size), countStyle: .file))")
                    .dsDetail()
                    .lineLimit(1)
            }
            Spacer()
            Button("Preview") { showingPreview.toggle() }
                .dsButton()
                .popover(isPresented: $showingPreview, arrowEdge: .trailing) {
                    ApprovalPreview(item: item)
                }
            if item.canApprove {
                Button("Approve") { Task { await model.approve(item) } }
                    .dsButton()
                    .busyOverlay(model.isBusy("approve-\(item.id)"))
            } else {
                Badge("Approve on that Mac")
                    .help("\(item.machine.name) does not accept approvals from this Mac.")
            }
        }
    }
}

/// The text of a waiting file, so it can be reviewed before approving.
private struct ApprovalPreview: View {
    @Environment(AppModel.self) private var model
    let item: ApprovalItem
    @State private var content: FileContent?
    @State private var loaded = false

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.m) {
            Text(item.path).font(.dsPageTitle).lineLimit(1).truncationMode(.middle)
            if let content {
                ScrollView([.vertical, .horizontal]) {
                    Text(content.text.isEmpty ? "(empty file)" : content.text)
                        .font(.system(.caption, design: .monospaced))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(width: 460, height: 300)
                .background(.quaternary.opacity(0.4), in: RoundedRectangle(cornerRadius: DS.Radius.control))
                if content.truncated {
                    Text("Preview truncated.").dsDetail()
                }
                if item.canApprove {
                    HStack {
                        Spacer()
                        Button("Approve") { Task { await model.approve(item, reviewed: content) } }
                            .dsButton(.primary, size: .regular)
                            .busyOverlay(model.isBusy("approve-\(item.id)"))
                    }
                }
            } else if loaded {
                Text("The content could not be loaded.").foregroundStyle(.secondary)
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .padding(12)
        .task {
            content = await model.content(of: item)
            loaded = true
        }
    }
}

/// One workshop file with its approval state and a history popover.
private struct WorkshopFileRow: View {
    @Environment(AppModel.self) private var model
    let entry: WorkshopEntry
    @State private var showingHistory = false

    var body: some View {
        HStack(spacing: DS.Space.m) {
            Image(systemName: entry.exec ? "terminal" : "doc")
                .foregroundStyle(.secondary)
                .frame(width: 16)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(entry.path)
                    .font(.dsMonoBody)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Text("\(entry.authorName) · v\(entry.version) · \(ByteCountFormatter.string(fromByteCount: Int64(entry.size), countStyle: .file)) · \(TimeFormat.relative(entry.updated))")
                    .dsDetail()
                    .lineLimit(1)
            }
            Spacer()
            if entry.needsApproval {
                Badge("Needs approval", tone: .warning)
                    .help("An executable from another Mac. Approve it to restore its executable bit.")
                Button("Approve") { Task { await model.approve(entry) } }
                    .dsButton()
                    .busyOverlay(model.isBusy("approve-\(entry.path)"))
            }
            IconButton(systemImage: "clock.arrow.circlepath", help: "Earlier versions") { showingHistory.toggle() }
                .popover(isPresented: $showingHistory, arrowEdge: .trailing) {
                    WorkshopHistoryView(entry: entry)
                }
        }
    }
}

/// The external git repository: state, connect, disconnect.
private struct WorkshopGitRow: View {
    @Environment(AppModel.self) private var model
    let git: WorkshopGit?
    @State private var editing = false
    @State private var remote = ""
    @State private var branch = "main"

    var body: some View {
        HStack(spacing: DS.Space.m) {
            Image(systemName: "externaldrive.connected.to.line.below")
                .foregroundStyle(.secondary)
                .frame(width: 16)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                if let git {
                    Text(git.remote).font(.dsMonoBody).lineLimit(1).truncationMode(.middle)
                    Text(status(git))
                        .font(.dsDetail)
                        .foregroundStyle(git.error == nil ? Color.secondary : Tone.warning.text)
                        .lineLimit(2)
                } else {
                    Text("Also store the workshop in a git repository (optional).")
                        .dsDetail()
                }
            }
            Spacer()
            Button(git == nil ? "Connect Git…" : "Change…") {
                remote = git?.remote ?? ""
                branch = git?.branch ?? "main"
                editing.toggle()
            }
            .controlSize(.small)
            .popover(isPresented: $editing, arrowEdge: .trailing) { form }
        }
    }

    private var form: some View {
        VStack(alignment: .leading, spacing: DS.Space.m) {
            Text("Git repository").font(.dsPageTitle)
            Text("This Mac commits the workshop, merges changes made in the repository and pushes, every two minutes. Best set on one Mac. Uses your own git credentials (SSH key or credential helper).")
                .dsDetail()
            TextField("Remote", text: $remote, prompt: Text("git@github.com:me/workshop.git"))
            TextField("Branch", text: $branch)
            HStack {
                if git != nil {
                    Button("Disconnect") {
                        editing = false
                        Task { await model.setWorkshopGit(remote: nil, branch: nil) }
                    }
                }
                Spacer()
                Button("Connect") {
                    editing = false
                    Task { await model.setWorkshopGit(remote: remote, branch: branch) }
                }
                .keyboardShortcut(.defaultAction)
                .disabled(remote.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(12)
        .frame(width: 340)
        .busyOverlay(model.isBusy("workshop-git"))
    }

    private func status(_ git: WorkshopGit) -> String {
        if let error = git.error { return "\(git.branch) · \(error)" }
        if let synced = git.syncedAt {
            return "\(git.branch) · in sync\(git.commit.map { " at \($0)" } ?? "") · \(TimeFormat.relative(synced))"
        }
        return "\(git.branch) · connecting…"
    }
}
