import SwiftUI

/// Pushed route to the statistics.
struct StatsRoute: Hashable {}

/// 「统计」: the subscription's quota, and usage and Cost over a time range, as on the desktop.
struct StatsView: View {
    @Environment(HostModel.self) private var model
    @State private var store: StatsStore
    @State private var range = StatsRange.current

    init(host: String) { _store = State(initialValue: StatsStore(host: host)) }

    private struct LoadKey: Equatable {
        var range: StatsRange
        /// Where a day, cycle or month starts: moves at midnight, and when the quota tells another reset.
        var start: Date?
        var minute: Date
        var resync: Int
    }

    var body: some View {
        // Every minute the figures are read again.
        TimelineView(.everyMinute) { context in
            page(minute: context.date)
        }
        .background(Color(uiColor: .systemGroupedBackground))
        .navigationTitle("统计")
        .navigationBarTitleDisplayMode(.inline)
        .task { await loadPlan(refresh: false) }
    }

    private func page(minute: Date) -> some View {
        let current = store.shows(range, now: minute)
        let failure = store.failure.flatMap { $0.range == range ? $0.text : nil }
        let start = range.isPageable ? range.resolve(now: minute, anchorMs: store.anchorMs).start : nil
        return ScrollViewReader { scroll in
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    RangeBar(range: $range, now: minute, anchorMs: store.anchorMs, loading: failure == nil && !current)
                    QuotaCard(plan: store.plan, reading: store.readingPlan, now: minute) { Task { await loadPlan(refresh: true) } }
                    figures(current: current, failure: failure) { picked in
                        range = picked
                        // Picked at the bottom of the page: back to where the range is named.
                        withAnimation { scroll.scrollTo(Self.top, anchor: .top) }
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .padding(.bottom, 32)
                .id(Self.top)
            }
        }
        .refreshable {
            // Its own Task: a view update while pulling must not cancel it.
            await Task {
                async let plan: Void = loadPlan(refresh: true)
                await load()
                await plan
            }.value
        }
        .task(id: LoadKey(range: range, start: start, minute: minute, resync: model.resyncGeneration)) { await load() }
    }

    private static let top = "top"

    @ViewBuilder
    private func figures(current: Bool, failure: String?, onSelect: @escaping (StatsRange) -> Void) -> some View {
        if let failure {
            StatsCard("用量") {
                Text(failure).font(.subheadline).foregroundStyle(.secondary)
                Button("重试") { Task { await load() } }.buttonStyle(PillButtonStyle(kind: .tinted, height: 44))
            }
        }
        // Another range's figures stay, dimmed, until this one's have come; not when these cannot be read.
        if let shown = store.shown, current || failure == nil {
            Group {
                if shown.stats.daily.isEmpty, shown.range.kind != .day {
                    Text("所选范围内没有数据")
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                        .frame(maxWidth: .infinity, minHeight: 120)
                } else {
                    UsageCard(shown: shown)
                    if let start = shown.resolved.start, let end = shown.resolved.end, shown.range.hasTrend {
                        TrendCard(shown: shown, plan: current ? store.plan : .loading, start: start, end: end)
                    }
                    if shown.range.kind == .day {
                        DaySessionsCard(shown: shown)
                    } else {
                        FrequencyCard(shown: shown, onSelect: onSelect)
                    }
                }
            }
            // Usually they come within 0.2 s: dimmed only when it takes longer.
            .animation(current ? nil : .easeIn(duration: 0.15).delay(0.3)) { $0.opacity(current ? 1 : 0.5) }
            .allowsHitTesting(current)
        } else if failure == nil {
            ProgressView().frame(maxWidth: .infinity, minHeight: 240)
        }
    }

    private func load() async {
        guard let client = model.client else { return }
        let model = model, generation = model.generation
        // Before the range is worked out: its days are the Host's.
        var unknownZone: (any Error)?
        do { try await model.readZone() } catch { unknownZone = error }
        guard model.generation == generation else { return }
        await store.load(range) { [unknownZone] range in
            try await Self.reporting(model, generation) {
                if let unknownZone { throw unknownZone }
                return try await client.stats(range)
            }
        }
    }

    private func loadPlan(refresh: Bool) async {
        guard let client = model.client else { return }
        let model = model, generation = model.generation
        await store.loadPlan {
            try await Self.reporting(model, generation) { try await client.planUsage(refresh: refresh) }
        }
    }

    /// A Host that no longer knows this iPhone (401) asks for pairing again, whichever read finds out.
    private nonisolated static func reporting<T: Sendable>(
        _ model: HostModel, _ generation: Int, _ read: @Sendable () async throws -> T
    ) async throws -> T {
        do {
            return try await read()
        } catch HostError.removed {
            await model.handleBridgeUnauthorized(generation: generation)
            throw HostError.removed
        }
    }
}

/// The time range: a menu, and ‹ › stepping a day, cycle or month (to the current one at most).
private struct RangeBar: View {
    @Binding var range: StatsRange
    let now: Date
    let anchorMs: Double?
    let loading: Bool

    var body: some View {
        let resolved = range.resolve(now: now, anchorMs: anchorMs)
        return VStack(alignment: .leading, spacing: 2) {
            HStack(spacing: 8) {
                Menu {
                    ForEach(StatsRange.menu, id: \.self) { group in
                        Section {
                            ForEach(group, id: \.self) { item in
                                Toggle(
                                    item.resolve(now: now, anchorMs: anchorMs).label,
                                    isOn: Binding(get: { item == range }, set: { _ in range = item })
                                )
                            }
                        }
                    }
                } label: {
                    HStack(spacing: 6) {
                        Text(resolved.label).font(.title3.weight(.semibold)).lineLimit(1)
                        Image(systemName: "chevron.down").font(.footnote.weight(.semibold)).foregroundStyle(.secondary)
                    }
                    .foregroundStyle(Color.primary)
                    .frame(minHeight: 44)
                    .contentShape(Rectangle())
                }
                .accessibilityLabel("时间范围：\(resolved.label)")
                if loading { ProgressView().controlSize(.small) }
                Spacer(minLength: 0)
                if range.isPageable {
                    step("chevron.left", "上一\(unit)", by: -1)
                    step("chevron.right", "下一\(unit)", by: 1).disabled(range.offset >= 0)
                }
            }
            let detail = [resolved.detail, Calendar.statsNote(now: now)].filter { !$0.isEmpty }.joined(separator: " · ")
            if !detail.isEmpty {
                Text(detail).font(.footnote).foregroundStyle(.secondary).monospacedDigit()
            }
        }
        .padding(.horizontal, 4)
    }

    private var unit: String { range.kind == .day ? "天" : range.kind == .month ? "个月" : "周期" }

    private func step(_ icon: String, _ label: String, by step: Int) -> some View {
        Button { range = range.paged(by: step) } label: {
            Image(systemName: icon)
                .font(.system(size: 15, weight: .semibold))
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .accessibilityLabel(label)
    }
}

/// A titled card, with a line about its figures beside or under the title.
struct StatsCard<Content: View>: View {
    private let title: String
    private let note: String
    private let content: Content

    init(_ title: String, note: String = "", @ViewBuilder content: () -> Content) {
        self.title = title
        self.note = note
        self.content = content()
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.headline)
                if !note.isEmpty { Text(note).font(.footnote).foregroundStyle(.secondary).monospacedDigit() }
            }
            content
        }
        .padding(16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(uiColor: .secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 18))
    }
}

extension ModelFamily {
    /// The desktop's (charts.ts), checked for color blindness in this order on both grounds.
    var color: Color {
        switch self {
        case .fable: Color(light: 0xB01870, dark: 0xC020A0)
        case .opus: Color(light: 0x2A78D6, dark: 0x3987E5)
        case .sonnet: Color(light: 0xEB6834, dark: 0xD95926)
        case .haiku: Color(light: 0x1BAF7A, dark: 0x199E70)
        case .other: Color(light: 0x4A3AA7, dark: 0x9085E9)
        }
    }
}
