import SwiftUI

/// Pushed route to a Project's page.
struct ProjectRoute: Hashable {
    var id: String
}

/// A row of the list's 「Project」: the name, how many Sessions, and when the last was active.
struct ProjectRow: View {
    let group: ProjectGroup
    let now: Date

    var body: some View {
        NavigationLink(value: ProjectRoute(id: group.id)) {
            HStack(spacing: 12) {
                Image(systemName: "folder").font(.system(size: 16)).foregroundStyle(Palette.accentText)
                Text(group.name).font(.system(size: 16)).lineLimit(1)
                Spacer(minLength: 0)
                Text("\(group.count) · \(RelativeTime.format(Date(timeIntervalSince1970: group.lastActiveMs / 1000), now: now))")
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                Image(systemName: "chevron.right").font(.footnote.weight(.semibold)).foregroundStyle(.tertiary)
            }
            .padding(.horizontal, 16)
            .frame(minHeight: 52)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }
}

/// One Project's Sessions, latest first; 「+」 starts one in its directory, without asking.
struct ProjectView: View {
    let route: ProjectRoute
    let onStarted: (StartingRoute) -> Void
    @Environment(HostModel.self) private var model
    @State private var starting = false
    @State private var error: String?

    private var project: ProjectSummary? { model.projects[route.id] }

    var body: some View {
        TimelineView(.everyMinute) { context in
            ScrollView {
                RowCard(items: model.sessions.filter { $0.projectId == route.id }) {
                    SessionRecentRow(session: $0, now: context.date)
                }
                .padding(.horizontal, 16)
                .padding(.top, 8)
                .padding(.bottom, 88)
            }
        }
        .background(Color(uiColor: .systemGroupedBackground))
        .overlay(alignment: .bottomTrailing) {
            if let project, project.missing != true {
                NewSessionButton(busy: starting) { start(in: project.path) }
                    .disabled(starting || model.needsPairing)
            }
        }
        .navigationTitle(project?.displayName ?? "Project")
        .navigationBarTitleDisplayMode(.inline)
        .alert(error ?? "", isPresented: Binding(get: { error != nil }, set: { if !$0 { error = nil } })) {
            Button("好", role: .cancel) {}
        }
    }

    private func start(in cwd: String) {
        let gen = model.generation
        starting = true
        Task {
            defer { starting = false }
            do {
                let conn = try await model.connect.startNew(cwd: cwd)
                guard model.generation == gen else { return }
                onStarted(StartingRoute(conn: conn, cwd: cwd))
            } catch {
                guard model.generation == gen else { return }
                self.error = "新建 Session 失败：\(ConnectStore.text(error))"
            }
        }
    }
}

/// The round 「+」 at the bottom right.
struct NewSessionButton: View {
    var busy = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Group {
                if busy {
                    ProgressView().tint(.white)
                } else {
                    Image(systemName: "plus").font(.system(size: 22, weight: .semibold))
                }
            }
            .foregroundStyle(.white)
            .frame(width: 56, height: 56)
            .background(Palette.accent, in: Circle())
            .shadow(color: Palette.accent.opacity(0.35), radius: 10, y: 6)
        }
        .padding(.trailing, 16)
        .padding(.bottom, 16)
        .accessibilityLabel("新建 Session")
    }
}
