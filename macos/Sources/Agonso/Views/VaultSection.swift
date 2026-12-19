import SwiftUI

/// The vault in the Workshop tab: which secrets it holds (never their values), which phones
/// open them, requests waiting for a phone, and exporting all of it after an approval there.
struct VaultSection: View {
    @Environment(AppModel.self) private var model
    let vault: VaultSnapshot

    var body: some View {
        PanelSection("Vault", accessory: {
            if vault.unavailable != nil {
                Badge("Paid plans", tone: .neutral)
            } else if !vault.secrets.isEmpty {
                Badge(vault.secrets.count == 1 ? "1 secret" : "\(vault.secrets.count) secrets", tone: .neutral)
            }
        }) {
            if let why = vault.unavailable {
                PanelRow {
                    Label(why.prefix(1).uppercased() + why.dropFirst() + ".", systemImage: "lock")
                        .dsDetail()
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            PanelRow {
                Label(phonesText, systemImage: "iphone")
                    .dsDetail()
                    .fixedSize(horizontal: false, vertical: true)
            }
            if vault.secrets.isEmpty {
                EmptyRow("The vault is empty. Agents keep keys and tokens here (vault_put), or: agonso vault put NAME --file FILE.",
                         systemImage: "key")
            }
            ForEach(vault.secrets) { secret in
                PanelRow {
                    VaultSecretRow(secret: secret)
                }
            }
            ForEach(vault.requests.filter { $0.state == "waiting" }) { request in
                PanelRow {
                    Label {
                        Text(request.export == true
                             ? "Export of every secret waits for your phone"
                             : "\(request.agent ?? "An agent") asks for \(request.name): \(request.reason)")
                            .dsDetail()
                            .lineLimit(2)
                    } icon: {
                        Image(systemName: "hourglass").foregroundStyle(Tone.warning.text)
                    }
                }
            }
            PanelRow(showsDivider: false) {
                exportRow
            }
        }
    }

    private var phonesText: String {
        if vault.phones.isEmpty {
            return "No phone has a vault key yet: open Agonso on your iPhone once."
        }
        let names = ListFormatter.localizedString(byJoining: vault.phones.map(\.name))
        return "Sealed to the key of \(names). A secret opens only after you approve there, for one agent, once."
    }

    @ViewBuilder private var exportRow: some View {
        HStack(alignment: .firstTextBaseline, spacing: DS.Space.m) {
            exportStatus
            Spacer(minLength: DS.Space.s)
            Button("Export All…") { Task { await model.exportVault() } }
                .dsButton()
                .busyOverlay(model.isBusy("vault-export"))
                .disabled(vault.secrets.isEmpty || !vault.canExport || model.isBusy("vault-export"))
                .help(vault.canExport
                      ? "Every secret as plain files in a new folder, after you approve on your phone."
                      : "Update Agonso on your iPhone to export.")
        }
    }

    @ViewBuilder private var exportStatus: some View {
        switch model.vaultExport {
        case let .waiting(until)?:
            Text("Approve the export on your phone (Agonso → Approvals), \(until, style: .relative) left.")
                .dsDetail()
        case let .done(folder, count, missing)?:
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text("Exported \(count) secret\(count == 1 ? "" : "s") to \((folder.path as NSString).abbreviatingWithTildeInPath). Plain files: keep them safe.")
                    .dsDetail()
                if !missing.isEmpty {
                    Text("Sealed for another phone: \(missing.joined(separator: ", ")).")
                        .dsDetail()
                        .foregroundStyle(Tone.warning.text)
                }
            }
        case let .failed(message)?:
            Text(message).dsDetail().foregroundStyle(Tone.danger.text)
        case nil:
            Text(vault.canExport || vault.phones.isEmpty
                 ? "Export everything as plain files, after an approval on your phone."
                 : "Exporting needs Agonso updated on your iPhone.")
                .dsDetail()
        }
    }
}

private struct VaultSecretRow: View {
    let secret: VaultSecret

    var body: some View {
        HStack(alignment: .top, spacing: DS.Space.m) {
            Image(systemName: "key.fill")
                .foregroundStyle(Tone.warning.text)
                .frame(width: DS.Size.icon)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                Text(secret.name).font(.dsMonoBody).lineLimit(1).truncationMode(.middle).textSelection(.enabled)
                if let note = secret.note, !note.isEmpty {
                    Text(note).dsDetail().lineLimit(2)
                }
                Text(details).font(.dsMicro).foregroundStyle(.secondary).lineLimit(1)
            }
            .accessibilityElement(children: .combine)
        }
    }

    private var details: String {
        var parts = ["opens on " + (secret.readableBy.isEmpty ? "no phone" : ListFormatter.localizedString(byJoining: secret.readableBy))]
        parts.append("added \(TimeFormat.relative(secret.createdAt))" + (secret.createdBy.map { " on \($0)" } ?? ""))
        return parts.joined(separator: " · ")
    }
}
