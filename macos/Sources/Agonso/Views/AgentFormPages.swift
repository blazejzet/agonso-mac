import SwiftUI

/// Full-panel form: start a new agent session.
struct NewSessionPage: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        let machines = model.startableMachines
        let machine = machines.first { $0.id == model.sessionDraft.machineID }
        let adapters = machine?.availableAdapters ?? []
        let adapter = adapters.first { $0.id == model.sessionDraft.adapterID } ?? adapters.first
        let runtimes = adapter?.runtimes ?? []

        VStack(alignment: .leading, spacing: DS.Space.l) {
            PageHeader(title: "New Session") { model.page = nil }

            Form {
                Picker("Machine", selection: $model.sessionDraft.machineID) {
                    ForEach(machines) { machine in
                        Text(machine.machine.isSelf ? "\(machine.machine.name) (this Mac)" : machine.machine.name)
                            .tag(Optional(machine.id))
                    }
                }
                Picker("Agent", selection: adapterBinding(default: adapter?.id)) {
                    ForEach(adapters) { adapter in
                        Text(adapter.name).tag(Optional(adapter.id))
                    }
                }
                if runtimes.count > 1 {
                    Picker("Runtime", selection: runtimeBinding(runtimes)) {
                        ForEach(runtimes, id: \.self) { runtime in
                            Text(runtimeTitle(runtime)).tag(Optional(runtime))
                        }
                    }
                }
                HStack {
                    TextField("Folder", text: $model.sessionDraft.cwd, prompt: Text("~"))
                    if machine?.machine.isSelf == true {
                        Button("Choose…") {
                            if let path = SystemActions.chooseFolder(startingAt: model.sessionDraft.cwd) {
                                model.sessionDraft.cwd = (path as NSString).abbreviatingWithTildeInPath
                            }
                        }
                    }
                }
                TextField("Task", text: $model.sessionDraft.task, prompt: Text("Optional: what the agent should do"), axis: .vertical)
                    .lineLimit(2...5)
                Toggle("Open the session window after starting", isOn: $model.sessionDraft.openViewer)
            }
            .onChange(of: model.sessionDraft.machineID) {
                model.sessionDraft.adapterID = nil
                model.sessionDraft.runtime = nil
            }

            if machine?.machine.isSelf == false {
                Text("The folder is a path on \(machine?.machine.name ?? "that Mac").")
                    .dsDetail()
            }

            HStack {
                Spacer()
                Button("Cancel") { model.page = nil }
                Button("Start") { Task { await model.startSession() } }
                    .dsButton(.primary, size: .regular)
                    .keyboardShortcut(.defaultAction)
                    .disabled(machine == nil || adapter == nil)
                    .busyOverlay(model.isBusy("start-session"))
            }
        }
    }

    private func adapterBinding(default id: String?) -> Binding<String?> {
        Binding(
            get: { model.sessionDraft.adapterID ?? id },
            set: {
                model.sessionDraft.adapterID = $0
                model.sessionDraft.runtime = nil
            }
        )
    }

    /// `native` is the default runtime when offered.
    private func runtimeBinding(_ runtimes: [String]) -> Binding<String?> {
        Binding(
            get: { model.sessionDraft.runtime ?? (runtimes.contains("native") ? "native" : runtimes.first) },
            set: { model.sessionDraft.runtime = $0 }
        )
    }

    private func runtimeTitle(_ runtime: String) -> String {
        switch runtime {
        case "native": "Native (default)"
        case "container": "Container"
        default: runtime.capitalized
        }
    }
}

/// Full-panel form: type one line into a session.
struct SendInputPage: View {
    @Environment(AppModel.self) private var model
    let ref: SessionRef

    var body: some View {
        @Bindable var model = model
        VStack(alignment: .leading, spacing: DS.Space.l) {
            PageHeader(title: "Send to Session") { model.page = nil }
            Text("\(ref.session.title) on \(ref.machine.name)")
                .font(.dsBody)
                .foregroundStyle(.secondary)
            TextField("Text", text: $model.inputDraft, prompt: Text("A line to type, followed by Enter"))
                .textFieldStyle(.roundedBorder)
                .onSubmit { Task { await model.sendInput(to: ref) } }
            HStack {
                Spacer()
                Button("Cancel") { model.page = nil }
                Button("Send") { Task { await model.sendInput(to: ref) } }
                    .dsButton(.primary, size: .regular)
                    .keyboardShortcut(.defaultAction)
                    .disabled(model.inputDraft.isEmpty)
                    .busyOverlay(model.isBusy("send-\(ref.session.id)"))
            }
        }
    }
}
