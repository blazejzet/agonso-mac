import SwiftUI

extension UsageLevel {
    var tone: Tone {
        switch self {
        case .ok: .accent
        case .warning: .warning
        case .over: .danger
        }
    }
}

/// Circle tab: the plan, relayed traffic this month against the limit, the reset date, a
/// per-machine breakdown and a refresh button. Hidden on daemons without the usage API.
struct UsageCard: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        if !model.usageUnsupported {
            PanelSection("Relay usage",
                         footer: "Only traffic relayed through Agonso's servers counts. Direct connections between your devices are unlimited.",
                         accessory: { refreshButton }) {
                if let usage = model.usage {
                    if let status = usage.status {
                        PanelRow(showsDivider: true) { summary(status, usage: usage) }
                        machinesRow(status, usage: usage)
                    } else {
                        PanelRow(showsDivider: false) { notReported(usage) }
                    }
                } else {
                    PanelRow(showsDivider: false) { ProgressLine(text: "Loading relay usage…") }
                }
            }
        }
    }

    private var refreshButton: some View {
        IconButton(systemImage: "arrow.clockwise", help: "Report usage now and refresh",
                   disabled: model.isBusy("usage-refresh")) {
            Task { await model.refreshUsage() }
        }
        .foregroundStyle(.secondary)
        .busyOverlay(model.isBusy("usage-refresh"))
    }

    private func summary(_ status: CircleUsage, usage: UsageSnapshot) -> some View {
        let level = status.level
        return VStack(alignment: .leading, spacing: DS.Space.s) {
            HStack(alignment: .firstTextBaseline, spacing: DS.Space.s) {
                PlanBadge(status: status)
                Text(status.summary).font(.dsRowTitleStrong)
                Spacer(minLength: DS.Space.s)
                if let fraction = status.fraction {
                    Text("\(Int((fraction * 100).rounded())) %")
                        .font(.dsBody.monospacedDigit().weight(.medium))
                        .foregroundStyle(level == .ok ? Color.secondary : level.tone.text)
                }
            }
            UsageBar(fraction: status.fraction ?? 0, tone: level.tone)
            if status.isThrottled {
                Label(UsageBanner.throttleText(status), systemImage: "tortoise.fill")
                    .font(.dsDetail.weight(.medium))
                    .foregroundStyle(Tone.danger.text)
            }
            HStack(alignment: .firstTextBaseline) {
                Text(detailLine(status, usage: usage)).dsDetail()
                Spacer(minLength: DS.Space.s)
                if status.plan?.id != "tier3" {
                    UpgradeButton(compact: true)
                }
            }
            if let error = usage.error {
                Label(error, systemImage: "exclamationmark.triangle.fill")
                    .font(.dsDetail)
                    .foregroundStyle(Tone.warning.text)
                    .fixedSize(horizontal: false, vertical: true)
                    .textSelection(.enabled)
            }
        }
    }

    private func detailLine(_ status: CircleUsage, usage: UsageSnapshot) -> String {
        var parts: [String] = []
        if let reset = status.resetAt { parts.append("Resets \(TimeFormat.day(reset))") }
        if let expires = status.plan?.expiresAt {
            parts.append(status.plan?.willRenew == false ? "plan ends \(TimeFormat.day(expires))"
                                                         : "renews \(TimeFormat.day(expires))")
        }
        parts.append("updated \(TimeFormat.relative(usage.updatedAt))")
        return parts.joined(separator: " · ")
    }

    @ViewBuilder private func machinesRow(_ status: CircleUsage, usage: UsageSnapshot) -> some View {
        @Bindable var model = model
        let machines = (status.machines ?? []).sorted { ($0.relayTx ?? 0) > ($1.relayTx ?? 0) }
        PanelRow(showsDivider: false) {
            DisclosureGroup(isExpanded: $model.usageExpanded) {
                VStack(alignment: .leading, spacing: DS.Space.s) {
                    ForEach(machines) { machine in
                        MachineUsageRow(machine: machine, total: status.usedBytes ?? 0)
                    }
                    if let mine = usage.thisMachine {
                        Text(thisMacLine(mine)).dsDetail().padding(.top, DS.Space.xxs)
                    }
                }
                .padding(.top, DS.Space.s)
            } label: {
                Text(machines.isEmpty ? "This Mac" : "By device (\(machines.count))").font(.dsBody)
            }
        }
    }

    private func thisMacLine(_ mine: MachineTraffic) -> String {
        "This Mac: \(UsageFormat.bytes(mine.relayTx ?? 0)) sent and \(UsageFormat.bytes(mine.relayRx ?? 0)) received "
            + "over the relay, \(UsageFormat.bytes((mine.directTx ?? 0) + (mine.directRx ?? 0))) directly (not counted)."
    }

    private func notReported(_ usage: UsageSnapshot) -> some View {
        VStack(alignment: .leading, spacing: DS.Space.xs) {
            EmptyState(systemImage: "chart.bar", message: model.circle == nil
                       ? "Usage is counted once this Mac is in a circle."
                       : "Not reported yet. Agonso reports relayed traffic every 10 minutes.")
            if let error = usage.error {
                Text(error).font(.dsDetail).foregroundStyle(Tone.warning.text).textSelection(.enabled)
            }
        }
    }
}

/// One device's share of the circle's relayed traffic.
private struct MachineUsageRow: View {
    let machine: MachineUsage
    let total: UInt64

    var body: some View {
        let bytes = machine.relayTx ?? 0
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: DS.Space.s) {
                Image(systemName: PlatformName.symbol(machine.platform))
                    .foregroundStyle(.secondary)
                    .frame(width: DS.Size.icon)
                Text(machine.name ?? String((machine.machine ?? "?").prefix(10))).font(.dsBody).lineLimit(1)
                Spacer(minLength: DS.Space.s)
                Text(UsageFormat.bytes(bytes)).font(.dsBody.monospacedDigit()).foregroundStyle(.secondary)
            }
            UsageBar(fraction: total > 0 ? Double(bytes) / Double(total) : 0, tone: .neutral, height: 3)
                .padding(.leading, DS.Size.icon + DS.Space.s)
        }
        .accessibilityElement(children: .combine)
    }
}

/// Free / Tier 1 / Tier 3.
struct PlanBadge: View {
    let status: CircleUsage

    var body: some View {
        let tone: Tone = switch status.plan?.id {
        case "tier1": .accent
        case "tier3": .automatic
        default: .neutral
        }
        Badge(status.planName, tone: tone)
            .help(status.plan?.source == "admin" ? "Plan granted by Agonso" : "This circle's plan")
    }
}

/// Top of the panel when the circle is near (warning) or over its monthly relay limit.
struct UsageBanner: View {
    @Environment(AppModel.self) private var model
    let usage: CircleUsage

    var body: some View {
        Banner(tone: usage.level == .over ? .danger : .warning,
               systemImage: usage.isThrottled ? "tortoise.fill" : "exclamationmark.triangle.fill",
               title: title, message: message,
               dismissHelp: "Hide until the usage changes or the month ends",
               dismiss: { model.dismissUsageBanner() }) {
            if usage.plan?.id != "tier3" { UpgradeButton(compact: false) }
            Button("Details") { model.showUsageDetails() }
                .dsButton()
        }
    }

    private var title: String {
        if usage.isThrottled { return Self.throttleText(usage) }
        if usage.level == .over { return "Over this month's relay limit" }
        return "Relay usage at \(Int(((usage.fraction ?? 0) * 100).rounded())) %"
    }

    private var message: String {
        let plan = "\(usage.summary) (\(usage.planName))."
        if usage.level == .over {
            return "\(plan) Direct connections between your devices stay at full speed."
        }
        return "\(plan) Only relayed traffic counts; direct connections are unlimited."
    }

    /// "Relay slowed to 1 Mb/s until Jan 1".
    static func throttleText(_ usage: CircleUsage) -> String {
        let speed = UsageFormat.speed(bytesPerSecond: usage.throttleBps ?? 0)
        return "Relay slowed to \(speed)" + (usage.resetAt.map { " until \(TimeFormat.day($0))" } ?? "")
    }
}

/// "Upgrade": plans are bought in the Agonso iPhone app; explains that in a popover.
struct UpgradeButton: View {
    let compact: Bool
    @State private var showing = false

    var body: some View {
        Group {
            if compact {
                Button("Upgrade…") { showing.toggle() }.dsButton(.link)
            } else {
                Button("Upgrade…") { showing.toggle() }.dsButton(.primary)
            }
        }
        .help("How to get more relay traffic")
        .popover(isPresented: $showing, arrowEdge: .bottom) { UpgradeInfo() }
    }
}

private struct UpgradeInfo: View {
    @State private var plans = PublishedPlans.fallback

    var body: some View {
        VStack(alignment: .leading, spacing: DS.Space.m) {
            Label("Get more relay traffic", systemImage: "iphone").font(.dsPageTitle)
            Text("Plans are bought in the Agonso app on your iPhone. A plan belongs to the circle, "
                 + "so every device in it gets it right away.")
                .font(.dsBody)
                .fixedSize(horizontal: false, vertical: true)
            VStack(alignment: .leading, spacing: DS.Space.xxs) {
                ForEach(plans.plans, id: \.id) { plan in
                    InfoRow(label: plan.name ?? plan.id,
                            value: plan.limitBytes.map { "\(UsageFormat.bytes($0)) a month" } ?? "—",
                            labelWidth: 60)
                }
            }
            .dsWell()
            .task { if let current = await PlansFeed.shared.load() { plans = current } }
            Text("Direct connections between your devices are always free and unlimited.").dsDetail()
            HStack {
                Button("Compare Plans") { SystemActions.open(AppModel.plansURL) }
                    .dsButton(.primary)
                Button("Get the iPhone App") { SystemActions.open(AppModel.appStoreURL) }
                    .dsButton()
            }
        }
        .padding(DS.Space.l)
        .frame(width: 320)
    }
}
