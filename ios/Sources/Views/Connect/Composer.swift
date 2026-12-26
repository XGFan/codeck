import PhotosUI
import SwiftUI

/// The button's fill while it cannot be used.
private let offFill = Color(uiColor: UIColor { trait in
    trait.userInterfaceStyle == .dark ? UIColor(rgb: 0xFFFFFF, alpha: 0.18) : UIColor(rgb: 0x787880, alpha: 0.32)
})

/// The button at the end of the input box.
enum ComposerAction: Equatable {
    case stop, steer, send

    static func of(state: ConnState.Phase?, isBusy: Bool, hasContent: Bool, uploading: Bool) -> ComposerAction {
        if isBusy, !hasContent, !uploading { return .stop }
        return state == .busy ? .steer : .send
    }
}

/// The input card (composer/Composer.tsx): idle → `prompt`; busy → `steer` (插话, delivered when the current tool call ends);
/// waiting → nothing (the card comes first). ccrpc runs a slash command itself, so a built-in command goes as a prompt
/// too. Photos are saved on the Host first and sent as `parts`, the text before the images. With the box empty while
/// busy, the button stops the turn (`abort`). Its bottom row holds `footer` (the controls) and the button.
struct Composer<Footer: View>: View {
    let c: ConnState
    let sessionId: String
    @Binding var text: String
    @Binding var images: [ComposerImage]
    @Binding var showingTasks: Bool
    var focused: FocusState<Bool>.Binding
    @ViewBuilder let footer: Footer
    @Environment(HostModel.self) private var model
    @State private var pickerItems: [PhotosPickerItem] = []
    @State private var sending = false
    @State private var sent = 0
    @State private var picking: Picking?
    @State private var viewing: Viewed?
    @State private var exported: Exported?
    /// What the Host last offered for the path being typed.
    @State private var paths: [String] = []

    private struct Viewed: Identifiable { let id: String }
    private struct Exported: Identifiable {
        let id = UUID()
        let markdown: String
    }

    /// What `/model` and `/effort` without arguments offer.
    private enum Picking { case model, effort }

    private var body_: String { text.trimmingCharacters(in: .whitespacesAndNewlines) }
    private var uploading: Bool { images.contains { $0.path == nil && !$0.failed } }
    private var hasContent: Bool { !body_.isEmpty || images.contains { $0.path != nil } }
    private var live: Bool { c.canCommand }

    /// The box holds a `/` and a name without whitespace: it calls up the commands.
    private var slashTyped: Bool { live && text.hasPrefix("/") && !text.contains(where: \.isWhitespace) }

    private var pathTyped: PathTyped? { live ? PathTyped(text) : nil }

    /// What the menu above the box lists, from the list the store keeps for this Connect.
    private var menuMatches: [SlashCommand] {
        guard slashTyped, let commands = model.connect.slashLists[c.conn] else { return [] }
        return SlashRules.matches(String(text.dropFirst()), commands)
    }

    var body: some View {
        VStack(spacing: 8) {
            let matches = menuMatches
            if !matches.isEmpty {
                SlashMenu(commands: matches, busy: c.isBusy) { text = "/\($0.name) " }
            } else if let typed = pathTyped, case let fitting = typed.fitting(paths), !fitting.isEmpty {
                PathMenu(paths: fitting) { text = typed.apply($0, to: text) }
            }
            card
        }
        // Again once the Session has its directory.
        .task(id: c.cwd) { _ = await model.connect.fetchSlashCommands(c) }
        .task(id: pathTyped) {
            guard let typed = pathTyped, let client = model.client else { return paths = [] }
            let found = try? await client.completePaths(cwd: c.cwd, typed.partial, files: typed.files)
            if !Task.isCancelled { paths = found ?? [] }
        }
        .onChange(of: slashTyped) { _, typed in
            let store = model.connect
            if typed, Date().timeIntervalSince(store.slashFetchedAt[c.conn] ?? .distantPast) > 15 || store.slashLists[c.conn] == nil {
                Task { _ = await store.fetchSlashCommands(c) }
            }
        }
    }

    private var card: some View {
        VStack(alignment: .leading, spacing: 0) {
            if !images.isEmpty {
                thumbnails
                    .padding(.horizontal, 12)
                    .padding(.top, 8)
            }
            HStack(alignment: .bottom, spacing: 2) {
                PhotosPicker(selection: $pickerItems, maxSelectionCount: 6, matching: .images) {
                    Image(systemName: "photo")
                        .font(.system(size: 20))
                        .foregroundStyle(Palette.accentText)
                        .frame(width: 44, height: 44)
                }
                .disabled(!live)
                .accessibilityLabel("添加图片")
                .padding(.vertical, 2)
                TextField(placeholder, text: $text, axis: .vertical)
                    .font(.system(size: 16))
                    .lineLimit(1...6)
                    .focused(focused)
                    .disabled(!live)
                    .padding(.vertical, 13)
            }
            .padding(.leading, 4)
            .padding(.trailing, 16)
            Rectangle().fill(Palette.hairline).frame(height: 0.5).padding(.leading, 12)
            HStack(spacing: 0) {
                footer
                sendButton
            }
            .padding(.leading, 2)
            .padding(.trailing, 6)
            .padding(.vertical, 2)
        }
        .glass(in: RoundedRectangle(cornerRadius: 26, style: .continuous))
        .opacity(live && c.state != .waiting ? 1 : 0.6)
        .sensoryFeedback(.success, trigger: sent)
        .confirmationDialog(
            picking == .effort ? "思考等级" : "模型",
            isPresented: Binding(get: { picking != nil }, set: { if !$0 { picking = nil } }),
            titleVisibility: .visible
        ) {
            if picking == .effort {
                ForEach(ConnectWords.efforts, id: \.level) { e in
                    Button(e.label) { Task { _ = await run(["type": "set_effort", "level": .string(e.level)], "切换思考等级") } }
                }
            } else {
                ForEach(ConnectWords.models, id: \.alias) { m in
                    Button(m.label) { Task { _ = await run(["type": "set_model", "model": .string(m.alias)], "切换模型") } }
                }
            }
            Button("取消", role: .cancel) {}
        }
        .sheet(item: $viewing) { SlashViewSheet(name: $0.id, c: c) }
        .sheet(item: $exported) { ShareSheet(text: $0.markdown) }
        .onChange(of: pickerItems) { _, items in
            guard !items.isEmpty else { return }
            pickerItems = []
            for item in items { add(item) }
        }
    }

    private var placeholder: String {
        guard live else { return "启动中…" }
        switch c.state {
        case .busy: return "插话，当前工具调用结束后送达"
        case .waiting: return "先回答上面的请求"
        case .idle: return "给 Claude 发消息"
        default: return "启动中…"
        }
    }

    // MARK: Send / stop

    @ViewBuilder
    private var sendButton: some View {
        switch ComposerAction.of(state: c.state, isBusy: c.isBusy, hasContent: hasContent, uploading: uploading) {
        case .stop:
            Button { Task { await abort() } } label: {
                RoundedRectangle(cornerRadius: 3)
                    .fill(.white)
                    .frame(width: 12, height: 12)
                    .frame(width: 40, height: 40)
                    .background(Palette.accent, in: Circle())
            }
            .accessibilityLabel("中止")
            .buttonStyle(.plain)
            // Not while ccrpc works the terminal's Rewind picker: an Esc would take it out of there.
            .disabled(!live || model.connect.rewinding[c.conn] != nil)
            .sensoryFeedback(.impact, trigger: sending)
        case .steer:
            // 插话: delivered when the current tool call ends. Held: 「立即发送」 as well (⌘Enter on the desktop).
            Menu {
                Button("立即发送，中断本轮", systemImage: "bolt") { Task { await send("steer", now: true) } }
                Button("插话，当前工具调用结束后送达", systemImage: "arrow.turn.down.right") { Task { await send("steer") } }
            } label: {
                Text("插话")
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 16)
                    .frame(height: 40)
                    .background(canSend ? Palette.accent : offFill, in: Capsule())
            } primaryAction: {
                Task { await send("steer") }
            }
            .menuOrder(.fixed)
            .buttonStyle(.plain)
            .disabled(!canSend)
        case .send:
            let enabled = canSend && c.state == .idle
            Button { Task { await send("prompt") } } label: {
                Image(systemName: "arrow.up")
                    .font(.system(size: 17, weight: .bold))
                    .foregroundStyle(.white)
                    .frame(width: 40, height: 40)
                    .background(enabled ? Palette.accent : offFill, in: Circle())
            }
            .accessibilityLabel("发送")
            .buttonStyle(.plain)
            .disabled(!enabled)
        }
    }

    private var canSend: Bool { live && hasContent && !sending && !uploading }

    /// `plain`: the text is a prompt as it is, not looked at for a command (what follows `/plan`).
    /// `now`: should it join Claude Code's queue, the turn is interrupted and the queue goes out at once.
    private func send(_ type: String, now: Bool = false, plain: Bool = false) async {
        guard canSend else { return }
        let body = body_
        let paths = images.compactMap(\.path)
        let slash = body.hasPrefix("/") && !plain
        if slash {
            // The list fetched with the box (the Host keeps it a while), else now; without it, the text goes as typed.
            var list = model.connect.slashLists[c.conn]
            if list == nil {
                sending = true
                list = await model.connect.fetchSlashCommands(c)
                sending = false
            }
            switch SlashRules.decide(body, list, busy: c.isBusy) {
            case .send: break
            case .blocked(let why): return model.connect.setError(sessionId, why)
            case .native(let name, let args):
                // `/plan <words>`: the words go as typed, now in plan mode.
                guard let words = await native(name, args, typed: body) else { return }
                // Not over what was typed meanwhile.
                guard body_ == body else { return }
                text = words
                // Words that start with `/` or `!` would be a command or a shell command to the terminal: left in the box.
                if words.hasPrefix("/") || words.hasPrefix("!") { return }
                return await send(type, now: now, plain: true)
            }
        }
        let cmd = Composer<EmptyView>.command(type: type, text: body, paths: paths)
        let (keptText, keptImages) = (text, images)
        // A command may leave no prompt (a panel, a local command).
        let shown = type == "prompt" && (!slash || body.contains("\n") || !paths.isEmpty)
        if shown {
            model.connect.sentPrompts[c.conn] = SentPrompt(
                text: body.isEmpty ? "图片" : body,
                at: (Date().timeIntervalSince1970 * 1000).rounded()
            )
        }
        model.connect.rememberImages(keptImages.filter { $0.path != nil })
        sending = true
        // One that joins Claude Code's queue stays in the box until it is there: it shows above the box then.
        if type != "steer" { (text, images) = ("", []) }
        let r = await model.connect.command(c.conn, .object(cmd))
        sending = false
        if shown { model.connect.promptAnswered(c, r) }
        if r.success {
            if type == "steer" {
                if text.hasPrefix(keptText) { text.removeFirst(keptText.count) }
                images.removeAll { i in keptImages.contains { $0.id == i.id } }
            }
            sent += 1
            model.connect.setError(sessionId, nil)
            if now, r.data?["delivered_as"]?.stringValue == "queued" { await model.connect.sendQueueNow(c, sessionId) }
        } else {
            // Back in the box, unless something new was typed meanwhile.
            if type != "steer", text.isEmpty, images.isEmpty { (text, images) = (keptText, keptImages) }
            model.connect.setError(sessionId, "发送失败：\(r.errorText)")
        }
    }

    /// A command CoDeck does itself; the box is emptied once it is taken. Returns what to send after it, if anything.
    private func native(_ name: String, _ args: String, typed body: String) async -> String? {
        let store = model.connect
        // Not of what was typed while the command ran.
        func empty() {
            if body_ == body { text = "" }
        }
        switch name {
        case "help":
            text = "/"
        case "model" where args.isEmpty, "effort" where args.isEmpty:
            text = ""
            picking = name == "model" ? .model : .effort
        case "model":
            if await run(["type": "set_model", "model": .string(args)], "切换模型") { empty() }
        case "effort":
            if await run(["type": "set_effort", "level": .string(args)], "切换思考等级") { empty() }
        case "plan":
            guard await run(["type": "set_mode", "mode": "plan"], "切换权限模式") else { return nil }
            if args.isEmpty || args == "open" { empty() } else { return args }
        case "tasks":
            text = ""
            showingTasks = true
        case "exit":
            text = ""
            store.closeAsked.insert(sessionId)
        case "rename" where args.isEmpty:
            guard c.sessionId != nil else {
                store.setError(sessionId, "这个 Session 还没有对话")
                return nil
            }
            text = ""
            store.renameAsked.insert(sessionId)
        case "rename":
            sending = true
            if await store.rename(c, sessionId, to: args) { empty() }
            sending = false
        case "status", "hooks", "permissions", "skills":
            text = ""
            viewing = Viewed(id: name)
        case "export":
            guard let id = c.sessionId else {
                store.setError(sessionId, "这个 Session 还没有对话")
                return nil
            }
            sending = true
            defer { sending = false }
            do {
                exported = Exported(markdown: try await store.exportMarkdown(sessionId: id))
                empty()
                store.setError(sessionId, nil)
            } catch {
                store.setError(sessionId, "导出失败：\(ConnectStore.text(error))")
            }
        default:
            // rewind: going back to a prompt means picking it in the transcript.
            store.setError(sessionId, "回退请点对话里提示词下方的「回退」")
        }
        return nil
    }

    private func run(_ cmd: JSONValue, _ what: String) async -> Bool {
        sending = true
        let r = await model.connect.command(c.conn, cmd)
        sending = false
        if r.success {
            model.connect.setError(sessionId, nil)
        } else {
            model.connect.setError(sessionId, "\(what)失败：\(r.errorText)")
        }
        return r.success
    }

    private func abort() async {
        sending = true
        let r = await model.connect.command(c.conn, ["type": "abort"])
        sending = false
        if !r.success { model.connect.setError(sessionId, "中止失败：\(r.errorText)") }
    }

    // MARK: Images

    private var thumbnails: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                ForEach(images) { image in
                    Image(uiImage: image.thumb)
                        .resizable()
                        .scaledToFill()
                        .frame(width: 56, height: 56)
                        .clipShape(RoundedRectangle(cornerRadius: 8))
                        .overlay {
                            if image.path == nil && !image.failed { ProgressView() }
                            if image.failed {
                                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.red)
                            }
                        }
                        .overlay(alignment: .topTrailing) {
                            Button("移除", systemImage: "xmark.circle.fill") {
                                images.removeAll { $0.id == image.id }
                            }
                            .labelStyle(.iconOnly)
                            .symbolRenderingMode(.palette)
                            .foregroundStyle(.white, .black.opacity(0.6))
                            .offset(x: 6, y: -6)
                        }
                }
            }
            .padding(.top, 6)
            .padding(.trailing, 6)
        }
    }

    private func add(_ item: PhotosPickerItem) {
        let id = UUID()
        Task {
            guard let data = try? await item.loadTransferable(type: Data.self),
                  let jpeg = await Task.detached(operation: { ComposerImage.jpeg(data) }).value,
                  let thumb = UIImage(data: jpeg)
            else {
                model.connect.setError(sessionId, "图片保存失败：无法读取这张图片")
                return
            }
            images.append(ComposerImage(id: id, thumb: thumb))
            do {
                let path = try await model.connect.saveImage(jpeg: jpeg)
                if let i = images.firstIndex(where: { $0.id == id }) { images[i].path = path }
            } catch {
                if let i = images.firstIndex(where: { $0.id == id }) { images[i].failed = true }
                model.connect.setError(sessionId, "图片保存失败：\(ConnectStore.text(error))")
            }
        }
    }
}

// Not on the generic type itself: `Composer.command` names it without a footer.
extension Composer where Footer == EmptyView {
    /// The command `send` puts on the wire: `prompt` with `if_busy: "steer"` in either case, since ccrpc picks prompt
    /// or steer by the state as it runs and runs a slash command itself; the text before the images.
    static func command(type _: String, text: String, paths: [String]) -> [String: JSONValue] {
        var cmd: [String: JSONValue] = ["type": "prompt", "if_busy": "steer"]
        if paths.isEmpty {
            cmd["text"] = .string(text)
        } else {
            let parts: [JSONValue] = text.isEmpty ? [] : [["text": .string(text)]]
            cmd["parts"] = .array(parts + paths.map { ["image": .string($0)] })
        }
        return cmd
    }
}

/// A photo in the box: saved on the Host once `path` is set.
struct ComposerImage: Identifiable {
    let id: UUID
    let thumb: UIImage
    var path: String?
    var failed = false

    /// JPEG at most 2048 px on its long side (a photo of 48 MP would be tens of MB as base64).
    nonisolated static func jpeg(_ data: Data, maxSide: CGFloat = 2048) -> Data? {
        guard let image = UIImage(data: data) else { return nil }
        let size = image.size
        let scale = min(1, maxSide / max(size.width, size.height, 1))
        let target = CGSize(width: (size.width * scale).rounded(), height: (size.height * scale).rounded())
        let format = UIGraphicsImageRendererFormat()
        format.scale = 1
        let out = UIGraphicsImageRenderer(size: target, format: format).image { _ in
            image.draw(in: CGRect(origin: .zero, size: target))
        }
        return out.jpegData(compressionQuality: 0.85)
    }
}

/// The paths an `@` (or `/add-dir`) calls up above the input box; a directory picked lists what is in it.
private struct PathMenu: View {
    let paths: [String]
    let pick: (String) -> Void

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(paths, id: \.self) { path in
                    Button { pick(path) } label: {
                        Label {
                            Text(path).lineLimit(1).truncationMode(.head)
                        } icon: {
                            Image(systemName: path.hasSuffix("/") ? "folder" : "doc").foregroundStyle(.secondary)
                        }
                        .font(.footnote.monospaced())
                        .padding(.horizontal, 14)
                        .frame(maxWidth: .infinity, minHeight: 36, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .frame(height: CGFloat(min(paths.count, 6)) * 36)
        .glass(in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }
}

/// The commands a `/` calls up above the input box: one that cannot be sent now is grey, with the reason beside it.
private struct SlashMenu: View {
    let commands: [SlashCommand]
    let busy: Bool
    let pick: (SlashCommand) -> Void

    var body: some View {
        ScrollView {
            LazyVStack(alignment: .leading, spacing: 0) {
                ForEach(commands, id: \.name) { cmd in
                    let reason = SlashRules.menuBlock(cmd, busy: busy)
                    Button { pick(cmd) } label: {
                        HStack(spacing: 6) {
                            Text("/\(cmd.name)").fontWeight(.medium).lineLimit(1)
                            if let hint = cmd.argumentHint, !hint.isEmpty {
                                Text(hint).foregroundStyle(.secondary).lineLimit(1)
                            }
                            if let description = cmd.description, !description.isEmpty {
                                Text(description).foregroundStyle(.secondary).lineLimit(1).truncationMode(.tail)
                            }
                            Spacer(minLength: 0)
                            if let reason { Text(reason).foregroundStyle(.tertiary).lineLimit(1).layoutPriority(1) }
                        }
                        .font(.footnote)
                        .padding(.horizontal, 14)
                        .frame(maxWidth: .infinity, minHeight: 36, alignment: .leading)
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .disabled(reason != nil)
                    .opacity(reason == nil ? 1 : 0.5)
                }
            }
        }
        .frame(height: CGFloat(min(commands.count, 8)) * 36)
        .glass(in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }
}
