import XCTest
@testable import CoDeck

/// The `agents` message of the Transcript page (web/src/features/subagent-panel/nativeAgents.ts).
final class LiveAgentTests: XCTestCase {
    private func row(_ over: [String: Any] = [:]) -> [String: Any] {
        [
            "key": "haa:w1", "kind": "haa", "name": "alpha", "state": "运行中", "tone": "running", "active": true,
            "since": 1_000_000, "working": true, "task": "修复限流边界", "doing": NSNull(), "model": "gpt-6.2-sol",
            "ctx": 37, "tokens": "18.4K", "stack": ["haa:cx1"], "title": "haa Worker · alpha", "taskId": NSNull(),
        ].merging(over) { $1 }
    }

    func testDecodesWhatThePagePosts() throws {
        let list = try XCTUnwrap(LiveAgent.decode([row(), row(["key": "run:a1", "kind": "subagent", "stack": NSNull(), "ctx": NSNull()])]))
        XCTAssertEqual(list.map(\.kind), [.haa, .subagent])
        XCTAssertEqual(list[0].stack, ["haa:cx1"])
        XCTAssertEqual(list[0].ctx, 37)
        XCTAssertNil(list[1].stack)
        XCTAssertEqual(LiveAgent.decode([Any]()), [])
        XCTAssertNil(LiveAgent.decode(nil))
        XCTAssertNil(LiveAgent.decode([row(["kind": "robot"])]))
    }

    func testTimeRunsWhileItWorksAndCountsBackOnceItStopped() throws {
        let now = Date(timeIntervalSince1970: 1000 + 364)
        let list = try XCTUnwrap(LiveAgent.decode([row(), row(["working": false]), row(["since": NSNull()])]))
        XCTAssertEqual(list.map { $0.time(at: now) }, ["6 分 04 秒", "6 分钟前", nil])
    }

    func testCountsEachKind() throws {
        let list = try XCTUnwrap(LiveAgent.decode([
            row(), row(["key": "2", "active": false]), row(["key": "3", "kind": "subagent"]),
        ]))
        XCTAssertEqual(LiveAgent.counts(list), "haa 1/2 · Subagent 1/1")
        XCTAssertEqual(LiveAgent.counts([list[2]]), "Subagent 1/1")
    }
}
