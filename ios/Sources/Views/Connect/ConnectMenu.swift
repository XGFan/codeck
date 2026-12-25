import SwiftUI

/// The 「···」 menu of the header: the Session's details; 「Fork」 for any indexed Session, running or not (a new
/// Session copying this one's conversation, in a new Pane); while connected, Disconnect (the Session keeps running)
/// and 「关闭 Session」 (ends it with its Pane, after a confirmation; see `CloseFlow`).
struct ConnectMenu: View {
    let sessionId: String
    /// For Fork (the directory to start in); nil while loading or not indexed.
    let detail: SessionDetail?
    let title: String?
    /// 「显示系统消息」; nil while there is no conversation, which then has nothing to find either.
    let showHidden: Binding<Bool>?
    let onFind: () -> Void
    let onTurns: () -> Void
    let onInfo: () -> Void
    @Environment(HostModel.self) private var model
    @State private var flow = CloseFlow()
    @State private var confirming = false
    @State private var closing = false
    @State private var confirmingFork = false
    @State private var renaming = false
    @State private var newTitle = ""

    var body: some View {
        let c = model.connect.conn(for: sessionId).flatMap { $0.isLive && !model.connect.isResuming(sessionId) ? $0 : nil }
        let fork = forkOffer
        Menu {
            if let showHidden {
                Section {
                    Button("在对话中查找", systemImage: "magnifyingglass", action: onFind)
                    Button("提示词目录", systemImage: "list.bullet", action: onTurns)
                    Toggle("显示系统消息", systemImage: "gearshape", isOn: showHidden)
                }
            }
            Section {
                Button("Session 详情", systemImage: "info.circle", action: onInfo)
                    .disabled(detail == nil)
                if let c, c.sessionId != nil {
                    Button("重命名", systemImage: "pencil", action: askTitle)
                }
                if fork != .hidden {
                    let forking = model.connect.isForking(sessionId)
                    Button {
                        confirmingFork = true
                    } label: {
                        Label(forking ? "Fork 中…" : "Fork", systemImage: "arrow.triangle.branch")
                        if case .disabled(let why) = fork { Text(why) }
                    }
                    .disabled(fork != .enabled || forking)
                }
            }
            if let c {
                Section {
                    Button("Disconnect", systemImage: "cable.connector.slash") {
                        Task { await model.connect.disconnect(c) }
                    }
                    Button("关闭 Session", systemImage: "power", role: .destructive) {
                        flow = CloseFlow()
                        confirming = true
                    }
                    .disabled(closing || !(c.isBusy || c.state == .idle))
                }
            }
        } label: {
            Image(systemName: "ellipsis")
                .font(.system(size: 18, weight: .semibold))
                .foregroundStyle(.primary)
                .frame(width: 48, height: 48)
                .glass(in: Circle())
                .contentShape(Circle())
                .accessibilityLabel("更多")
        }
        .menuOrder(.fixed)
        .tint(Color(uiColor: .label))
        .confirmationDialog("关闭 Session？", isPresented: $confirming, titleVisibility: .visible) {
            if let c {
                Button("关闭", role: .destructive) { Task { await close(c) } }
            }
            Button("取消", role: .cancel) {}
        } message: {
            Text(flow.message(busy: c?.isBusy ?? false, running: c?.runningTasks.count ?? 0))
        }
        .background {
            // A view of its own: two dialogs on one view do not both present.
            Color.clear.confirmationDialog("Fork 这个 Session？", isPresented: $confirmingFork, titleVisibility: .visible) {
                Button("Fork") { startFork() }
                Button("取消", role: .cancel) {}
            } message: {
                Text("在新的 Pane 里起一个新 Session，复制这个 Session 的全部对话，原 Session 不受影响。")
            }
        }
        .background {
            Color.clear.alert("重命名 Session", isPresented: $renaming) {
                TextField("标题", text: $newTitle)
                Button("取消", role: .cancel) {}
                Button("重命名") {
                    let title = newTitle
                    if let c { Task { _ = await model.connect.rename(c, sessionId, to: title) } }
                }
                .disabled(newTitle.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
            }
        }
        .onChange(of: model.connect.renameAsked.contains(sessionId)) { _, asked in
            guard asked else { return }
            model.connect.renameAsked.remove(sessionId)
            askTitle()
        }
        .sensoryFeedback(.warning, trigger: confirming) { _, new in new }
        .onChange(of: model.connect.closeAsked.contains(sessionId)) { _, asked in
            guard asked else { return }
            model.connect.closeAsked.remove(sessionId)
            guard let c, !closing, c.isBusy || c.state == .idle else { return }
            flow = CloseFlow()
            confirming = true
        }
    }

    private func askTitle() {
        newTitle = title ?? detail?.summary.title ?? ""
        renaming = true
    }

    private var forkOffer: StartOffer {
        guard let detail else { return .hidden }
        return StartOffer.fork(cwd: detail.cwd, cwdMissing: detail.cwdMissing ?? false, ccrpcError: model.connect.lsError)
    }

    private func startFork() {
        guard let cwd = detail?.cwd else { return }
        let store = model.connect
        let title = StartFlow.forkTitle(title ?? detail?.summary.title ?? "", taken: model.sessions.map(\.title))
        Task { await store.fork(sessionId: sessionId, cwd: cwd, title: title) }
    }

    private func close(_ c: ConnState) async {
        let store = model.connect
        closing = true
        defer { closing = false }
        if c.isBusy {
            let r = await store.command(c.conn, ["type": "abort"])
            if !r.success { return store.setError(sessionId, "关闭失败：\(r.errorText)") }
        }
        var cmd: [String: JSONValue] = ["type": "exit", "close_pane": true]
        if flow.stopTasks(running: c.runningTasks.count) { cmd["stop_tasks"] = true }
        let r = await store.command(c.conn, .object(cmd))
        switch flow.outcome(of: r) {
        case .done:
            // ccrpc stays on a closed Pane until told to go.
            await store.disconnect(c)
        case .confirmTasks: confirming = true
        case .failed(let text): store.setError(sessionId, text)
        }
    }
}
