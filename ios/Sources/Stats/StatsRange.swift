import Foundation
import os

/// The statistics' time range (web/src/features/stats/range.ts): a day, a usage cycle or a calendar month (paged with
/// `offset`, 0 = the current one), the last N days up to now, or everything.
struct StatsRange: Hashable, Sendable {
    enum Kind: Hashable, Sendable { case day, cycle, month, last7, last30, last90, all }

    var kind: Kind
    var offset = 0

    static let current = StatsRange(kind: .cycle)

    static let menu: [[StatsRange]] = [
        [.init(kind: .day), .init(kind: .day, offset: -1)],
        [.init(kind: .cycle), .init(kind: .cycle, offset: -1)],
        [.init(kind: .month), .init(kind: .month, offset: -1)],
        [.init(kind: .last7), .init(kind: .last30), .init(kind: .last90)],
        [.init(kind: .all)],
    ]

    var isPageable: Bool { kind == .day || kind == .cycle || kind == .month }

    /// Whether the Cost curve is drawn: the Host gives hours for these only.
    var hasTrend: Bool { kind == .day || kind == .cycle || kind == .last7 }

    func paged(by step: Int) -> StatsRange { StatsRange(kind: kind, offset: min(0, offset + step)) }

    /// The page of `day` (`YYYY-MM-DD`), or of its month.
    static func day(_ day: String, now: Date, calendar: Calendar = .stats) -> StatsRange {
        let days = calendar.dateComponents([.day], from: calendar.startOfDay(for: now), to: DayKey.date(day, calendar)).day ?? 0
        return StatsRange(kind: .day, offset: min(0, days))
    }

    static func month(year: Int, month: Int, now: Date, calendar: Calendar = .stats) -> StatsRange {
        let c = calendar.dateComponents([.year, .month], from: now)
        return StatsRange(kind: .month, offset: min(0, (year - c.year!) * 12 + month - c.month!))
    }

    /// `anchorMs`: a weekly reset of the subscription, which cycles follow; without one they start on Monday 00:00.
    func resolve(now: Date, anchorMs: Double?, calendar: Calendar = .stats) -> ResolvedRange {
        switch kind {
        case .day:
            let start = calendar.date(byAdding: .day, value: offset, to: calendar.startOfDay(for: now))!
            let end = calendar.date(byAdding: .day, value: 1, to: start)!
            return ResolvedRange(
                start: start,
                end: end,
                label: offset == 0 ? "今天" : offset == -1 ? "昨天" : DayKey.monthDay(start, calendar),
                detail: DayKey.title(start, calendar) + left(until: end, now: now)
            )
        case .cycle:
            let (start, end) = cycle(now: now, anchorMs: anchorMs, calendar: calendar)
            let time = { (d: Date) in "\(DayKey.monthDay(d, calendar)) \(DayKey.time(d, calendar))" }
            return ResolvedRange(
                start: start,
                end: end,
                label: offset == 0 ? "本周期" : offset == -1 ? "上一周期" : "\(DayKey.monthDay(start, calendar))起的周期",
                detail: "\(time(start)) 至 \(time(end))" + left(until: end, now: now)
            )
        case .month:
            let first = calendar.dateInterval(of: .month, for: now)!.start
            let start = calendar.date(byAdding: .month, value: offset, to: first)!
            let end = calendar.date(byAdding: .month, value: 1, to: start)!
            let c = calendar.dateComponents([.year, .month], from: start)
            let name = "\(c.year!) 年 \(c.month!) 月"
            return ResolvedRange(
                start: start,
                end: end,
                label: offset == 0 ? "本月" : offset == -1 ? "上月" : name,
                detail: offset < -1 ? "" : name + left(until: end, now: now)
            )
        case .last7, .last30, .last90:
            let days = kind == .last7 ? 7 : kind == .last30 ? 30 : 90
            return ResolvedRange(start: now.addingTimeInterval(Double(-days) * 86400), end: now, label: "最近 \(days) 天", detail: "")
        case .all:
            return ResolvedRange(start: nil, end: nil, label: "全部", detail: "")
        }
    }

    /// What the Cost curve is compared with: the day, cycle or 7 days before.
    func previous(now: Date, anchorMs: Double?, calendar: Calendar = .stats) -> ResolvedRange? {
        switch kind {
        case .day, .cycle:
            return StatsRange(kind: kind, offset: offset - 1).resolve(now: now, anchorMs: anchorMs, calendar: calendar)
        case .last7:
            let start = now.addingTimeInterval(-7 * 86400)
            return ResolvedRange(start: start.addingTimeInterval(-7 * 86400), end: start, label: "", detail: "")
        case .month, .last30, .last90, .all:
            return nil
        }
    }

    private func left(until end: Date, now: Date) -> String {
        guard offset == 0 else { return "" }
        let minutes = max(0, Int(end.timeIntervalSince(now) / 60)), hours = minutes / 60
        return "，还剩 " + (hours >= 24 ? "\(hours / 24) 天 \(hours % 24) 小时" : "\(hours) 小时 \(minutes % 60) 分")
    }

    private func cycle(now: Date, anchorMs: Double?, calendar: Calendar) -> (Date, Date) {
        if let anchorMs {
            // Exact 168-hour steps, as the subscription counts them.
            let week = 7 * 86400.0, anchor = anchorMs / 1000
            let start = anchor - ((anchor - now.timeIntervalSince1970) / week).rounded(.up) * week + Double(offset) * week
            return (Date(timeIntervalSince1970: start), Date(timeIntervalSince1970: start + week))
        }
        let today = calendar.startOfDay(for: now)
        let sinceMonday = (calendar.component(.weekday, from: today) + 5) % 7
        let start = calendar.date(byAdding: .day, value: offset * 7 - sinceMonday, to: today)!
        return (start, calendar.date(byAdding: .day, value: 7, to: start)!)
    }
}

/// A range at a moment: `[start, end)`, both nil for everything.
struct ResolvedRange: Equatable, Sendable {
    var start: Date?
    var end: Date?
    var label: String
    /// The exact dates, and what is left of a current one.
    var detail: String

    var timeRange: TimeRange? {
        guard let start, let end else { return nil }
        return TimeRange(
            fromMs: (start.timeIntervalSince1970 * 1000).rounded(),
            toMs: (end.timeIntervalSince1970 * 1000).rounded() - 1
        )
    }
}

extension Calendar {
    /// The zone the Host counts days in; nil until it said (an older Host never does): this iPhone's.
    static let hostZone = OSAllocatedUnfairLock<TimeZone?>(initialState: nil)

    /// The Host's days: Gregorian and in its zone, whichever calendar and zone the iPhone is set to.
    static var stats: Calendar {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = hostZone.withLock { $0 } ?? .current
        return c
    }

    /// Said beside the times shown when the Host's clock is not this iPhone's.
    static func statsNote(now: Date) -> String {
        stats.timeZone.secondsFromGMT(for: now) == TimeZone.current.secondsFromGMT(for: now) ? "" : "按 Host 的时区"
    }
}

/// Local calendar days as the Host writes them (`YYYY-MM-DD`), and their words.
enum DayKey {
    private static let weekdays = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"]

    static func of(_ date: Date, _ calendar: Calendar) -> String {
        let c = calendar.dateComponents([.year, .month, .day], from: date)
        return String(format: "%04d-%02d-%02d", c.year!, c.month!, c.day!)
    }

    static func date(_ key: String, _ calendar: Calendar) -> Date {
        let p = key.split(separator: "-").compactMap { Int($0) }
        guard p.count == 3 else { return .distantPast }
        return calendar.date(from: DateComponents(year: p[0], month: p[1], day: p[2])) ?? .distantPast
    }

    static func weekday(_ date: Date, _ calendar: Calendar) -> String { weekdays[calendar.component(.weekday, from: date) - 1] }

    static func monthDay(_ date: Date, _ calendar: Calendar) -> String {
        let c = calendar.dateComponents([.month, .day], from: date)
        return "\(c.month!)月\(c.day!)日"
    }

    static func title(_ date: Date, _ calendar: Calendar) -> String { "\(monthDay(date, calendar)) \(weekday(date, calendar))" }

    static func time(_ date: Date, _ calendar: Calendar) -> String {
        let c = calendar.dateComponents([.hour, .minute], from: date)
        return String(format: "%02d:%02d", c.hour!, c.minute!)
    }
}
