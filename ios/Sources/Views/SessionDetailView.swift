import SwiftUI

/// One Session: the Host's Transcript page across the whole screen, with the header and the Connect controls floating
/// over it, and native loading / error states.
struct SessionDetailView: View {
    @Environment(HostModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase
    @State private var sessionId: String
    private let openAgent: (AgentRoute) -> Void
    /// Tells this page from others reporting what is on screen.
    @State private var page = UUID()
    @State private var detail: SessionDetail?
    @State private var phase = Phase.loading
    @State private var reloadToken = 0
    @State private var copied = 0
    @State private var showingCopied = false
    @State private var showingInfo = false
    /// In screen coordinates, as the full-screen Transcript sees them.
    @State private var screen = CGRect.zero
    @State private var visibleBottom: CGFloat = 0
    @State private var headerBottom: CGFloat = 0
    @State private var slotTop: CGFloat?
    /// The prompt 「Fork」 was tapped under, while the app asks what to restore.
    @State private var forkAt: String?
    @State private var keyboardUp = false
    /// The Session's haa Workers and Subagents, as its page tells them.
    @State private var agents: [LiveAgent] = []
    @State private var showingAgents = false
    @State private var control = PageControl()
    @State private var finding = false
    @State private var findState: FindState?
    @State private var showingTurns = false
    @State private var showHidden = false
    @AppStorage(ConnectStore.autoConnectKey) private var autoConnect = true
    /// The Session this opening has connected, or tried to: 自动 Connect does it once, not again after a Disconnect.
    @State private var autoTried: String?

    enum Phase: Equatable {
        case loading, ready
        case failed(String)
    }

    init(sessionId: String, openAgent: @escaping (AgentRoute) -> Void) {
        _sessionId = State(initialValue: sessionId)
        self.openAgent = openAgent
    }

    private var summary: SessionSummary? { model.session(id: sessionId) ?? detail?.summary }

    /// Started from here and not indexed yet: no transcript before its first prompt.
    private var unindexed: Bool { summary == nil && model.connect.conn(for: sessionId) != nil }

    /// Nothing sent yet: there is no conversation to show.
    private var blank: Bool {
        guard unindexed, let c = model.connect.conn(for: sessionId) else { return false }
        return model.connect.sentPrompts[c.conn] == nil && !c.isBusy && c.lastTurn == nil
    }

    private var title: String { summary?.title ?? (unindexed ? "新 Session" : "Session") }

    /// Connected: what the Connect is doing. Otherwise, while the Session runs somewhere, its Live status.
    private var headerStatus: HeaderStatus? {
        if let c = model.connect.conn(for: sessionId), c.isLive, !model.connect.isResuming(sessionId) {
            return .connected(c)
        }
        return summary?.live.map { HeaderStatus(text: $0.status.label, dot: $0.status.color) }
    }

    private var connectSeen: Bool {
        model.connect.conn(for: sessionId) != nil || model.connect.connecting.contains(sessionId)
    }

    private var autoHolder: String? {
        guard autoConnect, autoTried != sessionId, scenePhase == .active else { return nil }
        return model.connect.autoHolder(for: sessionId)
    }

    private var hasRequests: Bool {
        guard let c = model.connect.conn(for: sessionId), c.isLive else { return false }
        return !model.connect.requests(of: c).isEmpty
    }

    private var forkOffer: StartOffer {
        guard let detail else { return .hidden }
        return StartOffer.fork(cwd: detail.cwd, cwdMissing: detail.cwdMissing ?? false, ccrpcError: model.connect.lsError)
    }

    /// What the page's 「回退」 and 「Fork」 buttons show.
    private var pageConnect: PageConnect {
        let store = model.connect
        let c = store.liveConn(for: sessionId)
        return PageConnect.of(
            c,
            rewinding: c.flatMap { store.rewinding[$0.conn] },
            rewound: c.flatMap(store.rewound(of:)),
            fork: forkOffer,
            forking: store.isForking(sessionId),
            unindexed: unindexed,
            showHidden: showHidden,
            pending: c.flatMap { store.sentPrompts[$0.conn] }
        )
    }

    /// How much of the screen, keyboard included, the bottom floats cover.
    private var bottomInset: CGFloat { max(0, screen.maxY - (finding ? visibleBottom : slotTop ?? screen.maxY)) }

    var body: some View {
        ZStack {
            Palette.transcriptGround
                // Inside `ignoresSafeArea`: outside it this would be the area left by the safe areas and the keyboard.
                .onGeometryChange(for: CGRect.self, of: { $0.frame(in: .global) }, action: { screen = $0 })
                .ignoresSafeArea()
            // Loaded for a new Session too, so its first prompt shows as soon as it is sent.
            if let url = transcriptURL {
                TranscriptWebView(
                    url: url,
                    reloadToken: reloadToken,
                    model: model,
                    onReady: { phase = .ready },
                    onFailure: { phase = .failed($0) },
                    onCopy: copy,
                    bottomInset: bottomInset,
                    topInset: headerBottom + 8,
                    connect: pageConnect,
                    onRewind: rewind,
                    onFork: { forkAt = $0 },
                    onOpenAgent: open,
                    onAgents: { agents = $0 },
                    onFind: { findState = $0 },
                    control: control,
                    onTouch: hideKeyboard
                )
                .id(model.generation)
                .ignoresSafeArea()
            }
            // Not a transparent page: WebKit would not draw it.
            if phase != .ready || blank { Palette.transcriptGround.ignoresSafeArea() }
            if blank {
                ContentUnavailableView("新 Session", systemImage: "text.bubble", description: Text("发送第一条提示词后显示对话"))
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                    .contentShape(Rectangle())
                    .onTapGesture(perform: hideKeyboard)
            }
            switch blank ? .ready : phase {
            case .loading:
                LateProgress()
            case .failed(let message):
                TranscriptFailure(message: message, onRetry: reload)
            case .ready:
                EmptyView()
            }
            // The status bar stays readable over the Transcript that scrolls under it.
            VStack {
                LinearGradient(
                    stops: [.init(color: Palette.transcriptGround, location: 0.6), .init(color: .clear, location: 1)],
                    startPoint: .top,
                    endPoint: .bottom
                )
                .frame(height: max(0, headerBottom - screen.minY - 49))
                Spacer(minLength: 0)
            }
            .ignoresSafeArea()
            .allowsHitTesting(false)
            if hasRequests { RequestScrim() }
        }
        .onGeometryChange(for: CGFloat.self, of: { $0.frame(in: .global).maxY }, action: { visibleBottom = $0 })
        .toolbar(.hidden, for: .navigationBar)
        .overlay(alignment: .top) {
            VStack(spacing: 8) {
                Group {
                    if finding {
                        FindBar(control: control, state: findState) { finding = false }
                    } else {
                        FloatingHeader(title: title, status: headerStatus) {
                            ConnectMenu(
                                sessionId: sessionId, detail: detail, title: summary?.title,
                                showHidden: blank ? nil : $showHidden,
                                onFind: {
                                    findState = nil
                                    finding = true
                                },
                                onTurns: { showingTurns = true },
                                onInfo: {
                                    showingInfo = true
                                    // Its title, Cost and tokens as they are now.
                                    Task { await loadDetail() }
                                }
                            )
                        }
                    }
                }
                .onGeometryChange(for: CGFloat.self, of: { $0.frame(in: .global).maxY }, action: { headerBottom = $0 })
                if showingCopied {
                    Label("已复制", systemImage: "checkmark")
                        .font(.subheadline.weight(.medium))
                        .padding(.horizontal, 14)
                        .padding(.vertical, 8)
                        .glassCapsule()
                        .transition(.move(edge: .top).combined(with: .opacity))
                }
            }
        }
        .overlay(alignment: .bottom) {
            ConnectBarSlot(
                sessionId: sessionId,
                detail: detail,
                agents: keyboardUp ? [] : agents,
                onOpenAgent: open,
                onListAgents: { showingAgents = true },
                panelMaxHeight: RequestPanel.heightLimit(screen: screen.height, belowHeader: visibleBottom - headerBottom - 8)
            )
            .onGeometryChange(for: CGFloat.self, of: { $0.frame(in: .global).minY }, action: { slotTop = $0 })
            // Finding takes its place; kept underneath, with what is typed and a photo being uploaded.
            .opacity(finding ? 0 : 1)
            .allowsHitTesting(!finding)
            .accessibilityHidden(finding)
        }
        .sensoryFeedback(.success, trigger: copied)
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardWillShowNotification)) { _ in keyboardUp = true }
        .onReceive(NotificationCenter.default.publisher(for: UIResponder.keyboardDidHideNotification)) { _ in keyboardUp = false }
        .confirmationDialog(
            "从这条提示词之前 Fork",
            isPresented: Binding(get: { forkAt != nil }, set: { if !$0 { forkAt = nil } }),
            titleVisibility: .visible,
            presenting: forkAt
        ) { at in
            Button("只恢复对话") { fork(at: at, restore: "conversation") }
            Button("恢复代码与对话") { fork(at: at, restore: "both") }
            Button("取消", role: .cancel) {}
        } message: { _ in
            Text("在新的 Pane 里起一个新 Session。恢复代码会把启动目录里的文件恢复到这条提示词之前，Origin Session 也在用这些文件。")
        }
        .sheet(isPresented: $showingInfo) {
            if let detail { SessionInfoSheet(detail: detail, project: model.project(of: detail.summary)) }
        }
        .sheet(isPresented: $showingTurns) { TurnsSheet(control: control) }
        .sheet(isPresented: $showingAgents) {
            AgentsSheet(agents: agents, conn: model.connect.liveConn(for: sessionId), onOpen: open)
        }
        .task(id: sessionId) { await loadDetail() }
        .onChange(of: connectSeen ? sessionId : nil, initial: true) { _, seen in
            if let seen { autoTried = seen }
        }
        .task(id: autoHolder) {
            // Only a page that stays open a moment.
            guard autoHolder != nil, (try? await Task.sleep(for: .milliseconds(300))) != nil else { return }
            let id = sessionId
            autoTried = id
            // Not in this task: it ends as soon as the Connect is on its way.
            Task { await model.connect.connect(sessionId: id) }
        }
        .onChange(of: unindexed) { was, now in
            // Indexed after its first prompt: the page refetches by itself.
            if was, !now {
                if case .failed = phase { reload() } else { Task { await loadDetail() } }
                reportViewing()
            }
        }
        .onChange(of: model.resyncGeneration) {
            // The page refetches by itself after a reconnect (its own socket's `hello`): only a failed load starts over.
            if case .failed = phase { reload() } else { Task { await loadDetail() } }
            // The Host forgets what a device looked at once its event connections are all gone: say it again.
            reportViewing()
        }
        .onAppear {
            model.connect.pageOpened(sessionId)
            reportViewing()
        }
        .onDisappear {
            model.connect.pageClosed(sessionId)
            model.stopViewing(page: page)
        }
        .onChange(of: sessionId) { old, new in
            agents = []
            finding = false
            showHidden = false
            model.connect.pageClosed(old)
            model.connect.pageOpened(new)
            reportViewing()
        }
        .onChange(of: scenePhase) { reportViewing() }
        .onChange(of: model.connect.moved[sessionId]) { _, next in
            // `/clear` and the like: the page follows its Connect, and the input box keeps what was typed.
            guard let next else { return }
            model.connect.moved[sessionId] = nil
            detail = nil
            phase = .loading
            sessionId = next
        }
        .onChange(of: model.needsPairing) { _, needs in
            if needs {
                showingInfo = false
                showingAgents = false
                showingTurns = false
                forkAt = nil
            }
        }
    }

    private func open(_ stack: [String], _ title: String) {
        openAgent(AgentRoute(sessionId: sessionId, stack: stack, title: title))
    }

    /// A new Session has no Session ID yet; nothing to report until it is indexed.
    private func reportViewing() {
        guard scenePhase == .active, !unindexed else { return }
        model.reportViewing(sessionId, page: page)
    }

    private var transcriptURL: URL? {
        guard model.host != nil else { return nil }
        return HostWebBridge.transcriptURL(sessionId: sessionId)
    }

    private func loadDetail() async {
        guard let client = model.client else { return }
        let gen = model.generation
        let requested = sessionId
        // The page may have moved on (`/clear`) or Host may have switched while this was on its way.
        guard let d = try? await client.getSession(requested),
              model.generation == gen,
              requested == sessionId
        else { return }
        // A Session carried on in another one opens that one, as on the desktop.
        if let next = d.supersededBy, next != sessionId {
            phase = .loading
            sessionId = next
            return
        }
        detail = d
    }

    private func reload() {
        phase = .loading
        reloadToken += 1
        Task { await loadDetail() }
    }

    /// 「回退」 under a prompt: its confirm page comes up as a card.
    private func rewind(_ uuid: String) {
        let store = model.connect
        guard let c = store.liveConn(for: sessionId) else { return }
        Task { await store.rewind(c, uuid: uuid) }
    }

    private func fork(at: String, restore: String) {
        guard let cwd = detail?.cwd, forkOffer == .enabled else { return }
        let store = model.connect
        let title = StartFlow.forkTitle(summary?.title ?? "", taken: model.sessions.map(\.title))
        Task { await store.fork(sessionId: sessionId, cwd: cwd, title: title, at: at, restore: restore) }
    }

    /// A touch on the conversation puts the keyboard away (the input box takes a line break on return). Only while
    /// it is up: the page has no text fields, so the keyboard is a native one's, and without it the first responder
    /// may be the page's own (a text selection), which stays.
    private func hideKeyboard() {
        guard keyboardUp else { return }
        UIApplication.shared.sendAction(#selector(UIResponder.resignFirstResponder), to: nil, from: nil, for: nil)
    }

    private func copy(_ text: String) {
        UIPasteboard.general.string = text
        copied += 1
        withAnimation { showingCopied = true }
        Task {
            try? await Task.sleep(for: .seconds(1.2))
            withAnimation { showingCopied = false }
        }
    }
}

struct SessionInfoSheet: View {
    let detail: SessionDetail
    let project: ProjectSummary?
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            List {
                Section {
                    LabeledContent("Project", value: project?.displayName ?? detail.projectPath)
                    if let cwd = detail.cwd { LabeledContent("目录", value: cwd) }
                    if let branch = detail.summary.gitBranch { LabeledContent("Git 分支", value: branch) }
                    if let model = detail.summary.primaryModel { LabeledContent("模型", value: model) }
                    LabeledContent("消息", value: "\(detail.summary.messageCount) 条")
                    if let n = detail.summary.toolCallCount { LabeledContent("工具调用", value: "\(n) 次") }
                    if let n = detail.summary.subagentCount, n > 0 { LabeledContent("Subagent", value: "\(n) 个") }
                }
                if let cost = detail.summary.cost {
                    let unpriced = detail.summary.unpricedMessages ?? 0
                    Section {
                        LabeledContent("Cost", value: ConnectWords.cost(cost) + (unpriced > 0 ? "+" : "")).bold()
                        if let costs = detail.modelCosts, costs.count > 1 {
                            ForEach(costs, id: \.model) { m in
                                LabeledContent(m.model, value: m.unpricedMessages > 0 ? "无价格" : ConnectWords.cost(m.cost))
                                    .foregroundStyle(.secondary)
                            }
                        }
                    } footer: {
                        if unpriced > 0 { Text("\(unpriced) 条消息的模型无价格，未计入") }
                    }
                }
                if let t = detail.summary.tokens {
                    Section("Tokens") {
                        LabeledContent("输出", value: ConnectWords.tokens(t.output))
                        if let speed = detail.outputSpeed { LabeledContent("输出速度", value: ConnectWords.speed(speed)) }
                        LabeledContent("输入", value: ConnectWords.tokens(t.input + t.cacheRead + t.cacheCreation))
                        LabeledContent("缓存读取", value: ConnectWords.tokens(t.cacheRead))
                    }
                }
                Section {
                    LabeledContent("Session ID") {
                        Text(detail.summary.id).font(.footnote.monospaced()).textSelection(.enabled)
                    }
                }
            }
            .navigationTitle(detail.summary.title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("完成", systemImage: "checkmark") { dismiss() }.labelStyle(.iconOnly)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
    }
}
