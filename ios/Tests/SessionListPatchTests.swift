import XCTest
@testable import CoDeck

/// The Session list follows `sessions-changed` by reading only the Sessions that changed.
@MainActor
final class SessionListPatchTests: XCTestCase {
    private func summary(_ id: String, at ms: Double, live: String? = nil) -> String {
        let state = live.map { #","live":{"status":"\#($0)"}"# } ?? ""
        return #"{"id":"\#(id)","projectId":"p","title":"\#(id)","createdMs":0,"lastActiveMs":\#(ms),"messageCount":1\#(state)}"#
    }

    private func model(_ host: PatchStubHost.State) throws -> HostModel {
        PatchStubHost.current = host
        addTeardownBlock { PatchStubHost.current = nil }
        let suite = "SessionListPatchTests.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        let store = HostStore(defaults: defaults, keychain: PatchMemoryKeychain(), allowLoopback: false)
        try store.save(
            PairedHost(
                address: HostAddress(host: "10.0.0.9", port: 38471),
                fingerprint: "vu8xtlO5XgT96RXqPEF3L6izmPVudCDb-uomlgZtiBQ",
                deviceId: "dev",
                token: "tok"
            )
        )
        let session = PatchStubHost.makeSession()
        let model = HostModel(
            store: store,
            clientFactory: { host, _ in HostClient(host: host, session: session) },
            streamFactory: { host, _ in EventStream(host: host, session: session) }
        )
        model.pause()
        return model
    }

    private func changed(_ ids: [String]) -> HostEvent {
        .sessionsChanged(SessionsChanged(changed: ids, removed: [], projectsChanged: false))
    }

    /// A patch that waited while the whole list was read again is dropped: that read came after the change.
    func testPatchAnsweredAfterAWholeReadIsDropped() async throws {
        let host = PatchStubHost.State()
        host.list = "[\(summary("a", at: 2)),\(summary("b", at: 1))]"
        let model = try model(host)
        await model.refresh(checkHealth: false)
        XCTAssertEqual(model.sessions.map(\.id), ["a", "b"])

        let asked = expectation(description: "summaries asked")
        host.onSummaries = { asked.fulfill() }
        host.holdSummaries = "[\(summary("b", at: 3))]"
        model.handle(changed(["b"]))
        await fulfillment(of: [asked], timeout: 5)

        host.list = "[\(summary("b", at: 5)),\(summary("c", at: 4)),\(summary("a", at: 2))]"
        await model.refresh(checkHealth: false)
        host.releaseSummaries()
        try await waitForNextPatch(host, model, asking: "c", answer: "[\(summary("c", at: 4))]")
        XCTAssertEqual(model.sessions.map(\.id), ["b", "c", "a"])
        XCTAssertEqual(model.sessions.first?.lastActiveMs, 5)
    }

    /// A patch answered after a newer Live state keeps that state: the Host reports a change only once.
    func testLiveStateReportedWhileAPatchWaitsIsKept() async throws {
        let host = PatchStubHost.State()
        host.list = "[\(summary("a", at: 2)),\(summary("b", at: 1))]"
        let model = try model(host)
        await model.refresh(checkHealth: false)

        let asked = expectation(description: "summaries asked")
        host.onSummaries = { asked.fulfill() }
        host.holdSummaries = "[\(summary("a", at: 3, live: "waiting"))]"
        model.handle(changed(["a"]))
        await fulfillment(of: [asked], timeout: 5)
        model.handle(.liveChanged(LiveChanged(live: [LiveEntry(sessionId: "a", state: LiveState(status: .busy))])))

        host.releaseSummaries()
        try await waitForNextPatch(host, model, asking: "b", answer: "[\(summary("b", at: 1))]")
        XCTAssertEqual(model.sessions.first?.lastActiveMs, 3)
        XCTAssertEqual(model.sessions.first?.live?.status, .busy)
    }

    /// A read begun after the last Live report keeps the states it brings: they are newer.
    func testLiveStateReadAfterTheLastReportIsKept() async throws {
        let host = PatchStubHost.State()
        host.list = "[\(summary("a", at: 2))]"
        let model = try model(host)
        await model.refresh(checkHealth: false)
        model.handle(.liveChanged(LiveChanged(live: [LiveEntry(sessionId: "a", state: LiveState(status: .waiting))])))
        XCTAssertEqual(model.sessions.first?.live?.status, .waiting)

        host.list = "[\(summary("a", at: 3, live: "busy"))]"
        await model.refresh(checkHealth: false)
        XCTAssertEqual(model.sessions.first?.live?.status, .busy)
    }

    /// Patches go one at a time: once the next one is asked for, the one before it is in (or dropped).
    private func waitForNextPatch(
        _ host: PatchStubHost.State, _ model: HostModel, asking id: String, answer: String
    ) async throws {
        let next = expectation(description: "next patch asked")
        host.lock.withLock {
            host.holdSummaries = nil
            host.summaries = answer
            host.onSummaries = { next.fulfill() }
        }
        model.handle(changed([id]))
        await fulfillment(of: [next], timeout: 5)
    }

    /// A Host without the method gets whole lists until it says hello again.
    func testHostWithoutTheMethodGetsWholeLists() async throws {
        let host = PatchStubHost.State()
        host.list = "[\(summary("a", at: 2))]"
        host.summariesError = true
        let model = try model(host)
        await model.refresh(checkHealth: false)
        let reads = host.listReads

        model.handle(changed(["b"]))
        host.list = "[\(summary("b", at: 3)),\(summary("a", at: 2))]"
        try await waitUntil { model.sessions.count == 2 }
        XCTAssertEqual(host.summaryCalls, 1)
        XCTAssertEqual(host.listReads, reads + 1)

        model.handle(changed(["a"]))
        try await waitUntil { host.listReads == reads + 2 }
        XCTAssertEqual(host.summaryCalls, 1)
    }

    private func waitUntil(_ ok: () -> Bool) async throws {
        for _ in 0..<50 where !ok() { try await Task.sleep(for: .milliseconds(100)) }
        XCTAssertTrue(ok())
    }
}

/// A Host on `URLProtocol`; a held summaries answer is sent later on the loading thread's run loop.
private final class PatchStubHost: URLProtocol, @unchecked Sendable {
    nonisolated(unsafe) static var current: PatchStubHost.State?

    final class State: @unchecked Sendable {
        let lock = NSLock()
        var list = "[]"
        var holdSummaries: String?
        var summaries = "[]"
        var summariesError = false
        var onSummaries: (@Sendable () -> Void)?
        var listReads = 0
        var summaryCalls = 0
        var held: (() -> Void)?

        func releaseSummaries() {
            let send = lock.withLock { held }
            send?()
        }
    }

    static func makeSession() -> URLSession {
        let config = URLSessionConfiguration.ephemeral
        config.protocolClasses = [PatchStubHost.self]
        return URLSession(configuration: config)
    }

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }

    override func startLoading() {
        guard let state = Self.current else { return }
        let path = request.url?.path ?? ""
        let method = Self.method(of: request)
        var body = #"{"product":"CoDeck","apiVersion":2}"#
        if path == "/v1/rpc" {
            switch method {
            case "list_sessions":
                body = state.lock.withLock {
                    state.listReads += 1
                    return #"{"result":"# + state.list + "}"
                }
            case "get_session_summaries":
                let (hold, answer, failing, notify) = state.lock.withLock {
                    state.summaryCalls += 1
                    return (state.holdSummaries, state.summaries, state.summariesError, state.onSummaries)
                }
                body = #"{"result":"# + answer + "}"
                if failing {
                    body = #"{"error":{"code":"invalid","message":"unknown method"}}"#
                } else if let hold {
                    let loop = CFRunLoopGetCurrent()
                    state.lock.withLock {
                        state.held = { [self] in
                            CFRunLoopPerformBlock(loop, CFRunLoopMode.commonModes.rawValue) {
                                self.respond(#"{"result":"# + hold + "}")
                            }
                            CFRunLoopWakeUp(loop)
                        }
                    }
                    // Asked once the answer can be released.
                    notify?()
                    return
                }
                notify?()
            default:
                body = #"{"result":[]}"#
            }
        }
        respond(body)
    }

    private func respond(_ body: String) {
        let response = HTTPURLResponse(url: request.url!, statusCode: 200, httpVersion: "HTTP/1.1", headerFields: ["Content-Type": "application/json"])!
        client?.urlProtocol(self, didReceive: response, cacheStoragePolicy: .notAllowed)
        client?.urlProtocol(self, didLoad: Data(body.utf8))
        client?.urlProtocolDidFinishLoading(self)
    }

    override func stopLoading() {}

    private static func method(of request: URLRequest) -> String? {
        var data = request.httpBody
        if data == nil, let stream = request.httpBodyStream {
            stream.open()
            defer { stream.close() }
            var out = Data()
            var buf = [UInt8](repeating: 0, count: 4096)
            while stream.hasBytesAvailable {
                let n = stream.read(&buf, maxLength: buf.count)
                if n <= 0 { break }
                out.append(buf, count: n)
            }
            data = out
        }
        guard let data, let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return nil }
        return json["method"] as? String
    }
}

private final class PatchMemoryKeychain: KeychainStoring, @unchecked Sendable {
    private let lock = NSLock()
    private var storage: [String: String] = [:]

    func read(service: String, account: String) -> String? { lock.withLock { storage["\(service):\(account)"] } }
    func write(_ value: String, service: String, account: String) throws { lock.withLock { storage["\(service):\(account)"] = value } }
    func delete(service: String, account: String) { lock.withLock { _ = storage.removeValue(forKey: "\(service):\(account)") } }
}
