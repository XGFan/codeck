import Foundation

/// What is typed in a Session's input box and not sent yet.
struct ComposerDraft {
    var text = ""
    var images: [ComposerImage] = []
}

struct CommandFailure: Error {
    var text: String
}

/// The drafts, by Session (state/drafts.ts): the text outlives the app, the photos last until it quits.
extension ConnectStore {
    static let draftsKey = "codeck.connect.drafts"

    /// A new Session has no id before its first prompt: its draft is the Connect's, and is not saved.
    private func key(_ c: ConnState) -> String { c.sessionId ?? c.conn }

    func draft(for c: ConnState) -> ComposerDraft {
        loadDrafts()
        return drafts[key(c)] ?? ComposerDraft()
    }

    func keepDraft(_ text: String, _ images: [ComposerImage], for c: ConnState) {
        loadDrafts()
        // A photo still on its way to the Host is not kept: nothing would finish it once the page is gone.
        let draft = ComposerDraft(text: text, images: images.filter { $0.path != nil })
        let blank = text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty
        drafts[key(c)] = blank && draft.images.isEmpty ? nil : draft
        saveDrafts()
    }

    /// The Connect went on to another Session, and its input box with it.
    func dropDraft(sessionId: String?, conn: String) {
        drafts[sessionId ?? conn] = nil
        saveDrafts()
    }

    /// Photos went out with a prompt: kept to give them back should it be taken from the queue, whose items have only
    /// their paths.
    func rememberImages(_ images: [ComposerImage]) {
        sentImages.removeAll { old in images.contains { $0.path == old.path } }
        sentImages = Array((sentImages + images).suffix(50))
    }

    /// Interrupts the turn: what waits in the queue goes out at once (`send_now`).
    func sendQueueNow(_ c: ConnState, _ sessionId: String) async {
        let r = await command(c.conn, ["type": "send_now"])
        if !r.success { setError(sessionId, "立即发送失败：\(r.errorText)") }
    }

    /// Takes what the person queued back out of Claude Code's queue (`edit_queue`, ↑ in the terminal), as a draft.
    func editQueue(_ c: ConnState) async -> Result<ComposerDraft, CommandFailure> {
        let r = await command(c.conn, ["type": "edit_queue"])
        guard r.success, let items = r.data?["items"], let data = try? JSONEncoder().encode(items),
              let queue = try? JSONDecoder().decode([QueueItem].self, from: data)
        else { return .failure(CommandFailure(text: r.errorText)) }
        return .success(Self.takenBack(queue, sent: sentImages))
    }

    /// The items one per line, oldest first (composer/queue.ts). `[Image #n]` in the text are the item's `images`; one
    /// not sent from here is left out, and an item that was only such images is gone.
    static func takenBack(_ items: [QueueItem], sent: [ComposerImage]) -> ComposerDraft {
        let lines = items
            .map { $0.text.replacingOccurrences(of: #"\[Image #\d+\] ?"#, with: "", options: .regularExpression) }
            .filter { !$0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty }
        let images = items.flatMap { $0.images ?? [] }.compactMap { path in sent.last { $0.path == path } }
        return ComposerDraft(text: lines.joined(separator: "\n"), images: images)
    }

    private func loadDrafts() {
        guard !draftsLoaded else { return }
        draftsLoaded = true
        let saved = draftDefaults.dictionary(forKey: Self.draftsKey) as? [String: String] ?? [:]
        drafts = saved.mapValues { ComposerDraft(text: $0) }
    }

    private func saveDrafts() {
        let texts = drafts.filter { UUID(uuidString: $0.key) != nil && !$0.value.text.isEmpty }.mapValues(\.text)
        draftDefaults.set(texts, forKey: Self.draftsKey)
    }
}
