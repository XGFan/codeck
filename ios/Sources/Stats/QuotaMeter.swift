import Foundation

/// One limit of the subscription as shown (web/src/features/quota/model.ts).
struct QuotaMeter: Equatable {
    enum Tone { case normal, warn, full }
    /// Used faster than time goes by, by 3 points or more: where time is (`0...1`), and by how many points.
    struct Ahead: Equatable {
        var from: Double
        var points: Int
    }

    var label: String
    var percent: Int
    /// `0...1`.
    var fill: Double
    var tone: Tone
    var ahead: Ahead?
    var status: String

    init(_ limit: PlanLimit, now: Date) {
        switch limit.kind {
        case .session: label = "当前 5 小时"
        case .weeklyAll: label = "本周 · 全部模型"
        case .weeklyScoped: label = "本周 · \(limit.model ?? "模型")"
        }
        percent = Int(limit.percent.rounded())
        fill = min(1, limit.percent / 100)
        tone = limit.percent >= 100 ? .full : limit.percent >= 80 ? .warn : .normal
        var words = tone == .full ? ["已用完"] : tone == .warn ? ["快用完了"] : []
        if let resets = limit.resetsMs, case let left = resets / 1000 - now.timeIntervalSince1970, left > 0 {
            words.append(Self.countdown(left) + "后重置")
            let window: Double = limit.kind == .session ? 5 * 3600 : 7 * 86400
            let elapsed = min(1, max(0, 1 - left / window))
            if fill - elapsed >= 0.03 {
                let points = Int(((fill - elapsed) * 100).rounded())
                ahead = Ahead(from: elapsed, points: points)
                words.append("超前 \(points)%")
            }
        }
        status = words.joined(separator: " · ")
    }

    /// 「4 天 21 小时」, 「2 小时 5 分」, 「48 分」.
    static func countdown(_ seconds: Double) -> String {
        let m = max(1, Int((seconds / 60).rounded())), h = m / 60
        if h >= 24 { return "\(h / 24) 天" + (h % 24 > 0 ? " \(h % 24) 小时" : "") }
        if h > 0 { return "\(h) 小时" + (m % 60 > 0 ? " \(m % 60) 分" : "") }
        return "\(m) 分"
    }
}
