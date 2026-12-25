import SwiftUI

/// 「使用频率」: when requests were made. A day opens that day; with several months, a month opens that month.
struct FrequencyCard: View {
    let shown: StatsStore.Snapshot
    let onSelect: (StatsRange) -> Void

    var body: some View {
        if shown.stats.hourly.isEmpty {
            let view = Frequency.months(shown.stats.daily, range: shown.resolved, now: shown.now)
            StatsCard("使用频率", note: view.summary) {
                if view.months.count == 1 {
                    month(view.months[0])
                } else {
                    let columns = view.months.count > 4 ? 3 : 2
                    LazyVGrid(
                        columns: Array(repeating: GridItem(.flexible(), spacing: 18, alignment: .top), count: columns),
                        spacing: 16
                    ) {
                        ForEach(view.months) { block($0, withYear: columns == 3) }
                    }
                }
            }
        } else {
            let view = Frequency.hours(shown.stats.hourly, range: shown.resolved, now: shown.now)
            StatsCard("使用频率", note: view.summary) { hours(view) }
        }
    }

    private func color(_ level: Int?) -> Color {
        guard let level else { return .clear }
        return level == 0 ? Palette.neutral : Palette.accentText.opacity([0.2, 0.42, 0.68, 1][level - 1])
    }

    private func hours(_ view: Frequency.Hours) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Color.clear.frame(width: 32, height: 1)
                HStack(spacing: 0) {
                    ForEach([0, 6, 12, 18], id: \.self) { Text("\($0) 时").frame(maxWidth: .infinity, alignment: .leading) }
                }
            }
            ForEach(view.rows) { row in
                Button { onSelect(.day(row.id, now: .now)) } label: {
                    HStack(spacing: 8) {
                        Text(row.weekday).frame(width: 32, alignment: .leading)
                        HStack(spacing: 2) {
                            ForEach(0..<24, id: \.self) { h in
                                RoundedRectangle(cornerRadius: 2).fill(color(row.levels[h]))
                            }
                        }
                        .frame(height: 18)
                    }
                    .frame(height: 28)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .disabled(row.isFuture)
                .accessibilityLabel("\(DayKey.title(DayKey.date(row.id, .stats), .stats))，\(row.levels.count { $0 ?? 0 > 0 }) 个小时有请求")
            }
        }
        .font(.caption)
        .foregroundStyle(.secondary)
        .dynamicTypeSize(...DynamicTypeSize.large)
    }

    private func month(_ m: Frequency.Month) -> some View {
        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 4), count: 7), spacing: 4) {
            ForEach(["一", "二", "三", "四", "五", "六", "日"], id: \.self) {
                Text($0).font(.caption).foregroundStyle(.secondary)
            }
            ForEach(0..<m.blanks, id: \.self) { _ in Color.clear.frame(height: 36) }
            ForEach(m.days) { day in
                Button { onSelect(.day(day.id, now: .now)) } label: {
                    RoundedRectangle(cornerRadius: 6)
                        .fill(color(day.level))
                        .overlay {
                            if day.isToday { RoundedRectangle(cornerRadius: 6).strokeBorder(Color.primary, lineWidth: 1.5) }
                        }
                        .overlay {
                            Text("\(day.number)")
                                .font(.caption.monospacedDigit())
                                .foregroundStyle((day.level ?? 0) >= 3 ? AnyShapeStyle(Color(uiColor: .systemBackground)) : AnyShapeStyle(.secondary))
                        }
                        .frame(height: 36)
                }
                .buttonStyle(.plain)
                .disabled(day.level == nil)
                .accessibilityLabel("\(m.month)月\(day.number)日，\(day.requests) 次请求")
            }
        }
    }

    private func block(_ m: Frequency.Month, withYear: Bool) -> some View {
        Button { onSelect(.month(year: m.year, month: m.month, now: .now)) } label: {
            VStack(alignment: .leading, spacing: 5) {
                Text(withYear ? "\(String(m.year))年\(m.month)月" : "\(m.month)月").font(.caption).foregroundStyle(.secondary)
                // Six weeks always, so that blocks side by side are as tall.
                Grid(horizontalSpacing: 2, verticalSpacing: 2) {
                    ForEach(0..<6, id: \.self) { week in
                        GridRow {
                            ForEach(0..<7, id: \.self) { weekday in
                                let i = week * 7 + weekday - m.blanks
                                RoundedRectangle(cornerRadius: 2)
                                    .fill(color(m.days.indices.contains(i) ? m.days[i].level : nil))
                                    .aspectRatio(1, contentMode: .fit)
                            }
                        }
                    }
                }
            }
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(String(m.year))年\(m.month)月，\(m.days.count { $0.level ?? 0 > 0 }) 天有请求")
    }
}
