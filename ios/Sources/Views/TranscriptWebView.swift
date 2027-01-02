import SwiftUI
import WebKit

/// What the page's 「回退」 and 「Fork」 buttons show (`window.codeckPage.setConnect`, state/native.ts): the app holds the
/// Connect, the page only draws the buttons and hands a tap back.
struct PageConnect: Encodable, Equatable {
    struct Rewound: Encodable, Equatable {
        var uuid: String
        var withCode: Bool
    }

    /// A Connect that takes commands drives the Session: its Main Line prompts offer 「回退」.
    var connected = false
    /// Idle, so a rewind can start.
    var idle = false
    /// The prompt whose confirm page a `rewind` is opening.
    var rewinding: String?
    var rewound: Rewound?
    var canFork = false
    var forking = false
    /// Code Mode: the calls the running code made that the transcript does not have yet (the Host folds them).
    var codeCalls: [JSONValue] = []
    /// The main line's text the terminal showed before the transcript had it (the Host folds it).
    var pendingTexts: [JSONValue] = []
    /// ccrpc's background tasks, which tell the page the Subagents at work; nil when not connected.
    var tasks: [ConnTask]?
    /// Working: the page shows the progress line at the end of the conversation, as on the desktop.
    var busy = false
    /// What it is doing (Claude Code's spinner line), while busy.
    var progress: String?
    /// Connected and not indexed yet: its transcript appears with the first prompt.
    var unindexed = false
    /// 「显示系统消息」.
    var showHidden = false
    /// A prompt just sent: the page holds its place until the transcript has it.
    var pending: SentPrompt?

    /// `c`: the Session's Connect while it takes commands.
    static func of(
        _ c: ConnState?, rewinding: String?, rewound: CoDeck.Rewound?, fork: StartOffer, forking: Bool,
        unindexed: Bool = false, showHidden: Bool = false, pending: SentPrompt? = nil
    ) -> PageConnect {
        PageConnect(
            connected: c != nil,
            idle: c?.state == .idle,
            rewinding: rewinding,
            rewound: rewound.map { Rewound(uuid: $0.uuid, withCode: $0.withCode) },
            canFork: fork == .enabled,
            forking: forking,
            codeCalls: c?.codeCalls ?? [],
            pendingTexts: c?.pendingTexts ?? [],
            tasks: c?.tasks,
            busy: c?.state == .busy,
            progress: c?.state == .busy ? c?.progress.flatMap { $0.text ?? $0.verb } : nil,
            unindexed: unindexed,
            showHidden: showHidden,
            pending: pending
        )
    }
}

/// The Host's read-only Transcript page (`codeck-web://host/web/transcript.html?sessionId=…`) in a WKWebView.
/// Static assets, RPC, and events are all relayed through the app (`HostSchemeHandler`, `codeckRpc`, and
/// `window.codeckPage.event`) so the page never talks to the Host directly.
struct TranscriptWebView: UIViewRepresentable {
    let url: URL
    let reloadToken: Int
    let model: HostModel
    var onReady: () -> Void
    var onFailure: (String) -> Void
    var onCopy: (String) -> Void
    var bottomInset: CGFloat
    var topInset: CGFloat
    var connect = PageConnect()
    /// 「回退」 was tapped under the prompt with this uuid.
    var onRewind: (String) -> Void = { _ in }
    /// 「Fork」 was tapped under the prompt with this uuid.
    var onFork: (String) -> Void = { _ in }
    /// A Subagent Run was opened: the runs it was launched inside, then itself, and its title.
    var onOpenAgent: ([String], String) -> Void = { _, _ in }
    /// The haa Workers and Subagents of the Session it shows, all of them each time.
    var onAgents: ([LiveAgent]) -> Void = { _ in }
    /// Where finding stands.
    var onFind: (FindState) -> Void = { _ in }
    /// Takes the page, to ask things of it.
    var control: PageControl?
    /// The page was tapped or dragged.
    var onTouch: () -> Void = {}

    static let handlerName = "codeck"

    func makeCoordinator() -> Coordinator { TranscriptPages.shared.take(url, model: model) }

    func makeUIView(context: Context) -> Holder {
        let page = context.coordinator
        page.parent = self
        control?.web = page.web
        page.appear(url, token: reloadToken)
        return Holder(page.web)
    }

    func updateUIView(_: Holder, context: Context) {
        let page = context.coordinator
        page.parent = self
        guard page.boundGeneration == model.generation else {
            // Host changed: revoke this WebView; SessionDetailView recreates a fresh one via `.id(model.generation)`.
            page.teardown()
            return
        }
        page.show(url, token: reloadToken)
        page.writeInsets()
        page.writeConnect()
    }

    static func dismantleUIView(_: Holder, coordinator: Coordinator) {
        TranscriptPages.shared.leave(coordinator)
    }

    /// Fills itself with the page, which keeps its size while this has none yet: laid out at no width, it would lose
    /// its place.
    final class Holder: UIView {
        private let web: WKWebView

        init(_ web: WKWebView) {
            self.web = web
            super.init(frame: .zero)
            web.accessibilityElementsHidden = false
            addSubview(web)
        }

        @available(*, unavailable)
        required init?(coder _: NSCoder) { fatalError() }

        override func layoutSubviews() {
            super.layoutSubviews()
            if web.superview === self, !bounds.isEmpty { web.frame = bounds }
        }
    }

    /// A Transcript page: its web view and what is between it and the app. It outlives the view showing it, so a
    /// Session opens in a page already loaded (`TranscriptPages`).
    @MainActor
    final class Coordinator: NSObject, WKNavigationDelegate, WKScriptMessageHandler, UIGestureRecognizerDelegate {
        /// The view showing it; nil while it is kept for later.
        var parent: TranscriptWebView?
        let model: HostModel
        let boundGeneration: Int
        /// What the Host served when the page was made.
        let build = TranscriptPages.shared.build
        let web: WKWebView
        /// What the page shows, or is about to: nil for one loaded ahead.
        private(set) var target: URL?
        /// There is something to see.
        private(set) var shown = false
        /// What the page last told of its Session's haa Workers and Subagents.
        private var agents: [LiveAgent] = []
        var loadedURL: URL?
        var loadedToken = 0
        var readyFallback: Task<Void, Never>?
        let schemeHandler: HostSchemeHandler
        let rpcHandler: HostRPCMessageHandler
        let eventBridge: TranscriptEventBridge

        private var activeNavigation: WKNavigation?
        private var startingLoad = false
        private var pendingNavID: String?
        private var pendingNavURL: URL?
        private var committedURL: URL?
        /// The page takes `open` and `setConnect`.
        private var ready = false
        private var writtenInsets: [CGFloat]?
        private var writtenConnect: PageConnect?

        init(model: HostModel) {
            let boundGen = model.generation
            self.model = model
            self.boundGeneration = boundGen
            self.schemeHandler = HostSchemeHandler(model: model)
            self.rpcHandler = HostRPCMessageHandler(model: model)
            let config = WKWebViewConfiguration()
            // Isolate WebKit cache/storage per WebView/Host generation.
            config.websiteDataStore = .nonPersistent()
            config.setURLSchemeHandler(schemeHandler, forURLScheme: HostWebBridge.scheme)
            config.allowsInlineMediaPlayback = true
            let web = WKWebView(frame: .zero, configuration: config)
            self.web = web
            self.eventBridge = TranscriptEventBridge(
                boundHostGeneration: boundGen,
                currentHostGeneration: { [weak model] in model?.generation ?? -1 },
                liveState: { [weak model] sessionId in
                    guard let model, model.generation == boundGen else { return nil }
                    return model.liveState(for: sessionId)
                },
                subscribe: { [weak model] handler in
                    guard let model, model.generation == boundGen else { return {} }
                    return model.subscribeRawEvents(handler)
                },
                push: { [weak model, weak web] text in
                    guard model?.generation == boundGen else { return }
                    web?.callAsyncJavaScript(
                        "window.codeckPage?.event?.(e)",
                        arguments: ["e": text],
                        in: nil,
                        in: .page,
                        completionHandler: nil
                    )
                }
            )
            super.init()
            rpcHandler.expectedWebView = web
            let content = web.configuration.userContentController
            content.add(WeakHandler(self), contentWorld: .page, name: TranscriptWebView.handlerName)
            content.addScriptMessageHandler(
                WeakReplyHandler(rpcHandler),
                contentWorld: .page,
                name: HostWebBridge.rpcHandlerName
            )
            web.isOpaque = false
            web.backgroundColor = .clear
            web.scrollView.backgroundColor = .clear
            web.scrollView.contentInsetAdjustmentBehavior = .never
            web.allowsBackForwardNavigationGestures = false
            web.navigationDelegate = self
            // Beside the page's own handling of the touch: the app puts its keyboard away.
            let tap = UITapGestureRecognizer(target: self, action: #selector(touched))
            let pan = UIPanGestureRecognizer(target: self, action: #selector(touched))
            for g in [tap, pan] as [UIGestureRecognizer] {
                g.cancelsTouchesInView = false
                g.delegate = self
                web.addGestureRecognizer(g)
            }
            #if DEBUG
            web.isInspectable = true
            #endif
        }

        func teardown() {
            readyFallback?.cancel()
            readyFallback = nil
            pendingNavID = nil
            pendingNavURL = nil
            committedURL = nil
            activeNavigation = nil
            schemeHandler.cancelAll()
            eventBridge.didStartNavigation()
        }

        /// For good: nothing uses this page again.
        func close() {
            let content = web.configuration.userContentController
            content.removeScriptMessageHandler(forName: TranscriptWebView.handlerName, contentWorld: .page)
            content.removeScriptMessageHandler(forName: HostWebBridge.rpcHandlerName, contentWorld: .page)
            parent = nil
            web.removeFromSuperview()
            teardown()
        }

        // MARK: What it shows

        /// Loads the page without a Session, for the next one opened.
        func loadAhead() {
            load(HostWebBridge.emptyPageURL, token: 0)
        }

        /// A view begins to show it.
        func appear(_ url: URL, token: Int) {
            if loadedURL != nil { loadedToken = token }
            eventBridge.resume()
            show(url, token: token)
            // Left with this conversation on it: there is something to see at once.
            if shown {
                Task {
                    parent?.onReady()
                    parent?.onAgents(agents)
                }
            }
        }

        /// Shows `url`: in the page as it is when it can, else by loading it. A new `token` loads it again.
        func show(_ url: URL, token: Int) {
            guard boundGeneration == model.generation else { return teardown() }
            if loadedURL == nil || loadedToken != token {
                target = url
                load(url, token: token)
            } else if target != url {
                target = url
                shown = false
                agents = []
                if ready { open(url) }
            }
        }

        private func open(_ url: URL) {
            let (sessionId, agents) = HostWebBridge.shown(by: url)
            eventBridge.didOpen(url: url)
            web.callAsyncJavaScript(
                "const p = window.codeckPage; p?.open?.(id, agents); return p?.open != null",
                arguments: ["id": sessionId, "agents": agents],
                in: nil,
                in: .page
            ) { [weak self] result in
                // An older Host's page takes the Session from its address only.
                guard let self, self.target == url, (try? result.get()) as? Bool != true else { return }
                self.load(url, token: self.loadedToken)
            }
            writeInsets(force: true)
            writeConnect(force: true)
            showAnyway()
        }

        private func load(_ url: URL, token: Int) {
            guard model.generation == boundGeneration else {
                teardown()
                return
            }
            loadedURL = url
            loadedToken = token
            ready = false
            shown = false
            agents = []
            committedURL = nil
            writtenInsets = nil
            writtenConnect = nil
            readyFallback?.cancel()
            // Stamp each load with a unique `nav` query param so a late `ready` from a previous
            // document of the same logical URL cannot preempt the newly committed reload.
            let navID = UUID().uuidString
            let navURL = HostWebBridge.withNavID(url, navID: navID)
            pendingNavID = navID
            pendingNavURL = navURL
            activeNavigation = nil
            eventBridge.didStartNavigation(expectedNavID: navID)
            startingLoad = true
            let nav = web.load(URLRequest(url: navURL, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: 20))
            startingLoad = false
            if activeNavigation == nil {
                activeNavigation = nav
            }
        }

        /// Sets the page's two CSS variables when they changed; a new page starts without them (`force`).
        func writeInsets(force: Bool = false) {
            guard let parent, model.generation == boundGeneration else { return }
            let insets = [parent.bottomInset, parent.topInset].map { $0.rounded() }
            guard force || insets != writtenInsets else { return }
            writtenInsets = insets
            let js = """
            (s => { s.setProperty("--connect-h", "\(Int(insets[0]))px"); s.setProperty("--transcript-top", "\(Int(insets[1]))px"); })(document.documentElement.style)
            """
            web.evaluateJavaScript(js, completionHandler: nil)
        }

        /// Tells the page what its 「回退」 and 「Fork」 buttons show, when that changed; a page takes it only once it
        /// said `ready` (it has `window.codeckPage` from then on), which writes it again (`force`).
        func writeConnect(force: Bool = false) {
            guard let parent, model.generation == boundGeneration else { return }
            guard force || parent.connect != writtenConnect, let json = try? JSONEncoder().encode(parent.connect) else { return }
            writtenConnect = parent.connect
            web.evaluateJavaScript("window.codeckPage?.setConnect(\(String(decoding: json, as: UTF8.self)))", completionHandler: nil)
        }

        @objc func touched(_ g: UIGestureRecognizer) {
            if g.state == .ended || g.state == .began { parent?.onTouch() }
        }

        nonisolated func gestureRecognizer(_: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith _: UIGestureRecognizer) -> Bool {
            true
        }

        private func markShown() {
            guard let parent, model.generation == boundGeneration, !shown else { return }
            shown = true
            readyFallback?.cancel()
            parent.onReady()
        }

        /// A page that does not say when there is something to see is shown after a while.
        private func showAnyway() {
            readyFallback?.cancel()
            readyFallback = Task { [weak self] in
                try? await Task.sleep(for: .seconds(1.5))
                guard !Task.isCancelled else { return }
                self?.markShown()
            }
        }

        // MARK: WKScriptMessageHandler

        func userContentController(_: WKUserContentController, didReceive message: WKScriptMessage) {
            guard message.webView === web, model.generation == boundGeneration else { return }
            let frame = message.frameInfo
            guard HostWebBridge.isAllowedOrigin(
                isMainFrame: frame.isMainFrame,
                protocol: frame.securityOrigin.protocol,
                host: frame.securityOrigin.host,
                port: frame.securityOrigin.port
            ) else { return }

            guard let body = message.body as? [String: Any], let type = body["type"] as? String else { return }
            switch type {
            case "ready":
                // Only accept `ready` after `didCommit` for the current committed page URL.
                guard eventBridge.pageDidReady(frameURL: frame.request.url) else { return }
                ready = true
                guard parent != nil, let target else { return eventBridge.pause() }
                if target != loadedURL { return open(target) }
                writeInsets(force: true)
                writeConnect(force: true)
            case "content":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let target, body["sessionId"] as? String == HostWebBridge.shown(by: target).sessionId { markShown() }
            case "rewind":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let id = body["nodeId"] as? String { parent?.onRewind(id) }
            case "fork":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let id = body["nodeId"] as? String { parent?.onFork(id) }
            case "promptShown":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let id = body["nodeId"] as? String { model.connect.promptShown(id) }
            case "openAgent":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let stack = body["stack"] as? [String], let title = body["title"] as? String {
                    parent?.onOpenAgent(stack, title)
                }
            case "agents":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL), let target else { return }
                let on = HostWebBridge.shown(by: target)
                guard on.agents.isEmpty, body["sessionId"] as? String == on.sessionId,
                      let list = LiveAgent.decode(body["agents"])
                else { return }
                agents = list
                parent?.onAgents(list)
            case "find":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let state = FindState(body) { parent?.onFind(state) }
            case "copyText":
                guard HostWebBridge.matchesPageURL(frame.request.url, expected: committedURL) else { return }
                if let text = body["text"] as? String { parent?.onCopy(text) }
            default: break
            }
        }

        // MARK: WKNavigationDelegate

        func webView(_: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
            ready = false
            committedURL = nil
            readyFallback?.cancel()
            if startingLoad {
                activeNavigation = navigation
            } else if activeNavigation !== navigation {
                pendingNavID = nil
                pendingNavURL = nil
                activeNavigation = navigation
            }
            eventBridge.didStartNavigation(expectedNavID: pendingNavID)
        }

        func webView(_ web: WKWebView, didCommit navigation: WKNavigation!) {
            guard model.generation == boundGeneration else {
                teardown()
                return
            }
            guard activeNavigation == nil || activeNavigation === navigation else { return }
            let url = web.url ?? pendingNavURL ?? loadedURL
            if let pendingNavID, HostWebBridge.navID(of: url) != pendingNavID {
                committedURL = nil
                return
            }
            committedURL = url
            eventBridge.didCommit(url: url)
        }

        func webView(_ web: WKWebView, didFinish navigation: WKNavigation!) {
            guard model.generation == boundGeneration else { return }
            guard activeNavigation == nil || activeNavigation === navigation else { return }
            writeInsets(force: true)
            showAnyway()
        }

        func webView(_: WKWebView, didFail _: WKNavigation!, withError error: Error) {
            fail(error)
        }

        func webView(_: WKWebView, didFailProvisionalNavigation _: WKNavigation!, withError error: Error) {
            fail(error)
        }

        private func failed(_ message: String) {
            if let parent { parent.onFailure(message) } else { TranscriptPages.shared.drop(self) }
        }

        private func fail(_ error: Error) {
            if (error as NSError).code == NSURLErrorCancelled { return }
            readyFallback?.cancel()
            eventBridge.didStartNavigation()
            committedURL = nil
            guard model.generation == boundGeneration else { return }
            failed("Transcript 加载失败：\(error.localizedDescription)")
        }

        func webView(
            _: WKWebView,
            decidePolicyFor response: WKNavigationResponse
        ) async -> WKNavigationResponsePolicy {
            guard model.generation == boundGeneration else { return .cancel }
            if response.isForMainFrame, let http = response.response as? HTTPURLResponse, http.statusCode >= 400 {
                eventBridge.didStartNavigation()
                committedURL = nil
                failed("Host 没有返回 Transcript 页面（HTTP \(http.statusCode)）。")
                return .cancel
            }
            return .allow
        }

        func webView(
            _: WKWebView,
            decidePolicyFor action: WKNavigationAction
        ) async -> WKNavigationActionPolicy {
            guard model.generation == boundGeneration else { return .cancel }
            let decision = HostWebBridge.navigationDecision(
                url: action.request.url,
                isMainFrame: action.targetFrame?.isMainFrame ?? true,
                isLinkActivated: action.navigationType == .linkActivated
            )
            switch decision {
            case .allow:
                return .allow
            case .openExternally(let url):
                await UIApplication.shared.open(url)
                return .cancel
            case .cancel:
                return .cancel
            }
        }

        func webViewWebContentProcessDidTerminate(_: WKWebView) {
            guard model.generation == boundGeneration else { return }
            guard parent != nil, let url = target ?? loadedURL else { return TranscriptPages.shared.drop(self) }
            load(url, token: loadedToken)
        }
    }
}

/// The Transcript pages kept loaded, so opening a Session does not wait for WebKit to start one (over a second): one
/// loaded ahead, with no Session yet, and the ones just left, as they were.
@MainActor
final class TranscriptPages {
    static let shared = TranscriptPages()

    /// The Host's `transcript.html`, which names the scripts: another one is another build.
    fileprivate private(set) var build: Data?
    private var ahead: TranscriptWebView.Coordinator?
    /// The latest last.
    private var left: [TranscriptWebView.Coordinator] = []
    private static let leftMax = 2

    private init() {
        NotificationCenter.default.addObserver(
            forName: UIApplication.didReceiveMemoryWarningNotification,
            object: nil,
            queue: .main
        ) { _ in
            MainActor.assumeIsolated { TranscriptPages.shared.dropAll() }
        }
    }

    /// The page to show `url` on; the next one is loaded once this one had its time.
    func take(_ url: URL, model: HostModel) -> TranscriptWebView.Coordinator {
        dropUnfit(model)
        let page: TranscriptWebView.Coordinator
        if let i = left.lastIndex(where: { $0.target == url }) {
            page = left.remove(at: i)
        } else {
            page = ahead ?? TranscriptWebView.Coordinator(model: model)
            ahead = nil
        }
        Task {
            try? await Task.sleep(for: .seconds(2))
            prepare(model)
        }
        return page
    }

    /// On every connect to the Host: pages of an older build go, and the next one is loaded.
    func refresh(_ model: HostModel) async {
        guard let client = model.client,
              let (data, http) = try? await client.get(path: HostWebBridge.transcriptPath),
              http.statusCode == 200
        else { return }
        build = data
        dropUnfit(model)
        prepare(model)
    }

    /// Loads a page for the next Session opened.
    private func prepare(_ model: HostModel) {
        guard ahead == nil, model.client != nil, !model.needsPairing else { return }
        let page = TranscriptWebView.Coordinator(model: model)
        ahead = page
        // Under everything else: a page on no window draws nothing, and its first drawing takes long.
        page.web.accessibilityElementsHidden = true
        if let window = UIApplication.shared.connectedScenes.compactMap({ ($0 as? UIWindowScene)?.keyWindow }).first {
            page.web.frame = window.bounds
            window.insertSubview(page.web, at: 0)
        }
        page.loadAhead()
    }

    /// Its view went away.
    func leave(_ page: TranscriptWebView.Coordinator) {
        page.parent = nil
        guard page.shown, fits(page, page.model) else { return page.close() }
        page.eventBridge.pause()
        for c in left where c.target == page.target { drop(c) }
        left.append(page)
        if left.count > Self.leftMax { drop(left[0]) }
    }

    func drop(_ page: TranscriptWebView.Coordinator) {
        left.removeAll { $0 === page }
        if ahead === page { ahead = nil }
        page.close()
    }

    func dropAll() {
        for c in left + [ahead].compactMap(\.self) { drop(c) }
    }

    private func dropUnfit(_ model: HostModel) {
        for c in left + [ahead].compactMap(\.self) where !fits(c, model) { drop(c) }
    }

    /// Of this Host, and of the build it serves now (a page stays on screen through the Host's update).
    private func fits(_ page: TranscriptWebView.Coordinator, _ model: HostModel) -> Bool {
        page.model === model && page.boundGeneration == model.generation && page.build == build
    }
}

/// WKUserContentController retains its handlers; these keep it from retaining the coordinator.
private final class WeakHandler: NSObject, WKScriptMessageHandler {
    weak var target: (any WKScriptMessageHandler)?

    init(_ target: any WKScriptMessageHandler) { self.target = target }

    func userContentController(_ controller: WKUserContentController, didReceive message: WKScriptMessage) {
        target?.userContentController(controller, didReceive: message)
    }
}

private final class WeakReplyHandler: NSObject, WKScriptMessageHandlerWithReply {
    weak var target: (any WKScriptMessageHandlerWithReply)?

    init(_ target: any WKScriptMessageHandlerWithReply) { self.target = target }

    func userContentController(
        _ controller: WKUserContentController,
        didReceive message: WKScriptMessage,
        replyHandler: @escaping @MainActor @Sendable (Any?, String?) -> Void
    ) {
        if let target {
            target.userContentController(controller, didReceive: message, replyHandler: replyHandler)
        } else {
            replyHandler(["error": ["code": "http", "message": "连不上 Host"]], nil)
        }
    }
}
