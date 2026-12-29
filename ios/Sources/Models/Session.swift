import Foundation

/// `LiveStatus` in bindings.ts. An unknown value from a newer Host decodes as `.unknown`.
enum LiveStatus: String, Codable, Sendable {
    case busy, waiting, idle, unknown

    init(from decoder: Decoder) throws {
        let raw = try decoder.singleValueContainer().decode(String.self)
        self = LiveStatus(rawValue: raw) ?? .unknown
    }

    /// Ordering in the Live section: waiting first, as on the desktop sidebar.
    var urgency: Int {
        switch self {
        case .waiting: 3
        case .busy: 2
        case .idle: 1
        case .unknown: 0
        }
    }
}

/// `LiveState` in bindings.ts.
struct LiveState: Codable, Hashable, Sendable {
    var status: LiveStatus
    var rawStatus: String?
    /// Only set while waiting (`permission prompt`, `input needed`, ...).
    var waitingFor: String?
    var pid: Int?
}

/// `TokenTotals` in bindings.ts.
struct TokenTotals: Codable, Hashable, Sendable {
    var input: Double
    var output: Double
    var cacheRead: Double
    var cacheCreation: Double
}

/// `ModelCost` in bindings.ts.
struct ModelCost: Codable, Hashable, Sendable {
    var model: String
    var cost: Double
    var unpricedMessages: Int
}

/// `SessionSummary` in bindings.ts (the subset the app shows).
struct SessionSummary: Codable, Hashable, Identifiable, Sendable {
    var id: String
    var projectId: String
    var title: String
    var createdMs: Double
    var lastActiveMs: Double
    var messageCount: Int
    var gitBranch: String?
    var live: LiveState?
    var primaryModel: String?
    var editedProjectIds: [String]?
    var cost: Double?
    /// Messages of a model without a price: not in `cost`.
    var unpricedMessages: Int?
    var tokens: TokenTotals?
    var toolCallCount: Int?
    var subagentCount: Int?

    var lastActive: Date { Date(timeIntervalSince1970: lastActiveMs / 1000) }
}

extension [SessionSummary] {
    /// The list with the Sessions `asked` read again as `got` (`get_session_summaries`): one asked but not got is no
    /// longer listed (superseded, empty or gone), and so is one `removed`. Ordered as the Host orders it: by last
    /// activity, then by id, both descending.
    func patched(asked: [String], got: [SessionSummary], removed: [String]) -> [SessionSummary] {
        let out = Set(asked).union(removed)
        return (filter { !out.contains($0.id) } + got).sorted {
            $0.lastActiveMs != $1.lastActiveMs ? $0.lastActiveMs > $1.lastActiveMs : $0.id > $1.id
        }
    }
}

/// `SessionDetail` in bindings.ts (the subset the app shows).
struct SessionDetail: Codable, Sendable {
    var summary: SessionSummary
    var cwd: String?
    /// `cwd` no longer exists on the Host.
    var cwdMissing: Bool?
    var projectPath: String
    /// Main conversation and Subagents, most expensive first.
    var modelCosts: [ModelCost]?
    /// Output tokens per second; nil when no request was timed.
    var outputSpeed: Double?
    /// The Session this one is carried on in; the app opens that one instead.
    var supersededBy: String?
}

/// `SessionQuery` in bindings.ts.
struct SessionQuery: Encodable, Sendable {
    var projectIds: [String] = []
    var sort: String = "lastActive"
    var descending: Bool = true
    var timeRange: TimeRange? = nil

    struct TimeRange: Encodable, Sendable {
        var fromMs: Double?
        var toMs: Double?
    }

    static let all = SessionQuery()

    enum CodingKeys: String, CodingKey { case projectIds, sort, descending, timeRange, drill }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode(projectIds, forKey: .projectIds)
        try c.encode(sort, forKey: .sort)
        try c.encode(descending, forKey: .descending)
        // The Host expects explicit nulls for the Option fields.
        if let timeRange { try c.encode(timeRange, forKey: .timeRange) } else { try c.encodeNil(forKey: .timeRange) }
        try c.encodeNil(forKey: .drill)
    }
}
