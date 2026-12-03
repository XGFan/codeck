import Foundation

/// `ProjectSummary` in bindings.ts.
struct ProjectSummary: Codable, Hashable, Identifiable, Sendable {
    var id: String
    var path: String
    var displayName: String
    /// The project directory no longer exists on disk.
    var missing: Bool?
    var sessionCount: Int?
    var lastActiveMs: Double?
}

/// `SidebarProject` in bindings.ts: a Project added to the desktop's sidebar.
struct SidebarProject: Codable, Hashable, Sendable {
    var path: String
    var nest: Bool?
}

/// A row of the list's 「Project」: a Project with its Sessions counted.
struct ProjectGroup: Equatable, Identifiable {
    var id: String
    var name: String
    var count: Int
    var lastActiveMs: Double

    /// The Projects added to the desktop's sidebar, those under one with 「收拢子 Project」 each on its own (every Project
    /// while none is added), latest first; one without Sessions is left out.
    static func list(sessions: [SessionSummary], projects: [String: ProjectSummary], sidebar: [SidebarProject]?) -> [ProjectGroup] {
        let added = sidebar ?? []
        var out: [String: ProjectGroup] = [:]
        for s in sessions {
            if let g = out[s.projectId] {
                out[s.projectId]?.count += 1
                out[s.projectId]?.lastActiveMs = max(g.lastActiveMs, s.lastActiveMs)
            } else if let p = projects[s.projectId],
                      added.isEmpty || added.contains(where: { p.path == $0.path || ($0.nest == true && p.path.hasPrefix($0.path + "/")) }) {
                out[s.projectId] = ProjectGroup(id: p.id, name: p.displayName, count: 1, lastActiveMs: s.lastActiveMs)
            }
        }
        return out.values.sorted { ($0.lastActiveMs, $0.id) > ($1.lastActiveMs, $1.id) }
    }
}
