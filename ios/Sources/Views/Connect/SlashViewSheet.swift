import SwiftUI

/// What a read-only slash command shows (`/status`, `/hooks`, `/permissions`, `/skills`): this Session's own
/// fields first, then what a claude on the Host reads in the same directory.
struct SlashViewSheet: View {
    let name: String
    let c: ConnState
    @Environment(HostModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var phase = Phase.loading

    private enum Phase {
        case loading, failed(String), loaded(SlashView)
    }

    /// Only `/status` and `/permissions` have fields of the Session's own.
    private var own: [SlashView.Row] {
        let mode = SlashView.Row(label: "权限模式", value: c.mode.map(ConnectWords.modeLabel) ?? "未记录")
        switch name {
        case "permissions": return [mode]
        case "status": break
        default: return []
        }
        return [
            SlashView.Row(label: "Session ID", value: c.sessionId ?? "未记录"),
            SlashView.Row(label: "目录", value: c.cwd ?? "未记录"),
            SlashView.Row(label: "模型", value: c.model?.name ?? "未记录"),
            SlashView.Row(label: "Effort", value: c.effort.map(ConnectWords.effortLabel) ?? "未记录"),
            mode,
        ]
    }

    var body: some View {
        NavigationStack {
            List {
                if !own.isEmpty { section("这个 Session", own) }
                switch phase {
                case .loading:
                    Section { ProgressView().frame(maxWidth: .infinity) }
                case .failed(let why):
                    Section { Text("读取失败：\(why)").foregroundStyle(.red).font(.footnote) }
                case .loaded(let view):
                    Section {
                        Text("以下由后台的 claude 在这个目录里读取").font(.caption).foregroundStyle(.secondary)
                    }
                    .listRowBackground(Color.clear)
                    if view.sections.allSatisfy({ $0.rows.isEmpty }) {
                        Section { Text("没有内容").foregroundStyle(.secondary) }
                    }
                    ForEach(Array(view.sections.enumerated()), id: \.offset) { section($1.title, $1.rows) }
                }
            }
            .navigationTitle("/\(name)")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("完成", systemImage: "checkmark") { dismiss() }.labelStyle(.iconOnly)
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationDragIndicator(.visible)
        .task {
            do {
                phase = .loaded(try await model.connect.slashView(cwd: c.cwd, name: name))
            } catch {
                phase = .failed(ConnectStore.text(error))
            }
        }
    }

    private func section(_ title: String, _ rows: [SlashView.Row]) -> some View {
        Section(title) {
            ForEach(Array(rows.enumerated()), id: \.offset) { _, row in
                VStack(alignment: .leading, spacing: 2) {
                    Text(row.label).font(.footnote.monospaced()).lineLimit(1).truncationMode(.middle)
                    Text(row.value).textSelection(.enabled)
                    if let note = row.note, !note.isEmpty {
                        Text(note).font(.caption).foregroundStyle(.secondary)
                    }
                }
            }
        }
    }
}

/// The system share sheet for a piece of text.
struct ShareSheet: UIViewControllerRepresentable {
    let text: String

    func makeUIViewController(context _: Context) -> UIActivityViewController {
        UIActivityViewController(activityItems: [text], applicationActivities: nil)
    }

    func updateUIViewController(_: UIActivityViewController, context _: Context) {}
}
