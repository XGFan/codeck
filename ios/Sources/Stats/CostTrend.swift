import Foundation

/// 「用量走势」: the Cost added up from the range's start, against the range before (trend.ts).
struct CostTrend: Equatable {
    struct Point: Equatable {
        /// Seconds since the range's start.
        var elapsed: Double
        var cost: Double
    }

    /// The current week's Cost at 100% of its quota, going by what is used so far.
    struct Estimate: Equatable {
        var cost: Double
        var percent: Int
    }

    var points: [Point]
    var previous: [Point]?
    /// Seconds into the range now is; nil once it is over.
    var now: Double?
    var summary: String
    var estimate: Estimate?

    init(
        range: StatsRange,
        resolved: ResolvedRange,
        hourly: [HourUsage],
        previous before: (resolved: ResolvedRange, hourly: [HourUsage])?,
        plan: PlanUsage?,
        now: Date
    ) {
        let start = resolved.start!, end = resolved.end!
        let current = end > now ? now.timeIntervalSince(start) : nil
        points = Self.cumulative(hourly, start: start, end: current == nil ? end : now)
        self.now = current
        previous = before.flatMap { $0.hourly.isEmpty ? nil : Self.cumulative($0.hourly, start: $0.resolved.start!, end: $0.resolved.end!) }

        let cost = points.last!.cost
        summary = current == nil ? "共 \(ConnectWords.cost(cost))" : "到现在 \(ConnectWords.cost(cost))"
        if let previous {
            let diff = cost - (current.map { Self.value(previous, at: $0) } ?? previous.last!.cost)
            let word = Self.previousLabel(range) + (current == nil ? "" : "同一时刻")
            summary += " · 比\(word)\(diff >= 0 ? "多" : "少") \(ConnectWords.cost(abs(diff)))"
        }
        if range == .current, cost > 0, let weekly = plan?.weeklyAll, weekly.percent >= 5,
           let resets = weekly.resetsMs, resets > now.timeIntervalSince1970 * 1000 {
            estimate = Estimate(cost: cost / (weekly.percent / 100), percent: Int(weekly.percent.rounded()))
        }
    }

    static func previousLabel(_ range: StatsRange) -> String {
        switch range.kind {
        case .day: "前一天"
        case .last7: "前 7 天"
        default: range.offset == 0 ? "上一周期" : "前一周期"
        }
    }

    /// From 0 at `start` to the sum at `end`; an hour `end` falls in counts whole.
    static func cumulative(_ hourly: [HourUsage], start: Date, end: Date) -> [Point] {
        let from = start.timeIntervalSince1970, length = end.timeIntervalSince(start)
        var out = [Point(elapsed: 0, cost: 0)], sum = 0.0
        for h in hourly.sorted(by: { $0.startMs < $1.startMs }) where h.startMs / 1000 - from < length {
            sum += h.cost
            let x = min(length, max(0, h.endMs / 1000 - from))
            if out.last!.elapsed == x { out[out.count - 1].cost = sum } else { out.append(Point(elapsed: x, cost: sum)) }
        }
        if out.last!.elapsed < length { out.append(Point(elapsed: length, cost: sum)) }
        return out
    }

    /// Between two points, on the line joining them.
    static func value(_ points: [Point], at elapsed: Double) -> Double {
        guard let i = points.firstIndex(where: { $0.elapsed >= elapsed }) else { return points.last?.cost ?? 0 }
        guard i > 0 else { return points[0].cost }
        let a = points[i - 1], b = points[i]
        return a.cost + (elapsed - a.elapsed) / (b.elapsed - a.elapsed) * (b.cost - a.cost)
    }
}
