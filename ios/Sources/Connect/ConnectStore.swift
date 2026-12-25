import Foundation
import Observation

/// A prompt sent that the transcript does not have yet.
struct SentPrompt: Encodable, Equatable {
    /// Its transcript entry; nil until ccrpc answers.
    var uuid: String?
    /// The page shows it as it will be in the transcript.
    var text = ""
    /// When it was sent, in ms.
    var at = 0.0
}

/// The Host's Connects and `ccrpc ls` list, kept in step with its events. The Host holds the state; this only
/// mirrors it, sends commands, and remembers what is local to this app (errors shown, answers just sent).
@MainActor
@Observable
final class ConnectStore {
    /// 「自动 Connect」 (on unless turned off): opening a Session that can be Connected connects it.
    static let autoConnectKey = "codeck.autoConnect"

    /// By conn id.
    private(set) var conns: [String: ConnState] = [:]
    private(set) var ls: [LsEntry] = []
    /// `ccrpc_ls` failed (ccrpc not available on the Host).
    private(set) var lsError: String?
    /// The last failure to show on a Session's page, by Session id.
    var errors: [String: String] = [:]
    /// Sessions whose input box asked for 「关闭 Session」 (`/exit`): the header's menu takes it from here.
    var closeAsked: Set<String> = []
    /// Sessions whose input box asked for a new title (`/rename`): the header's menu asks for it.
    var renameAsked: Set<String> = []
    /// Sessions a Connect is on its way for.
    private(set) var connecting: Set<String> = []
    /// Connects this app is ending (Disconnect, 关闭 Session, a failed start): gone without a trace when the Host
    /// removes them.
    @ObservationIgnored var ending: Set<String> = []
    /// Connections started here (新建 Session, Resume, Fork) until claude names their Session, by conn id.
    var starts: [String: StartKind] = [:]
    /// What a started connection became: its Session id, by conn id (the 「正在启动…」 page turns into it).
    var started: [String: String] = [:]
    /// Why a 新建 Session failed (claude exited before naming its Session), by conn id.
    var startFailures: [String: String] = [:]
    /// A Session to open now (a Fork that just got its Session).
    var openRequest: OpenRequest?
    /// Resumes and Forks whose call to the Host is on its way (no connection yet), so a second tap is refused at once.
    var pendingStarts: Set<StartKind> = []
    /// Forks whose Session was opened for a card before the Fork was done, by conn id.
    @ObservationIgnored var forkCardsOpened: Set<String> = []
    /// The prompt whose confirm page a `rewind` sent here is opening, by conn id.
    var rewinding: [String: String] = [:]
    /// Where a conversation was rewound to here, by conn id (see `rewound(of:)`).
    var rewounds: [String: Rewound] = [:]
    /// A prompt for the input box of a Connect (a rewind or a Fork put it back into Claude Code's), by conn id, until
    /// the box takes it.
    var restoredPrompts: [String: String] = [:]
    /// A prompt just sent, by conn id, until the Transcript page shows it.
    var sentPrompts: [String: SentPrompt] = [:]
    /// Unsent input, by Session (`ConnectStore+Drafts`); not observed: only the input box writes it.
    @ObservationIgnored var drafts: [String: ComposerDraft] = [:]
    @ObservationIgnored var draftsLoaded = false
    @ObservationIgnored var sentImages: [ComposerImage] = []
    @ObservationIgnored var draftDefaults = UserDefaults.standard
    /// Something to say briefly on a Connect's page, by conn id, until shown.
    var notes: [String: String] = [:]
    /// The first list claude answered with, per Connect, and the newest one: a plugin's change from the first asks for a Reload.
    private var slashBaseline: [String: [SlashCommand]] = [:]
    private var slashLatest: [String: [SlashCommand]] = [:]
    /// The plugins' commands that changed since the baseline, per Connect.
    private(set) var slashChanges: [String: [String]] = [:]
    private(set) var reloading: Set<String> = []
    /// The newest list the Host gave for each Connect (claude's answer or not), for the menu.
    private(set) var slashLists: [String: [SlashCommand]] = [:]
    @ObservationIgnored private(set) var slashFetchedAt: [String: Date] = [:]
    /// `/clear` and the like took the Connect of an open page to another Session: the new id, by the old one, until
    /// the page follows.
    var moved: [String: String] = [:]
    /// Session pages on screen, and how many of each.
    @ObservationIgnored var openPages: [String: Int] = [:]
    /// Conn ids in the order they appeared, so the last ended one of a Session is well defined.
    private var order: [String] = []
    /// Connections the events (or a start) changed since the last snapshot was asked for: what they say is newer.
    @ObservationIgnored var touched: Set<String> = []
    /// The latest snapshot asked for; an older one's answer is dropped.
    @ObservationIgnored private var syncRound = 0
    /// Incremented on every `reset(client:)` so in-flight calls from an older Host generation are dropped.
    @ObservationIgnored private(set) var generation = 0
    @ObservationIgnored private(set) var client: HostClient?

    /// A new Host: everything from the old one goes.
    func reset(client: HostClient?) {
        generation += 1
        self.client = client
        conns = [:]
        order = []
        ls = []
        lsError = nil
        errors = [:]
        connecting = []
        ending = []
        starts = [:]
        started = [:]
        startFailures = [:]
        openRequest = nil
        forkCardsOpened = []
        pendingStarts = []
        moved = [:]
        touched = []
        rewinding = [:]
        rewounds = [:]
        restoredPrompts = [:]
        sentPrompts = [:]
        // The photos are on the old Host; the texts are read again.
        drafts = [:]
        draftsLoaded = false
        sentImages = []
        notes = [:]
        slashBaseline = [:]
        slashLatest = [:]
        slashChanges = [:]
        reloading = []
        slashLists = [:]
        slashFetchedAt = [:]
    }

    // MARK: Snapshot and events

    /// After every `hello`: the Host keeps no event history, so take its whole state again.
    func resync() async {
        guard let client else { return }
        let gen = generation
        async let list = client.call("ccrpc_ls", args: Empty(), as: Lossy<LsEntry>.self)
        await syncStates()
        do {
            let entries = try await list
            guard generation == gen else { return }
            ls = entries.items
            lsError = nil
        } catch {
            guard generation == gen else { return }
            lsError = (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
        }
    }

    /// Takes the Host's Connect states again. False when that could not be done: nothing is known then.
    @discardableResult
    func syncStates() async -> Bool {
        guard let client else { return false }
        let gen = generation
        syncRound += 1
        let round = syncRound
        touched = []
        guard let states = try? await client.call("connect_states", args: Empty(), as: Lossy<ConnState>.self),
              generation == gen, round == syncRound
        else { return false }
        let merged = Self.merged(local: conns, snapshot: states.items, touched: touched, ending: ending)
        for s in states.items where !touched.contains(s.conn) {
            noteMove(from: conns[s.conn], to: s)
        }
        order = order.filter { merged[$0] != nil } + states.items.map(\.conn).filter { merged[$0] != nil && !order.contains($0) }
        conns = merged
        for conn in starts.keys { follow(conn, gone: merged[conn] == nil && !touched.contains(conn)) }
        return true
    }

    /// The Connects after a snapshot. An event that came while it was on its way is newer than it, whichever the Host
    /// did first; one that ended by itself is no longer on the Host, and stays so its page can say why.
    static func merged(
        local: [String: ConnState], snapshot: [ConnState], touched: Set<String>, ending: Set<String>
    ) -> [String: ConnState] {
        var out = Dictionary(snapshot.filter { !touched.contains($0.conn) }.map { ($0.conn, $0) }, uniquingKeysWith: { _, b in b })
        for (id, c) in local where out[id] == nil && (touched.contains(id) || endedByItself(c, ending: ending)) {
            out[id] = c
        }
        return out
    }

    private static func endedByItself(_ c: ConnState, ending: Set<String>) -> Bool {
        !ending.contains(c.conn) && !c.disconnected && (c.procExit != nil || c.sessionExited)
    }

    /// `connect-state-event`: the whole state of one Connect.
    func apply(_ state: ConnState) {
        touched.insert(state.conn)
        store(state)
    }

    private func store(_ state: ConnState) {
        if conns[state.conn] == nil, !order.contains(state.conn) { order.append(state.conn) }
        noteMove(from: conns[state.conn], to: state)
        conns[state.conn] = state
        follow(state.conn)
    }

    /// The connection went on to another Session: a page open on the old one goes with it (a start's own changes
    /// of Session are not that).
    private func noteMove(from old: ConnState?, to new: ConnState) {
        guard starts[new.conn] == nil, let from = old?.sessionId, let to = new.sessionId, from != to, openPages[from] != nil
        else { return }
        moved[from] = to
    }

    /// A Session page came on screen.
    func pageOpened(_ sessionId: String) {
        openPages[sessionId, default: 0] += 1
        // A card that came on a Fork of this Session while its page was off screen.
        for (conn, kind) in starts where kind == .fork(origin: sessionId) { follow(conn) }
    }

    /// A Session page left the screen.
    func pageClosed(_ sessionId: String) {
        guard let n = openPages[sessionId] else { return }
        openPages[sessionId] = n > 1 ? n - 1 : nil
    }

    /// `connect-removed-event` (after the final state, with `procExit`). One that ended by itself stays, so its
    /// page can say why; one this app ended goes.
    func remove(conn: String) {
        touched.insert(conn)
        follow(conn, gone: true)
        forkCardsOpened.remove(conn)
        rewounds[conn] = nil
        restoredPrompts[conn] = nil
        sentPrompts[conn] = nil
        notes[conn] = nil
        if let c = conns[conn], Self.endedByItself(c, ending: ending) {
            return
        }
        ending.remove(conn)
        conns[conn] = nil
        order.removeAll { $0 == conn }
    }

    /// Before a Resume: ended Connects of this Session go (one whose ccrpc has not ended yet, its Session just over,
    /// is disconnected: its end is then not kept as one that ended by itself).
    func dropEnded(of sessionId: String) async {
        let gen = generation
        for c in Array(conns.values) where c.sessionId == sessionId && !c.isLive {
            guard generation == gen else { return }
            if c.procExit == nil {
                await disconnect(c)
            } else {
                conns[c.conn] = nil
                order.removeAll { $0 == c.conn }
            }
        }
    }

    /// `ccrpc-ls-ended-event`: the Host's `ccrpc ls --watch` stopped; no list until the next one (or `hello`).
    func lsEnded(_ message: String) {
        ls = []
        lsError = message
    }

    /// `ccrpc-ls-event`: the JSON text `ccrpc ls --json` printed.
    func applyLs(_ text: String) {
        guard let entries = LsEntry.parseList(text) else { return }
        ls = entries
        lsError = nil
    }

    // MARK: Lookups

    /// The `ccrpc ls` entry of a Session (the Holder's session id is the Session id).
    func lsEntry(for sessionId: String) -> LsEntry? {
        ls.first { $0.sessionId == sessionId }
    }

    /// The Connect of a Session: a live one first, else the last that ended. Before ccrpc's `ready` it is known
    /// by its Holder only, or as the Resume of this Session. A page whose Connect just moved on still finds it.
    func conn(for requested: String) -> ConnState? {
        let sessionId = moved[requested] ?? requested
        let holder = lsEntry(for: sessionId)?.holderId
        let all = order.compactMap { conns[$0] }.filter { c in
            if c.sessionId == nil, starts[c.conn] == .resume(sessionId: sessionId) { return true }
            return c.ready || c.sessionId != nil ? c.sessionId == sessionId : holder != nil && c.holderId == holder
        }
        return all.last { $0.isLive } ?? all.last
    }

    /// The Holder already has a live Connect (possibly to another Session after `/clear`).
    func holderConnected(_ holderId: String) -> Bool {
        conns.values.contains { $0.holderId == holderId && $0.isLive }
    }

    /// The cards to show: main line first.
    func requests(of c: ConnState) -> [ConnRequest] {
        let open = c.requests
        // `/btw` last: the first request is the one answered from the list, and it has nothing to answer.
        let btw = open.filter { if case .btw = $0 { true } else { false } }
        let rest = open.filter { r in !btw.contains { $0.id == r.id } }
        return rest.filter { $0.agentId == nil } + rest.filter { $0.agentId != nil } + btw
    }

    // MARK: Commands

    func setError(_ sessionId: String, _ text: String?) {
        errors[sessionId] = text
    }

    /// 「Connect」: the Host attaches ccrpc to the Holder (or returns the Connect it already has).
    func connect(sessionId: String) async {
        guard let client, let entry = lsEntry(for: sessionId), !connecting.contains(sessionId) else { return }
        let gen = generation
        connecting.insert(sessionId)
        errors[sessionId] = nil
        defer { if generation == gen { connecting.remove(sessionId) } }
        do {
            let conn = try await client.call("connect_shared", args: ["holderId": entry.holderId], as: String.self)
            guard generation == gen else { return }
            // Until its first state event: a placeholder, so the page shows 「启动中」 at once.
            if conns[conn] == nil {
                var c = ConnState(conn: conn)
                c.holderId = entry.holderId
                c.state = .starting
                store(c)
            }
        } catch {
            guard generation == gen else { return }
            errors[sessionId] = "连接失败：\(Self.text(error))"
        }
    }

    func disconnect(_ c: ConnState) async {
        guard let client else { return }
        let gen = generation
        ending.insert(c.conn)
        do {
            _ = try await client.call("ccrpc_disconnect", args: ["conn": c.conn], as: JSONValue.self)
        } catch {
            guard generation == gen else { return }
            ending.remove(c.conn)
            if let id = c.sessionId { errors[id] = "Disconnect 失败：\(Self.text(error))" }
        }
    }

    /// `/rename`, answered once the transcript has the title; ccrpc takes it on one line only.
    func rename(_ c: ConnState, _ sessionId: String, to title: String) async -> Bool {
        let line = title.split(whereSeparator: \.isWhitespace).joined(separator: " ")
        let r = await command(c.conn, ["type": "rename", "title": .string(line)])
        setError(sessionId, r.success ? nil : "重命名失败：\(r.errorText)")
        if r.success, let id = c.sessionId {
            // The list has it at once, not after the Host's watcher.
            _ = try? await client?.call("sync_session", args: ["sessionId": id], as: JSONValue.self)
        }
        return r.success
    }

    /// What 自动 Connect would connect for this Session: in clay with the plugin, and nothing tried, failed or connected.
    func autoHolder(for sessionId: String) -> String? {
        guard let entry = lsEntry(for: sessionId), entry.plugin, lsError == nil, errors[sessionId] == nil,
              conn(for: sessionId) == nil, !connecting.contains(sessionId), !isResuming(sessionId),
              !holderConnected(entry.holderId)
        else { return nil }
        return entry.holderId
    }

    /// One ccrpc command; a failure to reach the Host comes back as an unsuccessful response.
    func command(_ conn: String, _ command: JSONValue) async -> CommandResponse {
        guard let client else { return .failed("未连接 Host") }
        do {
            // The Host waits up to 150 s for ccrpc's response.
            return try await client.call(
                "connect_command",
                args: ConnectCommandArgs(conn: conn, command: command),
                as: CommandResponse.self,
                timeout: 160
            )
        } catch {
            var code: String?
            if case .host(let c, _) = error as? HostError { code = c }
            return .failed(Self.text(error), code: code)
        }
    }

    /// ccrpc answered a prompt shown as sent: from now on it is known by its transcript entry. One that failed, or went
    /// into Claude Code's queue, does not come into the transcript now.
    func promptAnswered(_ c: ConnState, _ r: CommandResponse) {
        guard r.success, r.data?["delivered_as"]?.stringValue != "queued", let uuid = r.data?["uuid"]?.stringValue else {
            sentPrompts[c.conn] = nil
            return
        }
        sentPrompts[c.conn, default: SentPrompt()].uuid = uuid
        Task {
            // Indexed at once, not after the Host's watcher has waited for more changes.
            if let client, let id = c.sessionId {
                let _: JSONValue? = try? await client.call("sync_session", args: ["sessionId": id])
            }
            // Its entry may never be a prompt the page shows.
            try? await Task.sleep(for: .seconds(20))
            promptShown(uuid)
        }
    }

    /// The Transcript page shows this prompt.
    func promptShown(_ uuid: String) {
        for (conn, p) in sentPrompts where p.uuid == uuid { sentPrompts[conn] = nil }
    }

    /// The slash commands available in `cwd`; nil when the Host cannot say (the text then goes as a prompt).
    func slashCommands(cwd: String?, refresh: Bool = false) async -> [SlashCommand]? {
        guard let client else { return nil }
        return (try? await client.call("list_slash_commands", args: SlashArgs(cwd: cwd, refresh: refresh), as: Lossy<SlashCommand>.self))?.items
    }

    /// The list for `c`, which also feeds the check for commands changed since the Connect began. Without a `cwd`
    /// (before the Session has started) the Host answers for its own directory: that list is no baseline.
    func fetchSlashCommands(_ c: ConnState) async -> [SlashCommand]? {
        let gen = generation
        guard let list = await slashCommands(cwd: c.cwd, refresh: false), generation == gen else { return nil }
        // The Session got its directory meanwhile: this answer is for the one before.
        if let now = conns[c.conn], now.cwd != c.cwd { return nil }
        slashLists[c.conn] = list
        slashFetchedAt[c.conn] = Date()
        guard c.cwd != nil, SlashRules.fromClaude(list) else { return list }
        slashLatest[c.conn] = list
        if let base = slashBaseline[c.conn] {
            slashChanges[c.conn] = SlashRules.pluginChanges(base: base, now: list)
        } else {
            slashBaseline[c.conn] = list
        }
        return list
    }

    /// Takes the newest list as the baseline: the change it shows is not asked about again.
    func dismissSlashChanges(_ conn: String) {
        slashBaseline[conn] = slashLatest[conn]
        slashChanges[conn] = nil
    }

    /// Has claude read the plugins again; one at a time per Connect.
    func reloadCommands(_ c: ConnState) async {
        guard slashChanges[c.conn] != nil, !reloading.contains(c.conn) else { return }
        let (gen, target) = (generation, slashLatest[c.conn])
        reloading.insert(c.conn)
        defer { if generation == gen { reloading.remove(c.conn) } }
        let r = await command(c.conn, ["type": "slash", "command": "reload-plugins"])
        guard generation == gen else { return }
        guard r.success else {
            if let id = c.sessionId { errors[id] = "Reload 失败：\(r.errorText)" }
            return
        }
        // What came meanwhile is still a change from what was reloaded.
        slashBaseline[c.conn] = target
        slashChanges[c.conn] = target.flatMap { base in slashLatest[c.conn].flatMap { SlashRules.pluginChanges(base: base, now: $0) } }
        notes[c.conn] = "已提交 Reload"
    }

    /// What Claude Code's read-only command `name` shows, read by a claude on the Host in `cwd`.
    func slashView(cwd: String?, name: String) async throws -> SlashView {
        guard let client else { throw HostError.badResponse }
        return try await client.call("slash_view", args: SlashViewArgs(cwd: cwd, name: name), as: SlashView.self, timeout: 60)
    }

    /// The Session's current branch as Markdown.
    func exportMarkdown(sessionId: String) async throws -> String {
        guard let client else { throw HostError.badResponse }
        return try await client.call("export_markdown", args: ["sessionId": sessionId], as: String.self, timeout: 60)
    }

    /// Saves an image on the Host for a prompt's `parts`; returns its path there.
    func saveImage(jpeg: Data) async throws -> String {
        guard let client else { throw HostError.badResponse }
        return try await client.call(
            "ccrpc_save_image",
            args: ["base64": jpeg.base64EncodedString(), "ext": "jpg"],
            as: String.self,
            timeout: 60
        )
    }

    static func text(_ error: Error) -> String {
        (error as? LocalizedError)?.errorDescription ?? error.localizedDescription
    }

    private struct Empty: Encodable, Sendable {}

    private struct SlashArgs: Encodable, Sendable {
        var cwd: String?
        var refresh: Bool
    }

    private struct SlashViewArgs: Encodable, Sendable {
        var cwd: String?
        var name: String
    }

    private struct ConnectCommandArgs: Encodable, Sendable {
        var conn: String
        var command: JSONValue
    }
}
