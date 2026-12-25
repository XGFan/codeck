import Foundation
import Observation

/// What the statistics page shows. The last figures stay, with the range they are of, until those of another range
/// have come.
@MainActor
@Observable
final class StatsStore {
    struct Snapshot {
        var range: StatsRange
        var resolved: ResolvedRange
        var now: Date
        var stats: Stats
        /// What the Cost curve is compared with; nil when it could not be read.
        var previous: (resolved: ResolvedRange, hourly: [HourUsage])?
        /// The 7 days before a single day.
        var week: Stats?
    }

    enum Plan: Equatable {
        case loading
        /// `error`: reading it again failed.
        case ok(PlanUsage, error: String?)
        /// An account without a subscription.
        case none
        case failed(String)
    }

    private(set) var shown: Snapshot?
    /// The range that could not be read, and why.
    private(set) var failure: (range: StatsRange, text: String)?
    private(set) var plan = Plan.loading
    private(set) var readingPlan = false
    /// A weekly reset of the subscription, kept so that 「本周期」 is right before the quota has been read.
    private(set) var anchorMs: Double?

    /// Counts the loads: only the last one asked for may change what is shown.
    @ObservationIgnored private var loads = 0
    @ObservationIgnored private let host: String
    @ObservationIgnored private let defaults: UserDefaults
    /// `[Host: ms]`, of the last Host only.
    private static let anchorKey = "codeck.stats.cycleAnchor"

    /// `host` tells one Host's reset from another's.
    init(host: String, defaults: UserDefaults = .standard) {
        self.host = host
        self.defaults = defaults
        anchorMs = (defaults.dictionary(forKey: Self.anchorKey) as? [String: Double])?[host]
    }

    /// Whether what is shown is `range` as it is at `now`: a new day, or a reset that moved, makes 「今天」 another day.
    func shows(_ range: StatsRange, now: Date = .now, calendar: Calendar = .stats) -> Bool {
        guard let shown, shown.range == range else { return false }
        return !range.isPageable || shown.resolved.start == range.resolve(now: now, anchorMs: anchorMs, calendar: calendar).start
    }

    /// Reads `range` as of `now`. Cancelled, or overtaken by a later load, it changes nothing.
    func load(
        _ range: StatsRange,
        now: Date = .now,
        calendar: Calendar = .stats,
        fetch: @escaping @Sendable (TimeRange?) async throws -> Stats
    ) async {
        loads += 1
        let load = loads
        let resolved = range.resolve(now: now, anchorMs: anchorMs, calendar: calendar)
        let before = range.previous(now: now, anchorMs: anchorMs, calendar: calendar)
        let week = range.kind == .day ? resolved.start.map { start in
            ResolvedRange(start: calendar.date(byAdding: .day, value: -7, to: start), end: start, label: "", detail: "")
        } : nil
        async let current = fetch(resolved.timeRange)
        async let previousStats = Self.optional(before, fetch)
        async let weekStats = Self.optional(week, fetch)
        do {
            let stats = try await current
            let previous = await previousStats, week = await weekStats
            guard load == loads, !Task.isCancelled else { return }
            shown = Snapshot(
                range: range,
                resolved: resolved,
                now: now,
                stats: stats,
                previous: before.flatMap { b in previous.map { (b, $0.hourly) } },
                week: week
            )
            failure = nil
        } catch {
            guard load == loads, !Task.isCancelled, !(error is CancellationError) else { return }
            failure = (range, ConnectStore.text(error))
        }
    }

    private static func optional(
        _ range: ResolvedRange?,
        _ fetch: @Sendable (TimeRange?) async throws -> Stats
    ) async -> Stats? {
        guard let range else { return nil }
        return try? await fetch(range.timeRange)
    }

    func loadPlan(_ fetch: @Sendable () async throws -> PlanUsage?) async {
        guard !readingPlan else { return }
        readingPlan = true
        defer { readingPlan = false }
        do {
            guard let usage = try await fetch() else {
                plan = .none
                setAnchor(nil)
                return
            }
            plan = .ok(usage, error: nil)
            // Rounded: the same reset comes with seconds that differ from read to read.
            if let resets = usage.weeklyAll?.resetsMs { setAnchor((resets / 60000).rounded() * 60000) }
        } catch {
            guard !Task.isCancelled, !(error is CancellationError) else { return }
            let text = ConnectStore.text(error)
            if case .ok(let usage, _) = plan { plan = .ok(usage, error: text) } else { plan = .failed(text) }
        }
    }

    private func setAnchor(_ ms: Double?) {
        guard ms != anchorMs else { return }
        anchorMs = ms
        defaults.set(ms.map { [host: $0] } ?? [:], forKey: Self.anchorKey)
    }
}
