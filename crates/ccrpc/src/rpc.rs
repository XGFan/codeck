//! JSONL 协议层：把一行 JSON 解析成命令，把响应 / 事件写成一行 JSON。
//! 只做纯编解码，不碰 PTY、进程与 transcript。

use std::io::Write;
use std::sync::{Arc, Mutex};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Value, json};

use crate::pty::key_bytes;

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Allow,
    AllowAlways,
    Deny,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    Options(Vec<String>),
    Other(String),
    /// A multi-select question's options picked and its Other text, together.
    Both(Vec<String>, String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Key {
    Named(String),
    Text(String),
    Bytes(Vec<u8>),
}

/// One item of `parts`.
#[derive(Debug, Clone, PartialEq)]
pub enum Part {
    Text(String),
    /// An image file on the Host, pasted by path.
    Image(String),
}

/// What `prompt` and `steer` type into the input box.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// `text` with `images`: the image files pasted by path before the text.
    Text { text: String, images: Vec<String> },
    /// `parts`: text and image files pasted one by one, in this order.
    Parts(Vec<Part>),
}

impl Input {
    pub fn text(text: impl Into<String>) -> Input {
        Input::Text {
            text: text.into(),
            images: Vec::new(),
        }
    }

    /// The text typed: `text`, or the parts' text joined.
    pub fn typed_text(&self) -> String {
        match self {
            Input::Text { text, .. } => text.clone(),
            Input::Parts(parts) => parts
                .iter()
                .filter_map(|p| match p {
                    Part::Text(t) => Some(t.as_str()),
                    Part::Image(_) => None,
                })
                .collect(),
        }
    }

    /// The text for showing: `text`, or the parts' text joined with an `[Image]` where each
    /// image goes.
    pub fn display_text(&self) -> String {
        match self {
            Input::Text { text, .. } => text.clone(),
            Input::Parts(parts) => parts
                .iter()
                .map(|p| match p {
                    Part::Text(t) => t.as_str(),
                    Part::Image(_) => "[Image]",
                })
                .collect(),
        }
    }
}

/// What `prompt` does when the Session is busy (instead of failing with `not_idle`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum IfBusy {
    Steer,
}

/// Partial update for a guardrail limit in `set_limits`: omitted keeps the current value, `null`
/// clears it, and a value sets it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LimitUpdate<T> {
    Keep,
    Clear,
    Set(T),
}

impl<T> LimitUpdate<T> {
    pub fn apply(self, limit: &mut Option<T>) {
        match self {
            LimitUpdate::Keep => {}
            LimitUpdate::Clear => *limit = None,
            LimitUpdate::Set(v) => *limit = Some(v),
        }
    }
}

/// Update for `set_output_schema`: omitted queries current state, `null` clears the session
/// schema, and a schema object compiles and sets it.
#[derive(Debug, Clone, PartialEq)]
pub enum SchemaUpdate {
    Query,
    Clear,
    Set(crate::structured::CompiledSchema),
}

/// Per-turn structured output override on `prompt`: omitted inherits the session schema,
/// `null` disables structured output for that turn, and a schema object overrides it for that turn.
#[derive(Debug, Clone, PartialEq)]
pub enum PromptOutputSchema {
    Inherit,
    Disable,
    Set(crate::structured::CompiledSchema),
}

/// Decision for `answer_hook`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookDecision {
    Pass,
    Allow,
    Deny,
    Ask,
    Block,
}

impl HookDecision {
    pub fn name(&self) -> &'static str {
        match self {
            HookDecision::Pass => "pass",
            HookDecision::Allow => "allow",
            HookDecision::Deny => "deny",
            HookDecision::Ask => "ask",
            HookDecision::Block => "block",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    Prompt {
        input: Input,
        if_busy: Option<IfBusy>,
        keep_draft: bool,
        output_schema: PromptOutputSchema,
    },
    Steer {
        input: Input,
    },
    Abort,
    /// Closes the `/btw` panel.
    CloseBtw,
    /// `ctrl+enter`: interrupt the turn and send what waits in Claude Code's queue now.
    SendNow,
    /// `↑` on the empty input box: take what waits in Claude Code's queue back for editing.
    EditQueue,
    /// Takes one editable item (`queue_id`: `id` is the request's) out of Claude Code's queue, the
    /// others stay in their order.
    CancelQueue {
        id: String,
    },
    AnswerPermission {
        request_id: String,
        decision: Decision,
        message: Option<String>,
        interrupt: Option<bool>,
        updated_input: Option<Value>,
        updated_permissions: Option<Vec<Value>>,
    },
    /// `answer_question`: one answer per question (`None`: not answered; at least one is).
    AnswerQuestion {
        request_id: String,
        answers: Vec<Option<Answer>>,
    },
    /// `answer_question` with `chat`: the dialog's `Chat about this`, with the answers given so far
    /// (`None`: not answered; at least one is not).
    ChatAboutQuestion {
        request_id: String,
        answers: Vec<Option<Answer>>,
    },
    Slash {
        command: String,
    },
    Rename {
        title: String,
    },
    SetModel {
        model: String,
    },
    /// `/effort <level>`.
    SetEffort {
        level: String,
    },
    Compact {
        instructions: Option<String>,
    },
    Clear,
    SendKeys {
        keys: Vec<Key>,
    },
    GetState,
    GetMessages {
        since: Option<u64>,
        /// Only blocks before this cursor (paging back from the newest).
        before: Option<u64>,
        /// At most this many blocks: the newest ones in range.
        limit: Option<usize>,
        /// Also the Subagent Runs' blocks.
        subagents: bool,
    },
    /// Ends claude (`/exit`); `close_pane` also ends the Pane's shell.
    Exit {
        close_pane: bool,
        stop_tasks: bool,
    },
    GetScreen,
    GetToolResult {
        tool_use_id: String,
    },
    /// A prompt's image (`images` of its user block), by the block's `uuid` and the image's index.
    GetImage {
        uuid: String,
        index: usize,
    },
    SetMode {
        mode: PermissionMode,
    },
    GetTasks,
    StopTask {
        task_id: String,
    },
    DismissFeedbackDraft,
    AnswerChoice {
        request_id: String,
        option_id: String,
    },
    /// Opens the TUI's Rewind picker on a Main Line prompt and stops at its confirm page.
    Rewind {
        uuid: String,
    },
    /// Answers the rewind's confirm page: an option, or `None` to cancel.
    AnswerRewind {
        request_id: String,
        option: Option<RewindOption>,
    },
    /// Sets, updates, clears, or queries turn and USD budget guardrails.
    SetLimits {
        max_turns: LimitUpdate<u64>,
        max_budget_usd: LimitUpdate<f64>,
    },
    /// Opt-in hook forwarding: replaces active subscriptions (`None` queries current ones).
    SubscribeHooks {
        events: Option<Vec<crate::hook::HookSub>>,
    },
    /// Replies to a blocking `hook_event`.
    AnswerHook {
        request_id: String,
        decision: HookDecision,
        reason: Option<String>,
        updated_input: Option<Value>,
        additional_context: Option<String>,
        r#continue: Option<bool>,
        stop_reason: Option<String>,
        system_message: Option<String>,
    },
    /// Adds or updates custom tools on the opt-in MCP bridge.
    RegisterTools {
        tools: Vec<crate::mcp::ToolDef>,
    },
    /// Removes custom tools by name from the opt-in MCP bridge.
    UnregisterTools {
        names: Vec<String>,
    },
    /// Replaces (`Some`) or queries (`None`) custom tools on the opt-in MCP bridge.
    SetTools {
        tools: Option<Vec<crate::mcp::ToolDef>>,
    },
    /// Replies to a pending `tool_call_request` from the opt-in MCP bridge.
    AnswerToolCall {
        request_id: String,
        content: Vec<Value>,
        is_error: bool,
    },
    /// Sets, clears, or queries the session-wide structured output JSON Schema.
    SetOutputSchema {
        schema: SchemaUpdate,
    },
}

/// What a rewind restores (the confirm page's `Restore …` options).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RewindOption {
    Both,
    Conversation,
    Code,
}

impl RewindOption {
    pub const ALL: [RewindOption; 3] = [
        RewindOption::Both,
        RewindOption::Conversation,
        RewindOption::Code,
    ];

    pub fn name(self) -> &'static str {
        match self {
            RewindOption::Both => "both",
            RewindOption::Conversation => "conversation",
            RewindOption::Code => "code",
        }
    }

    /// The option's label on the confirm page (2.1.318).
    pub fn label(self) -> &'static str {
        match self {
            RewindOption::Both => "Restore code and conversation",
            RewindOption::Conversation => "Restore conversation",
            RewindOption::Code => "Restore code",
        }
    }

    /// The conversation goes back to before the prompt (which returns to the input box).
    pub fn restores_conversation(self) -> bool {
        self != RewindOption::Code
    }
}

/// Claude Code's permission modes, in shift+tab order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionMode {
    Manual,
    AcceptEdits,
    Plan,
    Auto,
    /// `bypass permissions on`: seen in the cycle, never set.
    Bypass,
}

impl PermissionMode {
    pub const CYCLE: [PermissionMode; 4] = [
        PermissionMode::Manual,
        PermissionMode::AcceptEdits,
        PermissionMode::Plan,
        PermissionMode::Auto,
    ];

    pub fn name(self) -> &'static str {
        match self {
            PermissionMode::Manual => "manual",
            PermissionMode::AcceptEdits => "accept_edits",
            PermissionMode::Plan => "plan",
            PermissionMode::Auto => "auto",
            PermissionMode::Bypass => "bypass",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub id: Option<String>,
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub id: Option<String>,
    pub command: Option<String>,
    pub code: &'static str,
    pub message: String,
}

fn bad_request(id: Option<String>, command: Option<String>, message: String) -> RpcError {
    RpcError {
        id,
        command,
        code: "bad_request",
        message,
    }
}

/// 必填的非空字符串字段（去掉首尾空白后为空也算缺失）。
fn req_text(obj: &Map<String, Value>, cmd: &str, field: &str) -> Result<String, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Err(format!("{cmd} 缺少 {field}")),
        Some(Value::String(s)) if s.trim().is_empty() => Err(format!("{cmd} 的 {field} 不能为空")),
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(format!("{cmd} 的 {field} 必须是字符串")),
    }
}

fn opt_text(obj: &Map<String, Value>, cmd: &str, field: &str) -> Result<Option<String>, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{cmd} 的 {field} 必须是字符串")),
    }
}

fn opt_bool(obj: &Map<String, Value>, cmd: &str, field: &str) -> Result<bool, String> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(format!("{cmd} 的 {field} 必须是布尔值")),
    }
}

/// `images`: each a path on the Host, or `{"data": base64, "media_type": …}` (stored as a file,
/// see [`store_image`]).
fn opt_images(obj: &Map<String, Value>, cmd: &str) -> Result<Vec<String>, String> {
    match obj.get("images") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(a)) => a
            .iter()
            .enumerate()
            .map(|(i, v)| match v {
                Value::String(s) if !s.trim().is_empty() => Ok(s.clone()),
                Value::Object(o) => image_data(o, &format!("{cmd} 的 images[{i}]")),
                _ => Err(format!(
                    "{cmd} 的 images[{i}] 必须是图片路径或 {{\"data\", \"media_type\"}}"
                )),
            })
            .collect(),
        Some(_) => Err(format!("{cmd} 的 images 必须是数组")),
    }
}

/// Image types Claude Code takes, with the file extension stored ones get.
const IMAGE_TYPES: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/gif", "gif"),
    ("image/webp", "webp"),
];

/// How long a stored image is kept (the TUI reads it once pasted; a follow-up may wait a while).
const IMAGE_KEEP: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// Largest image given by its content, decoded: past it is a mistake, not a picture (Claude Code
/// scales images down itself).
const IMAGE_MAX: usize = 20 << 20;

/// Starts an image given by its content (`{"data", "media_type"}`) where a path would be:
/// `\0<media_type>;<base64>`. No path has a control character (they are refused), so it cannot be
/// mistaken for one; it becomes a file only when the command runs ([`stored_image`]), not each
/// time its line is parsed.
pub const IMAGE_DATA: char = '\0';

/// `{"data": base64, "media_type": …}`, checked and kept as [`IMAGE_DATA`] (stored when used).
fn image_data(o: &Map<String, Value>, what: &str) -> Result<String, String> {
    let (Some(Value::String(data)), Some(Value::String(media_type)), 2) =
        (o.get("data"), o.get("media_type"), o.len())
    else {
        return Err(format!(
            "{what} 必须是图片路径或 {{\"data\", \"media_type\"}}"
        ));
    };
    if !IMAGE_TYPES.iter().any(|(t, _)| t == media_type) {
        return Err(format!(
            "{what} 的 media_type 只能是 image/png、image/jpeg、image/gif 或 image/webp"
        ));
    }
    let data = data.trim();
    if data.is_empty() {
        return Err(format!("{what} 的 data 为空"));
    }
    // Checked as decoding would (STANDARD: whole quanta, at most two `=` and only at the end, no
    // spare bits set in the last quantum) without decoding all of it.
    let len = data.len();
    let pad = data.bytes().rev().take_while(|&b| b == b'=').count();
    if !data
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
        || len % 4 != 0
        || pad > 2
        || data[..len - pad].contains('=')
        || BASE64.decode(&data[len - 4..]).is_err()
    {
        return Err(format!("{what} 的 data 不是合法 base64"));
    }
    if len / 4 * 3 - pad > IMAGE_MAX {
        return Err(format!("{what} 超过 {} MB", IMAGE_MAX >> 20));
    }
    Ok(format!("{IMAGE_DATA}{media_type};{data}"))
}

/// An [`IMAGE_DATA`] image stored as a file in ccrpc's state directory (`images/`): its path.
/// `None` for an image given by its path. Errors are `(code, message)`.
pub fn stored_image(image: &str) -> Option<Result<String, (&'static str, String)>> {
    let (media_type, data) = image.strip_prefix(IMAGE_DATA)?.split_once(';')?;
    let ext = IMAGE_TYPES
        .iter()
        .find(|(t, _)| *t == media_type)
        .map_or("img", |(_, e)| e);
    let bytes = match BASE64.decode(data) {
        Ok(b) if !b.is_empty() => b,
        _ => return Some(Err(("bad_request", "图片的 data 不是合法 base64".into()))),
    };
    Some(
        store_image(&crate::hook::state_dir().join("images"), &bytes, ext)
            .map(|p| p.display().to_string())
            .map_err(|e| ("io", format!("图片存不进文件：{e}"))),
    )
}

/// Writes `bytes` to `<dir>/<hash>.<ext>` (0600; the same image is the same file, so a line read
/// twice stores it once) and removes stored images older than [`IMAGE_KEEP`].
pub fn store_image(
    dir: &std::path::Path,
    bytes: &[u8],
    ext: &str,
) -> std::io::Result<std::path::PathBuf> {
    use std::hash::{Hash, Hasher};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > IMAGE_KEEP);
            if old {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    let path = dir.join(format!("{:016x}-{}.{ext}", h.finish(), bytes.len()));
    if path.is_file() {
        // Used again: kept another IMAGE_KEEP from now.
        if let Ok(f) = std::fs::File::options().write(true).open(&path) {
            let _ = f.set_modified(std::time::SystemTime::now());
        }
    } else {
        let tmp = dir.join(format!(".{}.tmp", std::process::id()));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        std::io::Write::write_all(&mut f, bytes)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(path)
}

/// `text` + `images`, or `parts` (then neither of the other two).
fn parse_input(obj: &Map<String, Value>, cmd: &str) -> Result<Input, String> {
    let parts = match obj.get("parts") {
        None | Some(Value::Null) => {
            return Ok(Input::Text {
                text: req_text(obj, cmd, "text")?,
                images: opt_images(obj, cmd)?,
            });
        }
        Some(Value::Array(a)) => a,
        Some(_) => return Err(format!("{cmd} 的 parts 必须是数组")),
    };
    if ["text", "images"]
        .iter()
        .any(|f| !matches!(obj.get(*f), None | Some(Value::Null)))
    {
        return Err(format!("{cmd} 给了 parts 就不能再给 text 或 images"));
    }
    if parts.is_empty() {
        return Err(format!("{cmd} 的 parts 不能为空"));
    }
    parts
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let item = v.as_object().filter(|o| o.len() == 1);
            match item.map(|o| (o.get("text"), o.get("image"))) {
                Some((Some(Value::String(t)), None)) => Ok(Part::Text(t.clone())),
                Some((None, Some(Value::String(p)))) if !p.trim().is_empty() => {
                    Ok(Part::Image(p.clone()))
                }
                Some((None, Some(Value::Object(o)))) => {
                    image_data(o, &format!("{cmd} 的 parts[{i}].image")).map(Part::Image)
                }
                _ => Err(format!(
                    "{cmd} 的 parts[{i}] 必须是 {{\"text\": 字符串}} 或 {{\"image\": 图片路径}}"
                )),
            }
        })
        .collect::<Result<_, _>>()
        .map(Input::Parts)
}

fn parse_decision(obj: &Map<String, Value>) -> Result<Decision, String> {
    match obj.get("decision") {
        None | Some(Value::Null) => Err("answer_permission 缺少 decision".into()),
        Some(Value::String(s)) => match s.as_str() {
            "allow" => Ok(Decision::Allow),
            "allow_always" => Ok(Decision::AllowAlways),
            "deny" => Ok(Decision::Deny),
            other => Err(format!(
                "answer_permission 的 decision 只能是 allow / allow_always / deny，收到 {other}"
            )),
        },
        Some(_) => Err("answer_permission 的 decision 必须是字符串".into()),
    }
}

fn parse_answer(item: &Value, cmd: &str, index: usize) -> Result<Answer, String> {
    let obj = item
        .as_object()
        .ok_or_else(|| format!("{cmd} 的 answers[{index}] 必须是对象"))?;
    let shape = || format!("{cmd} 的 answers[{index}] 只能有 options、other 两个字段，至少一个");
    if obj.is_empty() || obj.keys().any(|k| k != "options" && k != "other") {
        return Err(shape());
    }
    let options = match obj.get("options") {
        None => None,
        Some(value) => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("{cmd} 的 answers[{index}].options 必须是数组"))?;
            if items.is_empty() {
                return Err(format!("{cmd} 的 answers[{index}].options 不能为空"));
            }
            let mut labels = Vec::with_capacity(items.len());
            for label in items {
                match label.as_str() {
                    Some(s) if !s.is_empty() => labels.push(s.to_string()),
                    _ => {
                        return Err(format!(
                            "{cmd} 的 answers[{index}].options 里必须都是非空字符串"
                        ));
                    }
                }
            }
            Some(labels)
        }
    };
    let other = match obj.get("other") {
        None => None,
        Some(value) => match value.as_str() {
            Some(s) if !s.is_empty() => Some(s.to_string()),
            _ => return Err(format!("{cmd} 的 answers[{index}].other 必须是非空字符串")),
        },
    };
    Ok(match (options, other) {
        (Some(o), Some(t)) => Answer::Both(o, t),
        (Some(o), None) => Answer::Options(o),
        (None, Some(t)) => Answer::Other(t),
        (None, None) => return Err(shape()),
    })
}

fn parse_key(item: &Value, index: usize) -> Result<Key, String> {
    match item {
        Value::String(name) => match key_bytes(name) {
            Some(_) => Ok(Key::Named(name.clone())),
            None => Err(format!("send_keys 的 keys[{index}] 不是已知按键：{name}")),
        },
        Value::Object(obj) => {
            if let Some(value) = obj.get("text") {
                return match value.as_str() {
                    Some(s) => Ok(Key::Text(s.to_string())),
                    None => Err(format!("send_keys 的 keys[{index}].text 必须是字符串")),
                };
            }
            if let Some(value) = obj.get("bytes") {
                let encoded = value.as_str().ok_or_else(|| {
                    format!("send_keys 的 keys[{index}].bytes 必须是 base64 字符串")
                })?;
                let bytes = BASE64
                    .decode(encoded)
                    .map_err(|_| format!("send_keys 的 keys[{index}].bytes 不是合法 base64"))?;
                return Ok(Key::Bytes(bytes));
            }
            Err(format!(
                "send_keys 的 keys[{index}] 必须是字符串、{{\"text\":…}} 或 {{\"bytes\":…}}"
            ))
        }
        _ => Err(format!("send_keys 的 keys[{index}] 格式不对")),
    }
}

fn parse_command(kind: &str, obj: &Map<String, Value>) -> Result<Command, String> {
    match kind {
        "prompt" => {
            let input = parse_input(obj, kind)?;
            let if_busy = match obj.get("if_busy") {
                None | Some(Value::Null) => None,
                Some(v) => Some(match v.as_str() {
                    Some("steer") => IfBusy::Steer,
                    _ => return Err("prompt 的 if_busy 只能是 steer".into()),
                }),
            };
            let keep_draft = opt_bool(obj, kind, "keep_draft")?;
            let output_schema = match obj.get("output_schema") {
                None => PromptOutputSchema::Inherit,
                Some(Value::Null) => PromptOutputSchema::Disable,
                Some(v) => {
                    PromptOutputSchema::Set(crate::structured::CompiledSchema::compile(v.clone())?)
                }
            };
            if output_schema != PromptOutputSchema::Inherit && if_busy.is_some() {
                return Err("prompt 带 output_schema 时不能同时用 if_busy".into());
            }
            Ok(Command::Prompt {
                input,
                if_busy,
                keep_draft,
                output_schema,
            })
        }
        "set_mode" => {
            let m = req_text(obj, kind, "mode")?;
            let mode = PermissionMode::CYCLE
                .into_iter()
                .find(|p| p.name() == m)
                .ok_or_else(|| {
                    format!("set_mode 的 mode 只能是 manual / accept_edits / plan / auto，收到 {m}")
                })?;
            Ok(Command::SetMode { mode })
        }
        "get_tasks" => Ok(Command::GetTasks),
        "dismiss_feedback_draft" => Ok(Command::DismissFeedbackDraft),
        "stop_task" => Ok(Command::StopTask {
            task_id: req_text(obj, kind, "task_id")?,
        }),
        "answer_choice" => Ok(Command::AnswerChoice {
            request_id: req_text(obj, kind, "request_id")?,
            option_id: req_text(obj, kind, "option_id")?,
        }),
        "rewind" => Ok(Command::Rewind {
            uuid: req_text(obj, kind, "uuid")?,
        }),
        "answer_rewind" => {
            let request_id = req_text(obj, kind, "request_id")?;
            let option = match opt_text(obj, kind, "option")? {
                Some(o) => Some(
                    RewindOption::ALL
                        .into_iter()
                        .find(|r| r.name() == o)
                        .ok_or_else(|| {
                            format!(
                                "answer_rewind 的 option 只能是 both / conversation / code，收到 {o}"
                            )
                        })?,
                ),
                None => None,
            };
            let cancel = opt_bool(obj, kind, "cancel")?;
            if option.is_some() == cancel {
                return Err("answer_rewind 要么给 option，要么给 cancel: true".into());
            }
            Ok(Command::AnswerRewind { request_id, option })
        }
        "steer" => Ok(Command::Steer {
            input: parse_input(obj, kind)?,
        }),
        "abort" => Ok(Command::Abort),
        "close_btw" => Ok(Command::CloseBtw),
        "send_now" => Ok(Command::SendNow),
        "edit_queue" => Ok(Command::EditQueue),
        "cancel_queue" => Ok(Command::CancelQueue {
            id: req_text(obj, kind, "queue_id")?,
        }),
        "answer_permission" => {
            let request_id = req_text(obj, kind, "request_id")?;
            let decision = parse_decision(obj)?;
            let message = opt_text(obj, kind, "message")?;
            let interrupt = match obj.get("interrupt") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => return Err("answer_permission 的 interrupt 必须是布尔值".into()),
            };
            let updated_input = match obj.get("updated_input") {
                None | Some(Value::Null) => None,
                Some(v) if v.is_object() => Some(v.clone()),
                Some(_) => return Err("answer_permission 的 updated_input 必须是 JSON 对象".into()),
            };
            let updated_permissions = match obj.get("updated_permissions") {
                None | Some(Value::Null) => None,
                Some(Value::Array(arr)) => {
                    crate::hook::validate_permission_updates(arr)?;
                    Some(arr.clone())
                }
                Some(_) => return Err("answer_permission 的 updated_permissions 必须是数组".into()),
            };
            if (message.is_some() || interrupt.is_some()) && decision != Decision::Deny {
                return Err("answer_permission 的 message / interrupt 只能和 deny 一起用".into());
            }
            if (updated_input.is_some() || updated_permissions.is_some())
                && decision != Decision::Allow
            {
                return Err(
                    "answer_permission 的 updated_input / updated_permissions 只能和 allow 一起用"
                        .into(),
                );
            }
            Ok(Command::AnswerPermission {
                request_id,
                decision,
                message,
                interrupt,
                updated_input,
                updated_permissions,
            })
        }
        "answer_question" if obj.get("chat").is_some_and(|c| c != &Value::Null) => {
            if obj["chat"] != Value::Bool(true) {
                return Err("answer_question 的 chat 只能是 true".into());
            }
            let request_id = req_text(obj, kind, "request_id")?;
            let items = match obj.get("answers") {
                None | Some(Value::Null) => &[][..],
                Some(Value::Array(a)) => a.as_slice(),
                Some(_) => return Err("answer_question 的 answers 必须是数组".into()),
            };
            let mut answers = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                answers.push(match item {
                    Value::Null => None,
                    item => Some(parse_answer(item, kind, index)?),
                });
            }
            Ok(Command::ChatAboutQuestion {
                request_id,
                answers,
            })
        }
        "answer_question" => {
            let request_id = req_text(obj, kind, "request_id")?;
            let items = match obj.get("answers") {
                None | Some(Value::Null) => return Err("answer_question 缺少 answers".into()),
                Some(Value::Array(a)) => a,
                Some(_) => return Err("answer_question 的 answers 必须是数组".into()),
            };
            if items.is_empty() {
                return Err("answer_question 的 answers 不能为空".into());
            }
            let mut answers = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                answers.push(match item {
                    Value::Null => None,
                    item => Some(parse_answer(item, kind, index)?),
                });
            }
            Ok(Command::AnswerQuestion {
                request_id,
                answers,
            })
        }
        "rename" => {
            let title = req_text(obj, kind, "title")?.trim().to_string();
            if title.contains(['\n', '\r']) {
                return Err("rename 的 title 必须是单行".into());
            }
            Ok(Command::Rename { title })
        }
        "slash" => {
            let raw = req_text(obj, kind, "command")?;
            let command = raw.trim().trim_start_matches('/').to_string();
            if command.trim().is_empty() {
                return Err("slash 的 command 不能只有 /".into());
            }
            Ok(Command::Slash { command })
        }
        "set_model" => Ok(Command::SetModel {
            model: req_text(obj, kind, "model")?,
        }),
        "set_effort" => {
            let level = req_text(obj, kind, "level")?;
            // One word typed after `/effort`: nothing that could add arguments or keys.
            if !level.chars().all(|c| c.is_ascii_alphanumeric()) {
                return Err(format!("set_effort 的 level 只能是字母或数字：{level:?}"));
            }
            Ok(Command::SetEffort { level })
        }
        "compact" => Ok(Command::Compact {
            instructions: opt_text(obj, kind, "instructions")?,
        }),
        "clear" => Ok(Command::Clear),
        "send_keys" => {
            let items = match obj.get("keys") {
                None | Some(Value::Null) => return Err("send_keys 缺少 keys".into()),
                Some(Value::Array(a)) => a,
                Some(_) => return Err("send_keys 的 keys 必须是数组".into()),
            };
            if items.is_empty() {
                return Err("send_keys 的 keys 不能为空".into());
            }
            let mut keys = Vec::with_capacity(items.len());
            for (index, item) in items.iter().enumerate() {
                keys.push(parse_key(item, index)?);
            }
            Ok(Command::SendKeys { keys })
        }
        "get_state" => Ok(Command::GetState),
        "get_messages" => {
            let num = |field: &str| -> Result<Option<u64>, String> {
                match obj.get(field) {
                    None | Some(Value::Null) => Ok(None),
                    Some(Value::Number(n)) => n
                        .as_u64()
                        .map(Some)
                        .ok_or_else(|| format!("get_messages 的 {field} 必须是非负整数")),
                    Some(_) => Err(format!("get_messages 的 {field} 必须是非负整数")),
                }
            };
            Ok(Command::GetMessages {
                since: num("since")?,
                before: num("before")?,
                limit: num("limit")?.map(|n| n as usize),
                subagents: opt_bool(obj, kind, "subagents")?,
            })
        }
        "exit" => Ok(Command::Exit {
            close_pane: opt_bool(obj, kind, "close_pane")?,
            stop_tasks: opt_bool(obj, kind, "stop_tasks")?,
        }),
        "get_screen" => Ok(Command::GetScreen),
        "get_tool_result" => Ok(Command::GetToolResult {
            tool_use_id: req_text(obj, kind, "tool_use_id")?,
        }),
        "get_image" => Ok(Command::GetImage {
            uuid: req_text(obj, kind, "uuid")?,
            index: match obj.get("index") {
                None | Some(Value::Null) => 0,
                Some(v) => v.as_u64().ok_or("get_image 的 index 必须是非负整数")? as usize,
            },
        }),
        "set_limits" => {
            let max_turns = match obj.get("max_turns") {
                None => LimitUpdate::Keep,
                Some(Value::Null) => LimitUpdate::Clear,
                Some(Value::Number(n)) => match n.as_u64() {
                    Some(v) if v >= 1 => LimitUpdate::Set(v),
                    _ => return Err("set_limits 的 max_turns 必须是正整数或 null".into()),
                },
                Some(_) => return Err("set_limits 的 max_turns 必须是正整数或 null".into()),
            };
            let max_budget_usd = match obj.get("max_budget_usd") {
                None => LimitUpdate::Keep,
                Some(Value::Null) => LimitUpdate::Clear,
                Some(Value::Number(n)) => match n.as_f64() {
                    Some(v) if v.is_finite() && v > 0.0 => LimitUpdate::Set(v),
                    _ => return Err("set_limits 的 max_budget_usd 必须是正数或 null".into()),
                },
                Some(_) => return Err("set_limits 的 max_budget_usd 必须是正数或 null".into()),
            };
            Ok(Command::SetLimits {
                max_turns,
                max_budget_usd,
            })
        }
        "subscribe_hooks" => {
            let default_blocking = match obj.get("blocking") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => return Err("subscribe_hooks 的 blocking 必须是布尔值".into()),
            };
            let events = match obj.get("events") {
                None => None,
                Some(Value::Array(items)) => {
                    let mut out = Vec::with_capacity(items.len());
                    for (i, item) in items.iter().enumerate() {
                        let (event, blocking_opt, matcher) = match item {
                            Value::String(s) => (s.clone(), default_blocking, None),
                            Value::Object(o) => {
                                if o.keys().any(|k| {
                                    !matches!(k.as_str(), "event" | "blocking" | "matcher")
                                }) {
                                    return Err(format!(
                                        "subscribe_hooks 的 events[{i}] 含有不支持的字段"
                                    ));
                                }
                                let ev = match o.get("event").and_then(Value::as_str) {
                                    Some(s) if !s.trim().is_empty() => s.to_string(),
                                    _ => {
                                        return Err(format!(
                                            "subscribe_hooks 的 events[{i}] 缺少字符串 event"
                                        ));
                                    }
                                };
                                let blk = match o.get("blocking") {
                                    None | Some(Value::Null) => default_blocking,
                                    Some(Value::Bool(b)) => Some(*b),
                                    Some(_) => {
                                        return Err(format!(
                                            "subscribe_hooks 的 events[{i}].blocking 必须是布尔值"
                                        ));
                                    }
                                };
                                let mat = match o.get("matcher") {
                                    None | Some(Value::Null) => None,
                                    Some(Value::String(m)) if !m.trim().is_empty() => {
                                        Some(m.clone())
                                    }
                                    Some(_) => {
                                        return Err(format!(
                                            "subscribe_hooks 的 events[{i}].matcher 必须是非空字符串"
                                        ));
                                    }
                                };
                                (ev, blk, mat)
                            }
                            _ => {
                                return Err(format!(
                                    "subscribe_hooks 的 events[{i}] 必须是事件名字符串或对象"
                                ));
                            }
                        };
                        if event == "PermissionRequest" {
                            return Err(
                                "subscribe_hooks 不支持 PermissionRequest（请用 permission_request / answer_permission）"
                                    .into(),
                            );
                        }
                        if !crate::hook::is_subscribable_hook(&event) {
                            return Err(format!("subscribe_hooks 不支持事件 {event}"));
                        }
                        if matcher.is_some() && !crate::hook::is_tool_hook(&event) {
                            return Err(format!(
                                "subscribe_hooks 的事件 {event} 不支持 matcher（仅工具类钩子支持）"
                            ));
                        }
                        let interceptable = crate::hook::is_interceptable_hook(&event);
                        let blocking = match blocking_opt {
                            Some(true) if !interceptable => {
                                return Err(format!(
                                    "subscribe_hooks 的事件 {event} 只支持观察，不支持 blocking"
                                ));
                            }
                            Some(b) => b,
                            None => interceptable,
                        };
                        out.push(crate::hook::HookSub {
                            event,
                            blocking,
                            matcher,
                        });
                    }
                    Some(out)
                }
                Some(_) => return Err("subscribe_hooks 的 events 必须是数组".into()),
            };
            Ok(Command::SubscribeHooks { events })
        }
        "answer_hook" => {
            let request_id = req_text(obj, kind, "request_id")?;
            let decision = match obj.get("decision") {
                None | Some(Value::Null) => HookDecision::Pass,
                Some(Value::String(s)) => match s.as_str() {
                    "pass" => HookDecision::Pass,
                    "allow" => HookDecision::Allow,
                    "deny" => HookDecision::Deny,
                    "ask" => HookDecision::Ask,
                    "block" => HookDecision::Block,
                    other => {
                        return Err(format!(
                            "answer_hook 的 decision 只能是 pass / allow / deny / ask / block，收到 {other}"
                        ));
                    }
                },
                Some(_) => return Err("answer_hook 的 decision 必须是字符串".into()),
            };
            let reason = opt_text(obj, kind, "reason")?;
            let updated_input = match obj.get("updated_input") {
                None | Some(Value::Null) => None,
                Some(v) if v.is_object() => Some(v.clone()),
                Some(_) => return Err("answer_hook 的 updated_input 必须是 JSON 对象".into()),
            };
            let additional_context = opt_text(obj, kind, "additional_context")?;
            let r#continue = match obj.get("continue") {
                None | Some(Value::Null) => None,
                Some(Value::Bool(b)) => Some(*b),
                Some(_) => return Err("answer_hook 的 continue 必须是布尔值".into()),
            };
            let stop_reason = opt_text(obj, kind, "stop_reason")?;
            let system_message = opt_text(obj, kind, "system_message")?;
            Ok(Command::AnswerHook {
                request_id,
                decision,
                reason,
                updated_input,
                additional_context,
                r#continue,
                stop_reason,
                system_message,
            })
        }
        "register_tools" => {
            let items = match obj.get("tools") {
                None | Some(Value::Null) => return Err("register_tools 缺少 tools".into()),
                Some(Value::Array(a)) if a.is_empty() => {
                    return Err("register_tools 的 tools 不能为空".into());
                }
                Some(Value::Array(a)) => a,
                Some(_) => return Err("register_tools 的 tools 必须是数组".into()),
            };
            let tools = parse_tool_defs(items, "register_tools")?;
            Ok(Command::RegisterTools { tools })
        }
        "unregister_tools" => {
            let items = match obj.get("names") {
                None | Some(Value::Null) => return Err("unregister_tools 缺少 names".into()),
                Some(Value::Array(a)) if a.is_empty() => {
                    return Err("unregister_tools 的 names 不能为空".into());
                }
                Some(Value::Array(a)) => a,
                Some(_) => return Err("unregister_tools 的 names 必须是数组".into()),
            };
            let mut names = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                let Some(s) = item.as_str() else {
                    return Err(format!("unregister_tools 的 names[{i}] 必须是字符串"));
                };
                crate::mcp::validate_user_tool_name(s)?;
                names.push(s.to_string());
            }
            Ok(Command::UnregisterTools { names })
        }
        "set_tools" => {
            let tools = match obj.get("tools") {
                None => None,
                Some(Value::Array(a)) => Some(parse_tool_defs(a, "set_tools")?),
                Some(_) => return Err("set_tools 的 tools 必须是数组".into()),
            };
            Ok(Command::SetTools { tools })
        }
        "answer_tool_call" => {
            let request_id = req_text(obj, kind, "request_id")?;
            let is_error = opt_bool(obj, kind, "is_error")?;
            let has_text = !matches!(obj.get("text"), None | Some(Value::Null));
            let has_content = !matches!(obj.get("content"), None | Some(Value::Null));
            if has_text && has_content {
                return Err("answer_tool_call 的 text 与 content 不能同时提供".into());
            }
            if !has_text && !has_content {
                return Err("answer_tool_call 需要提供 text 或 content".into());
            }
            let content = if has_text {
                let Some(t) = obj.get("text").and_then(Value::as_str) else {
                    return Err("answer_tool_call 的 text 必须是字符串".into());
                };
                vec![crate::mcp::text_content(t)]
            } else {
                let Some(items) = obj.get("content").and_then(Value::as_array) else {
                    return Err("answer_tool_call 的 content 必须是数组".into());
                };
                if items.is_empty() {
                    return Err("answer_tool_call 的 content 不能为空".into());
                }
                for (i, item) in items.iter().enumerate() {
                    let Some(o) = item.as_object() else {
                        return Err(format!("answer_tool_call 的 content[{i}] 必须是对象"));
                    };
                    let Some(kind) = o
                        .get("type")
                        .and_then(Value::as_str)
                        .filter(|t| !t.trim().is_empty())
                    else {
                        return Err(format!(
                            "answer_tool_call 的 content[{i}] 必须是含非空字符串 type 的对象"
                        ));
                    };
                    match kind {
                        "text" => {
                            if !o.get("text").is_some_and(Value::is_string) {
                                return Err(format!(
                                    "answer_tool_call 的 content[{i}] 缺少字符串 text"
                                ));
                            }
                        }
                        "image" | "audio" => {
                            if o.get("data")
                                .and_then(Value::as_str)
                                .is_none_or(str::is_empty)
                            {
                                return Err(format!(
                                    "answer_tool_call 的 content[{i}] 缺少非空字符串 data"
                                ));
                            }
                            if o.get("mimeType")
                                .and_then(Value::as_str)
                                .is_none_or(|s| s.trim().is_empty())
                            {
                                return Err(format!(
                                    "answer_tool_call 的 content[{i}] 缺少非空字符串 mimeType"
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                items.clone()
            };
            Ok(Command::AnswerToolCall {
                request_id,
                content,
                is_error,
            })
        }
        "set_output_schema" => {
            let schema = match obj.get("schema") {
                None => SchemaUpdate::Query,
                Some(Value::Null) => SchemaUpdate::Clear,
                Some(v) => {
                    SchemaUpdate::Set(crate::structured::CompiledSchema::compile(v.clone())?)
                }
            };
            Ok(Command::SetOutputSchema { schema })
        }
        other => Err(format!("unknown::{other}")),
    }
}

fn parse_tool_defs(items: &[Value], cmd: &str) -> Result<Vec<crate::mcp::ToolDef>, String> {
    let mut out = Vec::with_capacity(items.len());
    let mut seen = std::collections::HashSet::new();
    for (i, item) in items.iter().enumerate() {
        let def = crate::mcp::ToolDef::from_json_value(item, &format!("{cmd} 的 tools[{i}]"))?;
        if !seen.insert(def.name.clone()) {
            return Err(format!("{cmd} 里有重复的工具名：{}", def.name));
        }
        out.push(def);
    }
    Ok(out)
}

pub fn parse_line(line: &str) -> Result<Request, RpcError> {
    let value: Value = match serde_json::from_str(line) {
        Ok(value) => value,
        Err(_) => return Err(bad_request(None, None, "不是合法的 JSON".into())),
    };
    let obj = match value.as_object() {
        Some(obj) => obj,
        None => return Err(bad_request(None, None, "每行必须是一个 JSON 对象".into())),
    };
    let id = match obj.get("id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(_) => return Err(bad_request(None, None, "id 必须是字符串或数字".into())),
    };
    let kind = match obj.get("type") {
        Some(Value::String(s)) => s.clone(),
        _ => return Err(bad_request(id, None, "缺少 type 或 type 不是字符串".into())),
    };
    match parse_command(&kind, obj) {
        Ok(command) => Ok(Request { id, command }),
        Err(message) => match message.strip_prefix("unknown::") {
            Some(unknown) => Err(RpcError {
                id,
                command: Some(unknown.to_string()),
                code: "unknown_command",
                message: format!("不认识的命令：{unknown}"),
            }),
            None => Err(bad_request(id, Some(kind), message)),
        },
    }
}

pub fn command_name(c: &Command) -> &'static str {
    match c {
        Command::Prompt { .. } => "prompt",
        Command::Steer { .. } => "steer",
        Command::Abort => "abort",
        Command::CloseBtw => "close_btw",
        Command::SendNow => "send_now",
        Command::EditQueue => "edit_queue",
        Command::CancelQueue { .. } => "cancel_queue",
        Command::AnswerPermission { .. } => "answer_permission",
        Command::AnswerQuestion { .. } | Command::ChatAboutQuestion { .. } => "answer_question",
        Command::Slash { .. } => "slash",
        Command::Rename { .. } => "rename",
        Command::SetModel { .. } => "set_model",
        Command::SetEffort { .. } => "set_effort",
        Command::Compact { .. } => "compact",
        Command::Clear => "clear",
        Command::SendKeys { .. } => "send_keys",
        Command::GetState => "get_state",
        Command::GetMessages { .. } => "get_messages",
        Command::GetScreen => "get_screen",
        Command::GetToolResult { .. } => "get_tool_result",
        Command::GetImage { .. } => "get_image",
        Command::SetMode { .. } => "set_mode",
        Command::GetTasks => "get_tasks",
        Command::DismissFeedbackDraft => "dismiss_feedback_draft",
        Command::StopTask { .. } => "stop_task",
        Command::AnswerChoice { .. } => "answer_choice",
        Command::Rewind { .. } => "rewind",
        Command::AnswerRewind { .. } => "answer_rewind",
        Command::SetLimits { .. } => "set_limits",
        Command::SubscribeHooks { .. } => "subscribe_hooks",
        Command::AnswerHook { .. } => "answer_hook",
        Command::RegisterTools { .. } => "register_tools",
        Command::UnregisterTools { .. } => "unregister_tools",
        Command::SetTools { .. } => "set_tools",
        Command::AnswerToolCall { .. } => "answer_tool_call",
        Command::SetOutputSchema { .. } => "set_output_schema",
        Command::Exit { .. } => "exit",
    }
}

pub fn key_to_bytes(k: &Key) -> Vec<u8> {
    match k {
        Key::Named(name) => key_bytes(name).map(<[u8]>::to_vec).unwrap_or_default(),
        Key::Text(text) => text.as_bytes().to_vec(),
        Key::Bytes(bytes) => bytes.clone(),
    }
}

pub fn response_ok(id: Option<&str>, command: &str, data: Value) -> Value {
    json!({
        "type": "response",
        "id": id,
        "command": command,
        "success": true,
        "data": data,
    })
}

pub fn response_err(id: Option<&str>, command: &str, code: &str, message: &str) -> Value {
    json!({
        "type": "response",
        "id": id,
        "command": command,
        "success": false,
        "error": { "code": code, "message": message },
    })
}

/// 线程安全地往 stdout 写一行 JSON。
#[derive(Clone)]
pub struct Out {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
}

impl Out {
    pub fn stdout() -> Out {
        Out::new(Box::new(std::io::stdout()))
    }

    pub fn new(w: Box<dyn Write + Send>) -> Out {
        Out {
            writer: Arc::new(Mutex::new(w)),
        }
    }

    /// 紧凑 JSON + `\n`，写完 flush；写失败静默忽略。U+2028 / U+2029 写成 `\u2028` / `\u2029`：
    /// 按 Unicode 行分隔符切行的读法（如 Node 的 readline）不会把一条记录切断。
    pub fn send(&self, v: &Value) {
        let Ok(json) = serde_json::to_vec(v) else {
            return;
        };
        let mut line = escape_line_separators(json);
        line.push(b'\n');
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(&line);
            let _ = w.flush();
        }
    }
}

/// U+2028（E2 80 A8）与 U+2029（E2 80 A9）换成 JSON 转义；在紧凑 JSON 里它们只会出现在字符串中。
fn escape_line_separators(json: Vec<u8>) -> Vec<u8> {
    if !json.windows(2).any(|w| w == [0xE2, 0x80]) {
        return json;
    }
    let mut out = Vec::with_capacity(json.len() + 8);
    let mut i = 0;
    while i < json.len() {
        match json[i..] {
            [0xE2, 0x80, 0xA8, ..] => out.extend_from_slice(b"\\u2028"),
            [0xE2, 0x80, 0xA9, ..] => out.extend_from_slice(b"\\u2029"),
            _ => {
                out.push(json[i]);
                i += 1;
                continue;
            }
        }
        i += 3;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Request {
        parse_line(line).expect("应该解析成功")
    }

    fn err(line: &str) -> RpcError {
        parse_line(line).expect_err("应该解析失败")
    }

    #[test]
    fn answer_choice_takes_an_option_id() {
        let r = parse(r#"{"type":"answer_choice","request_id":"choice:1","option_id":"2"}"#);
        assert_eq!(
            r.command,
            Command::AnswerChoice {
                request_id: "choice:1".into(),
                option_id: "2".into()
            }
        );
        // The label form of protocol 4 is gone.
        err(r#"{"type":"answer_choice","request_id":"choice:1","option":"Yes"}"#);
    }

    #[test]
    fn rewind_commands() {
        let r = parse(r#"{"type":"rewind","uuid":"u1","id":1}"#);
        assert_eq!(r.command, Command::Rewind { uuid: "u1".into() });
        let r = parse(r#"{"type":"answer_rewind","request_id":"rewind:1","option":"code"}"#);
        assert_eq!(
            r.command,
            Command::AnswerRewind {
                request_id: "rewind:1".into(),
                option: Some(RewindOption::Code)
            }
        );
        let r = parse(r#"{"type":"answer_rewind","request_id":"rewind:1","cancel":true}"#);
        assert_eq!(
            r.command,
            Command::AnswerRewind {
                request_id: "rewind:1".into(),
                option: None
            }
        );
        // One of option / cancel, and only the known options.
        err(r#"{"type":"answer_rewind","request_id":"rewind:1"}"#);
        err(r#"{"type":"answer_rewind","request_id":"rewind:1","option":"both","cancel":true}"#);
        err(r#"{"type":"answer_rewind","request_id":"rewind:1","option":"summarize"}"#);
        err(r#"{"type":"rewind"}"#);
    }

    #[test]
    fn parts_in_order_or_text_with_images() {
        let r = parse(
            r#"{"type":"prompt","parts":[{"text":"AAA "},{"image":"a.png"},{"text":""},{"image":"b.png"}]}"#,
        );
        let want = Input::Parts(vec![
            Part::Text("AAA ".into()),
            Part::Image("a.png".into()),
            Part::Text(String::new()),
            Part::Image("b.png".into()),
        ]);
        assert_eq!(
            r.command,
            Command::Prompt {
                input: want.clone(),
                if_busy: None,
                keep_draft: false,
                output_schema: PromptOutputSchema::Inherit,
            }
        );
        assert_eq!(want.typed_text(), "AAA ");
        assert_eq!(want.display_text(), "AAA [Image][Image]");
        let r =
            parse(r#"{"type":"steer","parts":[{"image":"a.png"},{"text":" look"}],"text":null}"#);
        let Command::Steer { input } = r.command else {
            panic!("{:?}", r.command)
        };
        assert_eq!(
            input,
            Input::Parts(vec![
                Part::Image("a.png".into()),
                Part::Text(" look".into())
            ])
        );
        // The old form stays.
        let r = parse(r#"{"type":"prompt","text":"look","images":["a.png"]}"#);
        assert_eq!(
            r.command,
            Command::Prompt {
                input: Input::Text {
                    text: "look".into(),
                    images: vec!["a.png".into()]
                },
                if_busy: None,
                keep_draft: false,
                output_schema: PromptOutputSchema::Inherit,
            }
        );
        // Not both forms, at least one item, each item exactly one of text / image.
        for line in [
            r#"{"type":"prompt","parts":[{"text":"a"}],"text":"a"}"#,
            r#"{"type":"steer","parts":[{"text":"a"}],"images":[]}"#,
            r#"{"type":"steer","parts":[]}"#,
            r#"{"type":"prompt","parts":{"text":"a"}}"#,
            r#"{"type":"prompt","parts":["a"]}"#,
            r#"{"type":"prompt","parts":[{"text":"a","image":"b.png"}]}"#,
            r#"{"type":"prompt","parts":[{"image":""}]}"#,
            r#"{"type":"prompt","parts":[{"image":1}]}"#,
            r#"{"type":"prompt","parts":[{"txt":"a"}]}"#,
            r#"{"type":"prompt","parts":[{}]}"#,
        ] {
            let e = err(line);
            assert_eq!(e.code, "bad_request", "{line}");
        }
    }

    #[test]
    fn parses_every_command() {
        assert_eq!(
            parse(r#"{"id":"1","type":"prompt","text":"hi"}"#),
            Request {
                id: Some("1".into()),
                command: Command::Prompt {
                    input: Input::text("hi"),
                    if_busy: None,
                    keep_draft: false,
                    output_schema: PromptOutputSchema::Inherit,
                },
            }
        );
        for (v, want) in [("\"steer\"", Some(IfBusy::Steer)), ("null", None)] {
            assert_eq!(
                parse(&format!(r#"{{"type":"prompt","text":"hi","if_busy":{v}}}"#)).command,
                Command::Prompt {
                    input: Input::text("hi"),
                    if_busy: want,
                    keep_draft: false,
                    output_schema: PromptOutputSchema::Inherit,
                }
            );
        }
        for v in ["\"queue\"", "\"follow_up\"", "1", "true"] {
            let line = format!(r#"{{"type":"prompt","text":"hi","if_busy":{v}}}"#);
            assert_eq!(err(&line).code, "bad_request", "{line}");
        }
        for (v, want) in [("true", true), ("false", false), ("null", false)] {
            assert_eq!(
                parse(&format!(
                    r#"{{"type":"prompt","text":"hi","keep_draft":{v}}}"#
                ))
                .command,
                Command::Prompt {
                    input: Input::text("hi"),
                    if_busy: None,
                    keep_draft: want,
                    output_schema: PromptOutputSchema::Inherit,
                }
            );
        }
        for v in ["\"true\"", "1", "[]"] {
            let line = format!(r#"{{"type":"prompt","text":"hi","keep_draft":{v}}}"#);
            assert_eq!(err(&line).code, "bad_request", "{line}");
        }
        assert_eq!(
            parse(r#"{"type":"steer","text":"stop"}"#),
            Request {
                id: None,
                command: Command::Steer {
                    input: Input::text("stop"),
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"cancel_queue","queue_id":"q1"}"#),
            Request {
                id: None,
                command: Command::CancelQueue { id: "q1".into() },
            }
        );
        err(r#"{"type":"cancel_queue"}"#);
        // ccrpc's own follow-up queue is gone.
        assert_eq!(
            err(r#"{"type":"follow_up","text":"x"}"#).code,
            "unknown_command"
        );
        assert_eq!(
            err(r#"{"type":"cancel_follow_up"}"#).code,
            "unknown_command"
        );
        assert_eq!(
            parse(r#"{"type":"abort"}"#),
            Request {
                id: None,
                command: Command::Abort,
            }
        );
        assert_eq!(
            parse(r#"{"type":"answer_permission","request_id":"t1","decision":"allow"}"#),
            Request {
                id: None,
                command: Command::AnswerPermission {
                    request_id: "t1".into(),
                    decision: Decision::Allow,
                    message: None,
                    interrupt: None,
                    updated_input: None,
                    updated_permissions: None,
                },
            }
        );
        assert_eq!(
            parse(
                r#"{"type":"answer_permission","request_id":"t1","decision":"deny","message":"no"}"#
            ),
            Request {
                id: None,
                command: Command::AnswerPermission {
                    request_id: "t1".into(),
                    decision: Decision::Deny,
                    message: Some("no".into()),
                    interrupt: None,
                    updated_input: None,
                    updated_permissions: None,
                },
            }
        );
        assert_eq!(
            parse(
                r#"{"type":"answer_question","request_id":"q1","answers":[{"options":["a","b"]},{"other":"x"},{"options":["c"],"other":"y"},null]}"#
            ),
            Request {
                id: None,
                command: Command::AnswerQuestion {
                    request_id: "q1".into(),
                    answers: vec![
                        Some(Answer::Options(vec!["a".into(), "b".into()])),
                        Some(Answer::Other("x".into())),
                        Some(Answer::Both(vec!["c".into()], "y".into())),
                        None,
                    ],
                },
            }
        );
        assert_eq!(
            parse(
                r#"{"type":"answer_question","request_id":"q1","chat":true,"answers":[null,{"options":["a"]}]}"#
            ),
            Request {
                id: None,
                command: Command::ChatAboutQuestion {
                    request_id: "q1".into(),
                    answers: vec![None, Some(Answer::Options(vec!["a".into()]))],
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"answer_question","request_id":"q1","chat":true}"#),
            Request {
                id: None,
                command: Command::ChatAboutQuestion {
                    request_id: "q1".into(),
                    answers: vec![],
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"rename","title":" 新标题 "}"#).command,
            Command::Rename {
                title: "新标题".into()
            }
        );
        for line in [
            r#"{"type":"rename"}"#,
            r#"{"type":"rename","title":"  "}"#,
            r#"{"type":"rename","title":"a\nb"}"#,
        ] {
            assert_eq!(err(line).code, "bad_request", "{line}");
        }
        assert_eq!(
            parse(r#"{"type":"slash","command":"/model sonnet"}"#),
            Request {
                id: None,
                command: Command::Slash {
                    command: "model sonnet".into()
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"set_model","model":"sonnet"}"#),
            Request {
                id: None,
                command: Command::SetModel {
                    model: "sonnet".into()
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"set_effort","level":"xhigh"}"#),
            Request {
                id: None,
                command: Command::SetEffort {
                    level: "xhigh".into()
                },
            }
        );
        // One word only: nothing typed after it.
        err(r#"{"type":"set_effort","level":"low max"}"#);
        err(r#"{"type":"set_effort","level":"low\n"}"#);
        assert_eq!(
            parse(r#"{"type":"compact","instructions":"focus on tests"}"#),
            Request {
                id: None,
                command: Command::Compact {
                    instructions: Some("focus on tests".into())
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"compact"}"#),
            Request {
                id: None,
                command: Command::Compact { instructions: None },
            }
        );
        assert_eq!(
            parse(r#"{"type":"clear"}"#),
            Request {
                id: None,
                command: Command::Clear,
            }
        );
        assert_eq!(
            parse(r#"{"type":"send_keys","keys":["esc",{"text":"abc"},{"bytes":"AQI="}]}"#),
            Request {
                id: None,
                command: Command::SendKeys {
                    keys: vec![
                        Key::Named("esc".into()),
                        Key::Text("abc".into()),
                        Key::Bytes(vec![1, 2]),
                    ],
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"get_state"}"#),
            Request {
                id: None,
                command: Command::GetState,
            }
        );
        assert_eq!(
            parse(r#"{"type":"get_messages","since":7}"#),
            Request {
                id: None,
                command: Command::GetMessages {
                    since: Some(7),
                    before: None,
                    limit: None,
                    subagents: false
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"get_messages"}"#),
            Request {
                id: None,
                command: Command::GetMessages {
                    since: None,
                    before: None,
                    limit: None,
                    subagents: false
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"get_tool_result","tool_use_id":"toolu_1"}"#),
            Request {
                id: None,
                command: Command::GetToolResult {
                    tool_use_id: "toolu_1".into(),
                },
            }
        );
        assert_eq!(
            parse(r#"{"type":"get_screen"}"#),
            Request {
                id: None,
                command: Command::GetScreen,
            }
        );
    }

    #[test]
    fn numeric_id_becomes_decimal_string() {
        let req = parse(r#"{"id":42,"type":"get_state"}"#);
        assert_eq!(req.id.as_deref(), Some("42"));
        assert_eq!(command_name(&req.command), "get_state");
    }

    #[test]
    fn unknown_command_keeps_id() {
        let e = err(r#"{"id":"9","type":"nope"}"#);
        assert_eq!(e.id.as_deref(), Some("9"));
        assert_eq!(e.command.as_deref(), Some("nope"));
        assert_eq!(e.code, "unknown_command");
    }

    #[test]
    fn rejects_bad_lines() {
        let e = err("not json");
        assert_eq!((e.code, e.id), ("bad_request", None));

        let e = err(r#"{"id":"1"}"#);
        assert_eq!((e.code, e.id.as_deref()), ("bad_request", Some("1")));

        let e = err(r#"{"type":"prompt"}"#);
        assert_eq!(e.code, "bad_request");
        assert_eq!(e.command.as_deref(), Some("prompt"));

        let e = err(r#"{"type":"prompt","text":"   "}"#);
        assert_eq!(e.code, "bad_request");

        let e = err(r#"{"type":"answer_permission","request_id":"t","decision":"maybe"}"#);
        assert_eq!(e.code, "bad_request");

        let e = err(
            r#"{"type":"answer_permission","request_id":"t","decision":"allow","message":"x"}"#,
        );
        assert_eq!(e.code, "bad_request");

        let e = err(r#"{"type":"answer_question","request_id":"q","answers":[{"options":[]}]}"#);
        assert_eq!(e.code, "bad_request");

        let e = err(r#"{"type":"answer_question","request_id":"q","answers":[{}]}"#);
        assert_eq!(e.code, "bad_request");

        let e = err(
            r#"{"type":"answer_question","request_id":"q","answers":[{"options":["a"],"other":""}]}"#,
        );
        assert_eq!(e.code, "bad_request");

        let e = err(
            r#"{"type":"answer_question","request_id":"q","answers":[{"options":["a"],"label":"b"}]}"#,
        );
        assert_eq!(e.code, "bad_request");

        let e = err(r#"{"type":"send_keys","keys":["hyper"]}"#);
        assert_eq!(e.code, "bad_request");

        let e = err(r#"{"type":"send_keys","keys":[{"bytes":"!!!!"}]}"#);
        assert_eq!(e.code, "bad_request");
    }

    #[test]
    fn key_to_bytes_three_kinds() {
        assert_eq!(key_to_bytes(&Key::Named("enter".into())), b"\r".to_vec());
        assert_eq!(
            key_to_bytes(&Key::Text("é".into())),
            "é".as_bytes().to_vec()
        );
        assert_eq!(key_to_bytes(&Key::Bytes(vec![0, 255])), vec![0, 255]);
    }

    #[test]
    fn response_shapes() {
        let ok = response_ok(Some("1"), "prompt", json!({"uuid": "u"}));
        assert_eq!(
            ok,
            json!({
                "type": "response",
                "id": "1",
                "command": "prompt",
                "success": true,
                "data": {"uuid": "u"},
            })
        );

        let failed = response_err(None, "abort", "busy", "当前不忙");
        assert_eq!(
            failed,
            json!({
                "type": "response",
                "id": null,
                "command": "abort",
                "success": false,
                "error": {"code": "busy", "message": "当前不忙"},
            })
        );
    }

    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);

    impl Write for Shared {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn out_writes_one_line_with_newline() {
        let shared = Shared::default();
        let out = Out::new(Box::new(shared.clone()));
        out.send(&json!({"type": "ready", "protocol": 1}));
        let text = String::from_utf8(shared.0.lock().unwrap().clone()).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(text.lines().count(), 1);
        let value: Value = serde_json::from_str(text.trim_end()).unwrap();
        assert_eq!(value, json!({"type": "ready", "protocol": 1}));
    }

    #[test]
    fn out_escapes_unicode_line_separators() {
        let shared = Shared::default();
        let out = Out::new(Box::new(shared.clone()));
        let v = json!({"type": "block", "text": "a\u{2028}b\u{2029}c — 中文", "k\u{2028}": 1});
        out.send(&v);
        let bytes = shared.0.lock().unwrap().clone();
        let text = String::from_utf8(bytes).unwrap();
        assert!(!text.contains(['\u{2028}', '\u{2029}']), "{text}");
        assert!(text.contains("a\\u2028b\\u2029c"), "{text}");
        assert_eq!(serde_json::from_str::<Value>(text.trim_end()).unwrap(), v);
    }

    #[test]
    fn stores_an_image_once_and_drops_old_ones() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let a = store_image(d.path(), b"png-bytes", "png").unwrap();
        let again = store_image(d.path(), b"png-bytes", "png").unwrap();
        assert_eq!(a, again);
        assert_eq!(std::fs::read(&a).unwrap(), b"png-bytes");
        let mode = std::fs::metadata(&a).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let old = d.path().join("old.png");
        std::fs::write(&old, b"x").unwrap();
        let f = std::fs::File::options().write(true).open(&old).unwrap();
        f.set_modified(std::time::SystemTime::now() - IMAGE_KEEP * 2)
            .unwrap();
        // Used again: its age starts over.
        std::fs::File::options()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - IMAGE_KEEP / 2 * 3)
            .unwrap();
        store_image(d.path(), b"png-bytes", "png").unwrap();
        let age = std::fs::metadata(&a)
            .unwrap()
            .modified()
            .unwrap()
            .elapsed()
            .unwrap();
        assert!(age < IMAGE_KEEP, "复用的图片没刷新时间");
        let b = store_image(d.path(), b"other", "jpg").unwrap();
        assert_ne!(a, b);
        assert!(!old.exists(), "过期的图片没删");
        assert!(a.exists());
    }

    #[test]
    fn image_data_must_be_a_known_type_in_base64() {
        for line in [
            r#"{"type":"prompt","text":"x","images":[{"data":"aGk=","media_type":"image/bmp"}]}"#,
            r#"{"type":"prompt","text":"x","images":[{"data":"!!","media_type":"image/png"}]}"#,
            r#"{"type":"prompt","text":"x","images":[{"data":"","media_type":"image/png"}]}"#,
            r#"{"type":"prompt","text":"x","images":[{"data":"aGk="}]}"#,
            r#"{"type":"prompt","text":"x","images":[{"data":"aGk=","media_type":"image/png","x":1}]}"#,
            r#"{"type":"prompt","text":"x","images":[1]}"#,
            r#"{"type":"prompt","parts":[{"image":{"data":"aGk=","media_type":"text/plain"}}]}"#,
        ] {
            assert_eq!(err(line).code, "bad_request", "{line}");
        }
        // A good one is kept as its content (stored only when the command runs).
        let r = parse(
            r#"{"type":"prompt","parts":[{"image":{"data":"aGk=","media_type":"image/png"}}]}"#,
        );
        let Command::Prompt {
            input: Input::Parts(parts),
            ..
        } = r.command
        else {
            panic!("{r:?}")
        };
        assert_eq!(parts, vec![Part::Image("\0image/png;aGk=".into())]);
        // Checked as decoding would, without decoding it.
        let with = |data: &str| {
            format!(
                r#"{{"type":"prompt","text":"x","images":[{{"data":"{data}","media_type":"image/png"}}]}}"#
            )
        };
        for bad in [
            "aGk", "a=Gk", "aGk==", "aGl=", "aG==", "a===", "====", "aGk=aGk=",
        ] {
            assert_eq!(err(&with(bad)).code, "bad_request", "{bad}");
        }
        for good in ["aGk=", "aA==", "aGVsbG8=", " aGVsbG8h "] {
            assert!(
                matches!(parse(&with(good)).command, Command::Prompt { .. }),
                "{good}"
            );
        }
        // Up to IMAGE_MAX bytes once decoded.
        let quanta = IMAGE_MAX / 3;
        let at_max = format!("{}AAA=", "A".repeat(quanta * 4));
        assert_eq!(at_max.len() / 4 * 3 - 1, IMAGE_MAX);
        assert!(matches!(
            parse(&with(&at_max)).command,
            Command::Prompt { .. }
        ));
        let over = "A".repeat((quanta + 1) * 4);
        let e = err(&with(&over));
        assert_eq!(e.code, "bad_request");
        assert!(e.message.contains("20 MB"), "{}", e.message);
        assert!(stored_image("/tmp/a.png").is_none());
        assert_eq!(
            stored_image("\0image/png;abc").map(|r| r.map_err(|e| e.0)),
            Some(Err("bad_request"))
        );
    }

    #[test]
    fn schema_covers_every_command() {
        let schema: Value =
            serde_json::from_str(include_str!("../docs/protocol.schema.json")).unwrap();
        let commands = schema["$defs"]["commands"]
            .as_object()
            .expect("缺少 commands 定义");
        let declared: Vec<&str> = commands
            .values()
            .filter_map(|c| c["properties"]["type"]["const"].as_str())
            .collect();
        for name in [
            "prompt",
            "steer",
            "abort",
            "close_btw",
            "send_now",
            "edit_queue",
            "cancel_queue",
            "answer_permission",
            "answer_question",
            "slash",
            "rename",
            "set_model",
            "set_effort",
            "compact",
            "clear",
            "send_keys",
            "get_state",
            "get_messages",
            "get_screen",
            "get_tool_result",
            "get_image",
            "set_mode",
            "get_tasks",
            "stop_task",
            "answer_choice",
            "rewind",
            "answer_rewind",
            "set_limits",
            "subscribe_hooks",
            "answer_hook",
            "register_tools",
            "unregister_tools",
            "set_tools",
            "answer_tool_call",
            "set_output_schema",
            "exit",
        ] {
            assert!(
                declared.contains(&name),
                "protocol.schema.json 缺少命令 {name}"
            );
        }
    }

    /// Every event type the non-test sources emit is declared in the schema, and every declared
    /// event is emitted somewhere, so the schema and the code cannot drift apart.
    #[test]
    fn schema_covers_every_event() {
        use std::collections::BTreeSet;
        use std::path::Path;

        fn sources(dir: &Path, src_root: &Path, out: &mut Vec<String>) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path.file_name().unwrap().to_str().unwrap().to_owned();
                if path.is_dir() {
                    if name != "tests" {
                        sources(&path, src_root, out);
                    }
                } else if name.ends_with(".rs")
                    && name != "tests.rs"
                    && path != src_root.join("mcp.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let end = text.find("#[cfg(test)]").unwrap_or(text.len());
                    out.push(text[..end].to_owned());
                }
            }
        }

        // `"type": "x"`, `["type"] = json!("x")` and `insert("type".into(), json!("x"))`.
        let mut emitted = BTreeSet::new();
        let mut texts = Vec::new();
        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        sources(&src_root, &src_root, &mut texts);
        for text in &texts {
            for (head, tail) in [
                ("\"type\"", ":"),
                ("[\"type\"]", "= json!("),
                ("insert(\"type\".into(),", "json!("),
            ] {
                for (at, _) in text.match_indices(head) {
                    let rest = text[at + head.len()..].trim_start();
                    let Some(rest) = rest.strip_prefix(tail) else {
                        continue;
                    };
                    let rest = rest.trim_start();
                    if let Some(rest) = rest.strip_prefix('"')
                        && let Some(name) = rest.split('"').next()
                    {
                        emitted.insert(name.to_owned());
                    }
                }
            }
        }
        for name in [
            "ready",
            "state",
            "permission_request",
            "question",
            "choice",
            "rewind",
            "dialog",
            "unrecognized",
            "btw",
            "request_end",
            "tasks",
            "fork",
            "started",
            "start_failed",
            "fatal",
        ] {
            assert!(
                emitted.contains(name),
                "源码扫描没找到事件 {name}：扫描方式失效了？"
            );
        }

        let schema: Value =
            serde_json::from_str(include_str!("../docs/protocol.schema.json")).unwrap();
        let defs = &schema["$defs"];
        let declared: BTreeSet<String> = defs["events"]
            .as_object()
            .expect("缺少 events 定义")
            .values()
            .filter_map(|e| e["properties"]["type"]["const"].as_str())
            .map(str::to_owned)
            .collect();
        let commands: BTreeSet<String> = defs["commands"]
            .as_object()
            .expect("缺少 commands 定义")
            .values()
            .filter_map(|c| c["properties"]["type"]["const"].as_str())
            .map(str::to_owned)
            .collect();
        // Not events: the response envelope, and the hook definitions of the generated plugin.
        let others: BTreeSet<String> = ["response", "command"].map(str::to_owned).into();
        let missing: Vec<_> = emitted
            .iter()
            .filter(|t| !declared.contains(*t) && !commands.contains(*t) && !others.contains(*t))
            .collect();
        assert!(
            missing.is_empty(),
            "protocol.schema.json 缺少事件 {missing:?}"
        );
        let stale: Vec<_> = declared.iter().filter(|t| !emitted.contains(*t)).collect();
        assert!(
            stale.is_empty(),
            "protocol.schema.json 里的事件源码没有发出 {stale:?}"
        );
    }

    #[test]
    fn parses_set_limits_command() {
        assert_eq!(
            parse_line(r#"{"id":"1","type":"set_limits","max_turns":5,"max_budget_usd":1.25}"#)
                .unwrap()
                .command,
            Command::SetLimits {
                max_turns: LimitUpdate::Set(5),
                max_budget_usd: LimitUpdate::Set(1.25),
            }
        );
        assert_eq!(
            parse_line(r#"{"type":"set_limits","max_turns":null}"#)
                .unwrap()
                .command,
            Command::SetLimits {
                max_turns: LimitUpdate::Clear,
                max_budget_usd: LimitUpdate::Keep,
            }
        );
        assert_eq!(
            parse_line(r#"{"type":"set_limits"}"#).unwrap().command,
            Command::SetLimits {
                max_turns: LimitUpdate::Keep,
                max_budget_usd: LimitUpdate::Keep,
            }
        );
        for bad in [
            r#"{"type":"set_limits","max_turns":0}"#,
            r#"{"type":"set_limits","max_turns":-1}"#,
            r#"{"type":"set_limits","max_turns":"5"}"#,
            r#"{"type":"set_limits","max_budget_usd":0}"#,
            r#"{"type":"set_limits","max_budget_usd":-0.5}"#,
            r#"{"type":"set_limits","max_budget_usd":"1.0"}"#,
        ] {
            let err = parse_line(bad).unwrap_err();
            assert_eq!(err.code, "bad_request", "{bad}");
        }
    }

    #[test]
    fn parses_answer_permission_rewriting_and_rejects_invalid_updates() {
        let cmd = parse_line(
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow","updated_input":{"command":"echo ok"},"updated_permissions":[{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"echo *"}],"behavior":"allow","destination":"session"}]}"#,
        )
        .unwrap()
        .command;
        assert_eq!(
            cmd,
            Command::AnswerPermission {
                request_id: "t1".into(),
                decision: Decision::Allow,
                message: None,
                interrupt: None,
                updated_input: Some(json!({"command": "echo ok"})),
                updated_permissions: Some(vec![json!({
                    "type": "addRules",
                    "rules": [{"toolName": "Bash", "ruleContent": "echo *"}],
                    "behavior": "allow",
                    "destination": "session"
                })]),
            }
        );

        let deny_cmd = parse_line(
            r#"{"type":"answer_permission","request_id":"t1","decision":"deny","message":"no","interrupt":false}"#,
        )
        .unwrap()
        .command;
        assert_eq!(
            deny_cmd,
            Command::AnswerPermission {
                request_id: "t1".into(),
                decision: Decision::Deny,
                message: Some("no".into()),
                interrupt: Some(false),
                updated_input: None,
                updated_permissions: None,
            }
        );

        for bad in [
            r#"{"type":"answer_permission","request_id":"t1","decision":"deny","updated_input":{"a":1}}"#,
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow_always","updated_input":{"a":1}}"#,
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow","updated_input":[1,2]}"#,
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow","interrupt":true}"#,
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow","updated_permissions":[{"type":"setMode","mode":"bypassPermissions","destination":"session"}]}"#,
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow","updated_permissions":[{"behavior":"allow","destination":"session"}]}"#,
            r#"{"type":"answer_permission","request_id":"t1","decision":"allow","updated_permissions":[]}"#,
        ] {
            assert_eq!(parse_line(bad).unwrap_err().code, "bad_request", "{bad}");
        }
    }

    #[test]
    fn parses_subscribe_hooks_and_answer_hook_commands() {
        assert_eq!(
            parse_line(r#"{"type":"subscribe_hooks"}"#).unwrap().command,
            Command::SubscribeHooks { events: None }
        );
        assert_eq!(
            parse_line(r#"{"type":"subscribe_hooks","events":[{"event":"PreToolUse","blocking":true,"matcher":"Bash"},{"event":"Stop"},{"event":"Notification"}]}"#)
                .unwrap()
                .command,
            Command::SubscribeHooks {
                events: Some(vec![
                    crate::hook::HookSub {
                        event: "PreToolUse".into(),
                        blocking: true,
                        matcher: Some("Bash".into()),
                    },
                    crate::hook::HookSub {
                        event: "Stop".into(),
                        blocking: true,
                        matcher: None,
                    },
                    crate::hook::HookSub {
                        event: "Notification".into(),
                        blocking: false,
                        matcher: None,
                    },
                ]),
            }
        );
        for bad in [
            r#"{"type":"subscribe_hooks","events":[{"event":"UnknownHook"}]}"#,
            r#"{"type":"subscribe_hooks","events":[{"event":"PermissionRequest"}]}"#,
            r#"{"type":"subscribe_hooks","events":[{"event":"Notification","blocking":true}]}"#,
            r#"{"type":"subscribe_hooks","events":[{"event":"Stop","matcher":"Bash"}]}"#,
        ] {
            assert_eq!(parse_line(bad).unwrap_err().code, "bad_request", "{bad}");
        }

        assert_eq!(
            parse_line(r#"{"type":"answer_hook","request_id":"hook:1"}"#)
                .unwrap()
                .command,
            Command::AnswerHook {
                request_id: "hook:1".into(),
                decision: HookDecision::Pass,
                reason: None,
                updated_input: None,
                additional_context: None,
                r#continue: None,
                stop_reason: None,
                system_message: None,
            }
        );
        assert_eq!(
            parse_line(r#"{"type":"answer_hook","request_id":"hook:2","decision":"block","reason":"wait","continue":false,"stop_reason":"halted","system_message":"msg"}"#)
                .unwrap()
                .command,
            Command::AnswerHook {
                request_id: "hook:2".into(),
                decision: HookDecision::Block,
                reason: Some("wait".into()),
                updated_input: None,
                additional_context: None,
                r#continue: Some(false),
                stop_reason: Some("halted".into()),
                system_message: Some("msg".into()),
            }
        );
        for bad in [
            r#"{"type":"answer_hook","request_id":"","decision":"pass"}"#,
            r#"{"type":"answer_hook","request_id":"hook:1","decision":"bogus"}"#,
            r#"{"type":"answer_hook","request_id":"hook:1","updated_input":"not-object"}"#,
        ] {
            assert_eq!(parse_line(bad).unwrap_err().code, "bad_request", "{bad}");
        }
    }

    #[test]
    fn parses_custom_tool_commands() {
        let r = parse_line(
            r#"{"type":"register_tools","tools":[{"name":"echo_tool","description":"Echo","input_schema":{"type":"object","properties":{"q":{"type":"string"}}}}]}"#,
        )
        .unwrap();
        assert!(matches!(r.command, Command::RegisterTools { tools } if tools.len() == 1));

        let u = parse_line(r#"{"type":"unregister_tools","names":["echo_tool"]}"#).unwrap();
        assert_eq!(
            u.command,
            Command::UnregisterTools {
                names: vec!["echo_tool".into()]
            }
        );

        assert_eq!(
            parse_line(r#"{"type":"set_tools"}"#).unwrap().command,
            Command::SetTools { tools: None }
        );
        assert_eq!(
            parse_line(r#"{"type":"set_tools","tools":[]}"#)
                .unwrap()
                .command,
            Command::SetTools {
                tools: Some(vec![])
            }
        );

        let a1 =
            parse_line(r#"{"type":"answer_tool_call","request_id":"mcp:1","text":"ok"}"#).unwrap();
        assert_eq!(
            a1.command,
            Command::AnswerToolCall {
                request_id: "mcp:1".into(),
                content: vec![json!({"type": "text", "text": "ok"})],
                is_error: false,
            }
        );

        let a2 = parse_line(
            r#"{"type":"answer_tool_call","request_id":"mcp:2","content":[{"type":"text","text":"err"}],"is_error":true}"#,
        )
        .unwrap();
        assert_eq!(
            a2.command,
            Command::AnswerToolCall {
                request_id: "mcp:2".into(),
                content: vec![json!({"type": "text", "text": "err"})],
                is_error: true,
            }
        );

        let a3 = parse_line(
            r#"{"type":"answer_tool_call","request_id":"mcp:3","content":[{"type":"image","data":"AAAA","mimeType":"image/png"},{"type":"audio","data":"BBBB","mimeType":"audio/wav"}]}"#,
        )
        .unwrap();
        assert!(matches!(a3.command, Command::AnswerToolCall { .. }));

        for bad in [
            r#"{"type":"register_tools","tools":[]}"#,
            r#"{"type":"register_tools","tools":[{"name":"a"},{"name":"a"}]}"#,
            r#"{"type":"register_tools","tools":[{"name":"x.y"}]}"#,
            r#"{"type":"register_tools","tools":[{"name":"a","input_schema":{}}]}"#,
            r#"{"type":"unregister_tools","names":[]}"#,
            r#"{"type":"unregister_tools","names":["bad name"]}"#,
            r#"{"type":"unregister_tools","names":["x.y"]}"#,
            r#"{"type":"set_tools","tools":"nope"}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1"}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","text":"a","content":[{"type":"text","text":"a"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"text":"missing-type"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"text"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"text","text":123}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"image"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"image","data":"AAAA"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"image","mimeType":"image/png"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"audio","data":"BBBB"}]}"#,
            r#"{"type":"answer_tool_call","request_id":"mcp:1","content":[{"type":"audio","mimeType":"audio/wav"}]}"#,
        ] {
            assert_eq!(parse_line(bad).unwrap_err().code, "bad_request", "{bad}");
        }
    }

    #[test]
    fn parses_structured_output_commands_and_rejects_reserved_tool_name() {
        assert_eq!(
            parse_line(r#"{"type":"set_output_schema"}"#)
                .unwrap()
                .command,
            Command::SetOutputSchema {
                schema: SchemaUpdate::Query
            }
        );
        assert_eq!(
            parse_line(r#"{"type":"set_output_schema","schema":null}"#)
                .unwrap()
                .command,
            Command::SetOutputSchema {
                schema: SchemaUpdate::Clear
            }
        );
        let set = parse_line(
            r#"{"type":"set_output_schema","schema":{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}}"#,
        )
        .unwrap();
        assert!(matches!(
            set.command,
            Command::SetOutputSchema {
                schema: SchemaUpdate::Set(_)
            }
        ));

        let p_inherit = parse_line(r#"{"type":"prompt","text":"hi"}"#).unwrap();
        assert!(matches!(
            p_inherit.command,
            Command::Prompt {
                output_schema: PromptOutputSchema::Inherit,
                ..
            }
        ));

        let p_disable =
            parse_line(r#"{"type":"prompt","text":"hi","output_schema":null}"#).unwrap();
        assert!(matches!(
            p_disable.command,
            Command::Prompt {
                output_schema: PromptOutputSchema::Disable,
                ..
            }
        ));

        let p = parse_line(
            r#"{"type":"prompt","text":"hi","output_schema":{"type":"object","properties":{"n":{"type":"integer"}}}}"#,
        )
        .unwrap();
        assert!(matches!(
            p.command,
            Command::Prompt {
                output_schema: PromptOutputSchema::Set(_),
                ..
            }
        ));

        for bad in [
            r#"{"type":"set_output_schema","schema":"not-an-object"}"#,
            r#"{"type":"set_output_schema","schema":{"type":"not-a-valid-type"}}"#,
            r#"{"type":"set_output_schema","schema":{"$ref":"file:///etc/passwd"}}"#,
            r#"{"type":"set_output_schema","schema":{"$ref":"https://example.invalid/a.json"}}"#,
            r#"{"type":"prompt","text":"hi","output_schema":{"type":"bogus"}}"#,
            r#"{"type":"prompt","text":"hi","if_busy":"steer","output_schema":{"type":"object"}}"#,
            r#"{"type":"prompt","text":"hi","if_busy":"steer","output_schema":null}"#,
            r#"{"type":"register_tools","tools":[{"name":"structured_output"}]}"#,
            r#"{"type":"set_tools","tools":[{"name":"structured_output"}]}"#,
            r#"{"type":"unregister_tools","names":["structured_output"]}"#,
        ] {
            assert_eq!(parse_line(bad).unwrap_err().code, "bad_request", "{bad}");
        }
    }
}
