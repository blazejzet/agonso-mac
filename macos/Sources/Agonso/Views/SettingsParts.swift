import SwiftUI

/// Runs `GET /v1/doctor` on demand and lists the checks.
struct DiagnosticsSection: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        PanelSection("Diagnostics", accessory: {
            Button(model.doctor == nil ? "Run" : "Run Again") { Task { await model.runDiagnostics() } }
                .dsButton()
                .busyOverlay(model.isBusy("doctor"))
        }) {
            if let report = model.doctor {
                ForEach(Array(report.checks.enumerated()), id: \.offset) { index, check in
                    PanelRow(showsDivider: index < report.checks.count - 1) {
                        HStack(alignment: .top, spacing: DS.Space.m) {
                            icon(check.level)
                            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                                Text(check.name).font(.dsBody.weight(.medium))
                                Text(check.detail)
                                    .dsDetail()
                                    .textSelection(.enabled)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    }
                }
            } else {
                EmptyRow("Checks the rendezvous, relays, connections to your Macs, Screen Sharing and more.", systemImage: "stethoscope")
            }
        }
    }

    @ViewBuilder private func icon(_ level: DoctorCheck.Level) -> some View {
        switch level {
        case .ok: Image(systemName: "checkmark.circle.fill").foregroundStyle(Tone.success.color)
        case .warn: Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(Tone.warning.text)
        case .fail: Image(systemName: "xmark.octagon.fill").foregroundStyle(Tone.danger.text)
        case .unknown: Image(systemName: "questionmark.circle").foregroundStyle(.secondary)
        }
    }
}

/// The controller picks whose settings Automation and Relay show: this Mac, a member, or all Macs.
struct SettingsTargetPicker: View {
    @Environment(AppModel.self) private var model
    let members: [Machine]

    var body: some View {
        PanelSection("Settings of") {
            PanelRow(showsDivider: false) {
                VStack(alignment: .leading, spacing: DS.Space.xs) {
                    Picker("Settings of", selection: Binding(
                        get: { model.settingsTarget },
                        set: { target in Task { await model.selectSettingsTarget(target) } }
                    )) {
                        Text("This Mac").tag(SettingsTarget.thisMac)
                        ForEach(members.filter { !$0.isSelf }) { member in
                            Text(member.online ? member.name : "\(member.name) (offline)")
                                .tag(SettingsTarget.machine(member.id))
                        }
                        Text("All Macs").tag(SettingsTarget.allMacs)
                    }
                    .labelsHidden()
                    Text(caption).dsDetail()
                }
            }
        }
    }

    private var caption: String {
        switch model.settingsTarget {
        case .thisMac: "As the circle's controller you can change the automation and relay settings of every Mac."
        case .machine: "Changes apply on that Mac right away; it doesn't have to confirm."
        case .allMacs: "Each change is made on every Mac of the circle. Shown: this Mac's current values."
        }
    }
}
