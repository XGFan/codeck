import XCTest
@testable import CoDeck

/// The same cases as web/src/features/stats and quota, whose figures these must match.
final class StatsTests: XCTestCase {
    private let calendar: Calendar = {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "Asia/Shanghai")!
        return c
    }()

    private func at(_ text: String) -> Date {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = calendar.timeZone
        f.dateFormat = "yyyy-MM-dd HH:mm"
        return f.date(from: text)!
    }

    private func ms(_ text: String) -> Double { at(text).timeIntervalSince1970 * 1000 }

    private func row(_ day: String, _ model: String = "claude-opus-5-6", cost: Double = 0, input: Double = 0, requests: Int = 1) -> DailyModelTokens {
        DailyModelTokens(day: day, model: model, input: input, output: 0, cacheRead: 0, cacheCreation: 0, cost: cost, requests: requests)
    }

    private func hour(_ start: String, cost: Double, requests: Int = 1) -> HourUsage {
        HourUsage(startMs: ms(start), endMs: ms(start) + 3_600_000, requests: requests, cost: cost)
    }

    private func stats(cost: Double = 0, hourly: [HourUsage] = []) -> Stats {
        Stats(
            overview: .init(outputTokens: 0, cost: cost, unpricedMessages: 0, requests: 0),
            daily: [], hourly: hourly, hourlyModels: [], sessions: []
        )
    }

    // MARK: Range

    func testCycleFollowsTheAnchorInWholeWeeks() {
        let now = at("2026-10-15 10:00"), anchor = ms("2026-10-19 14:00")
        let current = StatsRange.current.resolve(now: now, anchorMs: anchor, calendar: calendar)
        XCTAssertEqual(current.timeRange, TimeRange(fromMs: ms("2026-10-12 14:00"), toMs: anchor - 1))
        XCTAssertEqual(current.detail, "10月12日 14:00 至 10月19日 14:00，还剩 4 天 4 小时")
        // An anchor long past gives the same weeks.
        XCTAssertEqual(StatsRange.current.resolve(now: now, anchorMs: ms("2026-08-31 14:00"), calendar: calendar), current)
        let third = StatsRange(kind: .cycle, offset: -3).resolve(now: now, anchorMs: anchor, calendar: calendar)
        XCTAssertEqual(third.start, at("2026-09-21 14:00"))
        XCTAssertEqual(third.label, "9月21日起的周期")
        // Right at the reset the new cycle has begun.
        XCTAssertEqual(StatsRange.current.resolve(now: at("2026-10-19 14:00"), anchorMs: anchor, calendar: calendar).start, at("2026-10-19 14:00"))
    }

    func testCycleWithoutAnAnchorStartsOnMonday() {
        for now in ["2026-10-12 00:00", "2026-10-15 10:00", "2026-10-18 23:59"] {
            XCTAssertEqual(StatsRange.current.resolve(now: at(now), anchorMs: nil, calendar: calendar).start, at("2026-10-12 00:00"), now)
        }
    }

    func testDaysAndMonthsCrossTheYear() {
        let now = at("2027-01-01 08:00")
        let yesterday = StatsRange(kind: .day, offset: -1).resolve(now: now, anchorMs: nil, calendar: calendar)
        XCTAssertEqual(yesterday.timeRange, TimeRange(fromMs: ms("2026-12-31 00:00"), toMs: ms("2027-01-01 00:00") - 1))
        XCTAssertEqual([yesterday.label, yesterday.detail], ["昨天", "12月31日 周四"])
        let month = StatsRange(kind: .month, offset: -13).resolve(now: now, anchorMs: nil, calendar: calendar)
        XCTAssertEqual(month.start, at("2025-12-01 00:00"))
        XCTAssertEqual([month.label, month.detail], ["2025 年 12 月", ""])
        XCTAssertEqual(StatsRange.month(year: 2025, month: 12, now: now, calendar: calendar).offset, -13)
        XCTAssertEqual(StatsRange.day("2026-12-30", now: now, calendar: calendar).offset, -2)
        XCTAssertEqual(StatsRange(kind: .day).paged(by: 1).offset, 0)
    }

    // MARK: Usage

    func testBarsAreStackedByFamilyAndFillEveryDay() {
        let now = at("2026-10-15 10:00")
        let range = StatsRange.current.resolve(now: now, anchorMs: nil, calendar: calendar)
        let daily = [row("2026-10-13", cost: 2), row("2026-10-13", "claude-opus-5-5", cost: 1), row("2026-10-13", "gpt-x", cost: 4)]
        let series = UsageSeries(daily, metric: .cost, range: range, now: now, calendar: calendar)
        XCTAssertEqual(series.bars.map(\.id).first, "2026-10-12")
        XCTAssertEqual(series.bars.count, 7)
        XCTAssertEqual(series.bars[1].values, [.opus: 3, .other: 4])
        XCTAssertEqual(series.bars[1].title, "10月13日 周二")
        XCTAssertEqual(series.labels.count, 7)
    }

    func testBarsGrowToWeeksAndMonths() {
        let now = at("2026-10-15 10:00")
        let all = ResolvedRange(start: nil, end: nil, label: "", detail: "")
        let weeks = UsageSeries([row("2026-03-04", cost: 1), row("2026-10-15", cost: 2)], metric: .cost, range: all, now: now, calendar: calendar)
        XCTAssertEqual(weeks.bucket, .week)
        XCTAssertEqual(weeks.bars.first?.id, "2026-03-02")
        XCTAssertEqual(weeks.bars.last?.id, "2026-10-12")
        XCTAssertEqual(weeks.bars.map(\.total).reduce(0, +), 3)
        // A record dated 1970 does not make hundreds of bars.
        let months = UsageSeries([row("1970-01-01", cost: 1), row("2026-10-15", cost: 2)], metric: .cost, range: all, now: now, calendar: calendar)
        XCTAssertEqual(months.bucket, .month)
        XCTAssertEqual(months.bars.count, 170)
        XCTAssertEqual(months.labels.count, 5)
        XCTAssertEqual(months.bars.last?.total, 2)
        XCTAssertTrue(UsageSeries([], metric: .cost, range: all, now: now, calendar: calendar).bars.isEmpty)
    }

    func testModelSharesKeepAnUnpricedModel() {
        let shares = ModelShare.list([row("d", "claude-sonnet-5-6", cost: 1), row("d", cost: 3), row("d", "gpt-x")], metric: .cost)
        XCTAssertEqual(shares.map(\.family), [.opus, .sonnet, .other])
        XCTAssertEqual(shares.map(\.share), [0.75, 0.25, 0])
    }

    func testAverageDividesByTheDaysGoneBy() {
        let now = at("2026-10-15 12:00")
        let cycle = StatsRange.current.resolve(now: now, anchorMs: nil, calendar: calendar)
        XCTAssertEqual(cycle.elapsedDays([], now: now, calendar: calendar), 3.5)
        XCTAssertEqual(cycle.elapsedDays([], now: at("2026-10-12 01:00"), calendar: calendar), 1)
        let all = StatsRange(kind: .all).resolve(now: now, anchorMs: nil, calendar: calendar)
        XCTAssertEqual(all.elapsedDays([row("2026-10-05")], now: now, calendar: calendar), 10.5)
    }

    // MARK: Trend

    func testTrendComparesAtTheSameMoment() {
        let now = at("2026-10-15 01:30"), range = StatsRange(kind: .day)
        let today = range.resolve(now: now, anchorMs: nil, calendar: calendar)
        let yesterday = range.previous(now: now, anchorMs: nil, calendar: calendar)!
        let trend = CostTrend(
            range: range,
            resolved: today,
            hourly: [hour("2026-10-15 00:00", cost: 2), hour("2026-10-15 01:00", cost: 3), hour("2026-10-15 02:00", cost: 0)],
            previous: (yesterday, [hour("2026-10-14 00:00", cost: 1), hour("2026-10-14 01:00", cost: 2), hour("2026-10-14 20:00", cost: 9)]),
            plan: nil,
            now: now
        )
        XCTAssertEqual(trend.points, [.init(elapsed: 0, cost: 0), .init(elapsed: 3600, cost: 2), .init(elapsed: 5400, cost: 5)])
        XCTAssertEqual(trend.previous?.last, .init(elapsed: 86400, cost: 12))
        XCTAssertEqual(trend.summary, "到现在 $5.00 · 比前一天同一时刻多 $3.00")
    }

    func testEstimateOnlyForTheCurrentCycle() {
        let now = at("2026-10-15 10:00"), reset = ms("2026-10-19 14:00")
        let estimate = { (range: StatsRange, percent: Double) -> CostTrend.Estimate? in
            let resolved = range.resolve(now: now, anchorMs: reset, calendar: self.calendar)
            let first = HourUsage(startMs: resolved.timeRange!.fromMs, endMs: resolved.timeRange!.fromMs + 3_600_000, requests: 1, cost: 50)
            let plan = PlanUsage(plan: "max", fetchedMs: 0, limits: [PlanLimit(kind: .weeklyAll, percent: percent, resetsMs: reset)])
            return CostTrend(range: range, resolved: resolved, hourly: [first], previous: nil, plan: plan, now: now).estimate
        }
        XCTAssertEqual(estimate(.current, 25), .init(cost: 200, percent: 25))
        XCTAssertNil(estimate(.current, 4))
        XCTAssertNil(estimate(StatsRange(kind: .cycle, offset: -1), 25))
    }

    // MARK: Frequency

    func testHourGridLeavesOutWhatIsOutsideTheRange() {
        let now = at("2026-11-25 14:30")
        let range = StatsRange.current.resolve(now: now, anchorMs: ms("2026-11-30 14:00"), calendar: calendar)
        let grid = Frequency.hours(
            [hour("2026-11-23 14:00", cost: 0, requests: 10), hour("2026-11-25 14:00", cost: 0, requests: 80), hour("2026-11-25 15:00", cost: 0, requests: 0)],
            range: range, now: now, calendar: calendar
        )
        XCTAssertEqual(grid.rows.map(\.weekday), ["周一", "周二", "周三", "周四", "周五", "周六", "周日", "周一"])
        XCTAssertNil(grid.rows[0].levels[13])
        XCTAssertEqual(grid.rows[0].levels[14], 1)
        XCTAssertNil(grid.rows[2].levels[15])
        XCTAssertEqual(grid.rows.map(\.isFuture), [false, false, false, true, true, true, true, true])
        XCTAssertEqual(grid.summary, "2 个小时有请求 · 最忙 周三 14 时")
    }

    func testMonthBlocks() {
        let now = at("2026-11-25 14:30")
        let month = Frequency.months(
            [row("2026-11-02", requests: 5), row("2026-11-25", requests: 9)],
            range: StatsRange(kind: .month).resolve(now: now, anchorMs: nil, calendar: calendar), now: now, calendar: calendar
        )
        XCTAssertEqual(month.months.map(\.blanks), [6])
        XCTAssertEqual(month.months[0].days[0].level, 0)
        XCTAssertNil(month.months[0].days[25].level)
        XCTAssertTrue(month.months[0].days[24].isToday)
        XCTAssertEqual(month.summary, "2 天有请求 · 最忙 11月25日 周三")
        let capped = Frequency.months(
            [row("1970-01-01", requests: 99999), row("2026-11-25", requests: 9)],
            range: StatsRange(kind: .all).resolve(now: now, anchorMs: nil, calendar: calendar), now: now, calendar: calendar
        )
        XCTAssertEqual(capped.months.count, 36)
        XCTAssertEqual(capped.summary, "1 天有请求 · 最忙 11月25日 周三")
    }

    func testLevelsAreQuartilesOfWhatIsNotZero() {
        let level = Frequency.levels([0, 1, 2, 3, 4, 5])
        XCTAssertEqual([0, 1, 2, 3, 4, 5].map(level), [0, 1, 1, 2, 3, 4])
        XCTAssertEqual([0, 7].map(Frequency.levels([7, 7])), [0, 4])
    }

    // MARK: Quota

    func testQuotaMeter() {
        let now = at("2026-11-25 12:00")
        let ahead = QuotaMeter(PlanLimit(kind: .session, percent: 60, resetsMs: ms("2026-11-25 14:30")), now: now)
        XCTAssertEqual(ahead.ahead, .init(from: 0.5, points: 10))
        XCTAssertEqual(ahead.status, "2 小时 30 分后重置 · 超前 10%")
        let warn = QuotaMeter(PlanLimit(kind: .weeklyScoped, model: "Fable", percent: 80.4, resetsMs: ms("2026-11-26 12:00")), now: now)
        XCTAssertEqual([warn.label, warn.status], ["本周 · Fable", "快用完了 · 1 天后重置"])
        XCTAssertNil(warn.ahead)
        // A reset that has passed is not counted from.
        let full = QuotaMeter(PlanLimit(kind: .weeklyAll, percent: 104, resetsMs: ms("2026-11-25 11:00")), now: now)
        XCTAssertEqual([full.tone == .full, full.fill == 1, full.status == "已用完"], [true, true, true])
    }

    // MARK: Decoding

    func testDecodesWhatTheHostSends() throws {
        let body = #"""
        {"result": {"overview": {"outputTokens": 5, "cost": 1.5, "unpricedMessages": 2, "requests": 3},
          "daily": [{"day": "2026-11-25", "model": "claude-opus-5-6", "input": 1, "output": 5, "cacheRead": 97, "cacheCreation": 2, "cost": 1.5, "requests": 3}],
          "hourly": [], "hourlyModels": [], "sessions": [{"sessionId": "s", "title": "t", "cost": 1.5, "requests": 3, "spans": [{"startMs": 1, "endMs": 2}]}]}}
        """#
        let stats: Stats = try HostClient.decodeRPC(Data(body.utf8), status: 200)
        XCTAssertEqual(InputTotals(stats.daily).hitRate, "97.0%")
        let none: PlanUsage? = try HostClient.decodeRPC(Data(#"{"result": null}"#.utf8), status: 200)
        XCTAssertNil(none)
    }

    /// A Host elsewhere: a month is its month, so the days it counted are all in the bars.
    func testDaysAreTheHosts() {
        Calendar.hostZone.withLock { $0 = TimeZone(identifier: "UTC") }
        defer { Calendar.hostZone.withLock { $0 = nil } }
        // 2026-12-01 00:30 in Shanghai, still November there.
        let now = at("2026-12-01 00:30")
        let month = StatsRange(kind: .month).resolve(now: now, anchorMs: nil)
        XCTAssertEqual(month.start, at("2026-11-01 08:00"))
        let daily = [row("2026-11-30", cost: 2, requests: 3)]
        XCTAssertEqual(UsageSeries(daily, metric: .cost, range: month, now: now).bars.map(\.total).reduce(0, +), 2)
        XCTAssertTrue(Frequency.months(daily, range: month, now: now).summary.hasPrefix("1 天有请求"))
        XCTAssertEqual(Calendar.statsNote(now: now).isEmpty, TimeZone.current.secondsFromGMT(for: now) == 0)
    }

    // MARK: Store

    private func plan(resets: Double) -> PlanUsage {
        PlanUsage(plan: "max", fetchedMs: 0, limits: [PlanLimit(kind: .weeklyAll, percent: 25, resetsMs: resets)])
    }

    @MainActor
    private func store(_ defaults: UserDefaults, host: String = "h") -> StatsStore { StatsStore(host: host, defaults: defaults) }

    @MainActor
    func testAnAnchorComingAfterTheFiguresMakesThemStale() async {
        let defaults = UserDefaults(suiteName: "stats-\(UUID())")!
        let s = store(defaults), now = at("2026-10-15 10:00"), reset = ms("2026-10-19 14:00"), calendar = calendar
        await s.load(.current, now: now, calendar: calendar) { [stats = stats(cost: 1)] _ in stats }
        let shows = { s.shows(.current, now: now, calendar: calendar) }
        XCTAssertTrue(shows())
        await s.loadPlan { [plan = plan(resets: reset + 700)] in plan }
        XCTAssertEqual(s.anchorMs, reset)
        XCTAssertFalse(shows())
        await s.load(.current, now: now, calendar: calendar) { [stats = stats(cost: 2)] _ in stats }
        XCTAssertTrue(shows())
        XCTAssertEqual(s.shown?.resolved.end, at("2026-10-19 14:00"))
        // Remembered for this Host alone, and forgotten without a subscription.
        XCTAssertEqual(store(defaults).anchorMs, reset)
        XCTAssertNil(store(defaults, host: "other").anchorMs)
        await s.loadPlan { nil }
        XCTAssertEqual(s.plan, .none)
        XCTAssertNil(store(defaults).anchorMs)
    }

    @MainActor
    func testAFailureDoesNotPassOffOldFigures() async {
        let s = store(UserDefaults(suiteName: "stats-\(UUID())")!)
        await s.load(.current) { [stats = stats(cost: 1)] _ in stats }
        let month = StatsRange(kind: .month)
        await s.load(month) { _ in throw HostError.badResponse }
        XCTAssertEqual(s.failure?.range, month)
        XCTAssertFalse(s.shows(month))
        // Only what it is compared with fails: the rest shows.
        let first = StatsRange.current.resolve(now: at("2026-10-15 10:00"), anchorMs: nil, calendar: calendar).timeRange
        await s.load(.current, now: at("2026-10-15 10:00"), calendar: calendar) { [stats = stats(cost: 3)] range in
            guard range == first else { throw HostError.badResponse }
            return stats
        }
        XCTAssertNil(s.failure)
        XCTAssertEqual(s.shown?.stats.overview.cost, 3)
        XCTAssertNil(s.shown?.previous)
    }

    @MainActor
    func testACancelledLoadChangesNothing() async {
        let s = store(UserDefaults(suiteName: "stats-\(UUID())")!)
        let task = Task {
            await s.load(.current) { [stats = stats(cost: 1)] _ in
                try? await Task.sleep(for: .seconds(5))
                return stats
            }
        }
        await Task.yield()
        task.cancel()
        _ = await task.value
        XCTAssertNil(s.shown)
        XCTAssertNil(s.failure)
    }

    /// 「重试」 and pull to refresh are not cancelled when another range is picked.
    @MainActor
    func testAnOvertakenLoadChangesNothing() async {
        let s = store(UserDefaults(suiteName: "stats-\(UUID())")!), day = StatsRange(kind: .all)
        for fails in [false, true] {
            let (gate, open) = AsyncStream<Void>.makeStream()
            let (started, start) = AsyncStream<Void>.makeStream()
            let slow = Task {
                await s.load(StatsRange(kind: .month)) { [stats = stats(cost: 1)] _ in
                    start.finish()
                    for await _ in gate {}
                    if fails { throw HostError.badResponse }
                    return stats
                }
            }
            for await _ in started {}
            await s.load(day) { [stats = stats(cost: 2)] _ in stats }
            open.finish()
            await slow.value
            XCTAssertEqual(s.shown?.range, day)
            XCTAssertNil(s.failure)
        }
    }

    @MainActor
    func testYesterdaysFiguresAreNotTodays() async {
        let s = store(UserDefaults(suiteName: "stats-\(UUID())")!), today = StatsRange(kind: .day), calendar = calendar
        await s.load(today, now: at("2026-10-14 23:59"), calendar: calendar) { [stats = stats(cost: 1)] _ in stats }
        XCTAssertTrue(s.shows(today, now: at("2026-10-14 23:59"), calendar: calendar))
        XCTAssertFalse(s.shows(today, now: at("2026-10-15 00:00"), calendar: calendar))
    }

    @MainActor
    func testAFailedRereadKeepsTheQuota() async {
        let s = store(UserDefaults(suiteName: "stats-\(UUID())")!), usage = plan(resets: 1)
        await s.loadPlan { throw HostError.badResponse }
        XCTAssertEqual(s.plan, .failed(HostError.badResponse.errorDescription!))
        await s.loadPlan { usage }
        await s.loadPlan { throw HostError.badResponse }
        XCTAssertEqual(s.plan, .ok(usage, error: HostError.badResponse.errorDescription!))
    }
}
