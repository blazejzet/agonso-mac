import SwiftUI

/// Earlier versions of a file, each with Restore.
struct WorkshopHistoryView: View {
    @Environment(AppModel.self) private var model
    let entry: WorkshopEntry
    @State private var versions: [WorkshopHistoryEntry]?

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.m) {
            if let kept = entry.versions, !kept.isEmpty {
                Text("Versions of \(entry.path)").font(.dsPageTitle).lineLimit(1).truncationMode(.middle)
                Text("On every Mac; each stays usable at its own path.")
                    .dsDetail()
                ForEach(kept) { version in
                    HStack {
                        VStack(alignment: .leading, spacing: 1) {
                            Text("v\(version.version)").font(.dsMonoBody)
                            Text("\(model.machineName(version.author)) · \(TimeFormat.relative(version.updated))")
                                .dsDetail()
                        }
                        Spacer()
                        if version.current { Badge("Current") }
                        IconButton(systemImage: "doc.on.doc", help: "Copy path: \(version.file)") {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(version.file, forType: .string)
                        }
                        IconButton(systemImage: "folder", help: "Show in Finder") {
                            SystemActions.revealInFinder(path: version.file)
                        }
                    }
                    Divider()
                }
                Text("Local backups").font(.dsPageTitle).padding(.top, 4)
            } else {
                Text("History of \(entry.path)").font(.dsPageTitle).lineLimit(1).truncationMode(.middle)
            }
            if let versions {
                if versions.isEmpty {
                    Text("No earlier versions.").font(.dsBody).foregroundStyle(.secondary)
                }
                ForEach(versions) { version in
                    HStack {
                        VStack(alignment: .leading, spacing: 1) {
                            Text(version.label).font(.dsMonoBody)
                            Text("\(TimeFormat.relative(version.savedAt)) · \(ByteCountFormatter.string(fromByteCount: Int64(version.size), countStyle: .file))")
                                .dsDetail()
                        }
                        Spacer()
                        if version.label.hasPrefix("v\(entry.version)-") {
                            Badge("Current")
                        } else {
                            ConfirmButton(title: "Restore", confirmTitle: "Restore",
                                          disabled: model.isBusy("restore-\(entry.path)")) {
                                Task {
                                    await model.restore(entry, version: version)
                                    self.versions = await model.history(of: entry)
                                }
                            }
                        }
                    }
                    Divider()
                }
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .padding(12)
        .frame(width: 320)
        .task { versions = await model.history(of: entry) }
    }
}

/// Full-panel form: point agents (globally and/or in a project) at the workshop.
struct LinkWorkshopPage: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        VStack(alignment: .leading, spacing: DS.Space.l) {
            PageHeader(title: "Link Agents to Workshop") { model.page = nil }
            Text("Adds a short block to the agents' instruction files (CLAUDE.md, AGENTS.md, …) telling them where the shared workshop is.")
                .font(.dsBody)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            Form {
                Toggle("Global instruction files (all projects)", isOn: $model.linkDraft.global)
                HStack {
                    TextField("Project folder", text: $model.linkDraft.projectDir, prompt: Text("Optional"))
                    Button("Choose…") {
                        if let path = SystemActions.chooseFolder(startingAt: model.linkDraft.projectDir.isEmpty ? "~" : model.linkDraft.projectDir) {
                            model.linkDraft.projectDir = (path as NSString).abbreviatingWithTildeInPath
                        }
                    }
                }
            }
            HStack {
                Spacer()
                Button("Close") { model.page = nil }
                Button("Link") { Task { await model.linkWorkshop() } }
                    .dsButton(.primary, size: .regular)
                    .keyboardShortcut(.defaultAction)
                    .busyOverlay(model.isBusy("link"))
            }
            if let result = model.linkResult {
                PanelSection("Updated files") {
                    if result.files.isEmpty {
                        EmptyRow("Everything was already linked.")
                    }
                    ForEach(result.files, id: \.self) { file in
                        Text((file as NSString).abbreviatingWithTildeInPath)
                            .font(.dsMono)
                            .textSelection(.enabled)
                            .padding(.vertical, 2)
                    }
                }
                PanelSection("MCP server (optional)") {
                    PanelRow(showsDivider: false) {
                        VStack(alignment: .leading, spacing: DS.Space.xs) {
                            HStack(alignment: .top) {
                                Text(result.mcpHint).font(.dsMono).textSelection(.enabled)
                                Spacer()
                                CopyButton(text: result.mcpHint)
                            }
                            if let binary = model.daemon.binaryURL, !BinaryLocator.isOnPath(binary) {
                                let hint = result.mcpHint.replacingOccurrences(
                                    of: "-- agonso ", with: "-- \(SystemActions.shellQuote(binary.path)) ")
                                if hint != result.mcpHint {
                                    Text("agonso is not on your PATH; with the app's own binary:")
                                        .dsDetail()
                                    HStack(alignment: .top) {
                                        Text(hint).font(.dsMono).textSelection(.enabled)
                                        Spacer()
                                        CopyButton(text: hint)
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
