import SwiftUI

/// A single day's Sessions, most expensive first, each with when it was at work; one opens its page.
struct DaySessionsCard: View {
    let shown: StatsStore.Snapshot
    private static let limit = 6

    var body: some View {
        let sessions = shown.stats.sessions.sorted { ($0.cost, $0.requests, $1.sessionId) > ($1.cost, $1.requests, $0.sessionId) }
        let rest = sessions.dropFirst(Self.limit)
        StatsCard("Session", note: sessions.isEmpty ? "这一天没有请求" : "这一天有 \(sessions.count) 个") {
            ForEach(sessions.prefix(Self.limit), id: \.sessionId) { s in
                NavigationLink(value: SessionRoute(id: s.sessionId)) {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack {
                            Text(s.title.isEmpty ? "无标题" : s.title).lineLimit(1)
                            Spacer(minLength: 8)
                            Text(ConnectWords.cost(s.cost)).foregroundStyle(.secondary).monospacedDigit()
                        }
                        .font(.subheadline)
                        lane(s.spans)
                    }
                    .frame(minHeight: 40)
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
            }
            if !sessions.isEmpty {
                HStack(spacing: 0) {
                    ForEach([0, 6, 12, 18], id: \.self) { Text("\($0) 时").frame(maxWidth: .infinity, alignment: .leading) }
                }
                .font(.caption)
                .foregroundStyle(.secondary)
            }
            if !rest.isEmpty {
                LabeledContent("其余 \(rest.count) 个", value: ConnectWords.cost(rest.map(\.cost).reduce(0, +)))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
            }
        }
    }

    /// The day from 0 to 24, filled where the Session was at work.
    private func lane(_ spans: [SessionUsage.Span]) -> some View {
        let start = (shown.resolved.start ?? .now).timeIntervalSince1970 * 1000
        let length = (shown.resolved.end ?? .now).timeIntervalSince1970 * 1000 - start
        return GeometryReader { g in
            ZStack(alignment: .leading) {
                Palette.neutral
                ForEach(Array(spans.enumerated()), id: \.offset) { _, span in
                    let from = max(0, (span.startMs - start) / length), to = min(1, (span.endMs - start) / length)
                    Palette.accentText
                        .frame(width: max(3, g.size.width * (to - from)))
                        .offset(x: g.size.width * from)
                }
            }
        }
        .frame(height: 8)
        .clipShape(RoundedRectangle(cornerRadius: 3))
        .accessibilityHidden(true)
    }
}
