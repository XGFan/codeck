import SwiftUI

/// Pushed route to a Subagent Run or a haa Worker's conversation, opened from the Transcript that launched it.
struct AgentRoute: Hashable {
    var sessionId: String
    /// The runs it was launched inside, then itself (`haa:<id>` for a Worker).
    var stack: [String]
    var title: String
}

/// Its own conversation (the same Transcript page), over the one it was opened from.
struct AgentView: View {
    let route: AgentRoute
    let openAgent: (AgentRoute) -> Void
    @Environment(HostModel.self) private var model
    @Environment(\.scenePhase) private var scenePhase
    @State private var page = UUID()
    @State private var phase = SessionDetailView.Phase.loading
    @State private var reloadToken = 0
    @State private var headerBottom: CGFloat = 0
    @State private var safeBottom: CGFloat = 0

    var body: some View {
        ZStack {
            Palette.transcriptGround.ignoresSafeArea()
            TranscriptWebView(
                url: HostWebBridge.transcriptURL(sessionId: route.sessionId, agents: route.stack),
                reloadToken: reloadToken,
                model: model,
                onReady: { phase = .ready },
                onFailure: { phase = .failed($0) },
                onCopy: { UIPasteboard.general.string = $0 },
                bottomInset: safeBottom,
                topInset: headerBottom + 8,
                onOpenAgent: { openAgent(AgentRoute(sessionId: route.sessionId, stack: $0, title: $1)) }
            )
            .id(model.generation)
            .ignoresSafeArea()
            if phase != .ready { Palette.transcriptGround.ignoresSafeArea() }
            switch phase {
            case .loading: LateProgress()
            case .failed(let message): TranscriptFailure(message: message, onRetry: reload)
            case .ready: EmptyView()
            }
        }
        .onGeometryChange(for: CGFloat.self, of: \.safeAreaInsets.bottom) { safeBottom = $0 }
        .toolbar(.hidden, for: .navigationBar)
        .overlay(alignment: .top) {
            FloatingHeader(title: route.title, backLabel: "返回") { Color.clear }
                .onGeometryChange(for: CGFloat.self, of: { $0.frame(in: .global).maxY }, action: { headerBottom = $0 })
        }
        .onAppear(perform: reportViewing)
        .onDisappear { model.stopViewing(page: page) }
        .onChange(of: scenePhase) { reportViewing() }
        .onChange(of: model.resyncGeneration) {
            if case .failed = phase { reload() }
            reportViewing()
        }
    }

    /// Its Session is being looked at.
    private func reportViewing() {
        if scenePhase == .active { model.reportViewing(route.sessionId, page: page) }
    }

    private func reload() {
        phase = .loading
        reloadToken += 1
    }
}

/// Only for a wait long enough to notice.
struct LateProgress: View {
    @State private var late = false

    var body: some View {
        ProgressView()
            .opacity(late ? 1 : 0)
            .task {
                try? await Task.sleep(for: .seconds(0.4))
                late = true
            }
    }
}

/// The Transcript page did not load.
struct TranscriptFailure: View {
    let message: String
    let onRetry: () -> Void

    var body: some View {
        ContentUnavailableView {
            Label("Transcript 加载失败", systemImage: "exclamationmark.triangle")
        } description: {
            Text(message)
        } actions: {
            Button("重试", action: onRetry)
                .buttonStyle(PillButtonStyle(height: 50))
                .frame(width: 220)
        }
    }
}
