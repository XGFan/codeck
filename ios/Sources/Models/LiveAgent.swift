import Foundation

/// A haa Worker or a working Subagent of the Session on screen, as its Transcript page tells it (`agents`,
/// subagent-panel/nativeAgents.ts): the words are the page's, the time runs here.
struct LiveAgent: Decodable, Equatable, Identifiable, Sendable {
    enum Kind: String, Decodable, Sendable { case haa, subagent }
    enum Tone: String, Decodable, Sendable { case running, waiting, idle, dead }

    var key: String
    var kind: Kind
    var name: String
    var state: String
    var tone: Tone
    /// At work: listed without opening the whole list.
    var active: Bool
    /// Epoch ms the time counts from; `working`: how long it has been at it, else how long ago it stopped.
    var since: Double?
    var working: Bool
    var task: String
    /// The step it is at.
    var doing: String?
    var model: String
    /// Context use, in percent.
    var ctx: Int?
    var tokens: String?
    /// What opens its conversation, and that page's title; nil when it cannot be read.
    var stack: [String]?
    var title: String
    /// Its background task in ccrpc's list: what stops it.
    var taskId: String?

    var id: String { key }

    /// 「1 分 04 秒」 while it works, 「5 分钟前」 since it stopped.
    func time(at now: Date) -> String? {
        guard let since else { return nil }
        let seconds = max(0, now.timeIntervalSince1970 - since / 1000)
        return working ? ConnectWords.elapsed(seconds) : RelativeTime.format(Date(timeIntervalSince1970: since / 1000), now: now)
    }

    /// 「haa 1/3 · Subagent 2/2」: how many of each kind work.
    static func counts(_ agents: [LiveAgent]) -> String {
        [(Kind.haa, "haa"), (.subagent, "Subagent")].compactMap { kind, label in
            let own = agents.filter { $0.kind == kind }
            return own.isEmpty ? nil : "\(label) \(own.filter(\.active).count)/\(own.count)"
        }.joined(separator: " · ")
    }

    /// The `agents` of a page's message; nil when it is not one.
    static func decode(_ value: Any?) -> [LiveAgent]? {
        guard let value, JSONSerialization.isValidJSONObject(value),
              let data = try? JSONSerialization.data(withJSONObject: value)
        else { return nil }
        return try? JSONDecoder().decode([LiveAgent].self, from: data)
    }
}
