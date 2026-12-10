import SwiftUI

/// The "Projects" tab: folders this Mac shares, projects on other Macs (mounted as local
/// folders) and work that moved to another Mac.
struct ProjectsSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        Group {
            if model.projectsUnsupported {
                PanelSection("Projects") {
                    EmptyRow("The running Agonso daemon (\(model.status?.version ?? "?")) does not support projects. "
                             + "Update Agonso to share folders and move work between Macs.", systemImage: "arrow.down.circle")
                }
            } else if let projects = model.projects {
                SharedProjectsSection(projects: projects.shared)
                RemoteProjectsSection(projects: projects)
                if !projects.movedAway.isEmpty {
                    MovedWorkSection(projects: projects.movedAway)
                }
                footer(projects)
            } else {
                ProgressLine(text: "Loading projects…").frame(maxWidth: .infinity).padding(.top, 40)
            }
        }
    }

    private func footer(_ projects: ProjectsSnapshot) -> some View {
        Text(projects.mountsSupported
             ? "Mounted projects are folders in \((projects.mountsDir as NSString).abbreviatingWithTildeInPath); "
                + "files stay on the Mac that shares them."
             : "This Mac cannot mount projects; it can still share its own folders.")
            .dsDetail()
    }
}

/// "Shared from this Mac": shared folders with Unshare, and "Share Folder…".
private struct SharedProjectsSection: View {
    @Environment(AppModel.self) private var model
    let projects: [ProjectInfo]

    var body: some View {
        PanelSection("Shared from this Mac", accessory: {
            if !projects.isEmpty {
                Button {
                    Task { await model.shareFolder() }
                } label: {
                    Label("Share Folder", systemImage: "plus")
                }
                .dsButton()
                .disabled(model.circle == nil)
                .help(model.circle == nil ? "Join a circle first." : "Share a folder with the whole circle")
                .busyOverlay(model.isBusy("project-share"))
            }
        }) {
            if projects.isEmpty {
                if model.circle == nil {
                    EmptyRow("Join a circle to share folders with your other Macs.", systemImage: "folder.badge.plus")
                } else {
                    EmptyState(systemImage: "folder.badge.plus",
                               message: "No folder shared. Your other Macs can mount a shared folder and work in it.",
                               actionTitle: "Share Folder…") { Task { await model.shareFolder() } }
                }
            }
            ForEach(Array(projects.enumerated()), id: \.element.id) { index, project in
                PanelRow(showsDivider: index < projects.count - 1) {
                    SharedProjectRow(project: project)
                }
            }
        }
    }
}

private struct SharedProjectRow: View {
    @Environment(AppModel.self) private var model
    let project: ProjectInfo

    var body: some View {
        HStack(spacing: DS.Space.m) {
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                HStack(spacing: DS.Space.xs) {
                    Text(project.name).font(.dsRowTitleStrong)
                    if project.readOnly { Badge("read-only") }
                }
                Text("\((project.path as NSString).abbreviatingWithTildeInPath) · \(model.audience(of: project.visibility))")
                    .dsDetail()
                    .lineLimit(1)
                    .truncationMode(.middle)
                if let origin = project.origin {
                    Text("Moved here from \(model.machineName(origin.machine)) \(TimeFormat.relative(origin.at))")
                        .dsDetail()
                }
                if let description = project.description {
                    Text(description).dsDetail().lineLimit(2)
                }
            }
            Spacer()
            IconButton(systemImage: "folder", help: "Show in Finder") {
                SystemActions.revealInFinder(path: project.path)
            }
            ConfirmButton(title: "Unshare", confirmTitle: "Unshare",
                          disabled: model.isBusy("project-unshare-\(project.name)")) {
                Task { await model.unshare(project) }
            }
        }
    }
}
