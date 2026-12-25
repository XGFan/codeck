import Charts
import SwiftUI

/// 「用量」: Cost, input and output; the one picked is drawn over time and split by model below.
struct UsageCard: View {
    let shown: StatsStore.Snapshot
    @State private var metric = UsageMetric.cost

    var body: some View {
        let stats = shown.stats
        let input = InputTotals(stats.daily)
        let series = shown.range.kind == .day
            ? UsageSeries(hours: stats.hourlyModels, metric: metric)
            : UsageSeries(stats.daily, metric: metric, range: shown.resolved, now: shown.now)
        StatsCard("用量") {
            HStack(alignment: .top, spacing: 8) {
                ForEach(UsageMetric.allCases, id: \.self) { m in
                    figure(m, value: value(m, stats, input), average: average(m, input))
                }
            }
            .dynamicTypeSize(...DynamicTypeSize.xLarge)
            UsageChart(series: series, metric: metric)
            VStack(spacing: 10) {
                ForEach(ModelShare.list(stats.daily, metric: metric)) { row in
                    HStack(spacing: 8) {
                        RoundedRectangle(cornerRadius: 2).fill(row.family.color).frame(width: 10, height: 10)
                        Text(row.family.label)
                        Spacer()
                        Text("\(metric.text(row.value)) · \(Int((row.share * 100).rounded()))%").foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                }
                Divider()
                line("缓存命中率", input.hitRate)
                if metric == .input {
                    line("缓存读取", ConnectWords.tokens(input.read))
                    line("缓存写入", ConnectWords.tokens(input.write))
                    line("未缓存输入", ConnectWords.tokens(input.uncached))
                }
            }
            .font(.subheadline)
            .monospacedDigit()
            if stats.overview.unpricedMessages > 0 {
                Text("\(stats.overview.unpricedMessages) 条消息的模型无价格，未计入").font(.footnote).foregroundStyle(.secondary)
            }
        }
    }

    private func line(_ label: String, _ value: String) -> some View {
        LabeledContent(label, value: value)
    }

    private func figure(_ m: UsageMetric, value: Double, average: String) -> some View {
        Button { metric = m } label: {
            VStack(alignment: .leading, spacing: 2) {
                Text(m.label).font(.footnote).foregroundStyle(.secondary)
                Text(m.text(value)).font(.title2.weight(.semibold)).foregroundStyle(Color.primary)
                Text(average).font(.caption).foregroundStyle(.secondary)
                Capsule().fill(m == metric ? Palette.accentText : .clear).frame(height: 2).padding(.top, 4)
            }
            .monospacedDigit()
            .lineLimit(1)
            .minimumScaleFactor(0.6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(m == metric ? .isSelected : [])
    }

    private func value(_ m: UsageMetric, _ stats: Stats, _ input: InputTotals) -> Double {
        switch m {
        case .cost: stats.overview.cost
        case .input: input.total
        case .output: stats.overview.outputTokens
        }
    }

    /// Per day; for a single day, that of the 7 days before.
    private func average(_ m: UsageMetric, _ input: InputTotals) -> String {
        if shown.range.kind == .day {
            guard let week = shown.week else { return " " }
            return "前 7 天日均 " + m.text(value(m, week, InputTotals(week.daily)) / 7)
        }
        return "日均 " + m.text(value(m, shown.stats, input) / shown.resolved.elapsedDays(shown.stats.daily, now: shown.now))
    }
}

/// Bars stacked by model; one held or dragged over tells its figures.
private struct UsageChart: View {
    let series: UsageSeries
    let metric: UsageMetric
    @State private var selected: String?

    var body: some View {
        let labels = series.labels
        Chart {
            ForEach(series.bars) { bar in
                ForEach(ModelFamily.allCases.filter { bar.values[$0] ?? 0 > 0 }, id: \.self) { f in
                    BarMark(x: .value("时间", bar.id), y: .value(metric.label, bar.values[f] ?? 0))
                        .foregroundStyle(f.color)
                        .opacity(selected == nil || selected == bar.id ? 1 : 0.4)
                }
            }
            if let bar = series.bars.first(where: { $0.id == selected }) {
                RuleMark(x: .value("时间", bar.id))
                    .foregroundStyle(.clear)
                    .annotation(position: .top, spacing: 0, overflowResolution: .init(x: .fit(to: .chart), y: .fit(to: .chart))) {
                        tip(bar)
                    }
            }
        }
        .chartXScale(domain: series.bars.map(\.id))
        .chartXSelection(value: $selected)
        .chartXAxis {
            // `AxisMarks(values:)` with some of the categories still labels every one.
            AxisMarks { value in
                if let id = value.as(String.self), let text = labels[id] {
                    AxisValueLabel { Text(text).fixedSize() }
                }
            }
        }
        .chartYAxis {
            AxisMarks(position: .leading, values: .automatic(desiredCount: 3)) { value in
                AxisGridLine()
                AxisValueLabel {
                    if let v = value.as(Double.self) { Text(axis(v)) }
                }
            }
        }
        .frame(height: 170)
        .dynamicTypeSize(...DynamicTypeSize.xLarge)
        .accessibilityLabel("\(metric.label)，按模型堆叠")
    }

    private func axis(_ v: Double) -> String {
        guard metric == .cost else { return ConnectWords.tokens(v) }
        return "$" + v.formatted(.number.precision(.fractionLength(0...2)))
    }

    private func tip(_ bar: UsageSeries.Bar) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text("\(bar.title)　\(metric.text(bar.total))").fontWeight(.semibold)
            ForEach(ModelFamily.allCases.filter { bar.values[$0] ?? 0 > 0 }, id: \.self) { f in
                HStack(spacing: 5) {
                    RoundedRectangle(cornerRadius: 2).fill(f.color).frame(width: 8, height: 8)
                    Text("\(f.label)　\(metric.text(bar.values[f] ?? 0))")
                }
            }
        }
        .font(.caption)
        .monospacedDigit()
        .padding(8)
        .background(Color(uiColor: .tertiarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 8))
    }
}
