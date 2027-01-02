import XCTest
@testable import CoDeck

/// JSON shaped like web/src/ipc/bindings.ts (serde camelCase), including fields the app ignores.
final class DecodingTests: XCTestCase {
    private let sessionJSON = """
    {
      "id": "7c1e", "projectId": "p1", "title": "修复侧栏滚动", "titleSource": "ai",
      "createdMs": 1762650000000, "lastActiveMs": 1762653600000, "lastPromptMs": 1762653000000,
      "messageCount": 42, "toolCallCount": 10, "subagentCount": 1,
      "tokens": {"input": 1, "output": 2, "cacheRead": 3, "cacheCreation": 4},
      "cost": 0.12, "unpricedMessages": 0, "gitBranch": null,
      "live": {"status": "waiting", "rawStatus": "waiting", "waitingFor": "permission prompt", "pid": 123},
      "forkOrigin": null, "primaryModel": "claude-opus-5-5", "editedProjectIds": ["p1"]
    }
    """

    func testSessionSummary() throws {
        let s = try JSONDecoder().decode(SessionSummary.self, from: Data(sessionJSON.utf8))
        XCTAssertEqual(s.id, "7c1e")
        XCTAssertEqual(s.title, "修复侧栏滚动")
        XCTAssertEqual(s.messageCount, 42)
        XCTAssertNil(s.gitBranch)
        XCTAssertEqual(s.live?.status, .waiting)
        XCTAssertEqual(s.live?.waitingFor, "permission prompt")
        XCTAssertEqual(s.lastActive, Date(timeIntervalSince1970: 1_762_653_600))
        XCTAssertEqual(s.cost, 0.12)
        XCTAssertEqual(s.tokens?.cacheCreation, 4)
    }

    func testProjectGroupsFollowTheSidebar() {
        let project = { (id: String, path: String) in
            ProjectSummary(id: id, path: path, displayName: (path as NSString).lastPathComponent)
        }
        let projects = Dictionary(uniqueKeysWithValues: [
            project("a", "/w/joy/codeck"), project("b", "/w/infra"), project("c", "/w/infra/sub"), project("t", "/tmp/x"),
        ].map { ($0.id, $0) })
        let session = { (id: String, project: String, at: Double) in
            SessionSummary(id: id, projectId: project, title: id, createdMs: 0, lastActiveMs: at, messageCount: 1)
        }
        let sessions = [session("1", "t", 9), session("2", "b", 5), session("3", "a", 7), session("4", "a", 3), session("5", "c", 8)]
        let names = { (sidebar: [SidebarProject]?) in
            ProjectGroup.list(sessions: sessions, projects: projects, sidebar: sidebar).map { "\($0.name) \($0.count)" }
        }
        XCTAssertEqual(names([.init(path: "/w/joy", nest: true), .init(path: "/w/infra", nest: false)]), ["codeck 2", "infra 1"])
        XCTAssertEqual(names(nil), ["x 1", "sub 1", "codeck 2", "infra 1"])
    }

    func testAttentionEvent() throws {
        let text = #"{"event": "attention-event", "payload": {"done": ["s1", "s2"]}}"#
        guard case .attention(let done) = try HostEvent.decode(Data(text.utf8)) else { return XCTFail() }
        XCTAssertEqual(done, ["s1", "s2"])
    }

    func testRPCEnvelopeWithSessionList() throws {
        let body = Data(#"{"result": [\#(sessionJSON)]}"#.utf8)
        let list: [SessionSummary] = try HostClient.decodeRPC(body, status: 200)
        XCTAssertEqual(list.map(\.id), ["7c1e"])
    }

    func testRPCErrorWithStatus200() throws {
        // The Host sends errors with HTTP 200.
        let body = Data(#"{"error": {"code": "invalidQuery", "message": "没有这个连接，或 ccrpc 已退出"}}"#.utf8)
        XCTAssertThrowsError(try HostClient.decodeRPC(body, status: 200) as String) {
            XCTAssertEqual($0 as? HostError, .host(code: "invalidQuery", message: "没有这个连接，或 ccrpc 已退出"))
        }
        // A result with a null error is a result.
        let ok: String = try HostClient.decodeRPC(Data(#"{"result": "c1", "error": null}"#.utf8), status: 200)
        XCTAssertEqual(ok, "c1")
    }

    func testRPCErrorCarriesMessage() {
        let body = Data(#"{"error": {"code": "notFound", "message": "找不到这个 Session。"}}"#.utf8)
        XCTAssertThrowsError(try HostClient.decodeRPC(body, status: 404) as [SessionSummary]) {
            XCTAssertEqual($0 as? HostError, .host(code: "notFound", message: "找不到这个 Session。"))
            XCTAssertEqual(($0 as? HostError)?.errorDescription, "找不到这个 Session。")
        }
        XCTAssertThrowsError(try HostClient.decodeRPC(Data("oops".utf8), status: 500) as [SessionSummary]) {
            XCTAssertEqual($0 as? HostError, .badResponse)
        }
    }

    func testProjectSummary() throws {
        let json = """
        [{"id": "p1", "path": "/Users/a/codeck", "displayName": "codeck", "missing": false,
          "sessionCount": 12, "lastActiveMs": 1762653600000}]
        """
        let p = try JSONDecoder().decode([ProjectSummary].self, from: Data(json.utf8))
        XCTAssertEqual(p.first?.displayName, "codeck")
        XCTAssertEqual(p.first?.sessionCount, 12)
    }

    func testEvents() throws {
        let live = #"{"event": "live-changed-event", "payload": {"live": [{"sessionId": "a", "state": {"status": "busy", "rawStatus": null, "waitingFor": null, "pid": null}}, {"sessionId": "b", "state": {"status": "somethingNew", "rawStatus": "x", "waitingFor": null, "pid": 1}}]}}"#
        guard case .liveChanged(let snapshot) = try HostEvent.decode(Data(live.utf8)) else { return XCTFail() }
        XCTAssertEqual(snapshot.live.map(\.state.status), [.busy, .unknown])

        let changed = #"{"event": "sessions-changed-event", "payload": {"changed": ["a"], "removed": [], "projectsChanged": true}}"#
        guard case .sessionsChanged(let c) = try HostEvent.decode(Data(changed.utf8)) else { return XCTFail() }
        XCTAssertEqual(c.changed, ["a"])
        XCTAssertTrue(c.projectsChanged)

        guard case .hello(2) = try HostEvent.decode(Data(#"{"event": "hello", "payload": {"apiVersion": 2}}"#.utf8)) else {
            return XCTFail()
        }
        guard case .pricesChanged = try HostEvent.decode(Data(#"{"event": "prices-changed-event", "payload": null}"#.utf8)) else {
            return XCTFail()
        }
        let workerFiles = #"{"event": "worker-files-changed-event", "payload": {"sessionIds": ["w1", "w2"]}}"#
        guard case .workerFilesChanged(let workerIds) = try HostEvent.decode(Data(workerFiles.utf8)) else {
            return XCTFail()
        }
        XCTAssertEqual(workerIds, ["w1", "w2"])
        let haaWorkers = #"{"event": "haa-workers-event", "payload": {"workers": "[{\"id\":\"w1\"}]"}}"#
        guard case .haaWorkers = try HostEvent.decode(Data(haaWorkers.utf8)) else {
            return XCTFail()
        }
        guard case .other("connect-state") = try HostEvent.decode(Data(#"{"event": "connect-state", "payload": {}}"#.utf8)) else {
            return XCTFail()
        }
    }

    func testSessionQueryEncodesExplicitNulls() throws {
        let data = try JSONEncoder().encode(SessionQuery.all)
        let obj = try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(obj["projectIds"] as? [String], [])
        XCTAssertEqual(obj["sort"] as? String, "lastActive")
        XCTAssertEqual(obj["descending"] as? Bool, true)
        XCTAssertTrue(obj["timeRange"] is NSNull)
        XCTAssertTrue(obj["drill"] is NSNull)
    }

    func testHealthVersionCheck() throws {
        XCTAssertEqual(try HostClient.validateHealth(Data(#"{"product":"CoDeck","apiVersion":2,"version":"0.9.0"}"#.utf8)).version, "0.9.0")
        XCTAssertThrowsError(try HostClient.validateHealth(Data(#"{"product":"CoDeck","apiVersion":3,"version":"1.0.0"}"#.utf8))) {
            XCTAssertEqual($0 as? HostError, .versionMismatch(host: 3))
        }
        XCTAssertThrowsError(try HostClient.validateHealth(Data(#"{"product":"Other","apiVersion":2}"#.utf8))) {
            XCTAssertEqual($0 as? HostError, .notCoDeck)
        }
        XCTAssertThrowsError(try HostClient.validateHealth(Data("<html>".utf8))) {
            XCTAssertEqual($0 as? HostError, .notCoDeck)
        }
    }
}
