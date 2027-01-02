import Foundation
import Observation
import UIKit

/// Dependencies for `HostModel.executePairing`, injectable for unit tests.
struct PairingDependencies: Sendable {
    var checkHealth: @Sendable (HostAddress, String, TimeInterval) async throws -> HostHealth
    var checkToken: @Sendable (HostAddress, String, String) async throws -> Void
    var pair: @Sendable (HostAddress, String, String, String) async throws -> (deviceId: String, token: String)
    var save: @Sendable (PairedHost) throws -> Void

    static func live(store: HostStore) -> PairingDependencies {
        PairingDependencies(
            checkHealth: { address, fingerprint, timeout in
                try await HostClient(address: address, fingerprint: fingerprint).checkHealth(timeout: timeout)
            },
            checkToken: { address, fingerprint, token in
                try await HostClient(address: address, fingerprint: fingerprint, token: token).checkAuth(timeout: 5)
            },
            pair: { address, fingerprint, key, name in
                try await HostClient(address: address, fingerprint: fingerprint).pair(key: key, name: name)
            },
            save: { host in
                try store.save(host)
            }
        )
    }
}

/// App state for one Host: the Session list, Projects, Live states, and the event stream.
@MainActor
@Observable
final class HostModel {
    private(set) var host: PairedHost?
    var address: HostAddress? { host?.address }
    private(set) var sessions: [SessionSummary] = []
    private(set) var projects: [String: ProjectSummary] = [:]
    /// 「已完成」: a round of these ended and no one has looked yet (the Host decides, ADR-0019).
    private(set) var done: Set<String> = []
    /// The Projects added to the desktop's sidebar; nil before any were, or while unknown.
    private(set) var sidebar: [SidebarProject]?
    private(set) var hasLoaded = false
    private(set) var isLoading = false
    /// What went wrong with the Host; shown as the offline banner.
    private(set) var problem: String?
    /// Terminal auth/certificate error: stays set until the next successful pairing.
    private(set) var needsPairing = false
    /// Prevents concurrent pairing attempts.
    private(set) var isPairing = false
    /// True once `/v1/pair` redemption is in flight; prevents dismissing the QR setup sheet until it returns.
    private(set) var isRedeeming = false
    /// Total duration budget for probing all candidate addresses in a pairing link.
    static let defaultResolveTimeout: Duration = .seconds(10)
    /// Per-address `/health` timeout during pairing resolution.
    static let perAddressHealthTimeout: TimeInterval = 3
    /// Increments on each `hello` after the first, i.e. after every reconnect: open pages catch up.
    private(set) var resyncGeneration = 0
    /// Increments on every Host switch; in-flight work from older generations is discarded.
    private(set) var generation = 0
    /// Current Host's HTTP client (shares the pinned session with the event stream).
    private(set) var client: HostClient?
    /// A Session a `codeck://session` link asked to open; the Session list takes it once the list has loaded.
    var sessionOpenRequest: String?
    /// The page that last reported its Session as on screen (`set_viewing`), and the report in flight: reports go out
    /// in order.
    @ObservationIgnored private var viewing: UUID?
    @ObservationIgnored private var viewingReport: Task<Void, Never>?
    /// The Host's Connects and `ccrpc ls`.
    let connect = ConnectStore()

    @ObservationIgnored private var rawEventSubscribers: [UUID: (HostEvent, String) -> Void] = [:]
    @ObservationIgnored private let store: HostStore
    @ObservationIgnored private let makeClient: (PairedHost, PinnedSession) -> HostClient
    @ObservationIgnored private let makeStream: (PairedHost, PinnedSession) -> EventStream
    @ObservationIgnored private var stream: EventStream?
    @ObservationIgnored private var helloCount = 0
    @ObservationIgnored private var refreshTask: Task<Void, Never>?
    @ObservationIgnored private var attributionTask: Task<Void, Never>?
    /// Monotonic token per disconnect/reconnect cycle; valid `hello` increments it to invalidate in-flight probes.
    @ObservationIgnored private var disconnectEpoch = 0
    @ObservationIgnored private var refreshAgain = false
    @ObservationIgnored private var checkHealthNext = false
    /// Changes come a few times a second while a Session writes: gathered here, applied once a second.
    @ObservationIgnored private lazy var eventRefresh = TrailingThrottle(interval: .seconds(1)) { [weak self] in
        await self?.applyChanges()
    }
    @ObservationIgnored private var changedIds: Set<String> = []
    @ObservationIgnored private var removedIds: Set<String> = []
    /// The next update reads the whole list (and the Projects).
    @ObservationIgnored private var refetchAll = false
    /// The Host did not answer `get_session_summaries` (an older Host): whole lists until the next `hello`.
    @ObservationIgnored private var summariesFailed = false
    /// Patches go one at a time: an earlier one answering late must not undo a later one.
    @ObservationIgnored private var patching = false
    @ObservationIgnored private var patchAgain = false
    /// Counts the whole reads of the list that came in; a patch that waited across one is dropped.
    @ObservationIgnored private var listReads = 0
    /// The Live states last reported, and how many reports came: a read answered after a report that came while it
    /// waited may carry older states, which no event would correct.
    @ObservationIgnored private var liveStates: [String: LiveState] = [:]
    @ObservationIgnored private var liveReports = 0

    init(
        store: HostStore = HostStore(),
        clientFactory: @escaping (PairedHost, PinnedSession) -> HostClient = { host, pinned in
            HostClient(host: host, pinnedSession: pinned)
        },
        streamFactory: @escaping (PairedHost, PinnedSession) -> EventStream = { host, pinned in
            EventStream(host: host, pinnedSession: pinned)
        }
    ) {
        self.store = store
        self.makeClient = clientFactory
        self.makeStream = streamFactory
        if let saved = store.load() { use(saved) }
    }

    /// Subscribes to decoded WebSocket events and their raw JSON text for the current Host; returns a cancellation closure.
    func subscribeRawEvents(_ handler: @escaping (HostEvent, String) -> Void) -> () -> Void {
        let id = UUID()
        rawEventSubscribers[id] = handler
        return { [weak self] in
            self?.rawEventSubscribers.removeValue(forKey: id)
        }
    }

    /// Delivers a decoded event and its raw JSON text to all active subscribers (used by `EventStream` and tests).
    func emitRawEvent(_ event: HostEvent, text: String) {
        guard !needsPairing else { return }
        for handler in rawEventSubscribers.values {
            handler(event, text)
        }
    }

    /// Convenience for tests: decodes `text` once and delivers both the decoded event and raw JSON text.
    func emitRawEvent(_ text: String) {
        guard let event = try? HostEvent.decode(Data(text.utf8)) else { return }
        emitRawEvent(event, text: text)
    }

    /// DEBUG-only plaintext loopback path (`127.0.0.1`, no fingerprint, no token).
    func connect(to address: HostAddress) {
        guard store.allowLoopback, address.host == "127.0.0.1" else { return }
        let previousDeviceId = host?.deviceId ?? store.savedDeviceId
        let loopback = PairedHost(address: address, fingerprint: nil, deviceId: nil, token: nil)
        guard (try? store.save(loopback)) != nil else { return }
        use(loopback)
        if let oldId = previousDeviceId {
            store.deleteToken(forDeviceId: oldId)
        }
    }

    /// Probes `link.addresses` sequentially with unauthenticated pinned `/health` (3s each, 10s total)
    /// and returns the first reachable address without sending any credentials.
    func resolve(
        _ link: PairingLink,
        dependencies: PairingDependencies? = nil,
        totalTimeout: Duration = HostModel.defaultResolveTimeout
    ) async throws -> HostAddress {
        let deps = dependencies ?? .live(store: store)
        return try await Self.resolveAddress(for: link, dependencies: deps, totalTimeout: totalTimeout)
    }

    /// Pairs with `link` at a previously resolved `address`. Calls while pairing is in progress are ignored.
    @discardableResult
    func pair(with link: PairingLink, at address: HostAddress, dependencies: PairingDependencies? = nil) async throws -> Bool {
        try await performPairing(with: link, resolvedAddress: address, dependencies: dependencies)
    }

    /// Pairs with a Host from a `codeck://pair` link (in-app QR scan path: resolves then pairs directly).
    /// Calls while pairing is in progress are ignored.
    @discardableResult
    func pair(with link: PairingLink, dependencies: PairingDependencies? = nil) async throws -> Bool {
        try await performPairing(with: link, resolvedAddress: nil, dependencies: dependencies)
    }

    private func performPairing(
        with link: PairingLink,
        resolvedAddress: HostAddress?,
        dependencies: PairingDependencies?
    ) async throws -> Bool {
        guard !isPairing else { return false }
        isPairing = true
        isRedeeming = false
        defer {
            isRedeeming = false
            isPairing = false
        }
        let previousDeviceId = host?.deviceId ?? store.savedDeviceId
        let deps = dependencies ?? .live(store: store)
        let address: HostAddress
        if let resolvedAddress {
            address = resolvedAddress
        } else {
            address = try await Self.resolveAddress(for: link, dependencies: deps)
            try Task.checkCancellation()
        }
        let paired = try await Self.executePairing(
            link: link,
            at: address,
            existing: host,
            deviceName: UIDevice.current.name,
            dependencies: deps,
            onRedeemStart: { self.isRedeeming = true }
        )
        try Task.checkCancellation()
        use(paired)
        if let oldId = previousDeviceId, oldId != paired.deviceId {
            store.deleteToken(forDeviceId: oldId)
        }
        return true
    }

    private enum ResolveOutcome: Sendable {
        case resolved(HostAddress)
        case timedOut
        case failed(any Error)
    }

    /// Step 1 of pairing: probe `link.addresses` sequentially with unauthenticated pinned `/health`
    /// (up to 3s per address and `totalTimeout` overall, default 10s).
    static func resolveAddress(
        for link: PairingLink,
        dependencies deps: PairingDependencies,
        totalTimeout: Duration = defaultResolveTimeout
    ) async throws -> HostAddress {
        try Task.checkCancellation()
        guard totalTimeout > .zero else { throw HostError.pairingUnreachable }

        let clock = ContinuousClock()
        let deadline = clock.now.advanced(by: totalTimeout)
        let perLimit = perAddressHealthTimeout

        return try await withThrowingTaskGroup(of: ResolveOutcome.self) { group in
            group.addTask {
                var versionError: HostError?
                for candidate in link.addresses {
                    try Task.checkCancellation()
                    let remaining = clock.now.duration(to: deadline)
                    guard remaining > .zero else {
                        return .failed(versionError ?? HostError.pairingUnreachable)
                    }
                    let remainingSeconds = Double(remaining.components.seconds)
                        + Double(remaining.components.attoseconds) / 1e18
                    let timeout = min(perLimit, remainingSeconds)
                    do {
                        _ = try await deps.checkHealth(candidate, link.fingerprint, timeout)
                        try Task.checkCancellation()
                        return .resolved(candidate)
                    } catch is CancellationError {
                        throw CancellationError()
                    } catch let error as HostError {
                        if Task.isCancelled { throw CancellationError() }
                        if case .versionMismatch = error, versionError == nil {
                            versionError = error
                        }
                    } catch {
                        if Task.isCancelled { throw CancellationError() }
                    }
                }
                return .failed(versionError ?? HostError.pairingUnreachable)
            }

            group.addTask {
                try await clock.sleep(until: deadline)
                return .timedOut
            }

            defer { group.cancelAll() }

            while let outcome = try await group.next() {
                switch outcome {
                case .resolved(let address):
                    return address
                case .timedOut:
                    if Task.isCancelled { throw CancellationError() }
                    throw HostError.pairingUnreachable
                case .failed(let error):
                    throw error
                }
            }
            throw CancellationError()
        }
    }

    /// Steps 2–3 of pairing against a previously resolved `address`:
    /// 1. If the saved Host has the same fingerprint, verify its token via `get_app_info`:
    ///    - success → persist updated address only (skip `/v1/pair`; save error propagates as-is);
    ///    - explicit 401 (`.removed`) → proceed to `/v1/pair`;
    ///    - any other failure → fail with `.pairingUnreachable` without consuming the key.
    /// 2. Otherwise call `/v1/pair`, persist via `save`, and return the new `PairedHost`.
    /// Checks `Task.isCancelled` before `/v1/pair` and before `save`.
    static func executePairing(
        link: PairingLink,
        at address: HostAddress,
        existing: PairedHost?,
        deviceName: String,
        dependencies deps: PairingDependencies,
        onRedeemStart: (@MainActor () -> Void)? = nil
    ) async throws -> PairedHost {
        try Task.checkCancellation()

        if let existing,
           existing.fingerprint == link.fingerprint,
           let existingDeviceId = existing.deviceId,
           let existingToken = existing.token {
            let tokenValid: Bool
            do {
                try await deps.checkToken(address, link.fingerprint, existingToken)
                tokenValid = true
            } catch is CancellationError {
                throw CancellationError()
            } catch HostError.removed {
                // Token was revoked on the Host: fall through to fresh pairing.
                tokenValid = false
            } catch {
                if Task.isCancelled { throw CancellationError() }
                // Transient or unexpected error: do not consume the one-time pairing key.
                throw HostError.pairingUnreachable
            }
            if tokenValid {
                try Task.checkCancellation()
                let updated = PairedHost(
                    address: address,
                    fingerprint: link.fingerprint,
                    deviceId: existingDeviceId,
                    token: existingToken
                )
                try deps.save(updated)
                return updated
            }
        }

        try Task.checkCancellation()
        onRedeemStart?()
        let credentials = try await deps.pair(address, link.fingerprint, link.key, deviceName)
        try Task.checkCancellation()
        let paired = PairedHost(
            address: address,
            fingerprint: link.fingerprint,
            deviceId: credentials.deviceId,
            token: credentials.token
        )
        try deps.save(paired)
        return paired
    }

    /// Runs the full pairing state machine (`resolveAddress` + `executePairing(link:at:...)`).
    static func executePairing(
        link: PairingLink,
        existing: PairedHost?,
        deviceName: String,
        dependencies deps: PairingDependencies
    ) async throws -> PairedHost {
        let address = try await resolveAddress(for: link, dependencies: deps)
        return try await executePairing(
            link: link,
            at: address,
            existing: existing,
            deviceName: deviceName,
            dependencies: deps
        )
    }

    /// Reads the zone the Host counts the statistics' days in. A read that fails leaves the one known; without one it
    /// throws, as the days would be another zone's.
    func readZone() async throws {
        guard let client else { return }
        let gen = generation
        do {
            let zone = try await client.timeZone()
            guard generation == gen else { return }
            Calendar.hostZone.withLock { $0 = zone }
        } catch {
            guard generation == gen, Calendar.hostZone.withLock({ $0 }) == nil else { return }
            throw error
        }
    }

    private func use(_ paired: PairedHost) {
        generation += 1
        Calendar.hostZone.withLock { $0 = nil }
        let gen = generation
        disconnectEpoch += 1
        stream?.stop()
        eventRefresh.cancel()
        refreshTask?.cancel()
        refreshTask = nil
        refreshAgain = false
        checkHealthNext = false
        attributionTask?.cancel()
        attributionTask = nil
        changedIds = []
        removedIds = []
        refetchAll = false
        summariesFailed = false

        host = paired
        needsPairing = false
        sessions = []
        projects = [:]
        sidebar = nil
        done = []
        hasLoaded = false
        problem = nil
        helloCount = 0
        sessionOpenRequest = nil
        viewing = nil

        let pinned = PinnedSession(expectedFingerprint: paired.fingerprint)
        let client = makeClient(paired, pinned)
        self.client = client
        connect.reset(client: client)

        let stream = makeStream(paired, pinned)
        stream.onRawMessage = { [weak self] event, text in
            guard let self, self.generation == gen, !self.needsPairing else { return }
            self.emitRawEvent(event, text: text)
        }
        stream.onEvent = { [weak self] event in
            guard let self, self.generation == gen, !self.needsPairing else { return }
            self.handle(event, generation: gen)
        }
        stream.onDisconnect = { [weak self] attempt, certMismatch in
            guard let self, self.generation == gen, !self.needsPairing else { return }
            self.handleDisconnect(attempt: attempt, certMismatch: certMismatch, generation: gen, client: client)
        }
        self.stream = stream
        stream.start()
        Task { await refresh() }
    }

    /// Called when the Transcript web bridge observes an HTTP 401 from the bound Host.
    func handleBridgeUnauthorized(generation gen: Int) {
        guard generation == gen, !needsPairing else { return }
        enterNeedsPairing(.removed, generation: gen)
    }

    /// Attributes consecutive WebSocket disconnects via `get_app_info` (401 vs cert change vs unreachable).
    func handleDisconnect(attempt: Int, certMismatch: Bool, generation gen: Int, client: HostClient) {
        guard generation == gen, !needsPairing else { return }
        if certMismatch {
            enterNeedsPairing(.certificateChanged, generation: gen)
            return
        }
        // A single drop reconnects within a second; only probe and report one that keeps failing.
        guard attempt >= 1 else { return }
        disconnectEpoch += 1
        let epoch = disconnectEpoch
        attributionTask?.cancel()
        attributionTask = Task { [weak self] in
            guard let self else { return }
            do {
                try await client.checkAuth(timeout: 5)
                guard !Task.isCancelled, self.generation == gen, self.disconnectEpoch == epoch, !self.needsPairing else { return }
                self.problem = HostError.unreachable(client.address.display).errorDescription
            } catch is CancellationError {
                return
            } catch let error as HostError {
                guard !Task.isCancelled, self.generation == gen, self.disconnectEpoch == epoch, !self.needsPairing else { return }
                switch error {
                case .removed:
                    self.enterNeedsPairing(.removed, generation: gen)
                case .certificateChanged:
                    self.enterNeedsPairing(.certificateChanged, generation: gen)
                default:
                    self.problem = HostError.unreachable(client.address.display).errorDescription
                }
            } catch {
                guard !Task.isCancelled, self.generation == gen, self.disconnectEpoch == epoch, !self.needsPairing else { return }
                self.problem = HostError.unreachable(client.address.display).errorDescription
            }
        }
    }

    private func enterNeedsPairing(_ error: HostError, generation gen: Int) {
        guard generation == gen else { return }
        disconnectEpoch += 1
        needsPairing = true
        problem = error.errorDescription
        stream?.stop()
        eventRefresh.cancel()
        attributionTask?.cancel()
        attributionTask = nil
    }

    // MARK: Lifecycle

    /// The app came to the foreground: reconnect; the `hello` triggers the refetch.
    func resume() {
        guard !needsPairing, let stream, !stream.isRunning else { return }
        stream.start()
    }

    /// The app went to the background: close the socket.
    func pause() {
        stream?.stop()
    }

    /// 「重试」.
    func retry() {
        guard !needsPairing else { return }
        stream?.restart()
        Task { await refresh() }
    }

    // MARK: Fetching

    /// Refetches Sessions and Projects; concurrent calls coalesce into one more pass.
    func refresh(checkHealth: Bool = true) async {
        guard !needsPairing else { return }
        checkHealthNext = checkHealthNext || checkHealth
        if let refreshTask {
            refreshAgain = true
            await refreshTask.value
            return
        }
        let task = Task {
            repeat {
                refreshAgain = false
                let health = checkHealthNext
                checkHealthNext = false
                await fetchAll(checkHealth: health)
            } while refreshAgain && !Task.isCancelled && !needsPairing
        }
        refreshTask = task
        await task.value
        if refreshTask == task { refreshTask = nil }
    }

    private func fetchAll(checkHealth: Bool) async {
        guard !needsPairing, let client else { return }
        let gen = generation
        isLoading = true
        defer { if generation == gen { isLoading = false } }
        do {
            if checkHealth { _ = try await client.checkHealth() }
            let reports = liveReports
            async let sessions = client.listSessions()
            async let projects = client.listProjects()
            let (s, p) = try await (sessions, projects)
            guard generation == gen, !needsPairing else { return }
            self.sessions = withLive(s, since: reports)
            listReads += 1
            self.projects = Dictionary(p.map { ($0.id, $0) }, uniquingKeysWith: { a, _ in a })
            hasLoaded = true
            problem = nil
        } catch let error as HostError {
            guard generation == gen, !needsPairing else { return }
            switch error {
            case .removed:
                enterNeedsPairing(.removed, generation: gen)
            case .certificateChanged:
                enterNeedsPairing(.certificateChanged, generation: gen)
            default:
                problem = error.errorDescription
            }
        } catch {
            guard generation == gen, !needsPairing else { return }
            problem = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
        }
    }

    // MARK: Events

    func handle(_ event: HostEvent) {
        handle(event, generation: generation)
    }

    private func handle(_ event: HostEvent, generation gen: Int) {
        guard generation == gen, !needsPairing else { return }
        switch event {
        case .hello(let apiVersion):
            guard apiVersion == HostClient.apiVersion else {
                disconnectEpoch += 1
                attributionTask?.cancel()
                attributionTask = nil
                stream?.stop()
                problem = HostError.versionMismatch(host: apiVersion).errorDescription
                return
            }
            // Valid reconnect supersedes any in-flight disconnect attribution probe.
            disconnectEpoch += 1
            attributionTask?.cancel()
            attributionTask = nil
            helloCount += 1
            if helloCount > 1 { resyncGeneration += 1 }
            summariesFailed = false
            Task { await refresh() }
            Task { await connect.resync() }
            Task { await loadDone() }
            Task { await loadSidebar() }
        case .sessionsChanged(let change):
            changedIds.formUnion(change.changed)
            changedIds.subtract(change.removed)
            removedIds.formUnion(change.removed)
            // Projects carry counts and last activity that move with every append; they are read again with the
            // whole list, when one is added, emptied or changed, and on every reconnect.
            if change.projectsChanged { refetchAll = true }
            eventRefresh.fire()
        case .liveChanged(let snapshot):
            apply(snapshot)
        case .connectState(let state):
            connect.apply(state)
        case .connectRemoved(let conn):
            connect.remove(conn: conn)
        case .ccrpcLs(let text):
            connect.applyLs(text)
        case .ccrpcLsEnded(let message):
            connect.lsEnded(message)
        case .attention(let ids):
            done = Set(ids)
        case .indexStatus, .pricesChanged, .workerFilesChanged, .haaWorkers, .other:
            break
        }
    }

    /// Brings the list up to date with the changes gathered since the last time: only the Sessions that changed are
    /// read (about 1 KB each instead of the whole list), unless the list is not loaded yet, Projects changed, too many
    /// Sessions did at once, or the Host cannot.
    private func applyChanges() async {
        if patching {
            patchAgain = true
            return
        }
        patching = true
        defer { patching = false }
        repeat {
            patchAgain = false
            await applyChangesOnce()
        } while patchAgain
    }

    private func applyChangesOnce() async {
        let gen = generation
        // A whole read under way may predate these changes: patch what it brings.
        if let refreshTask { await refreshTask.value }
        guard generation == gen, !needsPairing else { return }
        let changed = Array(changedIds), removed = Array(removedIds), all = refetchAll
        changedIds = []
        removedIds = []
        refetchAll = false
        // An earlier round already took these changes.
        if !all, changed.isEmpty, removed.isEmpty { return }
        guard hasLoaded, !all, !summariesFailed, changed.count + removed.count <= 50, let client else {
            await refresh(checkHealth: false)
            return
        }
        let reads = listReads, reports = liveReports
        do {
            let got = changed.isEmpty ? [] : try await client.sessionSummaries(changed)
            // A whole read that came in meanwhile started after these changes: it has them already.
            guard generation == gen, !needsPairing, listReads == reads else { return }
            sessions = withLive(sessions.patched(asked: changed, got: got, removed: removed), since: reports)
        } catch {
            guard generation == gen, !needsPairing else { return }
            // The Host answered with an error (an older one has no such method); a dropped request only costs this read.
            if case HostError.host = error { summariesFailed = true }
            await refresh(checkHealth: false)
        }
    }

    func loadSidebar() async {
        guard let client else { return }
        let gen = generation
        guard let loaded = try? await client.sidebarProjects(), generation == gen else { return }
        sidebar = loaded
    }

    private func loadDone() async {
        guard let client else { return }
        let gen = generation
        guard let ids = try? await client.attentionDone(), generation == gen else { return }
        done = Set(ids)
    }

    /// The last reported Live state for `sessionId`, if currently Live.
    func liveState(for sessionId: String) -> LiveState? {
        liveStates[sessionId]
    }

    /// Applies a full Live snapshot; a Live Session missing from the list means the list is stale.
    func apply(_ snapshot: LiveChanged) {
        let states = Dictionary(snapshot.live.map { ($0.sessionId, $0.state) }, uniquingKeysWith: { a, _ in a })
        liveStates = states
        liveReports += 1
        for i in sessions.indices where sessions[i].live != states[sessions[i].id] {
            sessions[i].live = states[sessions[i].id]
        }
        let known = Set(sessions.map(\.id))
        if hasLoaded, states.keys.contains(where: { !known.contains($0) }) {
            refetchAll = true
            eventRefresh.fire()
        }
    }

    /// `rows` with the Live states last reported, when a report came after the read that brought them began.
    private func withLive(_ rows: [SessionSummary], since reports: Int) -> [SessionSummary] {
        guard liveReports != reports else { return rows }
        return rows.map {
            var s = $0
            s.live = liveStates[s.id]
            return s
        }
    }

    // MARK: Derived

    /// Tells the Host which Session is on screen (nil: none), so it stops notifying about it. Each report waits for
    /// the one before it, so the Host gets the last one last. Failures are ignored.
    func reportViewing(_ sessionId: String?, page: UUID?) {
        guard let client, !needsPairing else { return }
        viewing = page
        let gen = generation
        let previous = viewingReport
        viewingReport = Task {
            await previous?.value
            guard generation == gen else { return }
            let _: JSONValue? = try? await client.call("set_viewing", args: ["sessionId": sessionId])
        }
    }

    /// A page went away: no Session is on screen, unless another page reported itself meanwhile (a page pushed over
    /// this one appears before this one disappears).
    func stopViewing(page: UUID) {
        if viewing == page { reportViewing(nil, page: nil) }
    }

    func project(of session: SessionSummary) -> ProjectSummary? { projects[session.projectId] }

    func session(id: String) -> SessionSummary? { sessions.first { $0.id == id } }

    /// Matches the Session title and its Project's name or path, case-insensitively.
    func filtered(_ query: String) -> [SessionSummary] {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return sessions }
        return sessions.filter { s in
            if s.title.localizedCaseInsensitiveContains(q) { return true }
            guard let p = projects[s.projectId] else { return false }
            return p.displayName.localizedCaseInsensitiveContains(q) || p.path.localizedCaseInsensitiveContains(q)
        }
    }
}

/// Runs `action` `interval` after the first `fire()`; fires until then are covered by that run, later ones start
/// the next interval, so the last change is never lost.
@MainActor
final class TrailingThrottle {
    private let interval: Duration
    private let action: @MainActor () async -> Void
    private var pending: Task<Void, Never>?

    init(interval: Duration, action: @escaping @MainActor () async -> Void) {
        self.interval = interval
        self.action = action
    }

    func fire() {
        guard pending == nil else { return }
        pending = Task { [weak self, interval] in
            try? await Task.sleep(for: interval)
            guard let self, !Task.isCancelled else { return }
            self.pending = nil
            await self.action()
        }
    }

    func cancel() {
        pending?.cancel()
        pending = nil
    }
}
