import Foundation

/// Models are counted by family, in this order everywhere (charts.ts).
enum ModelFamily: String, CaseIterable, Sendable {
    case fable, opus, sonnet, haiku, other

    init(model: String) {
        let m = model.lowercased()
        self = Self.allCases.first { $0 != .other && m.contains($0.rawValue) } ?? .other
    }

    var label: String { self == .other ? "其他" : rawValue }
}

enum UsageMetric: CaseIterable, Sendable {
    case cost, input, output

    var label: String {
        switch self {
        case .cost: "Cost"
        case .input: "输入"
        case .output: "输出"
        }
    }

    func value(_ u: some ModelUsage) -> Double {
        switch self {
        case .cost: u.cost
        case .input: u.input + u.cacheRead + u.cacheCreation
        case .output: u.output
        }
    }

    func text(_ value: Double) -> String { self == .cost ? ConnectWords.cost(value) : ConnectWords.tokens(value.rounded()) }
}

/// What the input was made of.
struct InputTotals: Equatable {
    var uncached = 0.0
    var read = 0.0
    var write = 0.0

    init(_ daily: [DailyModelTokens]) {
        for d in daily {
            uncached += d.input
            read += d.cacheRead
            write += d.cacheCreation
        }
    }

    var total: Double { uncached + read + write }
    var hitRate: String { total > 0 ? String(format: "%.1f%%", read / total * 100) : "—" }
}

/// The bars of 「用量」, stacked by model family (usage.ts).
struct UsageSeries: Equatable {
    enum Bucket { case hour, day, week, month }

    struct Bar: Equatable, Identifiable {
        /// `YYYY-MM-DD` (a day, or a week's Monday), `YYYY-MM`, or the hour.
        var id: String
        var axis: String
        var title: String
        var values: [ModelFamily: Double] = [:]
        var total: Double { values.values.reduce(0, +) }
    }

    var bucket: Bucket
    var bars: [Bar]

    /// The first and last day of `range`; for everything, from the first day with data to today (or a later one with data).
    static func days(_ range: ResolvedRange, _ daily: [DailyModelTokens], now: Date, _ calendar: Calendar) -> (first: Date, last: Date)? {
        if let start = range.start, let end = range.end {
            return (calendar.startOfDay(for: start), calendar.startOfDay(for: end.addingTimeInterval(-0.001)))
        }
        let recorded = daily.map(\.day)
        guard let first = recorded.min(), let last = recorded.max() else { return nil }
        return (DayKey.date(first, calendar), max(DayKey.date(last, calendar), calendar.startOfDay(for: now)))
    }

    /// By day up to 92 days, by week (from Monday) up to 2 years, else by month.
    init(_ daily: [DailyModelTokens], metric: UsageMetric, range: ResolvedRange, now: Date, calendar: Calendar = .stats) {
        guard let (first, last) = Self.days(range, daily, now: now, calendar) else {
            (bucket, bars) = (.day, [])
            return
        }
        let count = (calendar.dateComponents([.day], from: first, to: last).day ?? 0) + 1
        let bucket: Bucket = count <= 92 ? .day : count <= 730 ? .week : .month
        let floor = { (d: Date) -> Date in
            switch bucket {
            case .hour, .day: d
            case .week: calendar.date(byAdding: .day, value: -((calendar.component(.weekday, from: d) + 5) % 7), to: d)!
            case .month: calendar.dateInterval(of: .month, for: d)!.start
            }
        }
        var bars: [Bar] = [], index: [String: Int] = [:]
        var d = floor(first)
        // A record with a broken date (1970) must not make thousands of bars.
        if bucket == .month { d = max(d, calendar.date(byAdding: .month, value: -169, to: floor(last))!) }
        while d <= last {
            let key = DayKey.of(d, calendar)
            index[key] = bars.count
            let next: Date
            switch bucket {
            case .hour, .day:
                next = calendar.date(byAdding: .day, value: 1, to: d)!
                let c = calendar.dateComponents([.month, .day], from: d)
                bars.append(Bar(
                    id: key,
                    axis: count <= 10 ? DayKey.weekday(d, calendar) : "\(c.month!)/\(c.day!)",
                    title: DayKey.title(d, calendar)
                ))
            case .week:
                next = calendar.date(byAdding: .day, value: 7, to: d)!
                let end = calendar.date(byAdding: .day, value: 6, to: d)!
                let c = calendar.dateComponents([.month, .day], from: d)
                bars.append(Bar(
                    id: key,
                    axis: "\(c.month!)/\(c.day!)",
                    title: "\(DayKey.monthDay(d, calendar))–\(DayKey.monthDay(end, calendar))"
                ))
            case .month:
                next = calendar.date(byAdding: .month, value: 1, to: d)!
                let c = calendar.dateComponents([.year, .month], from: d)
                bars.append(Bar(id: key, axis: c.month == 1 ? "\(c.year!)年" : "\(c.month!)月", title: "\(c.year!)年\(c.month!)月"))
            }
            d = next
        }
        for row in daily {
            guard let i = index[DayKey.of(floor(DayKey.date(row.day, calendar)), calendar)] else { continue }
            bars[i].values[ModelFamily(model: row.model), default: 0] += metric.value(row)
        }
        (self.bucket, self.bars) = (bucket, bars)
    }

    /// One day by the hour.
    init(hours: [HourModelUsage], metric: UsageMetric, calendar: Calendar = .stats) {
        bucket = .hour
        bars = (0..<24).map { Bar(id: "\($0)", axis: "\($0) 时", title: "\($0) 时") }
        for row in hours {
            let h = calendar.component(.hour, from: Date(timeIntervalSince1970: row.startMs / 1000))
            bars[h].values[ModelFamily(model: row.model), default: 0] += metric.value(row)
        }
    }

    /// The axis labels written, by bar: every one of a week, else about five.
    var labels: [String: String] {
        let step = bucket == .hour ? 6 : bars.count <= 10 ? 1 : Int((Double(bars.count) / 5).rounded(.up))
        return Dictionary(uniqueKeysWithValues: stride(from: 0, to: bars.count, by: step).map { (bars[$0].id, bars[$0].axis) })
    }
}

/// A row of 「按模型」.
struct ModelShare: Equatable, Identifiable {
    var family: ModelFamily
    var value: Double
    /// `0...1`.
    var share: Double
    var id: ModelFamily { family }

    /// Largest first; a family with requests but none of this metric (no price) stays, at 0.
    static func list(_ daily: [DailyModelTokens], metric: UsageMetric) -> [ModelShare] {
        var sums: [ModelFamily: Double] = [:]
        for d in daily where metric.value(d) > 0 || d.requests > 0 {
            sums[ModelFamily(model: d.model), default: 0] += metric.value(d)
        }
        let total = sums.values.reduce(0, +)
        return ModelFamily.allCases.compactMap { f in
            sums[f].map { ModelShare(family: f, value: $0, share: total > 0 ? $0 / total : 0) }
        }.sorted { $0.value > $1.value }
    }
}

extension ResolvedRange {
    /// The days 「日均」 divides by: those gone by, at least one.
    func elapsedDays(_ daily: [DailyModelTokens], now: Date, calendar: Calendar = .stats) -> Double {
        let from: Date
        if let start {
            from = start
        } else if let first = daily.map(\.day).min() {
            from = DayKey.date(first, calendar)
        } else {
            return 1
        }
        return max(1, min(end ?? now, now).timeIntervalSince(from) / 86400)
    }
}
