import Foundation

// Words and pure rules shared with the desktop's Connect (web/src/features/connect: Header.tsx, Model.tsx,
// requests/answers.ts, Tasks.tsx); kept identical in meaning.

enum ConnectWords {
    /// The one word for a connection's state (Header.tsx `STATE_WORD`).
    static func state(_ phase: ConnState.Phase?) -> String {
        switch phase {
        case .starting: "启动中"
        case .idle: "空闲"
        case .busy: "工作中"
        case .waiting: "等待作答"
        case .exited: "已结束"
        case nil: "启动中"
        }
    }

    /// Permission modes for `set_mode` (Header.tsx `MODES`).
    static let modes: [(id: String, label: String)] = [
        ("manual", "手动审批"),
        ("accept_edits", "自动接受编辑"),
        ("plan", "计划模式"),
        ("auto", "自动模式"),
    ]

    /// The aliases `set_model` takes (Model.tsx `MODELS`).
    static let models: [(alias: String, label: String)] = [
        ("default", "默认"),
        ("opus", "Opus"),
        ("fable", "Fable"),
        ("sonnet", "Sonnet"),
        ("haiku", "Haiku"),
    ]

    /// Effort levels for `set_effort`; xhigh is 「Extra」 (Model.tsx `EFFORTS`).
    static let efforts: [(level: String, label: String)] = [
        ("low", "Low"),
        ("medium", "Medium"),
        ("high", "High"),
        ("xhigh", "Extra"),
        ("max", "Max"),
    ]

    static func modeLabel(_ mode: String?) -> String {
        guard let mode else { return "权限模式" }
        // Bypass permissions (claude started with it allowed) is shown but never offered: ccrpc's `set_mode` passes
        // it by.
        if mode == "bypass" { return "跳过审批" }
        return modes.first { $0.id == mode }?.label ?? mode
    }

    /// The modes that let tools run unasked: shown in the warning color.
    static func isRiskyMode(_ mode: String?) -> Bool { mode == "auto" || mode == "bypass" }

    static func effortLabel(_ effort: String) -> String {
        efforts.first { $0.level == effort }?.label ?? effort.prefix(1).uppercased() + effort.dropFirst()
    }

    /// The alias family a model belongs to, for the check mark: ccrpc's `id`, or its name once `id` is null.
    static func modelFamily(_ model: ConnState.Model?) -> String? {
        guard let model = model?.id ?? model?.name else { return nil }
        return ["opus", "fable", "sonnet", "haiku"].first { model.lowercased().contains($0) }
    }

    /// 48300 → 「48.3K」, 1210000 → 「1.21M」 (`formatTokens` in web/src/lib/format.ts).
    static func tokens(_ n: Double) -> String {
        if n < 1000 { return String(Int(n)) }
        let units: [(size: Double, unit: String, digits: Int)] = [(1e3, "K", 1), (1e6, "M", 2), (1e9, "B", 2)]
        for (i, u) in units.enumerated() {
            let scale = pow(10, Double(u.digits))
            let v = (n / u.size * scale).rounded() / scale
            guard v < 1000 || i == units.count - 1 else { continue }
            var text = String(format: "%.\(u.digits)f", v)
            while text.hasSuffix("0") { text.removeLast() }
            if text.hasSuffix(".") { text.removeLast() }
            return text + u.unit
        }
        return String(Int(n))
    }

    /// `formatCost` in web/src/lib/format.ts.
    static func cost(_ usd: Double) -> String {
        if usd <= 0 { return "$0" }
        if usd < 0.01 { return "<$0.01" }
        if usd < 1000 { return String(format: "$%.2f", usd) }
        return "$" + Int(usd.rounded()).formatted(.number.locale(Locale(identifier: "en_US")))
    }

    /// Output speed, as `formatSpeed` in format.ts: "62 token/s", "8.3 token/s".
    static func speed(_ tokensPerSec: Double) -> String {
        let tenths = (tokensPerSec * 10).rounded() / 10
        let whole = tokensPerSec >= 10 || tenths == tenths.rounded()
        return (whole ? String(Int(tokensPerSec.rounded())) : String(format: "%.1f", tenths)) + " token/s"
    }

    /// How full the context is.
    static func context(_ c: ConnState) -> (used: Double, capacity: Double)? {
        guard let used = c.contextTokens else { return nil }
        return (used, c.contextWindowSize.map(Double.init) ?? estimatedWindow(c.model))
    }

    /// The capacity until Claude Code says it (Model.tsx `estimatedWindow`): 1M for the `[1m]` models and Claude's
    /// since 4.6; 200K for those before and for models not known.
    static func estimatedWindow(_ model: ConnState.Model?) -> Double {
        let key = (model?.id ?? model?.name ?? "").lowercased()
        if key.contains("1m") { return 1_000_000 }
        let version = #/(?:opus|fable|mythos|sonnet|haiku)(?:[- ](\d{1,2})(?!\d)(?:[-.](\d{1,2})(?!\d))?)?/#
        guard let m = key.firstMatch(of: version) else { return 200_000 }
        // A name without a version is the newest.
        guard let major = m.1.flatMap({ Int($0) }) else { return 1_000_000 }
        return major * 100 + (m.2.flatMap { Int($0) } ?? 0) < 406 ? 200_000 : 1_000_000
    }

    /// Task kinds in list order (Tasks.tsx `KINDS`).
    static func taskKind(_ kind: String) -> (label: String, symbol: String) {
        switch kind {
        case "shell": ("Shell", "apple.terminal")
        case "agent": ("Subagent", "point.3.connected.trianglepath.dotted")
        case "monitor": ("Monitor", "dot.radiowaves.left.and.right")
        case "workflow": ("Workflow", "flowchart")
        default: (kind, "apple.terminal")
        }
    }

    static let taskKindOrder = ["shell", "agent", "monitor", "workflow"]

    /// The kinds among `tasks`, in `taskKindOrder`; a kind a newer ccrpc reports goes last.
    static func taskKinds(of tasks: [ConnTask]) -> [String] {
        let present = Set(tasks.map(\.kind))
        return taskKindOrder.filter(present.contains) + present.subtracting(taskKindOrder).sorted()
    }

    static func taskStatus(_ status: String) -> String {
        switch status {
        case "running": "运行中"
        case "completed": "已完成"
        case "failed", "error": "失败"
        case "killed": "已终止"
        case "stopped": "已停止"
        default: status
        }
    }

    /// Seconds as a process detail (docs/spec.md): 「12 秒」, 「1 分 04 秒」, 「1 小时 02 分」.
    static func elapsed(_ seconds: Double) -> String {
        let s = max(0, Int(seconds))
        if s < 60 { return "\(s) 秒" }
        if s < 3600 { return "\(s / 60) 分 \(String(format: "%02d", s % 60)) 秒" }
        return "\(s / 3600) 小时 \(String(format: "%02d", (s % 3600) / 60)) 分"
    }

    /// Why ccrpc's process ended.
    static func procExit(_ e: ConnState.ProcExit) -> String {
        "ccrpc 已退出（\(e.code.map { "退出码 \($0)" } ?? "被信号终止")）"
    }

    /// All of a tool's input, as a permission card shows it, so nothing is approved unseen: the fields people read
    /// first in blocks of their own, whatever else it holds as JSON after them.
    static func inputBlocks(tool: String, _ input: JSONValue?) -> [InputBlock] {
        guard let input else { return [] }
        guard case .object(var rest) = input else {
            if case .null = input { return [] }
            return [InputBlock(kind: .code, text: input.stringValue ?? input.pretty)]
        }
        var out: [InputBlock] = []
        func take(_ key: String, _ kind: InputBlock.Kind, label: String? = nil) {
            guard let text = rest[key]?.stringValue else { return }
            rest[key] = nil
            if !text.isEmpty { out.append(InputBlock(kind: kind, text: text, label: label)) }
        }
        take("file_path", .path)
        take("notebook_path", .path)
        take("command", .code)
        take("description", .note)
        if ["Edit", "Write", "NotebookEdit"].contains(tool) {
            take("old_string", .removed, label: "改动前")
            take("new_string", .added, label: "改动后")
            take("content", .added, label: "写入内容")
            take("new_source", .added, label: "写入内容")
        }
        if !rest.isEmpty { out.append(InputBlock(kind: .code, text: JSONValue.object(rest).pretty)) }
        return out
    }

    /// The last non-blank line of ccrpc's stderr.
    static func lastLine(_ s: String?) -> String? {
        s?.split(whereSeparator: \.isNewline).last { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }.map(String.init)
    }
}

/// One part of a tool's input on a permission card.
struct InputBlock: Equatable {
    enum Kind: Equatable { case path, code, note, removed, added }

    var kind: Kind
    var text: String
    var label: String?
}

// MARK: Slash commands (composer/slash.ts)

/// A command from `list_slash_commands`. An older Host sends no `handling`, `aliases` or `argumentHint`.
struct SlashCommand: Decodable, Equatable, Sendable {
    /// What the Host says is to be done with a command: `text` goes to the terminal as typed, `native` is done by
    /// CoDeck's own screens, `view` is a read-only view, `terminal` needs the terminal, `terminalOnly` means
    /// something to the terminal alone.
    enum Handling: String, Decodable, Sendable { case text, native, view, terminal, terminalOnly }

    var name: String
    var description: String?
    var argumentHint: String?
    var aliases: [String]
    /// `builtin`, `user`, `project`, `plugin`, `synced` or `other`.
    var source: String
    /// Without arguments; nil from an older Host.
    var handling: Handling?
    /// With arguments; nil from an older Host.
    var argsHandling: Handling?
    /// Opens a panel or picker in the terminal rather than running (built-in commands only): what an older Host says.
    var interactive: Bool

    enum CodingKeys: String, CodingKey { case name, description, argumentHint, aliases, source, handling, argsHandling, interactive }

    init(
        name: String, source: String = "builtin", interactive: Bool = false, description: String? = nil,
        argumentHint: String? = nil, aliases: [String] = [], handling: Handling? = nil, argsHandling: Handling? = nil
    ) {
        self.name = name
        self.description = description
        self.argumentHint = argumentHint
        self.aliases = aliases
        self.source = source
        self.handling = handling
        self.argsHandling = argsHandling ?? handling
        self.interactive = interactive
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        name = try c.decode(String.self, forKey: .name)
        description = c.lenient(String.self, .description)
        argumentHint = c.lenient(String.self, .argumentHint)
        aliases = c.lenient([String].self, .aliases) ?? []
        source = c.lenient(String.self, .source) ?? ""
        handling = c.lenient(Handling.self, .handling)
        argsHandling = c.lenient(Handling.self, .argsHandling) ?? handling
        interactive = c.lenient(Bool.self, .interactive) ?? false
    }
}

/// A path being typed at the end of the box (composer/slash.ts `pathAt`): the argument of `/add-dir` (directories), or an
/// `@path` word (files too). SwiftUI's text field does not say where its caret is, so only the end is looked at.
struct PathTyped: Equatable {
    var partial: String
    var files: Bool

    init(partial: String, files: Bool) {
        self.partial = partial
        self.files = files
    }

    init?(_ text: String) {
        if let m = text.wholeMatch(of: #/\/add-dir +([^\n]*)/#) {
            self.init(partial: String(m.1), files: false)
        } else if let m = text.firstMatch(of: #/(?:^|\s)@([^\s@]*)$/#) {
            self.init(partial: String(m.1), files: true)
        } else {
            return nil
        }
    }

    /// `text` with the path completed; a file is followed by a space.
    func apply(_ path: String, to text: String) -> String {
        text.dropLast(partial.count) + path + (files && !path.hasSuffix("/") ? " " : "")
    }

    /// Those of `paths` (kept from the last answer while a new one loads) that still fit and are not typed already.
    func fitting(_ paths: [String]) -> [String] {
        let p = partial.lowercased()
        return paths.filter { $0.lowercased().hasPrefix(p) && $0.lowercased() != p }
    }
}

/// What to do with a message typed in the box.
enum SlashDecision: Equatable {
    /// As typed, to the terminal.
    case send
    /// CoDeck does it: the command's canonical name and its arguments.
    case native(String, String)
    /// Not sent; the text says why.
    case blocked(String)
}

enum SlashRules {
    /// The commands the iPhone does itself, by the names a Host may report them under.
    private static let canonical = ["bashes": "tasks", "quit": "exit", "checkpoint": "rewind", "undo": "rewind"]
    private static let handled: Set<String> = ["help", "model", "effort", "plan", "tasks", "exit", "rewind", "rename"]
    /// The read-only views (and `/export`) the iPhone shows itself; another command the Host calls a view has no screen here.
    private static let viewed: Set<String> = ["status", "hooks", "permissions", "skills", "export"]

    /// The name typed at the start of `body` (`/name args`), without the slash; empty when `body` is no `/name`.
    static func typedName(_ body: String) -> String {
        guard body.hasPrefix("/") else { return "" }
        return String(body.dropFirst().prefix { !$0.isWhitespace })
    }

    /// What follows the name in `body`, trimmed.
    static func arguments(_ body: String) -> String {
        guard body.hasPrefix("/") else { return "" }
        return String(body.dropFirst().drop { !$0.isWhitespace }).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// The command named at the start of `body`, by its name or an alias, when it is one in `list`. As in Claude Code,
    /// a plugin's command may be named without its plugin when no other has that name.
    static func commandOf(_ body: String, _ list: [SlashCommand]?) -> SlashCommand? {
        let name = typedName(body)
        guard !name.isEmpty, let list else { return nil }
        if let exact = list.first(where: { $0.name == name }) { return exact }
        if let alias = list.first(where: { $0.aliases.contains(name) }) { return alias }
        if name.contains(":") { return nil }
        let short = list.filter { $0.source == "plugin" && $0.name.split(separator: ":").last.map(String.init) == name }
        return short.count == 1 ? short[0] : nil
    }

    /// Why a command is not sent: the sentence for the input box's error, and the phrase beside it in the menu.
    private enum Block {
        case terminal, terminalOnly, noScreen, whenIdle, panelWhenIdle

        var phrase: String {
            switch self {
            case .terminal, .panelWhenIdle: "需在终端"
            case .terminalOnly: "只对终端"
            case .noScreen: "iPhone 无"
            case .whenIdle: "等空闲"
            }
        }

        func sentence(_ name: String) -> String {
            switch self {
            case .terminal: "/\(name) 需要在终端里操作"
            case .terminalOnly: "/\(name) 只对终端有效"
            case .noScreen: "/\(name) 在 iPhone 上没有对应界面"
            case .whenIdle: "/\(name) 等空闲时再发"
            case .panelWhenIdle: "/\(name) 会在终端里打开界面，等空闲时再发"
            }
        }
    }

    private static func block(_ cmd: SlashCommand, hasArgs: Bool, busy: Bool) -> Block? {
        guard let handling = hasArgs ? cmd.argsHandling : cmd.handling else {
            // An older Host.
            return busy && cmd.source == "builtin" && cmd.interactive ? .panelWhenIdle : nil
        }
        if cmd.name == "add-dir", busy { return .whenIdle }
        // Claude Code takes `/model` and `/effort` only while idle, as the controls under the box do.
        if handling == .native, busy, ["model", "effort"].contains(nativeName(cmd)) { return .whenIdle }
        switch handling {
        case .text: return nil
        case .terminal: return .terminal
        case .terminalOnly: return .terminalOnly
        case .view: return viewed.contains(nativeName(cmd)) ? nil : .noScreen
        case .native: return handled.contains(nativeName(cmd)) ? nil : .noScreen
        }
    }

    private static func nativeName(_ cmd: SlashCommand) -> String { canonical[cmd.name] ?? cmd.name }

    /// What to do with `body`: the arguments pick `argsHandling`, otherwise `handling`. Words in a sentence are the
    /// ones typed.
    static func decide(_ body: String, _ list: [SlashCommand]?, busy: Bool) -> SlashDecision {
        guard let cmd = commandOf(body, list) else { return .send }
        let args = arguments(body)
        if cmd.handling == nil, let hint = refusedHere(body) { return .blocked(hint) }
        if let block = block(cmd, hasArgs: !args.isEmpty, busy: busy) { return .blocked(block.sentence(typedName(body))) }
        let handling = args.isEmpty ? cmd.handling : cmd.argsHandling
        let own = handling == .native || (handling == .view && viewed.contains(nativeName(cmd)))
        return own ? .native(nativeName(cmd), args) : .send
    }

    /// Whether `list` is what claude answered: it has `compact`, which the Host's built-in table lacks.
    static func fromClaude(_ list: [SlashCommand]) -> Bool { list.contains { $0.name == "compact" } }

    /// The plugins' commands that differ, `base` to `now` (added, changed, then removed; one replaced by a command
    /// from elsewhere too); nil without any. Others are left out: claude watches the skill directories itself.
    static func pluginChanges(base: [SlashCommand], now: [SlashCommand]) -> [String]? {
        func custom(_ list: [SlashCommand]) -> [SlashCommand] { list.filter { $0.source != "builtin" } }
        let (was, cur) = (custom(base), custom(now))
        func same(_ a: SlashCommand, _ b: SlashCommand) -> Bool {
            a.description == b.description && a.argumentHint == b.argumentHint && a.source == b.source
        }
        let changed = cur.filter { n in was.first { $0.name == n.name }.map { !same($0, n) } ?? true }
            + was.filter { w in !cur.contains { $0.name == w.name } }
        // A plugin's command on either side: it is the one that was replaced, or the one that came.
        let names = changed.map(\.name).filter { n in (was + cur).contains { $0.name == n && $0.source == "plugin" } }
        return names.isEmpty ? nil : names
    }

    /// The short phrase for a command the menu shows greyed (not sent with arguments or without), nil when it can be
    /// picked.
    static func menuBlock(_ cmd: SlashCommand, busy: Bool) -> String? {
        guard let bare = block(cmd, hasArgs: false, busy: busy), block(cmd, hasArgs: true, busy: busy) != nil else {
            return nil
        }
        return bare.phrase
    }

    /// The commands `query` (the name typed after the slash) calls up, best first: the name is it, starts with it,
    /// has a part after a plugin's colon that starts with it, contains it; a command's aliases count too.
    static func matches(_ query: String, _ list: [SlashCommand]) -> [SlashCommand] {
        let q = query.lowercased()
        func rank(_ name: String) -> Int? {
            let n = name.lowercased()
            if n == q { return 0 }
            if n.hasPrefix(q) { return 1 }
            if let i = n.firstIndex(of: ":"), n[n.index(after: i)...].hasPrefix(q) { return 2 }
            return n.contains(q) ? 3 : nil
        }
        let ranked = list.compactMap { cmd -> (Int, SlashCommand)? in
            ([cmd.name] + cmd.aliases).compactMap(rank).min().map { ($0, cmd) }
        }
        return ranked.enumerated().sorted { ($0.element.0, $0.offset) < ($1.element.0, $1.offset) }.map(\.element.1)
    }

    /// Why `body` is not sent at all (an older Host): going back to a prompt means picking it in the transcript, not here.
    static func refusedHere(_ body: String) -> String? {
        body.range(of: #"^/(rewind|checkpoint)(\s|$)"#, options: .regularExpression) == nil
            ? nil : "回退请点对话里提示词下方的「回退」"
    }
}

/// What `slash_view` returns: sections of rows that Claude Code's own read-only commands show.
struct SlashView: Decodable, Equatable, Sendable {
    struct Row: Decodable, Equatable, Sendable {
        var label: String
        var value: String
        var note: String?

        enum CodingKeys: String, CodingKey { case label, value, note }

        init(label: String, value: String, note: String? = nil) {
            (self.label, self.value, self.note) = (label, value, note)
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            label = c.lenient(String.self, .label) ?? ""
            value = c.lenient(String.self, .value) ?? ""
            note = c.lenient(String.self, .note)
        }
    }

    struct Section: Decodable, Equatable, Sendable {
        var title: String
        var rows: [Row]

        enum CodingKeys: String, CodingKey { case title, rows }

        init(title: String, rows: [Row]) {
            (self.title, self.rows) = (title, rows)
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: CodingKeys.self)
            title = c.lenient(String.self, .title) ?? ""
            rows = c.lenient(Lossy<Row>.self, .rows)?.items ?? []
        }
    }

    var sections: [Section]

    enum CodingKeys: String, CodingKey { case sections }

    init(sections: [Section]) { self.sections = sections }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        sections = c.lenient(Lossy<Section>.self, .sections)?.items ?? []
    }
}

// MARK: Answers (requests/answers.ts)

enum Answers {
    /// What to say when ccrpc refuses an answer.
    static func error(_ r: CommandResponse) -> String {
        r.error?.code == "not_offered" ? "这次审批没有“总是允许”选项" : "作答失败：\(r.errorText)"
    }

    /// The words on a permission button for `meaning`: the dialog's own for a learned layout, and for an allow
    /// that says more than a plain `Yes…`; otherwise `fallback`.
    static func permissionLabel(_ r: PermissionRequest, meaning: String, fallback: String) -> String {
        guard let own = r.options?.first(where: { $0.meaning == meaning })?.label else { return fallback }
        if r.layoutSource == "learned" { return own }
        let yes = own.range(of: #"^yes\b"#, options: [.regularExpression, .caseInsensitive]) != nil
        return meaning == "allow" && !yes ? own : fallback
    }

    /// Picking an option: toggles it among the others when several can be picked, otherwise it is the only one.
    static func togglePick(_ picked: [String], _ label: String, multi: Bool) -> [String] {
        let on = picked.contains(label)
        if multi { return on ? picked.filter { $0 != label } : picked + [label] }
        return on ? [] : [label]
    }

    /// Question `i` is answered by its written text: 其他 is chosen and something is written.
    static func otherChosen(_ other: [String], _ useOther: [Bool], _ i: Int) -> Bool {
        i < useOther.count && useOther[i] && i < other.count && !other[i].trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
    }

    /// The `answers` of `answer_question`, one per question: on a single-select question the written answer
    /// when 其他 is chosen and not blank, otherwise the option picked; on a multi-select one the options picked
    /// and the written answer, either or both; null when not answered.
    static func questionAnswers(_ qs: [AskQuestion], picked: [[String]], other: [String], useOther: [Bool]) -> [JSONValue] {
        qs.indices.map { i in
            let options = i < picked.count ? picked[i] : []
            let optionsValue = JSONValue.array(options.map(JSONValue.string))
            guard otherChosen(other, useOther, i) else { return options.isEmpty ? .null : ["options": optionsValue] }
            let written = JSONValue.string(other[i].trimmingCharacters(in: .whitespacesAndNewlines))
            return qs[i].multiSelect && !options.isEmpty ? ["options": optionsValue, "other": written] : ["other": written]
        }
    }
}

// MARK: Rewind (rewind/rewind.ts)

enum RewindWords {
    static func label(_ option: RewindRequest.Option) -> String {
        switch option {
        case .both: "恢复代码与对话"
        case .conversation: "只恢复对话"
        case .code: "只恢复代码"
        }
    }

    /// What a restore leaves as it is.
    static func note(_ option: RewindRequest.Option) -> String? {
        switch option {
        case .both: nil
        case .conversation: "代码保持现状"
        case .code: "对话保持现状"
        }
    }

    /// Translate only the known overwrite warning. Other notices must reach the caller verbatim.
    static func warning(_ text: String) -> String {
        let overwrite = "Restored files go back whole, losing later changes by anyone. Bash changes to other files are not undone."
        return text.components(separatedBy: "\n").map { line in
            line == overwrite ? "恢复的文件整份覆盖，之后的改动都会丢失；Bash 对其他文件的改动不会撤销。" : line
        }.joined(separator: "\n")
    }

    private static let removed = "这条提示词及之后的对话会被移除"

    /// What the confirm page says about the code, in Chinese (ccrpc read it); a sentence it could not read as it is
    /// (`codeText`).
    static func codeLine(_ code: RewindRequest.Code?, _ codeText: String?) -> String {
        guard let code else { return codeText ?? removed }
        if !code.restores { return "\(removed)；代码不变" }
        guard let target = code.target else { return "\(removed)；代码会恢复" }
        let delta = code.delta.map { "（\($0.replacing(#/-(?=\d)/#, with: "−"))）" } ?? ""
        return "\(removed)；代码会恢复：\(target)\(delta)"
    }
}

// MARK: Closing (Header.tsx ConnectClose)

/// 「关闭 Session」: confirm, then `exit {close_pane}` (an `abort` first while busy); when Claude Code says
/// background work still runs (`tasks_running`), confirm again and resend with `stop_tasks`.
struct CloseFlow: Equatable {
    /// Claude Code said on exit that background work still runs.
    var tasksRan = false

    /// The confirmation's sentence.
    func message(busy: Bool, running: Int) -> String {
        var ends: [String] = []
        if busy { ends.append("中止本轮") }
        if running > 0 { ends.append("停掉 \(running) 个后台任务") } else if tasksRan { ends.append("停掉后台任务") }
        return ends.isEmpty ? "结束 Session 并关闭它的 Pane。" : "将\(ends.joined(separator: "、"))，结束 Session 并关闭它的 Pane。"
    }

    func stopTasks(running: Int) -> Bool { running > 0 || tasksRan }

    enum Outcome: Equatable {
        case done
        /// Confirm again: the exit was refused because background work runs.
        case confirmTasks
        case failed(String)
    }

    mutating func outcome(of r: CommandResponse) -> Outcome {
        if r.success { return .done }
        if r.error?.code == "tasks_running" {
            tasksRan = true
            return .confirmTasks
        }
        return .failed("关闭失败：\(r.errorText)")
    }
}
