// Claude Code runs this inside its own process (a hooks module). `HOOK`, the command every ccrpc hook runs, is put in
// front by plugin.rs.
//
// Narration (progress notes) is text in the TUI, but Claude Code keeps it as thinking blocks, and MessageDisplay comes
// for text blocks only. This reports each narration block as MessageDisplay would, once the model finished it: the row
// is appended then, while the transcript may get it only later. Only its signature tells it from thinking (see
// `RawBlock::is_narration` in crates/transcript).
export const register = (on) => {
  on("session.append", { door: "response" }, ($, e, next) => {
    const [b] = e.message.content;
    if (e.agentId === undefined && b?.type === "thinking" && atob(b.signature ?? "").includes("B\tnarration")) {
      const input = { hook_event_name: "MessageDisplay", message_id: e.uuid, index: 0, final: true, delta: b.thinking };
      // Not awaited: the row is not held up.
      $.process.run(HOOK, { stdin: JSON.stringify(input) }).catch(() => {});
    }
    return next(e);
  });
};
