import SwiftUI

/// 「额度」: what is used of each limit of the subscription. Absent for an account without one.
struct QuotaCard: View {
    let plan: StatsStore.Plan
    let reading: Bool
    let now: Date
    let onRefresh: () -> Void

    var body: some View {
        switch plan {
        case .none:
            EmptyView()
        case .loading:
            StatsCard("额度", note: "正在读取…") {
                // As tall as what usually comes, so that the rest of the page stays where it is.
                VStack(spacing: 14) {
                    ForEach([PlanLimit.Kind.session, .weeklyAll, .weeklyScoped], id: \.self) { kind in
                        QuotaRow(meter: QuotaMeter(PlanLimit(kind: kind, percent: 0, resetsMs: now.timeIntervalSince1970 * 1000 + 3_600_000), now: now))
                    }
                }
                .redacted(reason: .placeholder)
                .accessibilityHidden(true)
            }
        case .failed(let error):
            StatsCard("额度", note: "读不到订阅额度") {
                Text(error).font(.footnote).foregroundStyle(.secondary).textSelection(.enabled)
                Button("重试", action: onRefresh)
                    .buttonStyle(PillButtonStyle(kind: .tinted, height: 44))
                    .disabled(reading)
            }
        case .ok(let usage, let error):
            StatsCard("额度", note: note(usage, error)) {
                if let error { Text(error).font(.footnote).foregroundStyle(.secondary) }
                VStack(spacing: 14) {
                    ForEach(Array(usage.limits.enumerated()), id: \.offset) { _, limit in
                        QuotaRow(meter: QuotaMeter(limit, now: now))
                    }
                }
            }
            .overlay(alignment: .topTrailing) {
                Button(action: onRefresh) {
                    Group {
                        if reading { ProgressView().controlSize(.small) } else { Image(systemName: "arrow.clockwise") }
                    }
                    .frame(width: 44, height: 44)
                    .contentShape(Rectangle())
                }
                .disabled(reading)
                .padding(6)
                .accessibilityLabel("刷新额度")
            }
        }
    }

    private func note(_ usage: PlanUsage, _ error: String?) -> String {
        let time = DayKey.time(Date(timeIntervalSince1970: usage.fetchedMs / 1000), .current)
        if error != nil { return "读取失败，显示的是 \(time) 的数据" }
        return [usage.plan.map { $0.prefix(1).uppercased() + $0.dropFirst() }, "\(time) 更新"].compactMap { $0 }.joined(separator: " · ")
    }
}

private struct QuotaRow: View {
    let meter: QuotaMeter

    var body: some View {
        VStack(alignment: .leading, spacing: 5) {
            HStack(alignment: .firstTextBaseline) {
                Text(meter.label).foregroundStyle(.secondary)
                Spacer()
                Text("\(meter.percent)%").fontWeight(.semibold).monospacedDigit().foregroundStyle(text)
            }
            .font(.subheadline)
            GeometryReader { g in
                ZStack(alignment: .leading) {
                    Palette.neutral
                    bar.frame(width: g.size.width * meter.fill)
                    if let ahead = meter.ahead {
                        // What is used beyond the time gone by, darker.
                        Color.black.opacity(0.3)
                            .frame(width: g.size.width * (meter.fill - ahead.from))
                            .offset(x: g.size.width * ahead.from)
                    }
                }
            }
            .frame(height: 6)
            .clipShape(Capsule())
            if !meter.status.isEmpty {
                Text(meter.status)
                    .font(.footnote)
                    .foregroundStyle(meter.tone == .normal ? AnyShapeStyle(.secondary) : AnyShapeStyle(text))
                    .monospacedDigit()
            }
        }
        .accessibilityElement(children: .combine)
    }

    private var bar: Color {
        switch meter.tone {
        case .normal: Palette.accent
        case .warn: Palette.warn
        case .full: Palette.error
        }
    }

    private var text: Color {
        switch meter.tone {
        case .normal: .primary
        case .warn: Palette.warnText
        case .full: Palette.error
        }
    }
}
