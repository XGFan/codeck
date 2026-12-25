import Foundation

/// `Stats` in bindings.ts: days and hours are bucketed in the Host's local time.
struct Stats: Decodable, Equatable, Sendable {
    var overview: Overview
    var daily: [DailyModelTokens]
    /// Only for a range of at most 8 days.
    var hourly: [HourUsage]
    /// These two only for a single day.
    var hourlyModels: [HourModelUsage]
    var sessions: [SessionUsage]

    struct Overview: Decodable, Equatable, Sendable {
        var outputTokens: Double
        var cost: Double
        /// Messages of a model without a price: not in `cost`.
        var unpricedMessages: Int
        var requests: Int
    }
}

/// The figures of one model in a day or an hour.
protocol ModelUsage {
    var model: String { get }
    var input: Double { get }
    var output: Double { get }
    var cacheRead: Double { get }
    var cacheCreation: Double { get }
    var cost: Double { get }
}

/// `DailyModelTokens` in bindings.ts.
struct DailyModelTokens: Decodable, Equatable, Sendable, ModelUsage {
    /// `YYYY-MM-DD`.
    var day: String
    var model: String
    var input: Double
    var output: Double
    var cacheRead: Double
    var cacheCreation: Double
    var cost: Double
    var requests: Int
}

/// `HourModelUsage` in bindings.ts.
struct HourModelUsage: Decodable, Equatable, Sendable, ModelUsage {
    var startMs: Double
    var model: String
    var input: Double
    var output: Double
    var cacheRead: Double
    var cacheCreation: Double
    var cost: Double
}

/// `HourUsage` in bindings.ts: `[startMs, endMs)`, one local hour.
struct HourUsage: Decodable, Equatable, Sendable {
    var startMs: Double
    var endMs: Double
    var requests: Int
    var cost: Double
}

/// `SessionUsage` in bindings.ts.
struct SessionUsage: Decodable, Equatable, Sendable {
    var sessionId: String
    var title: String
    var cost: Double
    var requests: Int
    var spans: [Span]

    struct Span: Decodable, Equatable, Sendable {
        var startMs: Double
        var endMs: Double
    }
}

/// `TimeRange` in bindings.ts, both ends inclusive.
struct TimeRange: Encodable, Equatable, Sendable {
    var fromMs: Double
    var toMs: Double
}

/// `PlanUsage` in bindings.ts: the subscription's quota.
struct PlanUsage: Decodable, Equatable, Sendable {
    var plan: String?
    var fetchedMs: Double
    var limits: [PlanLimit]

    var weeklyAll: PlanLimit? { limits.first { $0.kind == .weeklyAll } }
}

/// `PlanLimit` in bindings.ts.
struct PlanLimit: Decodable, Equatable, Sendable {
    enum Kind: String, Decodable, Sendable { case session, weeklyAll, weeklyScoped }

    var kind: Kind
    /// The model a `weeklyScoped` one is for.
    var model: String?
    var percent: Double
    var resetsMs: Double?
}
