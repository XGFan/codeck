import SwiftUI

/// 「新建 Session」 (the desktop's ⌘N): search the Projects and tap one, and `ccrpc_new` starts claude there in a new
/// clay Pane and Connects it. 「其他目录…」 takes a directory that is not a Project yet.
struct NewSessionSheet: View {
    /// Host generation when the sheet was opened; any Host switch dismisses the sheet and drops results.
    let hostGeneration: Int
    /// The connection started and the directory it starts in.
    let onStarted: (_ conn: String, _ cwd: String) -> Void
    @Environment(HostModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var query = ""
    @State private var sidebar: [SidebarProject]?
    /// The directory a Session is being started in.
    @State private var starting: String?
    @State private var error: String?

    var body: some View {
        let targets = StartFlow.targets(sidebar: sidebar, projects: Array(model.projects.values), query: query)
        NavigationStack {
            List {
                if let error {
                    Section { Text(error).foregroundStyle(.red) }
                }
                Section("Project") {
                    ForEach(targets) { d in
                        Button { start(d.path) } label: {
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(d.name).foregroundStyle(Color(uiColor: .label))
                                    Text(d.path).font(.caption.monospaced()).foregroundStyle(Color(uiColor: .secondaryLabel))
                                        .lineLimit(1)
                                        .truncationMode(.head)
                                }
                                Spacer()
                                if starting == d.path { ProgressView() }
                            }
                        }
                    }
                    if targets.isEmpty {
                        Text(query.isEmpty ? "还没有 Project。" : "没有匹配的 Project。").foregroundStyle(.secondary)
                    }
                }
                Section {
                    NavigationLink {
                        OtherDirectoryPage(hostGeneration: hostGeneration, starting: starting != nil, error: error, start: start)
                    } label: {
                        Label("其他目录…", systemImage: "folder.badge.plus")
                    }
                }
            }
            .disabled(starting != nil)
            .searchable(text: $query, placement: .navigationBarDrawer(displayMode: .always), prompt: "在哪个 Project 新建 Session")
            .textInputAutocapitalization(.never)
            .autocorrectionDisabled()
            .navigationTitle("新建 Session")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("取消", systemImage: "xmark") { dismiss() }.labelStyle(.iconOnly)
                }
            }
            .task {
                let gen = hostGeneration
                let loaded = try? await model.client?.sidebarProjects()
                guard model.generation == gen else { return }
                sidebar = loaded
            }
            .onChange(of: model.generation) { _, newGen in
                if newGen != hostGeneration { dismiss() }
            }
        }
        .presentationDetents([.large])
        .presentationDragIndicator(.visible)
    }

    private func start(_ cwd: String) {
        let gen = hostGeneration
        guard model.generation == gen else {
            dismiss()
            return
        }
        guard starting == nil else { return }
        starting = cwd
        error = nil
        Task {
            defer { starting = nil }
            do {
                let conn = try await model.connect.startNew(cwd: cwd)
                guard model.generation == gen else {
                    dismiss()
                    return
                }
                dismiss()
                onStarted(conn, cwd)
            } catch is CancellationError {
                if model.generation != gen { dismiss() }
            } catch {
                guard model.generation == gen else {
                    dismiss()
                    return
                }
                self.error = "新建 Session 失败：\(ConnectStore.text(error))"
            }
        }
    }
}

/// A directory typed in full (completed from the Host's file system).
private struct OtherDirectoryPage: View {
    let hostGeneration: Int
    let starting: Bool
    let error: String?
    let start: (String) -> Void
    @Environment(HostModel.self) private var model
    @State private var path = ""
    @State private var completions: [String] = []
    @FocusState private var typing: Bool

    private var cwd: String { StartFlow.cwd(from: path) }
    private var usable: Bool { !starting && !cwd.isEmpty && StartFlow.cwdProblem(path) == nil }

    var body: some View {
        List {
            Section {
                TextField("目录，例如 /Users/me/work/app", text: $path)
                    .font(.body.monospaced())
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.go)
                    .focused($typing)
                    .onSubmit { if usable { start(cwd) } }
                ForEach(completions, id: \.self) { c in
                    Button { path = c } label: {
                        Label(c, systemImage: "folder").font(.callout.monospaced()).lineLimit(1).truncationMode(.head)
                    }
                }
            } footer: {
                if let error {
                    Text(error).foregroundStyle(.red)
                } else if let problem = StartFlow.cwdProblem(path) {
                    Text(problem)
                }
            }
        }
        .navigationTitle("其他目录")
        .navigationBarTitleDisplayMode(.inline)
        .safeAreaInset(edge: .bottom) {
            Button { start(cwd) } label: {
                HStack(spacing: 8) {
                    if starting { ProgressView().tint(.white) }
                    Text("新建")
                }
            }
            .buttonStyle(PillButtonStyle())
            .disabled(!usable)
            .padding(.horizontal, 16)
            .padding(.vertical, 8)
        }
        .onAppear { typing = true }
        .task(id: path) { await complete() }
    }

    private func complete() async {
        let gen = hostGeneration
        let partial = path
        // The Host completes full paths only.
        guard partial.hasPrefix("/") else { return completions = [] }
        try? await Task.sleep(for: .milliseconds(200))
        guard !Task.isCancelled,
              model.generation == gen,
              let found = try? await model.client?.completeDirectories(partial),
              model.generation == gen
        else { return }
        completions = found.filter { $0 != partial }
    }
}

/// Pushed route to a Session being started (`ccrpc_new`).
struct StartingRoute: Hashable {
    var conn: String
    var cwd: String
}

/// 「正在启动…」 until claude names the Session, then that Session's page; what claude asks before that (the folder
/// trust dialog) is answered here.
struct StartingView: View {
    let route: StartingRoute
    let openAgent: (AgentRoute) -> Void
    @Environment(HostModel.self) private var model

    var body: some View {
        if let sessionId = model.connect.started[route.conn] {
            SessionDetailView(sessionId: sessionId, openAgent: openAgent)
        } else {
            let failure = model.connect.startFailures[route.conn]
            let c = failure == nil ? model.connect.conns[route.conn] : nil
            let requests = c.map { model.connect.requests(of: $0) } ?? []
            GeometryReader { proxy in
                ZStack {
                    Color(uiColor: .systemBackground).ignoresSafeArea()
                    if let failure {
                        ContentUnavailableView {
                            Label("新建 Session 失败", systemImage: "exclamationmark.triangle")
                        } description: {
                            Text(failure)
                        }
                    } else {
                        VStack(spacing: 10) {
                            ProgressView().controlSize(.large)
                            Text("正在启动…").font(.title3.bold()).padding(.top, 4)
                            Text(route.cwd).font(.footnote.monospaced()).foregroundStyle(.secondary)
                        }
                        .padding(.horizontal, 40)
                    }
                    if !requests.isEmpty { RequestScrim() }
                }
                .overlay(alignment: .top) {
                    FloatingHeader(title: "新 Session") { Color.clear }
                }
                .overlay(alignment: .bottom) {
                    if let c, !requests.isEmpty {
                        RequestPanel(
                            requests: requests,
                            c: c,
                            maxHeight: RequestPanel.heightLimit(
                                screen: proxy.size.height + proxy.safeAreaInsets.top + proxy.safeAreaInsets.bottom,
                                belowHeader: proxy.size.height - 57
                            )
                        )
                    }
                }
            }
            .toolbar(.hidden, for: .navigationBar)
        }
    }
}
