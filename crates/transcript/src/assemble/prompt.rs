//! `PromptOrigin` classification; `<command-name>`, `<task-notification>`,
//! `<teammate-message>` and agent-to-agent message parsing.

use crate::model::{PeerSource, PromptOrigin, RelayedMessage, TeammateEvent};
use crate::raw::RawEntry;

/// Start of the line Claude Code puts before a message relayed from another agent
/// (`<teammate-message>`, `<cross-session-message>`, `<agent-message>`): "…sent a message:" or
/// "…sent a message while you were working:".
const RELAY_PREAMBLE: &str = "Another Claude session sent a message";
/// What a plugin's message starts with: `The <name> plugin sent a message:`.
const PLUGIN_PREAMBLE: (&str, &str) = ("The ", " plugin sent a message:");
/// What Claude Code wraps a coordinator message in (agent file, `origin.kind` `coordinator`).
const COORDINATOR_PREAMBLE: &str = "The coordinator sent a message while you were working:";
const COORDINATOR_SUFFIX: &str = "Address this before completing your current task.";

/// Title / first-prompt length cap in characters.
pub const TITLE_CHARS: usize = 120;

/// Text of a user message: the plain string content, or its `text` blocks joined by `\n`;
/// `<pasted_content>` tags removed ([`unwrap_pasted`]).
pub fn user_text(e: &RawEntry) -> String {
    if let Some(t) = e.content_text() {
        return unwrap_pasted(t);
    }
    let mut out = String::new();
    for b in e.blocks() {
        if b.block_type() == "text"
            && let Some(t) = b.text_str()
        {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&t);
        }
    }
    unwrap_pasted(&out)
}

/// A prompt without the `<pasted_content id="xxxx">` … `</pasted_content id="xxxx">` tags Claude
/// Code may put around a long paste (an account-level switch): the text as it was sent. Each tag
/// goes with the line break or space it adds on its inner side; the blank lines it puts before the
/// paste go too when nothing was typed before it (`\n\n<pasted_content …>` from an empty box).
pub fn unwrap_pasted(s: &str) -> String {
    const OPEN: &str = "<pasted_content id=\"";
    const CLOSE: &str = "</pasted_content id=\"";
    if !s.contains("pasted_content id=\"") {
        return s.to_string();
    }
    // `<tag id="` + 4 hex digits + `">` at the start of `rest`: its length.
    let tag_len = |rest: &str, head: &str| -> Option<usize> {
        let id = rest.strip_prefix(head)?.get(..4)?;
        (id.bytes().all(|b| b.is_ascii_hexdigit()) && rest[head.len() + 4..].starts_with("\">"))
            .then_some(head.len() + 6)
    };
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if let Some(n) = tag_len(rest, OPEN) {
            if out.trim().is_empty() {
                out.clear();
            }
            i += n;
            if s[i..].starts_with(['\n', ' ']) {
                i += 1;
            }
            continue;
        }
        if let Some(n) = tag_len(rest, CLOSE) {
            if out.ends_with(['\n', ' ']) {
                out.pop();
            }
            i += n;
            continue;
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Slash-command and `!` shell bookkeeping that Claude Code records as user entries: the
/// command line, its caveat and its output. Not a prompt of the person's.
pub fn is_command_record(s: &str) -> bool {
    let t = s.trim_start();
    t.starts_with("<local-command-caveat>")
        || t.starts_with("<command-name>")
        || t.starts_with("<command-message>")
        || t.starts_with("<local-command-stdout>")
        || t.starts_with("<local-command-stderr>")
        || t.starts_with("<bash-input>")
        || t.starts_with("<bash-stdout>")
        || t.starts_with("<bash-stderr>")
}

/// Claude Code's own note of an interruption (Esc, a denial that stops the turn):
/// `[Request interrupted by user]`, `[Request interrupted by user for tool use]`.
pub fn is_interruption(s: &str) -> bool {
    s.starts_with("[Request interrupted by user")
}

/// The fields of a `<task-notification>` (a background task's end, recorded as a user message).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskNotice {
    pub task_id: Option<String>,
    pub tool_use_id: Option<String>,
    pub status: Option<String>,
    pub summary: Option<String>,
}

/// `text` (leading whitespace ignored) as a `<task-notification>`.
pub fn task_notification(text: &str) -> Option<TaskNotice> {
    let t = text.trim_start();
    t.starts_with("<task-notification>")
        .then(|| notice_fields(t))
}

fn notice_fields(t: &str) -> TaskNotice {
    TaskNotice {
        task_id: tag(t, "task-id"),
        tool_use_id: tag(t, "tool-use-id"),
        status: tag(t, "status"),
        // Claude Code escapes it as XML text: a command's `>` arrives as `&gt;`.
        summary: tag(t, "summary").map(|v| unescape_xml(&v)),
    }
}

/// XML text back to what was written (`&amp;` last, so `&amp;gt;` stays `&gt;`).
pub(crate) fn unescape_xml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// Classifies a user entry that is neither a tool result nor a compact summary.
pub fn classify(e: &RawEntry, text: &str) -> PromptOrigin {
    let origin_kind = e.origin.as_ref().and_then(|o| o.kind.as_deref());
    // Recorded as meta, but it is the next thing the agent was asked to do.
    if origin_kind == Some("coordinator") {
        return PromptOrigin::Coordinator;
    }
    // Marked meta when it arrives while the Session is idle, but it is a message to read.
    if let Some(peer) = peer_origin(e, text) {
        return peer;
    }
    if e.is_meta == Some(true) {
        return PromptOrigin::Meta;
    }
    let t = text.trim_start();
    if origin_kind == Some("task-notification") || t.starts_with("<task-notification>") {
        let n = notice_fields(t);
        return PromptOrigin::TaskNotification {
            task_id: n.task_id,
            tool_use_id: n.tool_use_id,
            status: n.status,
            summary: n.summary,
        };
    }
    let teammate = strip_relay_preamble(t);
    if teammate.starts_with("<teammate-message") {
        return PromptOrigin::Teammate {
            teammate_id: attr(teammate, "teammate_id"),
            color: attr(teammate, "color"),
            summary: attr(teammate, "summary"),
        };
    }
    if (t.starts_with("<command-name>") || t.starts_with("<command-message>"))
        && let Some(name) = tag(t, "command-name")
    {
        // Claude Code stores the name as typed ("/release"); a few entries omit the slash.
        return PromptOrigin::Command {
            name: format!("/{}", name.trim_start_matches('/')),
            args: tag(t, "command-args").unwrap_or_default(),
            system: e.system_record,
        };
    }
    // A `!` shell command: typed by the user, like a slash command.
    if t.starts_with("<bash-input>")
        && let Some(line) = tag(t, "bash-input")
    {
        return PromptOrigin::Command {
            name: "!".into(),
            args: line,
            system: false,
        };
    }
    if t.starts_with("<local-command-stdout>")
        || t.starts_with("<local-command-stderr>")
        || t.starts_with("<bash-stdout>")
        || t.starts_with("<bash-stderr>")
    {
        return PromptOrigin::CommandOutput;
    }
    if t.starts_with("<local-command-caveat>") || t.starts_with("<system-reminder>") {
        return PromptOrigin::Meta;
    }
    PromptOrigin::Human
}

/// Tags wrapping a command's output in a [`PromptOrigin::CommandOutput`] prompt.
const OUTPUT_TAGS: [&str; 4] = [
    "local-command-stdout",
    "local-command-stderr",
    "bash-stdout",
    "bash-stderr",
];

/// A command output with nothing inside its tags (`<local-command-stdout></local-command-stdout>`).
pub fn is_empty_output(text: &str) -> bool {
    let mut rest = text.to_owned();
    for t in OUTPUT_TAGS {
        rest = rest
            .replace(&format!("<{t}>"), "")
            .replace(&format!("</{t}>"), "");
    }
    rest.trim().is_empty()
}

/// A human or command prompt typed by the user: counts as a message, can head a Branch and
/// supplies the title. Excludes other origins (`peer`, …), meta, outputs and notifications.
pub fn is_human(e: &RawEntry, origin: &PromptOrigin) -> bool {
    let kind_ok = match e.origin.as_ref().and_then(|o| o.kind.as_deref()) {
        None | Some("human") => true,
        Some(_) => false,
    };
    kind_ok && matches!(origin, PromptOrigin::Human | PromptOrigin::Command { .. })
}

/// [`is_human`] for any entry: a `user` entry that is not a tool result or compact summary and
/// classifies as a human or command prompt. Shared by assembly, the index and text extraction.
pub fn is_human_prompt(e: &RawEntry) -> bool {
    if e.entry_type() != "user" || e.is_tool_result() || e.is_compact_summary == Some(true) {
        return false;
    }
    let text = user_text(e);
    is_human(e, &classify(e, &text))
}

/// Title form of a prompt: `"name args"` for a command (`"!line"` for a `!` shell command), else
/// the text; whitespace collapsed, truncated to [`TITLE_CHARS`] characters.
pub fn title_text(origin: &PromptOrigin, text: &str) -> String {
    let raw = match origin {
        PromptOrigin::Command { name, args, .. } if name == "!" => format!("!{args}"),
        PromptOrigin::Command { name, args, .. } => format!("{name} {args}"),
        _ => text.to_owned(),
    };
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, TITLE_CHARS)
}

/// First `n` characters of `s`.
pub fn truncate_chars(s: &str, n: usize) -> String {
    match s.char_indices().nth(n) {
        Some((i, _)) => s[..i].to_owned(),
        None => s.to_owned(),
    }
}

/// Value of `name="…"` in the opening tag at the start of `s`; `None` when absent or empty.
/// `text` without the line Claude Code puts before a message relayed from another agent.
fn strip_relay_preamble(text: &str) -> &str {
    let t = text.trim_start();
    if t.starts_with(RELAY_PREAMBLE)
        && let Some((line, rest)) = t.split_once('\n')
        && line.trim_end().ends_with(':')
    {
        return rest.trim_start();
    }
    t
}

/// A message another agent sent with SendMessage (`<cross-session-message>` from another
/// Session, `<agent-message>` from a Subagent or Teammate of this one), or a plugin's.
fn peer_origin(e: &RawEntry, text: &str) -> Option<PromptOrigin> {
    let t = strip_relay_preamble(text);
    if t.starts_with("<cross-session-message") {
        return Some(PromptOrigin::Peer {
            source: PeerSource::Session,
            from: attr(t, "from-name").or_else(|| attr(t, "from")),
        });
    }
    if t.starts_with("<agent-message") {
        return Some(PromptOrigin::Peer {
            source: PeerSource::Agent,
            from: attr(t, "from"),
        });
    }
    let (open, close) = PLUGIN_PREAMBLE;
    let named = text
        .trim_start()
        .strip_prefix(open)
        .and_then(|rest| rest.split_once(close))
        .map(|(name, _)| name.trim())
        .filter(|name| !name.is_empty() && !name.contains('\n'));
    let plugin = e.origin.as_ref().and_then(|o| o.kind.as_deref()) == Some("plugin");
    (named.is_some() || plugin).then(|| PromptOrigin::Peer {
        source: PeerSource::Plugin,
        from: named.map(str::to_owned),
    })
}

/// A message another agent or a plugin sent, from its text alone (a plugin's only by its
/// `The <name> plugin sent a message:` line): where it came from and its messages, as
/// [`relayed_messages`] gives them. `None` for any other text.
pub fn peer_text(text: &str) -> Option<(PeerSource, Vec<RelayedMessage>)> {
    let Some(PromptOrigin::Peer { source, from }) = peer_origin(&RawEntry::default(), text) else {
        return None;
    };
    Some((source, peer_messages(text, from.as_deref())))
}

/// `origin.kind` values classified here; any other is reported by [`unrecognized_mark`].
const KNOWN_ORIGIN_KINDS: &[&str] = &[
    "human",
    "task-notification",
    "coordinator",
    "peer",
    "plugin",
    // Claude Code going on by itself once a usage limit has reset; meta, not shown.
    "auto-continuation",
];

/// Why a `user` entry looks machine-made although it would show as typed by the user, or is
/// hidden for an origin not classified here: an unrecognized leading tag (`<name>`) or
/// `origin.kind`. For the diagnostics, so new kinds of messages surface there.
pub fn unrecognized_mark(e: &RawEntry) -> Option<String> {
    if e.entry_type() != "user" || e.is_tool_result() || e.is_compact_summary == Some(true) {
        return None;
    }
    let kind = e.origin.as_ref().and_then(|o| o.kind.as_deref());
    let unknown_kind = kind
        .filter(|k| !KNOWN_ORIGIN_KINDS.contains(k))
        .map(|k| format!("origin.kind: {k}"));
    let text = user_text(e);
    match classify(e, &text) {
        PromptOrigin::Human => {
            let t = strip_relay_preamble(&text);
            let tag: String = t
                .strip_prefix('<')
                .map(|rest| {
                    rest.chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
                        .collect()
                })
                .unwrap_or_default();
            let tag = (tag.chars().next().is_some_and(|c| c.is_ascii_alphabetic()))
                .then(|| format!("<{tag}>"));
            tag.or(unknown_kind)
        }
        PromptOrigin::Meta => unknown_kind,
        _ => None,
    }
}

/// One `<teammate-message>` of a relayed message (a message may hold several).
#[derive(Debug, Clone, PartialEq)]
pub struct TeammateMessage {
    pub teammate_id: Option<String>,
    pub color: Option<String>,
    pub summary: Option<String>,
    pub body: String,
}

/// The `<teammate-message>` blocks of a relayed message, in order.
pub fn teammate_messages(text: &str) -> Vec<TeammateMessage> {
    const OPEN: &str = "<teammate-message";
    const CLOSE: &str = "</teammate-message>";
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(OPEN) {
        let block = &rest[at..];
        let (Some(gt), Some(end)) = (block.find('>'), block.find(CLOSE)) else {
            break;
        };
        if gt > end {
            break;
        }
        out.push(TeammateMessage {
            teammate_id: attr(block, "teammate_id"),
            color: attr(block, "color"),
            summary: attr(block, "summary"),
            body: block[gt + 1..end].trim().to_owned(),
        });
        rest = &block[end + CLOSE.len()..];
    }
    out
}

/// The messages of a prompt relayed from other agents (`origin` `Teammate` or `Peer`), in order;
/// none for any other prompt. A relayed prompt with no block of its kind is one message: its text.
pub fn relayed_messages(origin: &PromptOrigin, text: &str) -> Vec<RelayedMessage> {
    match origin {
        PromptOrigin::Teammate { .. } => {
            let found = teammate_messages(text);
            if found.is_empty() {
                return vec![plain_message(None, text.trim())];
            }
            found
                .into_iter()
                .map(|m| {
                    let event = teammate_event(&m);
                    let summary = own_summary(m.summary, &m.body);
                    RelayedMessage {
                        event,
                        preview: preview_of(summary.as_deref(), &m.body),
                        from: m.teammate_id,
                        address: None,
                        color: m.color,
                        summary,
                        body: m.body,
                    }
                })
                .collect()
        }
        PromptOrigin::Peer { from, .. } => peer_messages(text, from.as_deref()),
        _ => Vec::new(),
    }
}

fn plain_message(from: Option<&str>, body: &str) -> RelayedMessage {
    RelayedMessage {
        from: from.map(str::to_owned),
        address: None,
        color: None,
        summary: None,
        body: body.to_owned(),
        preview: preview_of(None, body),
        event: None,
    }
}

/// Each `<cross-session-message from="…" from-name="…">` / `<agent-message from="…">` block of a
/// message from another agent, the sender falling back to `from`; with no such block it is a
/// plugin's: its text after the `The <name> plugin sent a message:` line.
fn peer_messages(text: &str, from: Option<&str>) -> Vec<RelayedMessage> {
    const TAGS: [&str; 2] = ["cross-session-message", "agent-message"];
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let next = TAGS
            .iter()
            .filter_map(|t| find_open(rest, t).map(|at| (at, *t)))
            .min();
        let Some((at, name)) = next else { break };
        let block = &rest[at..];
        let close = format!("</{name}>");
        let (Some(gt), Some(end)) = (block.find('>'), block.find(&close)) else {
            break;
        };
        if gt > end {
            break;
        }
        let address = (name == TAGS[0]).then(|| attr(block, "from")).flatten();
        let body = block[gt + 1..end].trim();
        out.push(RelayedMessage {
            from: attr(block, "from-name")
                .or_else(|| attr(block, "from"))
                .or_else(|| from.map(str::to_owned)),
            address,
            ..plain_message(None, body)
        });
        rest = &block[end + close.len()..];
    }
    if !out.is_empty() {
        return out;
    }
    let t = text.trim();
    let (open, close) = PLUGIN_PREAMBLE;
    let body = t
        .strip_prefix(open)
        .and_then(|r| r.split_once(close))
        .filter(|(name, _)| !name.is_empty() && !name.contains('\n'))
        .map_or(t, |(_, body)| body.trim_start());
    vec![plain_message(from, body)]
}

/// Where `<name` opens a tag in `s` (followed by whitespace or `>`).
fn find_open(s: &str, name: &str) -> Option<usize> {
    let open = format!("<{name}");
    let mut from = 0;
    while let Some(i) = s[from..].find(&open) {
        let at = from + i;
        match s[at + open.len()..].chars().next() {
            Some(c) if c.is_whitespace() || c == '>' => return Some(at),
            _ => from = at + open.len(),
        }
    }
    None
}

/// A message body that is a JSON object.
fn json_object(body: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    if !body.starts_with('{') {
        return None;
    }
    match serde_json::from_str(body).ok()? {
        serde_json::Value::Object(o) => Some(o),
        _ => None,
    }
}

/// A string field of a JSON message, trimmed; `None` when absent or empty.
fn json_str(v: &serde_json::Map<String, serde_json::Value>, key: &str) -> Option<String> {
    let s = v.get(key)?.as_str()?.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// What a teammate's JSON message says ([`TeammateEvent`]); `None` for plain text and for kinds
/// not known here (shown as reports).
pub fn teammate_event(m: &TeammateMessage) -> Option<TeammateEvent> {
    let v = json_object(&m.body)?;
    let who = || json_str(&v, "from").or_else(|| m.teammate_id.clone());
    match v.get("type")?.as_str()? {
        "idle_notification" => {
            let failed = v.get("idleReason").and_then(|r| r.as_str()) == Some("failed");
            Some(match json_str(&v, "result") {
                Some(result) => TeammateEvent::Done {
                    who: who(),
                    result,
                    failed,
                },
                None if failed => TeammateEvent::Failed {
                    who: who(),
                    reason: json_str(&v, "failureReason"),
                },
                None => TeammateEvent::Idle { who: who() },
            })
        }
        "shutdown_approved" => Some(TeammateEvent::Exited {
            who: who(),
            system: false,
        }),
        "teammate_terminated" => {
            let message = json_str(&v, "message")?;
            let name = message
                .strip_suffix('.')
                .unwrap_or(&message)
                .strip_suffix(" has shut down")
                .filter(|n| !n.is_empty() && !n.contains('\n'))?;
            Some(TeammateEvent::Exited {
                who: Some(name.to_owned()),
                system: true,
            })
        }
        "task_assignment" => Some(TeammateEvent::Task {
            who: json_str(&v, "assignedBy").or_else(|| m.teammate_id.clone()),
            task_id: json_str(&v, "taskId"),
            subject: json_str(&v, "subject"),
        }),
        _ => None,
    }
}

/// One line for a relayed message: its `summary`; a JSON message's `summary`, else its `type`;
/// else its first line that says anything.
fn preview_of(summary: Option<&str>, body: &str) -> String {
    if let Some(s) = summary {
        return s.to_owned();
    }
    if let Some(v) = json_object(body) {
        return json_str(&v, "summary")
            .or_else(|| json_str(&v, "type"))
            .unwrap_or_default();
    }
    body.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn attr(s: &str, name: &str) -> Option<String> {
    let open = &s[..s.find('>')?];
    let key = format!(" {name}=\"");
    let start = open.find(&key)? + key.len();
    let end = open[start..].find('"')? + start;
    let v = open[start..end].trim();
    // Claude Code escapes what it writes into an attribute (`&quot;` for a quote in a summary).
    (!v.is_empty()).then(|| unescape_xml(v))
}

/// A relayed message's `summary` when it says something of its own. For a sender that gave none,
/// Claude Code fills in the start of the message cut off with `…`, which only repeats the body.
fn own_summary(summary: Option<String>, body: &str) -> Option<String> {
    let s = summary?;
    let squeeze = |t: &str| t.split_whitespace().collect::<String>();
    let cut = s.trim_end().strip_suffix('…').map(squeeze);
    match cut {
        Some(head) if squeeze(body).starts_with(&head) => None,
        _ => Some(s),
    }
}

/// A coordinator message without Claude Code's wrapper sentences.
pub fn coordinator_body(text: &str) -> String {
    let t = text.trim();
    let t = t.strip_prefix(COORDINATOR_PREAMBLE).unwrap_or(t);
    let t = t.trim_end().strip_suffix(COORDINATOR_SUFFIX).unwrap_or(t);
    t.trim().to_owned()
}

/// Inner text of the first `<name>…</name>` in `s`, trimmed; `None` when absent or empty.
pub fn tag(s: &str, name: &str) -> Option<String> {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    let start = s.find(&open)? + open.len();
    let end = s[start..].find(&close)? + start;
    let v = s[start..end].trim();
    (!v.is_empty()).then(|| v.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(json: &str) -> RawEntry {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn classifies_commands_notifications_and_outputs() {
        let e = entry(r#"{"type":"user","message":{"content":"x"}}"#);
        let cmd = "<command-message>release</command-message>\n<command-name>/release</command-name>\n<command-args>v1.2.0</command-args>";
        let o = classify(&e, cmd);
        assert_eq!(
            o,
            PromptOrigin::Command {
                name: "/release".into(),
                args: "v1.2.0".into(),
                system: false,
            }
        );
        assert_eq!(title_text(&o, cmd), "/release v1.2.0");
        let bare = "<command-message>codex-cli-runtime</command-message>\n<command-name>codex-cli-runtime</command-name>";
        assert!(
            matches!(classify(&e, bare), PromptOrigin::Command { name, .. } if name == "/codex-cli-runtime")
        );
        assert!(is_human(&e, &o));

        let bang = "<bash-input>goland .</bash-input>";
        let o = classify(&e, bang);
        assert_eq!(
            o,
            PromptOrigin::Command {
                name: "!".into(),
                args: "goland .".into(),
                system: false,
            }
        );
        assert_eq!(title_text(&o, bang), "!goland .");
        assert!(is_human(&e, &o));
        assert_eq!(
            classify(
                &e,
                "<bash-stdout>ok</bash-stdout><bash-stderr></bash-stderr>"
            ),
            PromptOrigin::CommandOutput
        );

        let n = "<task-notification>\n<task-id>a1</task-id>\n<tool-use-id>toolu_1</tool-use-id>\n<status>completed</status>\n<summary>done</summary>\n</task-notification>";
        match classify(&e, n) {
            PromptOrigin::TaskNotification {
                task_id,
                tool_use_id,
                status,
                summary,
            } => {
                assert_eq!(task_id.as_deref(), Some("a1"));
                assert_eq!(tool_use_id.as_deref(), Some("toolu_1"));
                assert_eq!(status.as_deref(), Some("completed"));
                assert_eq!(summary.as_deref(), Some("done"));
            }
            o => panic!("unexpected {o:?}"),
        }
        let cmd = "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n<summary>Background command \"a &gt; b.log 2&gt;&amp;1 &amp;&amp; echo &amp;gt;\" completed (exit code 0)</summary>\n</task-notification>";
        match classify(&e, cmd) {
            PromptOrigin::TaskNotification { summary, .. } => assert_eq!(
                summary.as_deref(),
                Some("Background command \"a > b.log 2>&1 && echo &gt;\" completed (exit code 0)")
            ),
            o => panic!("unexpected {o:?}"),
        }
        assert_eq!(
            classify(&e, "<local-command-stdout>ok</local-command-stdout>"),
            PromptOrigin::CommandOutput
        );
        assert!(is_empty_output(
            "<local-command-stdout> </local-command-stdout>"
        ));
        assert!(!is_empty_output(
            "<local-command-stdout>ok</local-command-stdout>"
        ));
        let meta = entry(r#"{"type":"user","isMeta":true}"#);
        assert_eq!(classify(&meta, "hi"), PromptOrigin::Meta);
        let peer = entry(r#"{"type":"user","origin":{"kind":"peer"}}"#);
        assert!(!is_human(&peer, &classify(&peer, "hi")));
    }

    #[test]
    fn splits_a_relayed_message_into_its_teammate_messages() {
        let text = "Another Claude session sent a message:\n<teammate-message teammate_id=\"a\" color=\"blue\" summary=\"s\">\nreport\n</teammate-message>\n\n<teammate-message teammate_id=\"system\">\n{\"type\":\"teammate_terminated\"}\n</teammate-message>\n\nThis came from another Claude session";
        let m = teammate_messages(text);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m[0],
            TeammateMessage {
                teammate_id: Some("a".into()),
                color: Some("blue".into()),
                summary: Some("s".into()),
                body: "report".into(),
            }
        );
        assert_eq!(m[1].teammate_id.as_deref(), Some("system"));
        assert_eq!(m[1].body, "{\"type\":\"teammate_terminated\"}");
        assert!(teammate_messages("no tags").is_empty());
    }

    /// A relayed prompt of teammate messages, each `(tag attributes, body)`.
    fn relayed(blocks: &[(&str, String)]) -> Vec<RelayedMessage> {
        let body: Vec<String> = blocks
            .iter()
            .map(|(attrs, body)| format!("<teammate-message {attrs}>\n{body}\n</teammate-message>"))
            .collect();
        let text = format!(
            "Another Claude session sent a message:\n{}\n\nThis came from another Claude session",
            body.join("\n\n")
        );
        let origin = PromptOrigin::Teammate {
            teammate_id: None,
            color: None,
            summary: None,
        };
        relayed_messages(&origin, &text)
    }

    const A: &str = r#"teammate_id="line-a" color="blue""#;

    #[test]
    fn a_teammates_round_ends_with_its_result_just_idle_or_failed() {
        let who = Some("line-a".to_owned());
        let done = r#"{"type":"idle_notification","from":"line-a","idleReason":"available","result":"Done.\n\n- a"}"#;
        let idle = r#"{"type":"idle_notification","from":"line-a","idleReason":"available"}"#;
        let failed = r#"{"type":"idle_notification","from":"line-a","idleReason":"failed","failureReason":"API Error"}"#;
        let m = relayed(&[(A, done.into()), (A, idle.into()), (A, failed.into())]);
        assert_eq!(
            m.iter().map(|m| m.event.clone()).collect::<Vec<_>>(),
            [
                Some(TeammateEvent::Done {
                    who: who.clone(),
                    result: "Done.\n\n- a".into(),
                    failed: false
                }),
                Some(TeammateEvent::Idle { who: who.clone() }),
                Some(TeammateEvent::Failed {
                    who: who.clone(),
                    reason: Some("API Error".into())
                }),
            ]
        );
        assert!(m.iter().all(|m| m.color.as_deref() == Some("blue")));
    }

    #[test]
    fn a_teammates_shutdown_and_a_task_assignment_say_who() {
        let m = relayed(&[
            (
                r#"teammate_id="system""#,
                r#"{"type":"teammate_terminated","message":"line-a has shut down."}"#.into(),
            ),
            (A, r#"{"type":"shutdown_approved","from":"line-a"}"#.into()),
            (
                r#"teammate_id="team-lead""#,
                r#"{"type":"task_assignment","taskId":"6","subject":"Write docs","assignedBy":"team-lead"}"#.into(),
            ),
            (r#"teammate_id="system""#, r#"{"type":"teammate_terminated"}"#.into()),
        ]);
        assert_eq!(
            m[0].event,
            Some(TeammateEvent::Exited {
                who: Some("line-a".into()),
                system: true
            })
        );
        assert_eq!(
            m[1].event,
            Some(TeammateEvent::Exited {
                who: Some("line-a".into()),
                system: false
            })
        );
        assert_eq!(
            m[2].event,
            Some(TeammateEvent::Task {
                who: Some("team-lead".into()),
                task_id: Some("6".into()),
                subject: Some("Write docs".into())
            })
        );
        // Names nobody: a report as it is.
        assert_eq!(m[3].event, None);
    }

    #[test]
    fn reports_are_previewed_by_summary_json_type_or_first_line() {
        let m = relayed(&[
            (
                r#"teammate_id="line-a" summary="Stage one""#,
                "Stage one done.".into(),
            ),
            (A, "\n  And the tests pass.\nMore.".into()),
            (A, r#"{"type":"plan_approval_request"}"#.into()),
        ]);
        assert!(m.iter().all(|m| m.event.is_none()));
        assert_eq!(
            m.iter().map(|m| m.preview.as_str()).collect::<Vec<_>>(),
            ["Stage one", "And the tests pass.", "plan_approval_request"]
        );
        assert_eq!(m[0].from.as_deref(), Some("line-a"));
        assert_eq!(m[0].summary.as_deref(), Some("Stage one"));
        assert_eq!(m[0].body, "Stage one done.");
    }

    #[test]
    fn a_summary_is_unescaped_and_dropped_when_it_only_starts_the_body() {
        // As recorded (2.1.329): no summary given, so Claude Code wrote the message's start, cut
        // off, with its quotes escaped.
        let body = "协议 6 冲突：`cancel_queue {id}` 的 `id` 是同一个键（`{\"id\":\"c1\",\"type\":\"cancel_queue\"}` 写不出来）。别的端请按 `queue_id` 发。";
        let m = relayed(&[
            (
                r#"teammate_id="ccrpc6" color="yellow" summary="协议 6 冲突：`cancel_queue {id}` 的 `id` 是同一个键（`{&quot;id&quot;:&quot;c1&quot;,&quot;type&quot;:&quot;canc…""#,
                body.into(),
            ),
            // A summary of the sender's own, with a quote in it.
            (
                r#"teammate_id="a" summary="Review: &quot;REQUEST CHANGES&quot; &amp; why""#,
                "Review: two defects.".into(),
            ),
            // A heading that starts the body, not cut off: the sender's own.
            (
                r#"teammate_id="a" summary="五条结论""#,
                "五条结论（已复核）：\n1. …".into(),
            ),
        ]);
        assert_eq!(m[0].summary, None);
        assert_eq!(m[0].preview, body);
        assert_eq!(
            m[1].summary.as_deref(),
            Some(r#"Review: "REQUEST CHANGES" & why"#)
        );
        assert_eq!(m[1].preview, r#"Review: "REQUEST CHANGES" & why"#);
        assert_eq!(m[2].summary.as_deref(), Some("五条结论"));
    }

    #[test]
    fn messages_from_other_agents_come_out_of_their_wrappers() {
        let peer = |source, from: Option<&str>| PromptOrigin::Peer {
            source,
            from: from.map(str::to_owned),
        };
        let text = "Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/1.sock\" from-name=\"codeck-99\">\nURGENT\n</cross-session-message>\n\n<agent-message from=\"w2\">\nhi\n</agent-message>\n\nThis came from another Claude session";
        let m = relayed_messages(&peer(PeerSource::Session, Some("codeck-99")), text);
        assert_eq!(m.len(), 2);
        assert_eq!(
            (
                m[0].from.as_deref(),
                m[0].address.as_deref(),
                m[0].body.as_str()
            ),
            (Some("codeck-99"), Some("uds:/tmp/1.sock"), "URGENT")
        );
        assert_eq!(
            (
                m[1].from.as_deref(),
                m[1].address.as_deref(),
                m[1].body.as_str()
            ),
            (Some("w2"), None, "hi")
        );
        // A plugin's message is its text after the opening line.
        let m = relayed_messages(
            &peer(PeerSource::Plugin, Some("plannotator")),
            "The plannotator plugin sent a message:\nFeedback.",
        );
        assert_eq!(m.len(), 1);
        assert_eq!(
            (
                m[0].from.as_deref(),
                m[0].body.as_str(),
                m[0].preview.as_str()
            ),
            (Some("plannotator"), "Feedback.", "Feedback.")
        );
        // A prompt that is not relayed has none.
        assert!(relayed_messages(&PromptOrigin::Human, text).is_empty());
    }

    #[test]
    fn peer_text_reads_the_sender_and_messages_from_the_text() {
        let session = "Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/1.sock\" from-name=\"codeck-99\">\nURGENT\nsecond line\n</cross-session-message>\n\nThis came from another Claude session";
        let (source, m) = peer_text(session).unwrap();
        assert_eq!(source, PeerSource::Session);
        assert_eq!(
            (m.len(), m[0].from.as_deref(), m[0].body.as_str()),
            (1, Some("codeck-99"), "URGENT\nsecond line")
        );
        let (source, m) = peer_text("<agent-message from=\"w2\">\nhi\n</agent-message>").unwrap();
        assert_eq!(
            (source, m[0].from.as_deref()),
            (PeerSource::Agent, Some("w2"))
        );
        let (source, m) = peer_text("The plannotator plugin sent a message:\nFeedback.").unwrap();
        assert_eq!(
            (source, m[0].from.as_deref(), m[0].body.as_str()),
            (PeerSource::Plugin, Some("plannotator"), "Feedback.")
        );
        assert!(peer_text("fix the test first").is_none());
        assert!(peer_text("[Image #1] look").is_none());
    }

    #[test]
    fn classifies_messages_from_other_agents_even_when_marked_meta() {
        let meta = entry(
            r#"{"type":"user","isMeta":true,"origin":{"kind":"peer"},"message":{"content":"x"}}"#,
        );
        let session = "Another Claude session sent a message:\n<cross-session-message from=\"uds:/tmp/cc-socks/1.sock\" from-name=\"codeck-99\" from-mode=\"bypass\">\nURGENT\n</cross-session-message>";
        let o = classify(&meta, session);
        assert_eq!(
            o,
            PromptOrigin::Peer {
                source: PeerSource::Session,
                from: Some("codeck-99".into()),
            }
        );
        assert!(!is_human(&meta, &o));
        // Delivered while the Session worked: a queued command, no preamble, no origin.
        let queued = entry(r#"{"type":"user","message":{"content":"x"}}"#);
        let agent = "Another Claude session sent a message while you were working:\n<agent-message from=\"line-a\">\nDone.\n</agent-message>";
        assert_eq!(
            classify(&queued, agent),
            PromptOrigin::Peer {
                source: PeerSource::Agent,
                from: Some("line-a".into()),
            }
        );
        assert_eq!(
            classify(&queued, "<agent-message from=\"w2\">\nhi\n</agent-message>"),
            PromptOrigin::Peer {
                source: PeerSource::Agent,
                from: Some("w2".into()),
            }
        );
        let plugin =
            entry(r#"{"type":"user","origin":{"kind":"plugin"},"message":{"content":"x"}}"#);
        assert_eq!(
            classify(&plugin, "The plannotator plugin sent a message:\nFeedback."),
            PromptOrigin::Peer {
                source: PeerSource::Plugin,
                from: Some("plannotator".into()),
            }
        );
        // The teammate preamble's other wording.
        let tm = "Another Claude session sent a message while you were working:\n<teammate-message teammate_id=\"a\">\nhi\n</teammate-message>";
        assert!(matches!(
            classify(&queued, tm),
            PromptOrigin::Teammate { .. }
        ));
    }

    #[test]
    fn reports_messages_that_would_pass_as_typed() {
        let mark = |line: &str| unrecognized_mark(&entry(line));
        assert_eq!(
            mark(
                r#"{"type":"user","message":{"content":"<new-kind-message from=\"x\">\nhi\n</new-kind-message>"}}"#
            ),
            Some("<new-kind-message>".into())
        );
        assert_eq!(
            mark(
                r#"{"type":"user","message":{"content":"Another Claude session sent a message:\n<future-tag>\nhi"}}"#
            ),
            Some("<future-tag>".into())
        );
        // Hidden as meta, with an origin not classified here.
        assert_eq!(
            mark(
                r#"{"type":"user","isMeta":true,"origin":{"kind":"channel"},"message":{"content":"<channel source=\"t\">\nhi\n</channel>"}}"#
            ),
            Some("origin.kind: channel".into())
        );
        // Recognized or plainly typed: nothing to report.
        for line in [
            r#"{"type":"user","message":{"content":"fix the bug"}}"#,
            r#"{"type":"user","message":{"content":"<command-name>/model</command-name>"}}"#,
            r#"{"type":"user","isMeta":true,"message":{"content":"<system-reminder>x</system-reminder>"}}"#,
            r#"{"type":"user","isMeta":true,"origin":{"kind":"peer"},"message":{"content":"<agent-message from=\"a\">x</agent-message>"}}"#,
            r#"{"type":"user","message":{"content":"<pasted_content id=\"a1b2\">\nlog\n</pasted_content id=\"a1b2\"> why?"}}"#,
        ] {
            assert_eq!(mark(line), None, "{line}");
        }
    }

    #[test]
    fn classifies_teammate_messages() {
        let e = entry(r#"{"type":"user","message":{"content":"x"}}"#);
        let relayed = "Another Claude session sent a message:\n<teammate-message teammate_id=\"gui-impl\" color=\"red\" summary=\"GUI done\">\nbody\n</teammate-message>\n\nThis came from another Claude session";
        let o = classify(&e, relayed);
        assert_eq!(
            o,
            PromptOrigin::Teammate {
                teammate_id: Some("gui-impl".into()),
                color: Some("red".into()),
                summary: Some("GUI done".into()),
            }
        );
        assert!(!is_human(&e, &o));
        let bare = "<teammate-message teammate_id=\"app\">\n{\"type\":\"idle_notification\"}\n</teammate-message>";
        assert_eq!(
            classify(&e, bare),
            PromptOrigin::Teammate {
                teammate_id: Some("app".into()),
                color: None,
                summary: None,
            }
        );
        // A typed prompt that merely mentions the tag stays human.
        let typed = "Fix how `<teammate-message teammate_id=\"x\">` renders";
        assert_eq!(classify(&e, typed), PromptOrigin::Human);
    }

    #[test]
    fn pasted_content_tags_are_taken_off() {
        let rec = "[Image #1]\n\n<pasted_content id=\"1b44\">\nline one\nline two\n</pasted_content id=\"1b44\">\n";
        assert_eq!(unwrap_pasted(rec), "[Image #1]\n\nline one\nline two\n");
        assert_eq!(
            unwrap_pasted("<pasted_content id=\"a0f9\"> x </pasted_content id=\"a0f9\">").trim(),
            "x"
        );
        // A paste into an empty box: Claude Code puts two line breaks before the tag.
        let alone =
            "\n\n<pasted_content id=\"6999\">\n第一行\n第二行\n</pasted_content id=\"6999\">\n";
        assert_eq!(unwrap_pasted(alone), "第一行\n第二行\n");
        let other = "see <pasted_content id=\"zz\"> and 中文"; // 不是 Claude Code 的标签：保留
        assert_eq!(unwrap_pasted(other), other);
        assert_eq!(unwrap_pasted("plain"), "plain");

        // `user_text` unwraps the tags too (here the content is a plain string).
        let e = entry(
            r#"{"type":"user","message":{"role":"user","content":"<pasted_content id=\"1b44\">\nline one\n</pasted_content id=\"1b44\">\n"}}"#,
        );
        assert_eq!(user_text(&e), "line one\n");
    }

    #[test]
    fn task_notification_fields() {
        let n = task_notification(
            "  <task-notification>\n<task-id>b1</task-id>\n<tool-use-id>toolu_9</tool-use-id>\n<status>completed</status>\n<summary>done</summary>\n</task-notification>",
        )
        .expect("a task notification");
        assert_eq!(n.task_id.as_deref(), Some("b1"));
        assert_eq!(n.tool_use_id.as_deref(), Some("toolu_9"));
        assert_eq!(n.status.as_deref(), Some("completed"));
        assert_eq!(n.summary.as_deref(), Some("done"));

        assert!(task_notification("see <task-notification>").is_none());
        let no_status =
            task_notification("<task-notification>\n<task-id>b2</task-id>\n</task-notification>")
                .expect("a task notification");
        assert_eq!(no_status.task_id.as_deref(), Some("b2"));
        assert_eq!(no_status.status, None);
    }

    #[test]
    fn command_records_and_interruptions() {
        assert!(is_command_record("<command-name>/x</command-name>"));
        assert!(is_command_record("  <bash-input>ls</bash-input>"));
        assert!(is_command_record(
            "<local-command-stdout>ok</local-command-stdout>"
        ));
        assert!(!is_command_record("hello <command-name>"));

        assert!(is_interruption("[Request interrupted by user]"));
        assert!(is_interruption(
            "[Request interrupted by user for tool use]"
        ));
        assert!(!is_interruption("hello"));
    }

    #[test]
    fn title_collapses_whitespace_and_truncates() {
        let t = title_text(
            &PromptOrigin::Human,
            &format!("  a\n\nb {}", "x".repeat(200)),
        );
        assert!(t.starts_with("a b x"));
        assert_eq!(t.chars().count(), TITLE_CHARS);
    }
}
