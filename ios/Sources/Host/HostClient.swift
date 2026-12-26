import Foundation

/// Errors shown to the user as-is (`errorDescription`).
enum HostError: Error, Equatable, LocalizedError {
    case unreachable(String)
    case notCoDeck
    case versionMismatch(host: Int)
    case host(code: String?, message: String)
    case badResponse
    case removed
    case certificateChanged
    case pairingExpired
    case pairingUnreachable

    var errorDescription: String? {
        switch self {
        case .unreachable(let address): "连不上 Host（\(address)）。"
        case .notCoDeck: "该地址上运行的不是 CoDeck Host。"
        case .versionMismatch(let v):
            "Host 与 App 版本不一致（Host 接口版本 \(v)，App 支持 \(HostClient.apiVersion)）。"
        case .host(_, let message): message
        case .badResponse: "Host 返回的数据无法识别。"
        case .removed: "这台 iPhone 已被 Host 移除，请重新扫码配对。"
        case .certificateChanged: "Host 的证书与配对时不同，请重新扫码配对。"
        case .pairingExpired: "配对码已过期或已用过，请在 Host 上重新生成。"
        case .pairingUnreachable: "连不上二维码里的 Host。"
        }
    }
}

/// HTTP side of the Host API: `/health`, `/v1/pair`, `POST /v1/rpc`, and authenticated `GET`.
struct HostClient: Sendable {
    /// The `apiVersion` this app speaks.
    static let apiVersion = 2

    let address: HostAddress
    let fingerprint: String?
    let token: String?
    let session: URLSession
    let pinnedSession: PinnedSession?

    var baseURL: URL {
        URL(string: "\(fingerprint != nil ? "https" : "http")://\(address.host):\(address.port)")!
    }

    init(host: PairedHost, session: URLSession? = nil, pinnedSession: PinnedSession? = nil) {
        self.init(
            address: host.address,
            fingerprint: host.fingerprint,
            token: host.token,
            session: session,
            pinnedSession: pinnedSession
        )
    }

    init(
        address: HostAddress,
        fingerprint: String? = nil,
        token: String? = nil,
        session: URLSession? = nil,
        pinnedSession: PinnedSession? = nil
    ) {
        self.address = address
        self.fingerprint = fingerprint
        self.token = token
        if let session {
            self.session = session
            self.pinnedSession = pinnedSession
        } else if let pinnedSession {
            self.session = pinnedSession.session
            self.pinnedSession = pinnedSession
        } else {
            let owned = PinnedSession(expectedFingerprint: fingerprint)
            self.session = owned.session
            self.pinnedSession = owned
        }
    }

    // MARK: Health & Pairing

    /// Checks that the address runs a compatible CoDeck Host. Does not send Authorization.
    func checkHealth(timeout: TimeInterval = 5) async throws -> HostHealth {
        var request = URLRequest(url: baseURL.appending(path: "health"))
        request.timeoutInterval = timeout
        let (data, http) = try await send(request)
        guard http.statusCode == 200 else { throw HostError.notCoDeck }
        return try Self.validateHealth(data)
    }

    static func validateHealth(_ data: Data) throws -> HostHealth {
        guard let health = try? JSONDecoder().decode(HostHealth.self, from: data), health.product == "CoDeck" else {
            throw HostError.notCoDeck
        }
        guard health.apiVersion == apiVersion else { throw HostError.versionMismatch(host: health.apiVersion) }
        return health
    }

    /// Exchanges a one-time pairing key for a device id and bearer token. Does not send Authorization.
    /// The timeout outlasts the Host's 10 s body read plus its commit, so a slow commit is not abandoned mid-way.
    func pair(key: String, name: String, timeout: TimeInterval = 30) async throws -> (deviceId: String, token: String) {
        var request = URLRequest(url: baseURL.appending(path: "v1/pair"))
        request.httpMethod = "POST"
        request.timeoutInterval = timeout
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        request.httpBody = try JSONEncoder().encode(PairRequest(key: key, name: name))
        let (data, http) = try await send(request)
        return try Self.decodePair(data, status: http.statusCode)
    }

    static func decodePair(_ data: Data, status: Int) throws -> (deviceId: String, token: String) {
        if status == 401 { throw HostError.removed }
        let decoder = JSONDecoder()
        if let body = try? decoder.decode(RPCError.self, from: data) {
            if status == 403, body.error.code == "pairing_expired" {
                throw HostError.pairingExpired
            }
            throw HostError.host(code: body.error.code, message: body.error.message)
        }
        guard (200..<300).contains(status) else { throw HostError.badResponse }
        do {
            let payload = try decoder.decode(RPCResult<PairPayload>.self, from: data).result
            guard !payload.deviceId.isEmpty, !payload.token.isEmpty else { throw HostError.badResponse }
            return (payload.deviceId, payload.token)
        } catch let error as HostError {
            throw error
        } catch {
            throw HostError.badResponse
        }
    }

    /// Authenticated probe (`get_app_info`) used to verify an existing token or attribute disconnects.
    func checkAuth(timeout: TimeInterval = 5) async throws {
        let _: JSONValue = try await call("get_app_info", args: [String: String](), as: JSONValue.self, timeout: timeout)
    }

    // MARK: RPC

    func listSessions(_ query: SessionQuery = .all) async throws -> [SessionSummary] {
        try await call("list_sessions", args: ["query": query])
    }

    func listProjects() async throws -> [ProjectSummary] {
        try await call("list_projects", args: [String: String]())
    }

    /// The listed Sessions among `ids`, newest first; a Host older than this method answers with an error.
    func sessionSummaries(_ ids: [String]) async throws -> [SessionSummary] {
        try await call("get_session_summaries", args: ["sessionIds": ids])
    }

    func getSession(_ sessionId: String) async throws -> SessionDetail {
        try await call("get_session", args: ["sessionId": sessionId])
    }

    /// The Projects in the desktop's sidebar; nil before any were added.
    func sidebarProjects() async throws -> [SidebarProject]? {
        try await call("get_sidebar_projects", args: [String: String]())
    }

    /// The 「已完成」 Sessions.
    func attentionDone() async throws -> [String] {
        try await call("attention_done", args: [String: String]())
    }

    /// The zone the Host counts the statistics' days in; nil from an older Host.
    func timeZone() async throws -> TimeZone? {
        struct AppInfo: Decodable { var timeZone: String? }
        let info: AppInfo = try await call("get_app_info", args: [String: String]())
        return info.timeZone.flatMap(TimeZone.init(identifier:))
    }

    /// Usage and Cost over `range` (nil: everything).
    func stats(_ range: TimeRange?) async throws -> Stats {
        try await call("get_stats", args: ["req": ["timeRange": range]])
    }

    /// The subscription's quota, nil without one. The Host starts a headless claude to read it (up to 15 s) and keeps
    /// the answer for a minute; `refresh` reads again now.
    func planUsage(refresh: Bool) async throws -> PlanUsage? {
        try await call("get_plan_usage", args: ["refresh": refresh], timeout: 60)
    }

    /// Directories on the Host completing a typed path (each ends in `/`).
    func completeDirectories(_ partial: String) async throws -> [String] {
        try await call("complete_paths", args: CompletePaths(partial: partial))
    }

    /// Paths completing one typed in a Session's input box, relative to its `cwd`.
    func completePaths(cwd: String?, _ partial: String, files: Bool) async throws -> [String] {
        try await call("complete_paths", args: CompletePaths(cwd: cwd, partial: partial, files: files))
    }

    private struct CompletePaths: Encodable, Sendable {
        var cwd: String?
        var partial: String
        var files = false
        enum CodingKeys: String, CodingKey { case cwd, partial, files }
        func encode(to encoder: Encoder) throws {
            var c = encoder.container(keyedBy: CodingKeys.self)
            try c.encode(cwd, forKey: .cwd)
            try c.encode(partial, forKey: .partial)
            try c.encode(files, forKey: .files)
        }
    }

    /// `{"method", "args"}` → `{"result"}` or `{"error": {"code", "message"}}`.
    func call<Args: Encodable & Sendable, Result: Decodable>(
        _ method: String,
        args: Args,
        as _: Result.Type = Result.self,
        timeout: TimeInterval = 20
    ) async throws -> Result {
        var request = URLRequest(url: baseURL.appending(path: "v1/rpc"))
        request.httpMethod = "POST"
        request.timeoutInterval = timeout
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        authorize(&request)
        request.httpBody = try JSONEncoder().encode(RPCRequest(method: method, args: args))
        let (data, http) = try await send(request)
        return try Self.decodeRPC(data, status: http.statusCode)
    }

    /// Forwards an RPC for the Transcript web bridge, returning the Host's raw JSON response body
    /// and HTTP status (including 401) without decoding `result` or mapping 401 to `.removed`.
    func forwardRPC(method: String, args: JSONValue, timeout: TimeInterval = 20) async throws -> (Data, HTTPURLResponse) {
        var request = URLRequest(url: baseURL.appending(path: "v1/rpc"))
        request.httpMethod = "POST"
        request.timeoutInterval = timeout
        request.setValue("application/json", forHTTPHeaderField: "Content-Type")
        authorize(&request)
        request.httpBody = try JSONEncoder().encode(RPCRequest(method: method, args: args))
        let (data, http) = try await send(request)
        if (200..<300).contains(http.statusCode) || http.statusCode == 401 {
            return (data, http)
        }
        if (try? JSONDecoder().decode(RPCError.self, from: data)) != nil {
            return (data, http)
        }
        throw HostError.badResponse
    }

    /// Authenticated `GET` against the Host (used by the Transcript scheme handler).
    /// Preserves raw HTTP status codes (including 401) and percent-encoded path/query values.
    func get(path: String, query: String? = nil, timeout: TimeInterval = 20) async throws -> (Data, HTTPURLResponse) {
        var components = URLComponents(url: baseURL, resolvingAgainstBaseURL: false)!
        let normalizedPath = path.hasPrefix("/") ? path : "/" + path
        if Self.isValidPercentEncoded(normalizedPath, allowed: Self.encodedPathAllowed) {
            components.percentEncodedPath = normalizedPath
        } else {
            components.path = normalizedPath
        }
        if let query {
            if Self.isValidPercentEncoded(query, allowed: Self.encodedQueryAllowed) {
                components.percentEncodedQuery = query
            } else {
                components.query = query
            }
        }
        guard let url = components.url else { throw HostError.badResponse }
        var request = URLRequest(url: url)
        request.httpMethod = "GET"
        request.timeoutInterval = timeout
        authorize(&request)
        return try await send(request)
    }

    private static let encodedPathAllowed: CharacterSet = {
        var set = CharacterSet.urlPathAllowed
        set.insert(charactersIn: "%")
        return set
    }()

    private static let encodedQueryAllowed: CharacterSet = {
        var set = CharacterSet.urlQueryAllowed
        set.insert(charactersIn: "%")
        return set
    }()

    private static func isValidPercentEncoded(_ value: String, allowed: CharacterSet) -> Bool {
        guard value.unicodeScalars.allSatisfy({ allowed.contains($0) }) else { return false }
        let bytes = Array(value.utf8)
        var i = 0
        while i < bytes.count {
            if bytes[i] == 0x25 { // '%'
                guard i + 2 < bytes.count,
                      isASCIIHex(bytes[i + 1]),
                      isASCIIHex(bytes[i + 2])
                else { return false }
                i += 3
            } else {
                i += 1
            }
        }
        return true
    }

    private static func isASCIIHex(_ b: UInt8) -> Bool {
        (b >= 0x30 && b <= 0x39) || (b >= 0x41 && b <= 0x46) || (b >= 0x61 && b <= 0x66)
    }

    /// `{"result"}`, or `{"error": {code, message}}`, which the Host sends with HTTP 200 (and any other status).
    /// HTTP 401 always maps to `.removed` regardless of body.
    static func decodeRPC<Result: Decodable>(_ data: Data, status: Int) throws -> Result {
        if status == 401 { throw HostError.removed }
        let decoder = JSONDecoder()
        if let body = try? decoder.decode(RPCError.self, from: data) {
            throw HostError.host(code: body.error.code, message: body.error.message)
        }
        guard (200..<300).contains(status) else { throw HostError.badResponse }
        do {
            return try decoder.decode(RPCResult<Result>.self, from: data).result
        } catch {
            throw HostError.badResponse
        }
    }

    private func authorize(_ request: inout URLRequest) {
        if let token, !token.isEmpty {
            request.setValue("Bearer \(token)", forHTTPHeaderField: "Authorization")
        }
    }

    private func send(_ request: URLRequest) async throws -> (Data, HTTPURLResponse) {
        let (data, response): (Data, URLResponse)
        do {
            if let pinnedSession {
                (data, response) = try await pinnedSession.data(for: request)
            } else {
                (data, response) = try await session.data(for: request)
            }
        } catch let error as HostError {
            throw error
        } catch is CancellationError {
            throw CancellationError()
        } catch {
            if Task.isCancelled { throw CancellationError() }
            throw HostError.unreachable(address.display)
        }
        guard let http = response as? HTTPURLResponse else { throw HostError.badResponse }
        return (data, http)
    }

    private struct PairRequest: Encodable {
        var key: String
        var name: String
    }

    private struct PairPayload: Decodable {
        var deviceId: String
        var token: String
    }

    private struct RPCRequest<Args: Encodable>: Encodable {
        var method: String
        var args: Args
    }

    private struct RPCResult<T: Decodable>: Decodable { var result: T }

    private struct RPCError: Decodable {
        struct Body: Decodable {
            var code: String?
            var message: String
        }
        var error: Body
    }
}
