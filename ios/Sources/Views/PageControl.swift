import SwiftUI
import WebKit

/// What the app asks of the Transcript page on screen: finding text and going to a prompt (`window.codeckPage`).
@MainActor
final class PageControl {
    weak var web: WKWebView?

    /// A prompt of the conversation (reading.ts `TurnInfo`).
    struct Turn: Decodable, Equatable, Identifiable {
        var turn: Int
        var nodeId: String
        var text: String
        var id: String { nodeId }
    }

    struct Turns: Decodable, Equatable {
        var turns: [Turn] = []
        /// The turn being read.
        var current = -1
    }

    /// nil stops finding.
    func find(_ query: String?) {
        run("window.codeckPage?.find?.(query)", ["query": query as Any? ?? NSNull()])
    }

    func step(_ d: Int) {
        run("window.codeckPage?.findStep?.(d)", ["d": d])
    }

    func go(to turn: Turn) {
        run("window.codeckPage?.goToTurn?.(id)", ["id": turn.nodeId])
    }

    func turns() async -> Turns {
        let js = "return JSON.stringify(window.codeckPage?.turns?.() ?? null)"
        guard let text = try? await web?.callAsyncJavaScript(js, contentWorld: .page) as? String else { return Turns() }
        return (try? JSONDecoder().decode(Turns.self, from: Data(text.utf8))) ?? Turns()
    }

    private func run(_ js: String, _ arguments: [String: Any]) {
        web?.callAsyncJavaScript(js, arguments: arguments, in: nil, in: .page, completionHandler: nil)
    }
}

/// Where finding stands, as the page tells it (`find`, NativeFind.tsx).
struct FindState: Equatable {
    var query: String
    /// nil while the Host looks.
    var total: Int?
    var index: Int
    var error: String?

    init?(_ body: [String: Any]) {
        guard let query = body["query"] as? String else { return nil }
        self.query = query
        total = body["total"] as? Int
        index = body["index"] as? Int ?? 0
        error = body["error"] as? String
    }

    /// 「2 / 14」 for what is typed now, or that finding it failed.
    func count(for typed: String) -> String {
        guard typed == query, !typed.trimmingCharacters(in: .whitespaces).isEmpty else { return "" }
        if error != nil { return "查找失败" }
        guard let total else { return "" }
        return total == 0 ? "无结果" : "\(index + 1) / \(total)"
    }
}

/// Finding in the conversation, in place of the page's header.
struct FindBar: View {
    let control: PageControl
    let state: FindState?
    let onClose: () -> Void
    @State private var query = ""
    @FocusState private var focused: Bool

    var body: some View {
        let count = state?.count(for: query) ?? ""
        let some = state?.query == query && (state?.total ?? 0) > 0
        HStack(spacing: 8) {
            HStack(spacing: 6) {
                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                TextField("在对话中查找", text: $query)
                    .focused($focused)
                    .submitLabel(.search)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .onSubmit {
                        if some { control.step(1) }
                        focused = true
                    }
                Text(count).font(.footnote).foregroundStyle(.secondary).monospacedDigit().fixedSize()
                Button("上一个", systemImage: "chevron.up") { control.step(-1) }.disabled(!some)
                    .frame(width: 32, height: 44)
                Button("下一个", systemImage: "chevron.down") { control.step(1) }.disabled(!some)
                    .frame(width: 32, height: 44)
            }
            .labelStyle(.iconOnly)
            .font(.system(size: 16))
            .padding(.leading, 14)
            .padding(.trailing, 6)
            .frame(height: 48)
            .glassCapsule()
            Button("关闭查找", systemImage: "xmark", action: onClose)
                .labelStyle(.iconOnly)
                .buttonStyle(GlassCircleButtonStyle())
        }
        .padding(.horizontal, 16)
        .padding(.top, 1)
        .onAppear { focused = true }
        .onChange(of: query) { control.find(query) }
        .onDisappear { control.find(nil) }
    }
}

/// The prompts of the conversation (the desktop's turn outline): a tap goes to one.
struct TurnsSheet: View {
    let control: PageControl
    @Environment(\.dismiss) private var dismiss
    @State private var turns: PageControl.Turns?

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
                List(turns?.turns ?? []) { turn in
                    Button {
                        control.go(to: turn)
                        dismiss()
                    } label: {
                        HStack(alignment: .firstTextBaseline, spacing: 10) {
                            Text("\(turn.turn + 1)").font(.footnote).monospacedDigit().foregroundStyle(.secondary)
                                .frame(minWidth: 22, alignment: .trailing)
                            Text(turn.text.isEmpty ? "图片" : turn.text).font(.subheadline).lineLimit(2)
                            Spacer(minLength: 0)
                            if turn.turn == turns?.current {
                                Image(systemName: "eye").font(.footnote).foregroundStyle(Palette.accentText)
                                    .accessibilityLabel("正在看")
                            }
                        }
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .id(turn.turn)
                }
                .overlay { if turns?.turns.isEmpty == true { ContentUnavailableView("没有提示词", systemImage: "text.bubble") } }
                .task {
                    let read = await control.turns()
                    turns = read
                    // Once the list has its rows.
                    try? await Task.sleep(for: .milliseconds(50))
                    proxy.scrollTo(read.current, anchor: .center)
                }
            }
            .navigationTitle("提示词")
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
