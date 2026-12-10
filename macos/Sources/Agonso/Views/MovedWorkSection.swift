import SwiftUI

/// "Moved work": projects whose work moved from this Mac to another one, with "Move Back".
struct MovedWorkSection: View {
    let projects: [ProjectInfo]

    var body: some View {
        PanelSection("Moved work") {
            ForEach(Array(projects.enumerated()), id: \.element.id) { index, project in
                PanelRow(showsDivider: index < projects.count - 1) {
                    MovedWorkRow(project: project)
                }
            }
        }
    }
}

/// One moved project. "VS Code" opens the moved copy on the other Mac; "Move Back" mirrors the files from the other Mac into the original
/// folder here, after an inline confirmation that says so (modals are unreliable in the
/// menu bar panel; see `ConfirmButton`).
private struct MovedWorkRow: View {
    @Environment(AppModel.self) private var model
    let project: ProjectInfo
    @State private var confirming = false

    var body: some View {
        if let movedTo = project.movedTo {
            let target = model.member(movedTo.machine)
            let targetName = model.machineName(movedTo.machine)
            let moving = model.moveInProgress(AppModel.moveBackKey(project)) != nil
            VStack(alignment: .leading, spacing: DS.Space.xs) {
                HStack(spacing: DS.Space.m) {
                    VStack(alignment: .leading, spacing: DS.Space.xxs) {
                        HStack(spacing: DS.Space.xs) {
                            Text(project.name).font(.dsRowTitleStrong)
                            if !project.isMovedRecord { Badge("still shared") }
                        }
                        Text("Moved to \(targetName) · \(movedTo.path) · \(TimeFormat.relative(movedTo.at))")
                            .dsDetail()
                            .lineLimit(2)
                            .truncationMode(.middle)
                        Text("Original folder: \((project.path as NSString).abbreviatingWithTildeInPath)")
                            .dsDetail()
                            .lineLimit(1)
                            .truncationMode(.middle)
                    }
                    Spacer()
                    VSCodeButton(path: movedTo.path, machine: movedTo.machine, online: target?.online == true)
                    Button("Move Back") { confirming = true }
                        .dsButton()
                        .disabled(target?.online != true || moving || confirming)
                        .help(target?.online == true ? "Bring the work back to this Mac" : "\(targetName) is offline")
                        .busyOverlay(moving)
                }
                VSCodeProgressLine(path: movedTo.path, machine: movedTo.machine)
                if moving {
                    MoveProgressLine(target: model.me?.name ?? "this Mac")
                } else if confirming {
                    confirmation(targetName: targetName)
                }
            }
        }
    }

    private func confirmation(targetName: String) -> some View {
        VStack(alignment: .leading, spacing: DS.Space.m) {
            Text("Move “\(project.name)” back to this Mac?").font(.dsGroupTitle)
            Text("The project's files on \(targetName), including uncommitted changes and git state, will be "
                 + "mirrored into the original folder here (\((project.path as NSString).abbreviatingWithTildeInPath)). "
                 + "Files there that changed meanwhile are replaced.")
                .dsDetail()
            HStack(spacing: DS.Space.s) {
                Spacer()
                Button("Cancel") { confirming = false }
                if let adapter = model.localAdapters.first {
                    Button("Move Back and Start \(adapter.name)") { start(adapter: adapter.id) }
                }
                Button("Move Back") { start(adapter: nil) }
                    .dsButton(.primary, size: .regular)
            }
            .dsButton()
        }
        .padding(8)
        .background(Tone.warning.fill, in: RoundedRectangle(cornerRadius: DS.Radius.control))
    }

    private func start(adapter: String?) {
        confirming = false
        Task { await model.moveBack(project, startingAgent: adapter) }
    }
}

/// "Moving to X…" with a spinner, shown while a move runs (it can take minutes).
struct MoveProgressLine: View {
    let target: String

    var body: some View {
        HStack(spacing: DS.Space.s) {
            ProgressView().controlSize(.small)
            Text("Moving to \(target)… packing and transferring the project can take a few minutes.")
                .dsDetail()
        }
    }
}
