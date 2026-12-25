import Charts
import SwiftUI

/// 「用量走势」: the Cost added up, against the day, cycle or 7 days before; the current cycle with what its quota
/// comes to.
struct TrendCard: View {
    let shown: StatsStore.Snapshot
    let plan: StatsStore.Plan
    let start: Date
    let end: Date

    var body: some View {
        let trend = CostTrend(
            range: shown.range,
            resolved: shown.resolved,
            hourly: shown.stats.hourly,
            previous: shown.previous,
            plan: usage,
            now: shown.now
        )
        let top = max(trend.points.last!.cost, trend.previous?.last?.cost ?? 0, trend.estimate?.cost ?? 0, 0.01)
        StatsCard("用量走势", note: trend.summary) {
            Chart {
                if let previous = trend.previous {
                    line(previous, "对照").foregroundStyle(Color(uiColor: .systemGray2)).lineStyle(StrokeStyle(lineWidth: 1.5))
                }
                ForEach(Array(trend.points.enumerated()), id: \.offset) { _, p in
                    AreaMark(x: .value("时间", at(p.elapsed)), y: .value("Cost", p.cost)).foregroundStyle(Palette.accentText.opacity(0.12))
                }
                line(trend.points, "当前").foregroundStyle(Palette.accentText).lineStyle(StrokeStyle(lineWidth: 2))
                if let now = trend.now {
                    RuleMark(x: .value("现在", at(now)))
                        .foregroundStyle(.secondary)
                        .lineStyle(StrokeStyle(lineWidth: 1, dash: [2, 3]))
                }
                if let estimate = trend.estimate {
                    RuleMark(y: .value("预估额度", estimate.cost))
                        .foregroundStyle(Palette.warn)
                        .lineStyle(StrokeStyle(lineWidth: 1.5, dash: [5, 3]))
                }
            }
            .chartXScale(domain: start...end)
            .chartYScale(domain: 0...(top * 1.08))
            .chartXAxis {
                AxisMarks(values: ticks) { value in
                    AxisGridLine()
                    if let d = value.as(Date.self), d < end {
                        AxisValueLabel(anchor: .topLeading) { Text(label(d)) }
                    }
                }
            }
            .chartYAxis {
                AxisMarks(position: .leading, values: .automatic(desiredCount: 3)) { value in
                    AxisGridLine()
                    AxisValueLabel {
                        if let v = value.as(Double.self) { Text("$" + v.formatted(.number.precision(.fractionLength(0...2)))) }
                    }
                }
            }
            .frame(height: 170)
            .dynamicTypeSize(...DynamicTypeSize.xLarge)
            .accessibilityLabel("累计 Cost，\(trend.summary)")
            VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 14) {
                    legend(Palette.accentText, shown.range.kind == .day ? "这一天" : shown.range.kind == .last7 ? "最近 7 天" : "这个周期")
                    if trend.previous != nil { legend(Color(uiColor: .systemGray2), CostTrend.previousLabel(shown.range)) }
                }
                if let e = trend.estimate {
                    legend(Palette.warn, "预估额度 \(ConnectWords.cost(e.cost))，按本周已用 \(e.percent)% 推算")
                }
            }
            .font(.footnote)
            .foregroundStyle(.secondary)
        }
    }

    private var usage: PlanUsage? {
        if case .ok(let usage, _) = plan { usage } else { nil }
    }

    private func at(_ elapsed: Double) -> Date { start.addingTimeInterval(elapsed) }

    private func line(_ points: [CostTrend.Point], _ series: String) -> some ChartContent {
        ForEach(Array(points.enumerated()), id: \.offset) { _, p in
            LineMark(x: .value("时间", at(p.elapsed)), y: .value("Cost", p.cost), series: .value("线", series))
        }
    }

    private var ticks: [Date] {
        let day = shown.range.kind == .day
        return (0..<(day ? 4 : 7)).map { Calendar.stats.date(byAdding: day ? .hour : .day, value: day ? $0 * 6 : $0, to: start)! }
    }

    private func label(_ d: Date) -> String {
        shown.range.kind == .day ? "\(Calendar.stats.component(.hour, from: d)) 时" : DayKey.weekday(d, .stats)
    }

    private func legend(_ color: Color, _ text: String) -> some View {
        HStack(spacing: 5) {
            Capsule().fill(color).frame(width: 14, height: 3)
            Text(text)
        }
    }
}
