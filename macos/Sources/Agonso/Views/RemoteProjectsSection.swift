import SwiftUI

/// "On other Macs": projects other machines share with this one, with VS Code (running on that
/// Mac), Mount / Unmount and, once mounted, Finder, Terminal and local VS Code shortcuts. Mounts whose project is not listed right now
/// (e.g. its Mac is offline) are listed too, so they can still be opened or unmounted.
struct RemoteProjectsSection: View {
    @Environment(AppModel.self) private var model
    let projects: ProjectsSnapshot

    var body: some View {
        let groups = projects.remote.filter { !$0.projects.isEmpty }
        let orphans = projects.orphanMounts
        PanelSection("On other Macs") {
            if groups.isEmpty && orphans.isEmpty {
                EmptyRow(model.circle == nil ? "Join a circle to use projects on other Macs."
                                             : "No other Mac shares a project with this one.",
                         systemImage: "folder.badge.person.crop")
            }
            ForEach(groups) { group in
                VStack(alignment: .leading, spacing: 0) {
                    GroupHeader(machine: group.machine)
                    ForEach(group.projects) { project in
                        PanelRow(showsDivider: project.id != group.projects.last?.id || group.id != groups.last?.id
                                    || !orphans.isEmpty) {
                            RemoteProjectRow(project: project, machine: group.machine,
                                             mount: projects.mount(of: project.name, on: group.machine.id),
                                             canMount: projects.mountsSupported)
                        }
                    }
                }
            }
            if !orphans.isEmpty {
                VStack(alignment: .leading, spacing: 0) {
                    Text("Mounted, not shared right now").font(.dsGroupTitle).padding(.top, DS.Space.m)
                    ForEach(orphans) { mount in
                        PanelRow(showsDivider: mount.id != orphans.last?.id) {
                            HStack(spacing: DS.Space.m) {
                                VStack(alignment: .leading, spacing: DS.Space.xxs) {
                                    Text(mount.project).font(.dsRowTitleStrong)
                                    Text("from \(mount.machine.name)").dsDetail()
                                }
                                Spacer()
                                MountActions(mount: mount)
                            }
                        }
                    }
                }
            }
        }
    }

}

/// A project on another Mac. "VS Code" opens it in VS Code running on that Mac.
private struct RemoteProjectRow: View {
    @Environment(AppModel.self) private var model
    let project: ProjectSummary
    let machine: Machine
    let mount: ProjectMount?
    /// This Mac can mount projects.
    let canMount: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            HStack(spacing: DS.Space.m) {
                details
                Spacer()
                VSCodeButton(path: project.path, machine: machine.id, online: machine.online)
                if let mount {
                    MountActions(mount: mount)
                } else if canMount {
                    Button("Mount") { Task { await model.mount(project, on: machine) } }
                        .dsButton()
                        .disabled(!machine.online)
                        .help(machine.online ? "Mount it as a local folder" : "\(machine.name) is offline")
                        .busyOverlay(model.isBusy(AppModel.mountKey(project.name, on: machine.id)))
                }
            }
            VSCodeProgressLine(path: project.path, machine: machine.id)
        }
    }

    private var details: some View {
        VStack(alignment: .leading, spacing: DS.Space.xxs) {
            HStack(spacing: DS.Space.xs) {
                Text(project.name).font(.dsRowTitleStrong)
                if project.readOnly { Badge("read-only") }
                if mount != nil { Badge("mounted", tone: .success) }
            }
            Text(subtitle)
                .dsDetail()
                .lineLimit(1)
                .truncationMode(.middle)
            if let origin = project.origin {
                Text("Moved there from \(model.machineName(origin.machine)) \(TimeFormat.relative(origin.at))")
                    .dsDetail()
            }
            if let description = project.description {
                Text(description).dsDetail().lineLimit(2)
            }
        }
    }

    private var subtitle: String {
        if let mount { return (mount.path as NSString).abbreviatingWithTildeInPath }
        return "\(project.path) on \(machine.name)"
    }
}

/// Finder, Terminal, VS Code (here, when installed) and Unmount for a mounted project.
private struct MountActions: View {
    @Environment(AppModel.self) private var model
    let mount: ProjectMount

    var body: some View {
        HStack(spacing: DS.Space.s) {
            IconButton(systemImage: "folder", help: "Open in Finder") {
                SystemActions.revealInFinder(path: mount.path)
            }
            IconButton(systemImage: "terminal", help: "Open in Terminal") { model.openTerminal(at: mount.path) }
            if SystemActions.hasVSCode {
                IconButton(systemImage: VSCodeButton.icon, help: "Open folder in VS Code here") {
                    model.openInLocalVSCode(mount.path)
                }
            }
            CopyButton(text: mount.path)
            Button("Unmount") { Task { await model.unmount(mount) } }
                .dsButton()
                .busyOverlay(model.isBusy(AppModel.mountKey(mount.project, on: mount.machine.id)))
        }
    }
}
