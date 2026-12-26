import XCTest
@testable import CoDeck

@MainActor
final class DraftTests: XCTestCase {
    private let sid = "aa82cfb8-39fd-43ec-959f-520e19d3f3d8"
    private var defaults: UserDefaults!

    override func setUp() async throws {
        defaults = UserDefaults(suiteName: "DraftTests")
        defaults.removePersistentDomain(forName: "DraftTests")
    }

    private func store() -> ConnectStore {
        let s = ConnectStore()
        s.draftDefaults = defaults
        return s
    }

    private func conn(_ sessionId: String?) -> ConnState {
        var c = ConnState(conn: "c1")
        c.sessionId = sessionId
        return c
    }

    func testATextOutlivesTheAppAndAPhotoOnlyThePage() {
        let one = store()
        let done = ComposerImage(id: UUID(), thumb: UIImage(), path: "/img/a.jpg")
        let uploading = ComposerImage(id: UUID(), thumb: UIImage())
        one.keepDraft("还没写完", [done, uploading], for: conn(sid))
        XCTAssertEqual(one.draft(for: conn(sid)).text, "还没写完")
        XCTAssertEqual(one.draft(for: conn(sid)).images.map(\.id), [done.id])
        let again = store().draft(for: conn(sid))
        XCTAssertEqual(again.text, "还没写完")
        XCTAssertTrue(again.images.isEmpty)
        one.keepDraft(" ", [], for: conn(sid))
        XCTAssertEqual(store().draft(for: conn(sid)).text, "")
    }

    func testADraftGoesWithItsConnectToAnotherSession() {
        let s = store()
        s.keepDraft("第一条", [], for: conn(nil))
        XCTAssertEqual(defaults.dictionary(forKey: ConnectStore.draftsKey)?.count, 0, "a connection's key dies with it")
        s.dropDraft(sessionId: nil, conn: "c1")
        s.keepDraft("第一条", [], for: conn(sid))
        XCTAssertEqual(s.draft(for: conn(nil)).text, "")
        XCTAssertEqual(store().draft(for: conn(sid)).text, "第一条")
    }

    func testWhatIsTakenBackFromTheQueue() {
        let a = ComposerImage(id: UUID(), thumb: UIImage(), path: "/img/a.jpg")
        func item(_ text: String, _ images: [String]?) -> QueueItem {
            QueueItem(id: "q", kind: "typed", from: nil, text: text, editable: true, images: images)
        }
        let back = ConnectStore.takenBack(
            [item("先看这个 [Image #1] [Image #2]", ["/img/a.jpg", "/elsewhere.png"]), item("[Image #1]", nil), item("再跑测试", [])],
            sent: [a]
        )
        XCTAssertEqual(back.text, "先看这个 \n再跑测试")
        XCTAssertEqual(back.images.map(\.id), [a.id])
        let s = store()
        s.rememberImages([a])
        s.rememberImages([a])
        XCTAssertEqual(s.sentImages.count, 1)
    }

    func testThePathBeingTyped() {
        XCTAssertEqual(PathTyped("看看 @src/ma"), PathTyped(partial: "src/ma", files: true))
        XCTAssertEqual(PathTyped("@"), PathTyped(partial: "", files: true))
        XCTAssertEqual(PathTyped("/add-dir ../in"), PathTyped(partial: "../in", files: false))
        for none in ["/add-dir", "me@host", "@src next", ""] { XCTAssertNil(PathTyped(none), none) }
        let typed = PathTyped("看 @sr")!
        XCTAssertEqual(typed.apply("src/", to: "看 @sr"), "看 @src/")
        XCTAssertEqual(typed.apply("src.rs", to: "看 @sr"), "看 @src.rs ")
        XCTAssertEqual(typed.fitting(["src/", "Sr", "docs/"]), ["src/"])
    }

    func testWhereFindingStands() {
        XCTAssertNil(FindState(["total": 3]))
        let some = FindState(["query": "限流", "total": 14, "index": 1])
        XCTAssertEqual(some?.count(for: "限流"), "2 / 14")
        XCTAssertEqual(some?.count(for: "限流器"), "", "typed on: that answer is for the text before")
        XCTAssertEqual(FindState(["query": "x", "total": 0, "index": -1])?.count(for: "x"), "无结果")
        XCTAssertEqual(FindState(["query": "x", "total": NSNull(), "index": -1])?.count(for: "x"), "")
        let failed = FindState(["query": "x", "total": NSNull(), "index": -1, "error": "查找失败：Host 已断开"])
        XCTAssertEqual(failed?.count(for: "x"), "查找失败")
        XCTAssertEqual(failed?.count(for: "xy"), "")
    }

    func testContextUse() {
        XCTAssertEqual([0, 999, 48_300, 200_000, 999_999, 1_210_000].map(ConnectWords.tokens), ["0", "999", "48.3K", "200K", "1M", "1.21M"])
        var c = conn(sid)
        XCTAssertNil(ConnectWords.context(c))
        XCTAssertEqual([0, 0.004, 3.456, 12_345.6].map(ConnectWords.cost), ["$0", "<$0.01", "$3.46", "$12,346"])
        c.contextTokens = 50_000
        XCTAssertEqual(ConnectWords.context(c)?.capacity, 200_000)
        c.model = .init(id: "claude-sonnet-5-6[1m]", name: "Sonnet 5.6")
        XCTAssertEqual(ConnectWords.context(c)?.capacity, 1_000_000)
        let window = { (id: String?, name: String) in ConnectWords.estimatedWindow(.init(id: id, name: name)) }
        for id in ["claude-opus-5-6", "claude-fable-5", "claude-opus-4-6"] { XCTAssertEqual(window(id, ""), 1_000_000, id) }
        for id in ["claude-sonnet-4-5-20250929", "claude-haiku-4-5", "claude-opus-4-20250514", "gateway"] {
            XCTAssertEqual(window(id, ""), 200_000, id)
        }
        XCTAssertEqual(window(nil, "Opus 5.6"), 1_000_000)
        XCTAssertEqual(window(nil, "Haiku 4.5"), 200_000)
        XCTAssertEqual(window(nil, "Opus"), 1_000_000)
        c.contextWindowSize = 500_000
        XCTAssertEqual(ConnectWords.context(c)?.capacity, 500_000)
    }
}
