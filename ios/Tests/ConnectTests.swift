import XCTest
@testable import CoDeck

/// ConnState as the Host sends it (connect-wire-contract): camelCase outside, ccrpc's snake_case inside.
final class ConnStateDecodingTests: XCTestCase {
    static let stateJSON = """
    {
      "conn": "c1", "holderId": "h1", "sessionId": "s1", "cwd": "/repo", "claudeVersion": "2.1.0",
      "ready": true, "state": "waiting", "waiting": {"kind": "permission", "waiting_for": "permission prompt"},
      "mode": "accept_edits", "model": {"id": "claude-opus-4-7", "name": "Opus 4.7"}, "effort": "xhigh", "contextTokens": 51234,
      "requests": [
        {"type": "permission_request", "request_id": "toolu_1", "tool_use_id": "toolu_1", "tool_name": "Bash",
         "input": {"command": "rm -rf build", "description": "清理"}, "agent_id": null,
         "options": [{"id": "1", "label": "Yes", "meaning": "allow"},
                     {"id": "2", "label": "Yes, and don't ask again for rm commands", "meaning": "allow_always"},
                     {"id": "3", "label": "No", "meaning": "deny"}],
         "layout_source": "builtin"},
        {"type": "question", "request_id": "toolu_2", "tool_use_id": "toolu_2", "agent_id": "a1b2c3d4e5f6",
         "questions": [{"question": "用哪个方案？", "header": "方案",
                        "options": [{"label": "A", "description": "快"}, {"label": "B", "preview": "x"}],
                        "multiSelect": false}]},
        {"type": "choice", "request_id": "choice:1", "title": "切换模型？",
         "detail": "about 8% of your 5-hour usage limit", "options": [{"id": "1", "label": "Yes", "meaning": "allow", "description": null},
                     {"id": "2", "label": "No", "meaning": "deny"}],
         "tool_use_id": null, "layout": "model_switch", "layout_source": "builtin"},
        {"type": "dialog", "request_id": "dialog:trust", "waiting_for": "trust", "lines": ["", "Trust this folder?", ""],
         "analyzing": true},
        {"type": "unrecognized", "request_id": "unrecognized:cost", "context": "cost", "lines": ["Total cost: $1"]},
        {"type": "rewind", "request_id": "rw1", "uuid": "u", "text": "hi", "code": {"restores": false, "delta": null, "target": null}, "code_text": "The code will be unchanged.", "warning": null,
         "options": [{"option": "conversation", "label": "Restore conversation"}, {"option": "both", "label": "Restore code and conversation"},
                     {"option": "summarize", "label": "Summarize from here"}]},
        {"type": "teleport", "request_id": "t1"},
        {"type": "permission_request", "request_id": "p7"},
        {"type": "unknown_without_id"}
      ],
      "progress": {"text": "Thinking… (12s)", "verb": "Thinking", "elapsed_s": 12, "tokens": null},
      "queue": [{"id": "q1", "kind": "typed", "from": null, "text": "先这样", "editable": true, "images": []},
                {"id": "q2", "kind": "session", "from": "api", "text": "\\n迁移完成\\n第二行", "editable": false, "images": null},
                {"kind": "typed", "text": "没有 id", "editable": true}, 3],
      "tasks": [
        {"id": "b1", "kind": "shell", "tool_use_id": "toolu_9", "description": null, "command": "npm run dev", "status": "running"},
        {"id": "m1", "kind": "monitor", "description": "watch", "status": "completed"},
        {"id": "t1", "kind": "agent", "tool_use_id": null, "description": "docs", "status": "running", "idle": true},
        {"kind": "agent"}
      ],
      "lastTurn": {"type": "turn_end", "duration_ms": 1200},
      "startFailed": null, "fatal": null,
      "codeCalls": [{"toolUseId": "toolu_c1", "name": "Read", "input": {"file_path": "w.txt"}, "code": "read('w.txt')",
                     "end": {"isError": false, "response": {"lines": 12}}}],
      "pendingTexts": [{"messageId": "m1", "text": "Plan:\\n"}],
      "procExit": null, "sessionExited": false,
      "notices": [{"id": 1, "text": "分析完成"}],
      "feedbackDraft": null, "somethingNew": {"x": 1}
    }
    """

    func testDecodesEveryRequestType() throws {
        let c = try JSONDecoder().decode(ConnState.self, from: Data(Self.stateJSON.utf8))
        XCTAssertEqual(c.conn, "c1")
        XCTAssertEqual(c.state, .waiting)
        XCTAssertEqual(c.waiting?.waitingFor, "permission prompt")
        XCTAssertEqual(c.effort, "xhigh")
        XCTAssertTrue(c.canCommand)
        XCTAssertEqual(c.requests.count, 8)

        XCTAssertEqual(c.model, .init(id: "claude-opus-4-7", name: "Opus 4.7"))
        guard case .permission(let p) = c.requests[0] else { return XCTFail("permission") }
        XCTAssertEqual(p.toolName, "Bash")
        XCTAssertEqual(p.options?.map(\.id), ["1", "2", "3"])
        XCTAssertEqual(p.toolUseId, "toolu_1")
        XCTAssertEqual(p.allowAlways?.label, "Yes, and don't ask again for rm commands")
        XCTAssertEqual(ConnectWords.inputBlocks(tool: p.toolName, p.input), [
            InputBlock(kind: .code, text: "rm -rf build"),
            InputBlock(kind: .note, text: "清理"),
        ])

        guard case .question(let q) = c.requests[1] else { return XCTFail("question") }
        XCTAssertEqual(q.agentId, "a1b2c3d4e5f6")
        XCTAssertEqual(q.questions.first?.header, "方案")
        XCTAssertEqual(q.questions.first?.options.map(\.label), ["A", "B"])
        XCTAssertEqual(q.questions.first?.multiSelect, false)

        guard case .choice(let ch) = c.requests[2] else { return XCTFail("choice") }
        XCTAssertEqual(ch.title, "切换模型？")
        XCTAssertEqual(ch.detail, "about 8% of your 5-hour usage limit")
        XCTAssertEqual(ch.options.map(\.label), ["Yes", "No"])
        XCTAssertEqual(ch.options.map(\.id), ["1", "2"])

        guard case .screen(let d) = c.requests[3] else { return XCTFail("dialog") }
        XCTAssertEqual(d.type, "dialog")
        XCTAssertEqual(d.context, "trust")
        XCTAssertTrue(d.analyzing)
        guard case .screen(let u) = c.requests[4] else { return XCTFail("unrecognized") }
        XCTAssertEqual(u.context, "cost")
        XCTAssertEqual(u.lines, ["Total cost: $1"])
        XCTAssertFalse(u.analyzing)

        let btw = try JSONDecoder().decode(ConnRequest.self, from: Data(#"{"type":"btw","request_id":"btw","question":"q","answering":false,"text":"a"}"#.utf8))
        guard case .btw(let b) = btw else { return XCTFail("btw") }
        XCTAssertEqual(b.question, "q")
        XCTAssertEqual(b.text, "a")

        // The restores this app knows, in the card's order.
        XCTAssertEqual(c.requests[5], .rewind(RewindRequest(
            requestId: "rw1", uuid: "u", text: "hi", code: .init(restores: false), codeText: "The code will be unchanged.",
            options: [.both, .conversation]
        )))
        XCTAssertEqual(c.requests[6], .other(type: "teleport", requestId: "t1"))
        // A known type that does not decode is kept as a card without actions; one without an id is dropped.
        guard case .other("permission_request", "p7") = c.requests[7] else { return XCTFail("malformed permission") }
    }

    func testKeepsWhatDecodesAndDropsTheRest() throws {
        let c = try JSONDecoder().decode(ConnState.self, from: Data(Self.stateJSON.utf8))
        // An item without ccrpc's id is dropped.
        XCTAssertEqual(c.queue.map(\.kind), ["typed", "session"])
        XCTAssertEqual(c.queue.map(\.id), ["q1", "q2"])
        XCTAssertEqual(c.queue.map(\.editable), [true, false])
        XCTAssertEqual(c.queue.map(\.label), ["先这样", "api：迁移完成"])
        XCTAssertEqual(c.queue.map(\.images), [[], nil])
        XCTAssertEqual(c.codeCalls.count, 1)
        XCTAssertEqual(c.codeCalls.first?["toolUseId"], .string("toolu_c1"))
        XCTAssertEqual(c.codeCalls.first?["end"]?["response"]?["lines"], .number(12))
        XCTAssertEqual(c.pendingTexts.first?["text"], .string("Plan:\n"))
        XCTAssertNil(c.startFailed)
        XCTAssertNil(c.fatal)
        XCTAssertEqual(c.tasks.first { $0.id == "t1" }?.toolUseId, nil)
        XCTAssertEqual(c.tasks.map(\.id), ["b1", "m1", "t1"])
        XCTAssertEqual(c.runningTasks.map(\.name), ["npm run dev", "docs"])
        XCTAssertEqual(c.workingTasks.map(\.name), ["npm run dev"])
        XCTAssertEqual(c.progress?.elapsedS, 12)
        XCTAssertEqual(c.notices, [.init(id: 1, text: "分析完成")])
    }

    func testMinimalAndUnknownState() throws {
        let c = try JSONDecoder().decode(ConnState.self, from: Data(#"{"conn": "c9", "state": "hibernating", "ready": "yes"}"#.utf8))
        XCTAssertNil(c.state)
        XCTAssertFalse(c.ready)
        XCTAssertTrue(c.requests.isEmpty)
        XCTAssertTrue(c.isLive)
        XCTAssertFalse(c.canCommand)
        // Nothing of a start's failure, and nothing that ran as code.
        XCTAssertNil(c.fork)
        XCTAssertNil(c.model)
        XCTAssertNil(c.startFailed)
        XCTAssertNil(c.fatal)
        XCTAssertEqual(c.codeCalls, [])
        XCTAssertEqual(c.pendingTexts, [])
        XCTAssertFalse(c.disconnected)
    }

    /// `start_failed` is ccrpc's `{code, message}` as it wrote it.
    func testStartFailedCarriesItsCode() throws {
        let json = #"{"conn": "c1", "startFailed": {"code": "untrusted", "message": "没有信任这个目录"}}"#
        let c = try JSONDecoder().decode(ConnState.self, from: Data(json.utf8))
        XCTAssertEqual(c.startFailed, .init(code: "untrusted", message: "没有信任这个目录"))
    }

    func testForkAndDisconnected() throws {
        let okJSON = #"{"conn": "c2", "disconnected": true, "fork": {"type": "fork", "session_id": "s9", "origin": "s1", "text": null, "title": "拆分 (Fork)", "title_error": "rename failed"}}"#
        let ok = try JSONDecoder().decode(ConnState.self, from: Data(okJSON.utf8))
        XCTAssertTrue(ok.disconnected)
        XCTAssertEqual(ok.fork, .init(sessionId: "s9", titleError: "rename failed"))
        let failedJSON = #"{"conn": "c3", "fork": {"type": "fork", "error": {"code": "bad_prompt", "message": "没有这个提示词"}}}"#
        let failed = try JSONDecoder().decode(ConnState.self, from: Data(failedJSON.utf8))
        XCTAssertEqual(failed.fork?.error?.message, "没有这个提示词")
        XCTAssertNil(failed.fork?.sessionId)
    }

    func testConnectEvents() throws {
        let state = try HostEvent.decode(Data(#"{"event": "connect-state-event", "payload": \#(Self.stateJSON)}"#.utf8))
        guard case .connectState(let c) = state else { return XCTFail("state") }
        XCTAssertEqual(c.sessionId, "s1")

        let removed = try HostEvent.decode(Data(#"{"event": "connect-removed-event", "payload": {"conn": "c1"}}"#.utf8))
        guard case .connectRemoved("c1") = removed else { return XCTFail("removed") }

        let ended = try HostEvent.decode(Data(#"{"event": "ccrpc-ls-ended-event", "payload": {"message": "ccrpc ls 退出了"}}"#.utf8))
        guard case .ccrpcLsEnded("ccrpc ls 退出了") = ended else { return XCTFail("ls ended") }

        let ls = try HostEvent.decode(Data(#"{"event": "ccrpc-ls-event", "payload": {"ls": "[{\"holder_id\":\"h1\",\"session_id\":\"s1\",\"plugin\":true}]"}}"#.utf8))
        guard case .ccrpcLs(let text) = ls else { return XCTFail("ls") }
        XCTAssertEqual(LsEntry.parseList(text), [LsEntry(holderId: "h1", sessionId: "s1", plugin: true)])
    }

    func testCommandResponse() throws {
        let ok = try HostClient.decodeRPC(
            Data(#"{"result": {"type": "response", "command": "prompt", "success": true, "data": {"uuid": "u1"}}}"#.utf8),
            status: 200
        ) as CommandResponse
        XCTAssertTrue(ok.success)
        XCTAssertEqual(ok.data?["uuid"], "u1")
        let refused = try HostClient.decodeRPC(
            Data(#"{"result": {"type": "response", "command": "exit", "success": false, "error": {"code": "tasks_running", "message": "Background work is running"}}}"#.utf8),
            status: 200
        ) as CommandResponse
        XCTAssertEqual(refused.error?.code, "tasks_running")
        XCTAssertEqual(refused.errorText, "Background work is running")
    }

    func testCommandEncoding() throws {
        let cmd: JSONValue = ["type": "prompt", "parts": [["text": "看图"], ["image": "/tmp/a.jpg"]], "n": 2]
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let text = String(decoding: try encoder.encode(cmd), as: UTF8.self)
        XCTAssertEqual(text, #"{"n":2,"parts":[{"text":"看图"},{"image":"\/tmp\/a.jpg"}],"type":"prompt"}"#)
    }
}

/// Mirrors web/src/features/connect/rewind/rewind.test.ts, plus what the Transcript page is told.
@MainActor
final class RewindTests: XCTestCase {
    func testOnlyTheKnownOverwriteWarningIsTranslated() {
        let original = "Restored files go back whole, losing later changes by anyone. Bash changes to other files are not undone."
        let translated = "恢复的文件整份覆盖，之后的改动都会丢失；Bash 对其他文件的改动不会撤销。"
        XCTAssertEqual(RewindWords.warning(original), translated)
        XCTAssertEqual(RewindWords.warning(original + "\n\nMore detail."), translated + "\n\nMore detail.")
        XCTAssertEqual(RewindWords.warning("Unknown notice."), "Unknown notice.")
    }

    func testCodeLineSaysWhatTheConfirmPageSays() {
        XCTAssertEqual(RewindWords.codeLine(nil, nil), "这条提示词及之后的对话会被移除")
        XCTAssertEqual(RewindWords.codeLine(.init(restores: false), "x"), "这条提示词及之后的对话会被移除；代码不变")
        XCTAssertEqual(
            RewindWords.codeLine(.init(restores: true, delta: "+2 -1", target: "w.txt, a/b.rs"), "x"),
            "这条提示词及之后的对话会被移除；代码会恢复：w.txt, a/b.rs（+2 −1）"
        )
        XCTAssertEqual(RewindWords.codeLine(.init(restores: true, delta: "-1", target: "w.txt"), nil).hasSuffix("（−1）"), true)
        XCTAssertEqual(RewindWords.codeLine(.init(restores: true), nil), "这条提示词及之后的对话会被移除；代码会恢复")
        XCTAssertEqual(RewindWords.codeLine(nil, "Something else."), "Something else.")
    }

    func testThePageOffersRewindOnlyOnAConnectAndForkOnlyWhenItCanStart() {
        var c = ConnState(conn: "c1")
        c.sessionId = "s1"
        c.ready = true
        c.state = .busy
        let off = PageConnect.of(nil, rewinding: nil, rewound: nil, fork: .disabled("目录 /w 已不存在"), forking: false)
        XCTAssertEqual(off, PageConnect())
        let busy = PageConnect.of(c, rewinding: nil, rewound: nil, fork: .enabled, forking: true)
        XCTAssertEqual(busy, PageConnect(connected: true, idle: false, canFork: true, forking: true, tasks: [], busy: true))
        c.state = .idle
        let idle = PageConnect.of(
            c, rewinding: "u2", rewound: Rewound(sessionId: "s1", uuid: "u1", withCode: true), fork: .hidden, forking: false
        )
        XCTAssertEqual(idle, PageConnect(connected: true, idle: true, rewinding: "u2", rewound: .init(uuid: "u1", withCode: true), tasks: []))
        // As the page reads it: what is not there is left out.
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        XCTAssertEqual(
            String(decoding: try! encoder.encode(busy), as: UTF8.self),
            #"{"busy":true,"canFork":true,"codeCalls":[],"connected":true,"forking":true,"idle":false,"pendingTexts":[],"showHidden":false,"tasks":[],"unindexed":false}"#
        )
        // Working: what it is doing, for the progress line at the end of the conversation (the verb when no text).
        c.state = .busy
        c.progress = ConnState.Progress(text: "运行 pnpm test", verb: "Running", elapsedS: 3, tokens: nil)
        XCTAssertEqual(PageConnect.of(c, rewinding: nil, rewound: nil, fork: .hidden, forking: false).progress, "运行 pnpm test")
        c.progress = ConnState.Progress(text: nil, verb: "Thinking", elapsedS: nil, tokens: nil)
        XCTAssertEqual(PageConnect.of(c, rewinding: nil, rewound: nil, fork: .hidden, forking: false).progress, "Thinking")
        c.progress = nil
        c.state = .idle
        // Code Mode's running calls go with it, as the Host folded them.
        c.codeCalls = [["toolUseId": "toolu_c1", "name": "Read", "code": "read('w.txt')", "end": nil]]
        let running = PageConnect.of(c, rewinding: nil, rewound: nil, fork: .hidden, forking: false)
        XCTAssertEqual(running.codeCalls.count, 1)
        XCTAssertEqual(running.codeCalls.first?["code"], .string("read('w.txt')"))
        XCTAssertEqual(
            String(decoding: try! encoder.encode(running), as: UTF8.self).contains(#""codeCalls":[{"#),
            true
        )
        // And the text shown before the transcript had it.
        c.pendingTexts = [["messageId": "m1", "text": "Plan:\n"]]
        let shown = PageConnect.of(c, rewinding: nil, rewound: nil, fork: .hidden, forking: false)
        XCTAssertEqual(shown.pendingTexts.first?["text"], .string("Plan:\n"))
        // And ccrpc's tasks, by its names.
        let task = Data(#"{"id":"t1","kind":"agent","tool_use_id":"toolu_1","status":"running","idle":true,"agent_id":"a1"}"#.utf8)
        c.tasks = [try! JSONDecoder().decode(ConnTask.self, from: task)]
        let listed = PageConnect.of(c, rewinding: nil, rewound: nil, fork: .hidden, forking: false)
        XCTAssertTrue(String(decoding: try! encoder.encode(listed), as: UTF8.self)
            .contains(#""tasks":[{"agent_id":"a1","id":"t1","idle":true,"kind":"agent","status":"running","tool_use_id":"toolu_1"}]"#))
    }

    func testAutoConnectOnlyWhatCanBeConnectedAndIsNot() {
        let ls = { (plugin: Bool) in #"[{"holder_id":"h1","session_id":"s1","plugin":\#(plugin)}]"# }
        let store = ConnectStore()
        XCTAssertNil(store.autoHolder(for: "s1"), "not in clay")
        store.applyLs(ls(false))
        XCTAssertNil(store.autoHolder(for: "s1"), "without the plugin")
        store.applyLs(ls(true))
        XCTAssertEqual(store.autoHolder(for: "s1"), "h1")
        store.errors["s1"] = "连接失败"
        XCTAssertNil(store.autoHolder(for: "s1"))
        store.errors["s1"] = nil
        var c = ConnState(conn: "c1")
        c.holderId = "h1"
        store.apply(c)
        XCTAssertNil(store.autoHolder(for: "s1"), "connected already")
    }

    func testAPromptSentIsKeptUntilThePageShowsIt() {
        let store = ConnectStore()
        let c = ConnState(conn: "c1")
        let answer = { (data: JSONValue) in CommandResponse(command: "prompt", success: true, data: data, error: nil) }
        store.sentPrompts["c1"] = SentPrompt()
        store.promptAnswered(c, answer(["delivered_as": "prompt", "uuid": "u1"]))
        XCTAssertEqual(store.sentPrompts["c1"], SentPrompt(uuid: "u1"))
        store.promptShown("u0")
        XCTAssertEqual(store.sentPrompts["c1"], SentPrompt(uuid: "u1"))
        store.promptShown("u1")
        XCTAssertNil(store.sentPrompts["c1"])
        // Into Claude Code's queue, or not sent at all: nothing comes into the transcript now.
        store.sentPrompts["c1"] = SentPrompt()
        store.promptAnswered(c, answer(["delivered_as": "queued", "uuid": "u2"]))
        XCTAssertNil(store.sentPrompts["c1"])
        store.sentPrompts["c1"] = SentPrompt()
        store.promptAnswered(c, .failed("连不上 Host"))
        XCTAssertNil(store.sentPrompts["c1"])
    }

    func testTheRewoundMarkEndsWithItsSessionOrConnect() {
        let store = ConnectStore()
        var c = ConnState(conn: "c1")
        c.sessionId = "s1"
        c.ready = true
        store.apply(c)
        store.rewounds["c1"] = Rewound(sessionId: "s1", uuid: "u1", withCode: false)
        XCTAssertEqual(store.rewound(of: c)?.uuid, "u1")
        // `/clear` took the Connect to another Session.
        var moved = c
        moved.sessionId = "s2"
        XCTAssertNil(store.rewound(of: moved))
        var ended = c
        ended.sessionExited = true
        XCTAssertNil(store.rewound(of: ended))
        store.ending.insert("c1")
        store.remove(conn: "c1")
        XCTAssertNil(store.rewounds["c1"])
    }

    func testAResumeOnItsWayTakesNoRewind() {
        let store = ConnectStore()
        var c = ConnState(conn: "c1")
        c.sessionId = "s1"
        c.ready = true
        store.apply(c)
        XCTAssertEqual(store.liveConn(for: "s1")?.conn, "c1")
        store.pendingStarts.insert(.resume(sessionId: "s1"))
        XCTAssertNil(store.liveConn(for: "s1"))
        store.pendingStarts = []
        c.ready = false
        store.apply(c)
        XCTAssertNil(store.liveConn(for: "s1"))
    }

    func testForkArgumentsAreAllThereForTheHost() throws {
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        let whole = ConnectStore.ForkArgs(sessionId: "s1", cwd: "/w", at: nil, restore: nil, title: "T (Fork)")
        XCTAssertEqual(
            String(decoding: try encoder.encode(whole), as: UTF8.self),
            #"{"at":null,"cwd":"\/w","restore":null,"sessionId":"s1","title":"T (Fork)"}"#
        )
        let before = ConnectStore.ForkArgs(sessionId: "s1", cwd: "/w", at: "u2", restore: "both", title: "T (Fork)")
        XCTAssertEqual(
            String(decoding: try encoder.encode(before), as: UTF8.self),
            #"{"at":"u2","cwd":"\/w","restore":"both","sessionId":"s1","title":"T (Fork)"}"#
        )
    }
}

@MainActor
final class ConnectStoreTests: XCTestCase {
    private func state(_ conn: String, session: String?, holder: String? = nil, ready: Bool = true) -> ConnState {
        var c = ConnState(conn: conn)
        c.sessionId = session
        c.holderId = holder
        c.ready = ready
        c.state = .idle
        return c
    }

    func testAppliesStatesAndRemovals() {
        let store = ConnectStore()
        store.apply(state("c1", session: "s1"))
        var busy = state("c1", session: "s1")
        busy.state = .busy
        store.apply(busy)
        XCTAssertEqual(store.conn(for: "s1")?.state, .busy)
        store.remove(conn: "c1")
        XCTAssertNil(store.conn(for: "s1"))
    }

    func testKeepsAConnectThatEndedByItselfButNotOneEndedHere() {
        let store = ConnectStore()
        var crashed = state("c1", session: "s1")
        crashed.procExit = .init(code: 1, stderr: "boom")
        store.apply(crashed)
        store.remove(conn: "c1")
        XCTAssertEqual(store.conn(for: "s1")?.procExit?.code, 1)

        var closed = state("c2", session: "s2")
        store.apply(closed)
        store.ending.insert("c2")
        closed.procExit = .init(code: 0, stderr: "")
        store.apply(closed)
        store.remove(conn: "c2")
        XCTAssertNil(store.conn(for: "s2"))
    }

    func testFindsAConnectBeforeReadyByItsHolder() {
        let store = ConnectStore()
        store.applyLs(#"[{"holder_id": "h1", "session_id": "s1", "plugin": true, "hidden": false, "extra": 1}]"#)
        XCTAssertEqual(store.lsEntry(for: "s1")?.holderId, "h1")
        store.apply(state("c1", session: nil, holder: "h1", ready: false))
        XCTAssertEqual(store.conn(for: "s1")?.conn, "c1")
        XCTAssertTrue(store.holderConnected("h1"))
        XCTAssertNil(store.conn(for: "s2"))
    }

    func testPrefersTheLiveConnectOverOneThatEnded() {
        let store = ConnectStore()
        var ended = state("c1", session: "s1")
        ended.procExit = .init(code: 1, stderr: "boom")
        store.apply(ended)
        XCTAssertEqual(store.conn(for: "s1")?.conn, "c1")
        store.apply(state("c2", session: "s1"))
        XCTAssertEqual(store.conn(for: "s1")?.conn, "c2")
        // A Session that ended (kept to say so) does not hide the new Connect either.
        var exited = state("c2", session: "s1")
        exited.sessionExited = true
        store.apply(exited)
        store.remove(conn: "c2")
        store.apply(state("c3", session: "s1"))
        XCTAssertEqual(store.conn(for: "s1")?.conn, "c3")
    }

    func testADisconnectedConnectGoesWithoutATrace() {
        let store = ConnectStore()
        var c = state("c1", session: "s1")
        c.procExit = .init(code: 0, stderr: "")
        c.disconnected = true
        store.apply(c)
        store.remove(conn: "c1")
        XCTAssertNil(store.conn(for: "s1"))
    }

    func testLsEndedClearsTheListAndSaysWhy() {
        let store = ConnectStore()
        store.applyLs(#"[{"holder_id": "h1", "session_id": "s1", "plugin": true}]"#)
        store.lsEnded("ccrpc ls 退出了")
        XCTAssertNil(store.lsEntry(for: "s1"))
        XCTAssertEqual(store.lsError, "ccrpc ls 退出了")
        store.applyLs(#"[{"holder_id": "h1", "session_id": "s1", "plugin": true}]"#)
        XCTAssertNil(store.lsError)
    }

    func testBadLsTextKeepsTheLastList() {
        let store = ConnectStore()
        store.applyLs(#"[{"holder_id": "h1", "session_id": "s1", "plugin": false}]"#)
        store.applyLs("not json")
        XCTAssertEqual(store.ls.count, 1)
        XCTAssertFalse(store.ls[0].plugin)
    }

    // MARK: Snapshots

    func testAnEventThatCameDuringASnapshotIsNewerThanIt() {
        var ended = state("c5", session: "s5")
        ended.procExit = .init(code: 0, stderr: "")
        var busy = state("c6", session: "s6")
        busy.state = .busy
        let stale = [state("c5", session: "s5"), state("c6", session: "s6"), state("c7", session: "s7")]

        let merged = ConnectStore.merged(
            local: ["c5": ended, "c6": busy], snapshot: stale, touched: ["c5", "c6", "c8"], ending: []
        )
        XCTAssertEqual(merged["c5"]?.procExit?.code, 0, "not brought back as live")
        XCTAssertEqual(merged["c6"]?.state, .busy)
        XCTAssertEqual(merged["c7"]?.sessionId, "s7", "unknown to the events: from the snapshot")
        XCTAssertNil(merged["c8"], "removed by an event while the snapshot was on its way")
    }

    func testAConnectThatEndedByItselfOutlivesASnapshot() {
        var crashed = state("c1", session: "s1")
        crashed.procExit = .init(code: 1, stderr: "boom")
        var closedHere = state("c2", session: "s2")
        closedHere.procExit = .init(code: 0, stderr: "")
        var disconnected = state("c3", session: "s3")
        disconnected.procExit = .init(code: 0, stderr: "")
        disconnected.disconnected = true
        let wentAway = state("c4", session: "s4")

        let merged = ConnectStore.merged(
            local: ["c1": crashed, "c2": closedHere, "c3": disconnected, "c4": wentAway],
            snapshot: [], touched: [], ending: ["c2"]
        )
        XCTAssertEqual(Array(merged.keys), ["c1"])
    }

    // MARK: A page following its Connect

    func testAnOpenPageFollowsItsConnectToTheNewSession() {
        let store = ConnectStore()
        store.pageOpened("s1")
        store.apply(state("c1", session: "s1"))
        store.apply(state("c1", session: "s2"))
        XCTAssertEqual(store.moved, ["s1": "s2"])
        // Until the page takes it: the bar (and what is typed in it) stays.
        XCTAssertEqual(store.conn(for: "s1")?.conn, "c1")
    }

    func testAPageNotOnScreenDoesNotFollow() {
        let store = ConnectStore()
        store.pageOpened("s1")
        store.pageClosed("s1")
        store.apply(state("c1", session: "s1"))
        store.apply(state("c1", session: "s2"))
        XCTAssertTrue(store.moved.isEmpty)
        XCTAssertNil(store.conn(for: "s1"))
    }

    func testAForkSettingUpIsNotAMove() {
        let store = ConnectStore()
        store.pageOpened("origin")
        store.starts["c1"] = .fork(origin: "origin")
        store.apply(state("c1", session: "origin"))
        store.apply(state("c1", session: "forked"))
        XCTAssertTrue(store.moved.isEmpty)
    }

    func testFirstNameOfANewSessionIsNotAMove() {
        let store = ConnectStore()
        store.pageOpened("s1")
        store.apply(state("c1", session: nil))
        store.apply(state("c1", session: "s1"))
        XCTAssertTrue(store.moved.isEmpty)
    }

    func testAResumeBeforeItsNameIsFoundOnItsSession() {
        let store = ConnectStore()
        store.starts["c1"] = .resume(sessionId: "s1")
        store.apply(state("c1", session: nil, ready: false))
        XCTAssertEqual(store.conn(for: "s1")?.conn, "c1")
        XCTAssertNil(store.conn(for: "s2"))
    }

    func testListsMainLineRequestsFirst() throws {
        let store = ConnectStore()
        let c = try JSONDecoder().decode(ConnState.self, from: Data(ConnStateDecodingTests.stateJSON.utf8))
        store.apply(c)
        let ids = store.requests(of: c).map(\.id)
        XCTAssertEqual(ids.last, "toolu_2")
        XCTAssertEqual(ids.first, "toolu_1")
    }
}

/// Mirrors web/src/features/connect/requests/answers.test.ts.
final class AnswersTests: XCTestCase {
    private func q(_ question: String, multi: Bool = false) -> AskQuestion {
        AskQuestion(question: question, multiSelect: multi)
    }

    func testPermissionLabel() {
        let opts = { (allow: String, deny: String) in
            [PermissionRequest.Option(id: "1", label: allow, meaning: "allow"), .init(id: "2", label: deny, meaning: "deny")]
        }
        let builtin = PermissionRequest(requestId: "r", toolUseId: "r", toolName: "Bash", input: nil, options: opts("Yes", "No"), layoutSource: "builtin")
        XCTAssertEqual(Answers.permissionLabel(builtin, meaning: "allow", fallback: "允许"), "允许")
        XCTAssertEqual(Answers.permissionLabel(builtin, meaning: "deny", fallback: "拒绝"), "拒绝")
        let learned = PermissionRequest(requestId: "r", toolUseId: "r", toolName: "Bash", input: nil, options: opts("Yes", "No"), layoutSource: "learned")
        XCTAssertEqual(Answers.permissionLabel(learned, meaning: "allow", fallback: "允许"), "Yes")
        let none = PermissionRequest(requestId: "r", toolUseId: "r", toolName: "Bash", input: nil)
        XCTAssertEqual(Answers.permissionLabel(none, meaning: "allow", fallback: "允许"), "允许")
        let grant = PermissionRequest(
            requestId: "r", toolUseId: "r", toolName: "computer", input: nil,
            options: opts("Allow for this session (4 apps)", "Deny, and tell Claude what to do differently (esc)"),
            layoutSource: "builtin"
        )
        XCTAssertEqual(Answers.permissionLabel(grant, meaning: "allow", fallback: "允许"), "Allow for this session (4 apps)")
        XCTAssertEqual(Answers.permissionLabel(grant, meaning: "deny", fallback: "拒绝"), "拒绝")
        let workflow = PermissionRequest(requestId: "r", toolUseId: "r", toolName: "W", input: nil, options: opts("Yes, run it", "No"), layoutSource: "builtin")
        XCTAssertEqual(Answers.permissionLabel(workflow, meaning: "allow", fallback: "允许"), "允许")
    }

    func testTogglePick() {
        XCTAssertEqual(Answers.togglePick([], "A", multi: false), ["A"])
        XCTAssertEqual(Answers.togglePick(["A"], "B", multi: false), ["B"])
        XCTAssertEqual(Answers.togglePick(["A"], "A", multi: false), [])
        XCTAssertEqual(Answers.togglePick(["A"], "B", multi: true), ["A", "B"])
        XCTAssertEqual(Answers.togglePick(["A", "B", "C"], "B", multi: true), ["A", "C"])
    }

    func testWrittenAnswerWhereOtherIsChosenAndNotBlank() {
        let answers = Answers.questionAnswers(
            [q("a"), q("b"), q("c")],
            picked: [["X"], [], ["Y"]], other: ["", "  写的  ", "   "], useOther: [false, true, true]
        )
        XCTAssertEqual(answers, [["options": ["X"]], ["other": "写的"], ["options": ["Y"]]])
    }

    func testMultiSelectSendsOptionsAndWrittenTogether() {
        let answers = Answers.questionAnswers(
            [q("a", multi: true), q("b", multi: true), q("c", multi: true)],
            picked: [["X", "Y"], [], ["Z"]], other: [" 写的 ", "只有字", "划掉的"], useOther: [true, true, false]
        )
        XCTAssertEqual(answers, [["options": ["X", "Y"], "other": "写的"], ["other": "只有字"], ["options": ["Z"]]])
    }

    func testNotAnsweredIsNull() {
        let answers = Answers.questionAnswers(
            [q("a"), q("b", multi: true), q("c")],
            picked: [[], [], ["X"]], other: ["   ", "划掉的", ""], useOther: [true, false, false]
        )
        XCTAssertEqual(answers, [.null, .null, ["options": ["X"]]])
    }

    func testTextSetAsideDoesNotCount() {
        XCTAssertFalse(Answers.otherChosen(["写的"], [false], 0))
        XCTAssertTrue(Answers.otherChosen(["写的"], [true], 0))
    }

    func testAnswerError() {
        XCTAssertEqual(Answers.error(.failed("x", code: "not_offered")), "这次审批没有“总是允许”选项")
        XCTAssertEqual(Answers.error(.failed("按键超时", code: "timeout")), "作答失败：按键超时")
        XCTAssertEqual(Answers.error(.failed("", code: "timeout")), "作答失败：timeout")
    }

    func testModelFamilyComesFromTheIdOrElseTheName() {
        XCTAssertEqual(ConnectWords.modelFamily(.init(id: "claude-opus-4-7", name: "Opus 4.7")), "opus")
        XCTAssertEqual(ConnectWords.modelFamily(.init(id: "claude-sonnet-4-5-20250929", name: "Sonnet 4.5")), "sonnet")
        // Right after `/model`: only the name, which ccrpc says.
        XCTAssertEqual(ConnectWords.modelFamily(.init(id: nil, name: "Fable 5.1 (1M)")), "fable")
        XCTAssertNil(ConnectWords.modelFamily(nil))
    }

    func testBypassPermissionsHasANameAndTheWarningColorButIsNotOffered() {
        XCTAssertEqual(ConnectWords.modeLabel("bypass"), "跳过审批")
        XCTAssertTrue(ConnectWords.isRiskyMode("bypass"))
        XCTAssertTrue(ConnectWords.isRiskyMode("auto"))
        XCTAssertFalse(ConnectWords.isRiskyMode("accept_edits"))
        // ccrpc's set_mode passes it by: not among the modes to pick.
        XCTAssertFalse(ConnectWords.modes.contains { $0.id == "bypass" })
    }

    func testTaskKindsKeepTheirOrderAndPutANewKindLast() {
        let tasks = ["monitor", "future", "shell", "shell"].enumerated().map { ConnTask(id: "t\($0)", kind: $1, status: "running") }
        XCTAssertEqual(ConnectWords.taskKinds(of: tasks), ["shell", "monitor", "future"])
    }
}

/// Mirrors web/src/features/connect/composer/slash.test.ts.
final class SlashRulesTests: XCTestCase {
    private static func cmd(_ name: String, _ source: String = "builtin", interactive: Bool = false) -> SlashCommand {
        SlashCommand(name: name, source: source, interactive: interactive)
    }

    private let list = [
        cmd("clear"), cmd("compact"), cmd("cost"),
        SlashCommand(name: "changelog", interactive: true, aliases: ["release-notes"], handling: .terminal),
        cmd("release", "project"),
        cmd("kit:review", "plugin"), cmd("review"), cmd("omc:autopilot", "plugin"), cmd("omc:plan", "plugin"),
        cmd("kit:plan", "plugin"), cmd("dir:test", "project"), cmd("model", interactive: true),
    ]

    func testCommandOf() {
        XCTAssertEqual(SlashRules.commandOf("/review the PR", list)?.name, "review")
        XCTAssertEqual(SlashRules.commandOf("/kit:review", list)?.name, "kit:review")
        XCTAssertEqual(SlashRules.commandOf("/autopilot build it", list)?.name, "omc:autopilot")
        XCTAssertNil(SlashRules.commandOf("/plan", list), "two plugins have it")
        XCTAssertNil(SlashRules.commandOf("/kit:autopilot", list))
        XCTAssertNil(SlashRules.commandOf("/auto", list))
        XCTAssertNil(SlashRules.commandOf("/test", list), "only a plugin's goes by its short name")
        XCTAssertNil(SlashRules.commandOf("autopilot", list))
    }

    func testGoingBackToAPromptIsRefusedHere() {
        XCTAssertEqual(SlashRules.refusedHere("/rewind"), "回退请点对话里提示词下方的「回退」")
        XCTAssertEqual(SlashRules.refusedHere("/checkpoint now"), "回退请点对话里提示词下方的「回退」")
        XCTAssertNil(SlashRules.refusedHere("/rewinder"))
        XCTAssertNil(SlashRules.refusedHere("rewind"))
    }

    /// ccrpc runs a slash command itself now: a built-in one goes as a plain `prompt`, idle or busy.
    @MainActor
    func testABuiltInCommandGoesAsAPrompt() {
        for type in ["prompt", "steer"] {
            let cmd = Composer.command(type: type, text: "/cost", paths: [])
            XCTAssertEqual(cmd["type"], .string("prompt"))
            XCTAssertEqual(cmd["if_busy"], .string("steer"))
            XCTAssertEqual(cmd["text"], .string("/cost"))
            XCTAssertNil(cmd["parts"])
        }
        let withImage = Composer.command(type: "prompt", text: "/cost", paths: ["/i/1.jpg"])
        guard case .array(let parts)? = withImage["parts"] else { return XCTFail("parts") }
        XCTAssertEqual(parts.count, 2)
        XCTAssertEqual(parts[0]["text"], .string("/cost"))
        XCTAssertEqual(parts[1]["image"], .string("/i/1.jpg"))
    }

    func testAnOlderHostKeepsTheOldRules() {
        XCTAssertEqual(SlashRules.decide("/model opus", list, busy: true), .blocked("/model 会在终端里打开界面，等空闲时再发"))
        XCTAssertEqual(SlashRules.decide("/model opus", list, busy: false), .send)
        XCTAssertEqual(SlashRules.decide("/compact", list, busy: true), .send)
        XCTAssertEqual(SlashRules.decide("/model", nil, busy: true), .send)
        XCTAssertEqual(SlashRules.decide("继续", list, busy: true), .send)
        let old = [Self.cmd("rewind"), Self.cmd("checkpoint")]
        XCTAssertEqual(SlashRules.decide("/rewind", old, busy: false), .blocked("回退请点对话里提示词下方的「回退」"))
    }

    private let hosted: [SlashCommand] = [
        SlashCommand(name: "tasks", description: "Background tasks", aliases: ["bashes"], handling: .native),
        SlashCommand(name: "exit", aliases: ["quit"], handling: .native),
        SlashCommand(name: "rewind", aliases: ["checkpoint", "undo"], handling: .native),
        SlashCommand(name: "plan", argumentHint: "[open|prompt]", handling: .native),
        SlashCommand(name: "rename", handling: .native, argsHandling: .native),
        SlashCommand(name: "usage", handling: .native),
        SlashCommand(name: "diff", handling: .view),
        SlashCommand(name: "login", handling: .terminal),
        SlashCommand(name: "vim", handling: .terminalOnly),
        SlashCommand(name: "add-dir", argumentHint: "<path>", handling: .terminal, argsHandling: .text),
        SlashCommand(name: "compact", handling: .text),
        SlashCommand(name: "model", handling: .native, argsHandling: .native),
        SlashCommand(name: "kit:review", source: "plugin", handling: .text),
    ]

    func testViewCommandsAreTakenOverOnlyWhenTheyHaveAScreen() {
        let list = [
            SlashCommand(name: "status", handling: .view),
            SlashCommand(name: "mcp", handling: .terminal),
            SlashCommand(name: "export", handling: .view, argsHandling: .text),
            SlashCommand(name: "diff", handling: .view),
        ]
        XCTAssertEqual(SlashRules.decide("/status", list, busy: false), .native("status", ""))
        XCTAssertEqual(SlashRules.decide("/mcp", list, busy: false), .blocked("/mcp 需要在终端里操作"))
        XCTAssertEqual(SlashRules.decide("/export", list, busy: false), .native("export", ""))
        XCTAssertEqual(SlashRules.decide("/export a.md", list, busy: false), .send)
        XCTAssertEqual(SlashRules.decide("/diff", list, busy: false), .blocked("/diff 在 iPhone 上没有对应界面"))
    }

    private static func custom(_ name: String, _ source: String = "user", _ description: String? = nil) -> SlashCommand {
        SlashCommand(name: name, source: source, description: description)
    }

    func testAPluginsCommandAddedChangedOrRemovedIsAChange() {
        let base = [Self.custom("a"), Self.custom("k:x", "plugin", "x"), Self.custom("k:old", "plugin")]
        XCTAssertNil(SlashRules.pluginChanges(base: base, now: base))
        let now = [Self.custom("a"), Self.custom("k:x", "plugin", "y"), Self.custom("k:new", "plugin")]
        XCTAssertEqual(SlashRules.pluginChanges(base: base, now: now), ["k:x", "k:new", "k:old"])
    }

    func testOtherSkillsAndCommandsAreNoChange() {
        let base = [Self.custom("dots-review"), Self.custom("k:x", "plugin")]
        XCTAssertNil(SlashRules.pluginChanges(base: base, now: [Self.custom("bot-review"), Self.custom("k:x", "plugin")]))
        XCTAssertNil(SlashRules.pluginChanges(base: [Self.custom("a", "user")], now: [Self.custom("a", "project")]))
    }

    func testAPluginOnEitherSideOfAReplacementCounts() {
        let (plugin, project) = ([Self.custom("a", "plugin", "d")], [Self.custom("a", "project", "d")])
        XCTAssertEqual(SlashRules.pluginChanges(base: plugin, now: project), ["a"])
        XCTAssertEqual(SlashRules.pluginChanges(base: project, now: plugin), ["a"])
    }

    func testBuiltInCommandsDoNotCountAsChanges() {
        let base = [Self.custom("a"), SlashCommand(name: "cost", source: "builtin")]
        let now = [Self.custom("a"), SlashCommand(name: "cost", source: "builtin", description: "new"), SlashCommand(name: "vim")]
        XCTAssertNil(SlashRules.pluginChanges(base: base, now: now))
    }

    func testOnlyAListWithCompactIsClaudes() {
        XCTAssertTrue(SlashRules.fromClaude([SlashCommand(name: "compact")]))
        XCTAssertFalse(SlashRules.fromClaude([Self.custom("a"), SlashCommand(name: "cost")]))
        XCTAssertFalse(SlashRules.fromClaude([]))
    }

    func testASlashViewDecodesLeniently() throws {
        let json = #"{"sections":[{"title":"Hooks","rows":[{"label":"PreToolUse","value":"2","note":"user"},{"label":"Stop","value":"1"},"junk"]},{"rows":5},7]}"#
        let v = try JSONDecoder().decode(SlashView.self, from: Data(json.utf8))
        XCTAssertEqual(v.sections.count, 2)
        XCTAssertEqual(v.sections[0].rows, [.init(label: "PreToolUse", value: "2", note: "user"), .init(label: "Stop", value: "1")])
        XCTAssertEqual(v.sections[1], .init(title: "", rows: []))
        XCTAssertEqual(try JSONDecoder().decode(SlashView.self, from: Data("{}".utf8)).sections, [])
    }

    func testAliasesFindTheirCommand() {
        XCTAssertEqual(SlashRules.commandOf("/bashes", hosted)?.name, "tasks")
        XCTAssertEqual(SlashRules.decide("/bashes", hosted, busy: false), .native("tasks", ""))
        XCTAssertEqual(SlashRules.decide("/quit", hosted, busy: true), .native("exit", ""))
        XCTAssertEqual(SlashRules.decide("/undo", hosted, busy: false), .native("rewind", ""))
    }

    func testChangelogAliasBeatsShortPluginNamesButNotExactNames() throws {
        let commands = list + [Self.cmd("kit:release-notes", "plugin")]
        for name in ["changelog", "release-notes"] {
            let first = try XCTUnwrap(SlashRules.matches(name, commands).first)
            XCTAssertEqual(first.name, "changelog")
            for busy in [false, true] {
                XCTAssertEqual(SlashRules.menuBlock(first, busy: busy), "需在终端")
                for suffix in ["", " query"] {
                    XCTAssertEqual(SlashRules.decide("/\(name)\(suffix)", commands, busy: busy), .blocked("/\(name) 需要在终端里操作"))
                }
            }
        }
        let shadowed = commands + [Self.cmd("release-notes", "project")]
        XCTAssertEqual(SlashRules.decide("/release-notes", shadowed, busy: false), .send)
        XCTAssertEqual(SlashRules.decide("/changelog", shadowed, busy: false), .blocked("/changelog 需要在终端里操作"))
        XCTAssertEqual(SlashRules.decide("/kit:release-notes", commands, busy: false), .send)
    }

    func testArgumentsPickTheHandling() {
        XCTAssertEqual(SlashRules.decide("/add-dir", hosted, busy: false), .blocked("/add-dir 需要在终端里操作"))
        XCTAssertEqual(SlashRules.decide("/add-dir  /tmp/x", hosted, busy: false), .send)
        XCTAssertEqual(SlashRules.decide("/add-dir /tmp/x", hosted, busy: true), .blocked("/add-dir 等空闲时再发"))
        XCTAssertEqual(SlashRules.decide("/add-dir   ", hosted, busy: false), .blocked("/add-dir 需要在终端里操作"))
        XCTAssertEqual(SlashRules.decide("/plan fix the bug", hosted, busy: false), .native("plan", "fix the bug"))
        XCTAssertEqual(SlashRules.decide("/model opus", hosted, busy: false), .native("model", "opus"))
        XCTAssertEqual(SlashRules.decide("/model opus", hosted, busy: true), .blocked("/model 等空闲时再发"))
        // Sent with arguments: not greyed.
        XCTAssertNil(SlashRules.menuBlock(hosted[9], busy: false))
    }

    func testWhatTheIPhoneCannotDoIsBlocked() {
        XCTAssertEqual(SlashRules.decide("/rename x", hosted, busy: false), .native("rename", "x"))
        XCTAssertEqual(SlashRules.decide("/usage", hosted, busy: false), .blocked("/usage 在 iPhone 上没有对应界面"))
        XCTAssertEqual(SlashRules.decide("/diff", hosted, busy: false), .blocked("/diff 在 iPhone 上没有对应界面"))
        XCTAssertEqual(SlashRules.decide("/login", hosted, busy: false), .blocked("/login 需要在终端里操作"))
        XCTAssertEqual(SlashRules.decide("/vim", hosted, busy: false), .blocked("/vim 只对终端有效"))
        XCTAssertEqual(SlashRules.decide("/compact", hosted, busy: true), .send)
        XCTAssertEqual(SlashRules.decide("/unknown", hosted, busy: false), .send)
        XCTAssertEqual(SlashRules.decide("hello /vim", hosted, busy: false), .send)
        XCTAssertEqual(SlashRules.menuBlock(hosted[7], busy: false), "需在终端")
        XCTAssertEqual(SlashRules.menuBlock(hosted[5], busy: false), "iPhone 无")
        XCTAssertNil(SlashRules.menuBlock(hosted[0], busy: false))
    }

    func testMatchesRankLikeTheDesktop() {
        let names = { (q: String) in SlashRules.matches(q, self.list).map(\.name) }
        XCTAssertEqual(names("re"), ["changelog", "release", "review", "kit:review"])
        XCTAssertEqual(names("review"), ["review", "kit:review"])
        XCTAssertEqual(names("plan"), ["omc:plan", "kit:plan"])
        XCTAssertEqual(names("ease").count, 2)
        XCTAssertEqual(names("").count, list.count)
        XCTAssertEqual(SlashRules.matches("bash", hosted).map(\.name), ["tasks"])
        XCTAssertEqual(SlashRules.matches("qu", hosted).map(\.name), ["exit"])
    }

    func testANewHostsFieldsDecode() throws {
        let json = #"[{"name":"plan","description":null,"argumentHint":"[x]","aliases":["p"],"source":"builtin","handling":"native","argsHandling":"text","interactive":false},{"name":"old","source":"user"}]"#
        let items = try JSONDecoder().decode(Lossy<SlashCommand>.self, from: Data(json.utf8)).items
        XCTAssertEqual(items[0].argsHandling, .text)
        XCTAssertEqual(items[0].aliases, ["p"])
        XCTAssertEqual(items[1].handling, nil)
        XCTAssertEqual(items[1].aliases, [])
    }
}

/// A permission card shows all of a tool's input.
final class InputBlocksTests: XCTestCase {
    func testEditShowsBothSides() {
        let blocks = ConnectWords.inputBlocks(tool: "Edit", [
            "file_path": "/w/a.swift", "old_string": "let a = 1", "new_string": "let a = 2", "replace_all": true,
        ])
        XCTAssertEqual(blocks, [
            InputBlock(kind: .path, text: "/w/a.swift"),
            InputBlock(kind: .removed, text: "let a = 1", label: "改动前"),
            InputBlock(kind: .added, text: "let a = 2", label: "改动后"),
            InputBlock(kind: .code, text: "{\n  \"replace_all\" : true\n}"),
        ])
    }

    func testWriteAndCommandAreNotCut() {
        let long = (1...400).map { "line \($0)" }.joined(separator: "\n")
        XCTAssertEqual(ConnectWords.inputBlocks(tool: "Write", ["file_path": "/w/a", "content": .string(long)]), [
            InputBlock(kind: .path, text: "/w/a"),
            InputBlock(kind: .added, text: long, label: "写入内容"),
        ])
        XCTAssertEqual(ConnectWords.inputBlocks(tool: "Bash", ["command": .string(long)]), [InputBlock(kind: .code, text: long)])
    }

    func testNotebookEditShowsItsSource() {
        let blocks = ConnectWords.inputBlocks(tool: "NotebookEdit", ["notebook_path": "/w/n.ipynb", "new_source": "print(1)"])
        XCTAssertEqual(blocks.map(\.text), ["/w/n.ipynb", "print(1)"])
    }

    func testAnyOtherToolShowsEveryField() {
        let blocks = ConnectWords.inputBlocks(tool: "mcp__x__do", ["content": "正文", "deep": ["a": [1, 2]]])
        XCTAssertEqual(blocks.count, 1)
        XCTAssertTrue(blocks[0].text.contains("正文"))
        XCTAssertTrue(blocks[0].text.contains("\"deep\""))
        XCTAssertEqual(blocks[0].kind, .code)
    }

    func testNothingToShow() {
        XCTAssertEqual(ConnectWords.inputBlocks(tool: "Bash", nil), [])
        XCTAssertEqual(ConnectWords.inputBlocks(tool: "Bash", .null), [])
        XCTAssertEqual(ConnectWords.inputBlocks(tool: "Bash", [:]), [])
    }
}

@MainActor
final class TrailingThrottleTests: XCTestCase {
    func testABurstRunsOnceAfterTheIntervalAndALaterChangeRunsAgain() async throws {
        var runs = 0
        let throttle = TrailingThrottle(interval: .milliseconds(40)) { runs += 1 }
        for _ in 0..<5 { throttle.fire() }
        XCTAssertEqual(runs, 0, "trailing, not leading")
        try await Task.sleep(for: .milliseconds(120))
        XCTAssertEqual(runs, 1)
        throttle.fire()
        try await Task.sleep(for: .milliseconds(120))
        XCTAssertEqual(runs, 2, "a change after the run is not lost")
    }

    func testCancelDropsWhatIsPending() async throws {
        var runs = 0
        let throttle = TrailingThrottle(interval: .milliseconds(20)) { runs += 1 }
        throttle.fire()
        throttle.cancel()
        try await Task.sleep(for: .milliseconds(80))
        XCTAssertEqual(runs, 0)
    }
}

/// 「关闭 Session」 (Header.tsx ConnectClose, docs/spec.md Connect).
final class CloseFlowTests: XCTestCase {
    func testConfirmationSaysWhatEnds() {
        let flow = CloseFlow()
        XCTAssertEqual(flow.message(busy: false, running: 0), "结束 Session 并关闭它的 Pane。")
        XCTAssertEqual(flow.message(busy: true, running: 2), "将中止本轮、停掉 2 个后台任务，结束 Session 并关闭它的 Pane。")
        XCTAssertFalse(flow.stopTasks(running: 0))
        XCTAssertTrue(flow.stopTasks(running: 1))
    }

    func testTasksRunningAsksAgainThenStopsThem() {
        var flow = CloseFlow()
        let refused = CommandResponse(
            command: "exit", success: false, data: nil,
            error: .init(code: "tasks_running", message: "Background work is running")
        )
        XCTAssertEqual(flow.outcome(of: refused), .confirmTasks)
        XCTAssertEqual(flow.message(busy: false, running: 0), "将停掉后台任务，结束 Session 并关闭它的 Pane。")
        XCTAssertTrue(flow.stopTasks(running: 0))
        XCTAssertEqual(flow.outcome(of: CommandResponse(command: "exit", success: true)), .done)
    }

    func testOtherFailuresAreShown() {
        var flow = CloseFlow()
        XCTAssertEqual(flow.outcome(of: .failed("ccrpc 已退出", code: "exited")), .failed("关闭失败：ccrpc 已退出"))
        XCTAssertFalse(flow.tasksRan)
    }
}
