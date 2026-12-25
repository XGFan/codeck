import Foundation

/// 「使用频率」 (frequency.ts): requests by the hour for up to 8 days, else by the day in month blocks. Colored in five
/// levels: none, then the quartiles of what is not zero.
enum Frequency {
    struct Hours: Equatable {
        struct Row: Equatable, Identifiable {
            /// `YYYY-MM-DD`.
            var id: String
            var weekday: String
            var isFuture: Bool
            /// 24; nil outside the range or not come yet.
            var levels: [Int?]
        }

        var rows: [Row]
        var summary: String
    }

    struct Month: Equatable, Identifiable {
        struct Day: Equatable, Identifiable {
            var id: String
            var number: Int
            var isToday: Bool
            /// nil outside the range or not come yet.
            var level: Int?
            var requests: Int
        }

        var year: Int
        var month: Int
        /// Empty places before the 1st, weeks starting on Monday.
        var blanks: Int
        var days: [Day]
        var id: Int { year * 12 + month }
    }

    struct Months: Equatable {
        var months: [Month]
        var summary: String
    }

    static func levels(_ values: [Int]) -> (Int) -> Int {
        let sorted = values.filter { $0 > 0 }.sorted()
        guard let low = sorted.first, let high = sorted.last else { return { _ in 0 } }
        let at = { (p: Double) in sorted[Int(Double(sorted.count - 1) * p)] }
        let q = [at(0.25), at(0.5), at(0.75)]
        return { v in
            if v <= 0 { return 0 }
            if low == high { return 4 }
            return (q.firstIndex { v <= $0 } ?? 3) + 1
        }
    }

    static func hours(_ hourly: [HourUsage], range: ResolvedRange, now: Date, calendar: Calendar = .stats) -> Hours {
        var counts: [String: [Int: Int]] = [:]
        for h in hourly where h.startMs <= now.timeIntervalSince1970 * 1000 {
            let d = Date(timeIntervalSince1970: h.startMs / 1000)
            counts[DayKey.of(d, calendar), default: [:]][calendar.component(.hour, from: d), default: 0] += h.requests
        }
        let level = levels(counts.values.flatMap(\.values))
        var rows: [Hours.Row] = [], active = 0
        var busiest: (requests: Int, text: String)?
        guard let (first, last) = UsageSeries.days(range, [], now: now, calendar) else { return Hours(rows: [], summary: "") }
        var d = first
        while d <= last {
            let key = DayKey.of(d, calendar), weekday = DayKey.weekday(d, calendar), day = counts[key] ?? [:]
            for h in 0..<24 {
                guard let n = day[h], n > 0 else { continue }
                active += 1
                if n > busiest?.requests ?? 0 { busiest = (n, "\(weekday) \(h) 时") }
            }
            rows.append(.init(id: key, weekday: weekday, isFuture: d > now, levels: (0..<24).map { day[$0].map(level) }))
            d = calendar.date(byAdding: .day, value: 1, to: d)!
        }
        return Hours(rows: rows, summary: "\(active) 个小时有请求" + (busiest.map { " · 最忙 \($0.text)" } ?? ""))
    }

    /// The latest 36 months at most.
    static func months(_ daily: [DailyModelTokens], range: ResolvedRange, now: Date, calendar: Calendar = .stats) -> Months {
        guard let (from, last) = UsageSeries.days(range, daily, now: now, calendar) else { return Months(months: [], summary: "") }
        let monthStart = { (d: Date) in calendar.dateInterval(of: .month, for: d)!.start }
        let first = max(from, calendar.date(byAdding: .month, value: -35, to: monthStart(last))!)
        let firstKey = DayKey.of(first, calendar), today = DayKey.of(now, calendar)
        let lastKey = min(DayKey.of(last, calendar), today)
        var counts: [String: Int] = [:]
        for d in daily where d.day >= firstKey && d.day <= lastKey { counts[d.day, default: 0] += d.requests }
        let level = levels(Array(counts.values))

        var months: [Month] = []
        var m = monthStart(first)
        while m <= last {
            let c = calendar.dateComponents([.year, .month, .weekday], from: m)
            let days = calendar.range(of: .day, in: .month, for: m)!.map { n in
                let key = String(format: "%04d-%02d-%02d", c.year!, c.month!, n)
                let requests = counts[key] ?? 0
                return Month.Day(
                    id: key,
                    number: n,
                    isToday: key == today,
                    level: key >= firstKey && key <= lastKey ? level(requests) : nil,
                    requests: requests
                )
            }
            months.append(Month(year: c.year!, month: c.month!, blanks: (c.weekday! + 5) % 7, days: days))
            m = calendar.date(byAdding: .month, value: 1, to: m)!
        }
        let active = counts.filter { $0.value > 0 }
        var summary = "\(active.count) 天有请求"
        if let b = active.min(by: { $0.value != $1.value ? $0.value > $1.value : $0.key < $1.key }) {
            summary += " · 最忙 \(DayKey.title(DayKey.date(b.key, calendar), calendar))"
        }
        return Months(months: months, summary: summary)
    }
}
