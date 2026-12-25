import SwiftUI

/// Pushed route to a Session's detail page.
struct SessionRoute: Hashable {
    var id: String
}

struct SessionListView: View {
    @Environment(HostModel.self) private var model
    @State private var query = ""
    @State private var changingHost = false
    @State private var path = NavigationPath()
    @State private var creating = false
    /// The order 等你处理 was last shown in.
    @State private var pendingOrder: [String] = []
    @State private var openError: String?
    /// Under the Live ones: the Projects instead of the latest Sessions.
    @AppStorage("codeck.list.byProject") private var byProject = false
    @AppStorage(ConnectStore.autoConnectKey) private var autoConnect = true

    var body: some View {
        NavigationStack(path: $path) {
            TimelineView(.everyMinute) { context in
                content(now: context.date)
            }
            .background(Color(uiColor: .systemGroupedBackground))
            .overlay(alignment: .bottomTrailing) { newButton }
            .navigationTitle("Session")
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .automatic), prompt: "搜索标题或 Project")
            .toolbar { toolbar }
            .navigationDestination(for: SessionRoute.self) { route in
                // A link may put another Session where this page is: a page of its own, not this one's state.
                SessionDetailView(sessionId: route.id, openAgent: { path.append($0) }).id(route)
            }
            .navigationDestination(for: StartingRoute.self) { StartingView(route: $0, openAgent: { path.append($0) }) }
            .navigationDestination(for: ProjectRoute.self) { ProjectView(route: $0, onStarted: { path.append($0) }) }
            .navigationDestination(for: StatsRoute.self) { _ in StatsView(host: model.host?.fingerprint ?? "") }
            .navigationDestination(for: AgentRoute.self) { AgentView(route: $0, openAgent: { path.append($0) }) }
            .sheet(isPresented: $creating) {
                let gen = model.generation
                NewSessionSheet(hostGeneration: gen) { conn, cwd in
                    guard model.generation == gen else { return }
                    path.append(StartingRoute(conn: conn, cwd: cwd))
                }
            }
            .onChange(of: model.connect.openRequest) { _, request in
                // A Fork got its Session: open it over the Origin's page.
                guard let request else { return }
                model.connect.openRequest = nil
                path.append(SessionRoute(id: request.sessionId))
            }
            .alert(
                openError ?? "",
                isPresented: Binding(get: { openError != nil }, set: { if !$0 { openError = nil } })
            ) {
                Button("好", role: .cancel) {}
            }
            .onChange(of: model.generation) { _, _ in
                TranscriptPages.shared.dropAll()
                creating = false
                path = NavigationPath()
            }
            .onChange(of: model.needsPairing) { _, needsPairing in
                if PairingPresentation.shouldReturnToSessionList(needsPairing: needsPairing) {
                    TranscriptPages.shared.dropAll()
                    creating = false
                    path = NavigationPath()
                }
            }
            .sheet(isPresented: $changingHost) {
                NavigationStack {
                    HostSetupView(current: model.address) {
                        path = NavigationPath()
                    }
                }
            }
        }
        .task(id: model.hasLoaded ? [model.generation, model.resyncGeneration] : []) {
            if model.hasLoaded { await TranscriptPages.shared.refresh(model) }
        }
        // On the stack, not on the list: the list's tasks do not run while a Session page covers it.
        .task(id: model.sessionOpenRequest.map { "\($0)|\(model.hasLoaded)" }) { await openRequestedSession() }
    }

    /// Opens the Session a `codeck://session` link named, once the list has loaded: in place of whatever is open, so
    /// going back leads to the list. One already on screen stays as it is.
    private func openRequestedSession() async {
        guard let id = model.sessionOpenRequest, model.hasLoaded, let client = model.client else { return }
        let gen = model.generation
        var found = model.session(id: id) != nil
        if !found { found = (try? await client.getSession(id)) != nil }
        guard model.generation == gen, model.sessionOpenRequest == id else { return }
        model.sessionOpenRequest = nil
        if found {
            guard model.connect.openPages[id] == nil else { return }
            creating = false
            path = NavigationPath([SessionRoute(id: id)])
        } else {
            openError = "找不到这个 Session。"
        }
    }

    private func content(now: Date) -> some View {
        let all = model.filtered(query)
        let searching = !query.trimmingCharacters(in: .whitespaces).isEmpty
        return ScrollView {
            VStack(alignment: .leading, spacing: 16) {
                if searching {
                    if let problem = model.problem {
                        OfflineCard(
                            message: problem,
                            showsRetry: PairingPresentation.showsRetryInOfflineCard(needsPairing: model.needsPairing),
                            onRetry: model.retry,
                            onRescan: { changingHost = true }
                        )
                    }
                    if !all.isEmpty {
                        RowCard(items: all) { SessionSearchRow(session: $0, project: model.project(of: $0), now: now) }
                    }
                } else {
                    sections(all, now: now)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(.horizontal, 16)
            .padding(.top, 8)
            .padding(.bottom, 88)
            .coordinateSpace(.named(PendingCard.listSpace))
        }
        .refreshable { await model.refresh() }
        .overlay {
            if all.isEmpty {
                if searching {
                    ContentUnavailableView.search(text: query)
                } else if !model.hasLoaded, model.problem == nil {
                    ProgressView()
                } else if model.hasLoaded {
                    ContentUnavailableView("没有 Session", systemImage: "text.bubble", description: Text("Host 的数据目录里还没有 Session。"))
                }
            }
        }
    }

    @ViewBuilder
    private func sections(_ all: [SessionSummary], now: Date) -> some View {
        let store = model.connect
        let s = SessionSections(all, pendingOrder: pendingOrder) { id in
            store.conn(for: id).map { $0.isLive && !store.requests(of: $0).isEmpty } ?? false
        }
        if let problem = model.problem {
            OfflineCard(
                message: problem,
                showsRetry: PairingPresentation.showsRetryInOfflineCard(needsPairing: model.needsPairing),
                onRetry: model.retry,
                onRescan: { changingHost = true }
            )
        }
        Group {
            if !s.pending.isEmpty {
                section("等你处理 \(s.pending.count)", color: Palette.warnText) {
                    VStack(spacing: 8) {
                        ForEach(s.pending) { PendingCard(session: $0, project: model.project(of: $0)) }
                    }
                }
            }
            if !s.running.isEmpty {
                section("进行中") {
                    LazyVGrid(columns: [GridItem(.flexible(), spacing: 8), GridItem(.flexible())], spacing: 8) {
                        ForEach(s.running) { SessionRunningCard(session: $0, project: model.project(of: $0), now: now) }
                    }
                }
            }
            if !all.isEmpty {
                VStack(spacing: 8) {
                    Picker("列表", selection: $byProject) {
                        Text("最近").tag(false)
                        Text("Project").tag(true)
                    }
                    .pickerStyle(.segmented)
                    if byProject {
                        let groups = ProjectGroup.list(sessions: all, projects: model.projects, sidebar: model.sidebar)
                        RowCard(items: groups) { ProjectRow(group: $0, now: now) }
                    } else {
                        RowCard(items: s.recent) { SessionRecentRow(session: $0, now: now) }
                    }
                }
            }
        }
        .opacity(model.problem == nil ? 1 : 0.55)
        .animation(.default, value: s)
        .onChange(of: s.pending.map(\.id), initial: true) { _, order in pendingOrder = order }
    }

    private func section<C: View>(_ title: String, color: Color = .secondary, @ViewBuilder content: () -> C) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(title).font(.footnote.weight(.semibold)).foregroundStyle(color).padding(.horizontal, 4)
            content()
        }
    }

    private var newButton: some View {
        NewSessionButton { creating = true }
            .disabled(!model.hasLoaded || model.needsPairing)
            .opacity(model.hasLoaded && !model.needsPairing ? 1 : 0.5)
    }

    @ToolbarContentBuilder
    private var toolbar: some ToolbarContent {
        ToolbarItem(placement: .topBarTrailing) {
            NavigationLink(value: StatsRoute()) { Image(systemName: "chart.bar").foregroundStyle(Color.primary).accessibilityLabel("统计") }
                .disabled(!model.hasLoaded || model.needsPairing)
        }
        ToolbarItem(placement: .topBarTrailing) {
            Menu {
                if let address = model.address {
                    Section("Host") {
                        Text(address.display)
                    }
                }
                Toggle("打开 Session 时自动 Connect", systemImage: "cable.connector", isOn: $autoConnect)
                Button("重新扫码", systemImage: "qrcode.viewfinder") { changingHost = true }
            } label: {
                Image(systemName: "desktopcomputer")
                    .overlay(alignment: .topTrailing) {
                        Circle()
                            .fill(model.problem == nil ? Palette.ok : Palette.warn)
                            .frame(width: 9, height: 9)
                            .offset(x: 4, y: -3)
                    }
                    .foregroundStyle(model.problem == nil ? Color.primary : Palette.warnText)
                    .accessibilityLabel("Host")
            }
        }
    }
}

/// 连不上 Host: what happened, and what to do about it.
struct OfflineCard: View {
    let message: String
    var showsRetry: Bool = true
    let onRetry: () -> Void
    let onRescan: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(message).font(.subheadline.weight(.semibold)).foregroundStyle(Palette.warnText)
            HStack(spacing: 8) {
                if showsRetry {
                    Button("重试", action: onRetry).buttonStyle(PillButtonStyle(height: 44))
                }
                Button("重新扫码", action: onRescan)
                    .buttonStyle(PillButtonStyle(kind: showsRetry ? .tinted : .primary, height: 44))
            }
        }
        .padding(14)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color(uiColor: .secondarySystemGroupedBackground), in: RoundedRectangle(cornerRadius: 18))
    }
}
