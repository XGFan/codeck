import SwiftUI

/// The Session's haa Workers and working Subagents, above the input card (the desktop's status tables): how many work,
/// and a line for each that does; a line opens its conversation, the head the whole list.
struct AgentsBar: View {
    let agents: [LiveAgent]
    let onOpen: ([String], String) -> Void
    let onList: () -> Void
    static let linesMax = 3

    var body: some View {
        let active = Array(agents.filter(\.active).prefix(Self.linesMax))
        VStack(spacing: 0) {
            Button(action: onList) {
                HStack(spacing: 6) {
                    Text(LiveAgent.counts(agents)).fontWeight(.medium).monospacedDigit()
                    Spacer(minLength: 0)
                    Image(systemName: "chevron.up").font(.system(size: 10, weight: .semibold))
                }
                .font(.caption)
                .foregroundStyle(.secondary)
                .padding(.horizontal, 14)
                .frame(minHeight: 34)
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint("查看全部")
            ForEach(active) { agent in
                Button { if let stack = agent.stack { onOpen(stack, agent.title) } } label: { line(agent) }
                    .buttonStyle(.plain)
                    // Not `disabled`, which would grey what the line says.
                    .allowsHitTesting(agent.stack != nil)
            }
        }
        .padding(.bottom, active.isEmpty ? 0 : 4)
        .glass(in: RoundedRectangle(cornerRadius: 18, style: .continuous))
    }

    private func line(_ agent: LiveAgent) -> some View {
        HStack(spacing: 8) {
            AgentDot(tone: agent.tone)
            Text(agent.name).fontWeight(.medium).lineLimit(1).layoutPriority(1)
            Text(agent.task).foregroundStyle(.secondary).lineLimit(1)
            Spacer(minLength: 0)
            AgentTime(agent: agent).foregroundStyle(.secondary).fixedSize()
            if let ctx = agent.ctx {
                Text("\(ctx)%").foregroundStyle(.secondary).monospacedDigit().fixedSize().accessibilityLabel("上下文 \(ctx)%")
            }
        }
        .font(.footnote)
        .padding(.horizontal, 14)
        .frame(minHeight: 36)
        .contentShape(Rectangle())
    }
}

/// All of them, with what a line has no room for; one connected and idle can be stopped, as in `TasksSheet`.
struct AgentsSheet: View {
    let agents: [LiveAgent]
    /// The Session's Connect while it takes commands.
    let conn: ConnState?
    let onOpen: ([String], String) -> Void
    @Environment(HostModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    @State private var error: String?
    @State private var stopping: Set<String> = []

    var body: some View {
        NavigationStack {
            List {
                section("Subagent", .subagent)
                section("haa Worker", .haa)
                if let error {
                    Section { Text(error).foregroundStyle(Palette.error).font(.footnote) }
                }
            }
            .overlay { if agents.isEmpty { ContentUnavailableView("没有 Subagent 或 haa Worker", systemImage: "person.2") } }
            .navigationTitle("Subagent 与 haa Worker")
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

    @ViewBuilder
    private func section(_ label: String, _ kind: LiveAgent.Kind) -> some View {
        let own = agents.filter { $0.kind == kind }
        if !own.isEmpty {
            Section(label) { ForEach(own, content: row) }
        }
    }

    private func row(_ agent: LiveAgent) -> some View {
        HStack(spacing: 10) {
            Button {
                guard let stack = agent.stack else { return }
                dismiss()
                onOpen(stack, agent.title)
            } label: {
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 3) {
                        HStack(spacing: 6) {
                            AgentDot(tone: agent.tone)
                            Text(agent.name).fontWeight(.medium).lineLimit(1)
                            Text(agent.state).font(.footnote).foregroundStyle(.secondary)
                            AgentTime(agent: agent).font(.footnote).foregroundStyle(.secondary)
                        }
                        if !agent.task.isEmpty { Text(agent.task).font(.footnote).lineLimit(3) }
                        if let doing = agent.doing {
                            Text("正在做：\(doing)").font(.caption).foregroundStyle(.secondary).lineLimit(2)
                        }
                        Text(details(agent)).font(.caption).foregroundStyle(.secondary)
                    }
                    Spacer(minLength: 0)
                    if agent.stack != nil {
                        Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(.tertiary)
                    }
                }
                .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .allowsHitTesting(agent.stack != nil)
            if let task = agent.taskId, let conn {
                Button("停止", role: .destructive) { stop(task, conn) }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                    .disabled(conn.state != .idle || stopping.contains(task))
            }
        }
    }

    private func details(_ agent: LiveAgent) -> String {
        [
            agent.model.isEmpty ? nil : agent.model,
            agent.ctx.map { "上下文 \($0)%" },
            agent.tokens.map { "\($0) tokens" },
        ].compactMap { $0 }.joined(separator: " · ")
    }

    private func stop(_ task: String, _ c: ConnState) {
        stopping.insert(task)
        error = nil
        Task {
            let r = await model.connect.command(c.conn, ["type": "stop_task", "task_id": .string(task)])
            stopping.remove(task)
            if !r.success { error = "停止失败：\(r.errorText)" }
        }
    }
}

private struct AgentDot: View {
    let tone: LiveAgent.Tone

    var body: some View {
        let color = switch tone {
        case .running: Palette.ok
        case .waiting: Palette.warn
        case .idle: Palette.idle
        case .dead: Palette.error
        }
        Circle().fill(color).frame(width: 7, height: 7)
    }
}

private struct AgentTime: View {
    let agent: LiveAgent

    var body: some View {
        TimelineView(.periodic(from: .now, by: agent.working ? 1 : 30)) { t in
            if let time = agent.time(at: t.date) { Text(time).monospacedDigit().lineLimit(1) }
        }
    }
}
