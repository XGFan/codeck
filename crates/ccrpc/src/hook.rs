//! The ccrpc Plugin's side (`ccrpc hook`, run by Claude Code for every hook event) and ccrpc's
//! side of the hook channel (ADR-0003).
//!
//! - Only inside a clay Pane (`TOH_HOLDER_ID` set); elsewhere every hook exits at once.
//! - Never writes to stdout except a PermissionRequest decision ccrpc sent back: nothing a hook
//!   prints may reach the model's context.
//! - SessionStart checks in: `<state>/sessions/<claude pid>.json` says the Session has the plugin
//!   and where its transcript is. Other events go to the ccrpc connected to the Session over
//!   `<state>/s/<claude pid>.sock`; with nobody listening the hook just exits.
//! - A PermissionRequest waits for ccrpc's one-line reply; ccrpc going away (EOF) releases it with
//!   no output, so Claude Code's own dialog (shown meanwhile) is answered by the person.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::wake::Wake;

/// Version of the plugin (its hook events and the line protocol between `ccrpc hook` and ccrpc);
/// recorded in the check-in. 2: SubagentStart / SubagentStop.
pub const HOOK_PROTOCOL: u32 = 2;

/// ccrpc's own state directory: `CCRPC_STATE_DIR`, else `$XDG_STATE_HOME/ccrpc`, else
/// `~/.local/state/ccrpc`. Never inside Claude Code's or ToH's directories.
pub fn state_dir() -> PathBuf {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(d) = env("CCRPC_STATE_DIR") {
        return d;
    }
    if let Some(d) = env("XDG_STATE_HOME") {
        return d.join("ccrpc");
    }
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/state/ccrpc")
}

pub fn checkin_path(state: &Path, claude_pid: u32) -> PathBuf {
    state.join("sessions").join(format!("{claude_pid}.json"))
}

pub fn socket_path(state: &Path, claude_pid: u32) -> PathBuf {
    state.join("s").join(format!("{claude_pid}.sock"))
}

/// Where the plugin keeps `claude_pid`'s main-line AskUserQuestion call `tool_use_id` while it
/// waits: one file per call (code can ask several at once), `None` for an id that is no file name.
pub fn ask_path(state: &Path, claude_pid: u32, tool_use_id: &str) -> Option<PathBuf> {
    let plain = tool_use_id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    (plain && !tool_use_id.is_empty() && tool_use_id.len() <= 128).then(|| {
        state
            .join("asks")
            .join(format!("{claude_pid}.{tool_use_id}.json"))
    })
}

/// Largest record [`read_asks`] reads.
const ASK_RECORD_MAX: u64 = 1 << 20;

/// A main-line AskUserQuestion still waiting, as its PreToolUse hook saw it. A ccrpc that attaches
/// while a question waits finds it in the transcript, except one asked from Code Mode's code:
/// Claude Code writes those calls only once the code's result is delivered.
#[derive(Debug, Clone, PartialEq)]
pub struct AskRecord {
    pub tool_use_id: String,
    pub tool_input: Value,
    /// The Session that asked it (the hook's `session_id`).
    pub session_id: Option<String>,
}

/// The records of `claude_pid`'s questions, oldest first: regular files (not links) in a private
/// directory, each with its call's id and questions.
pub fn read_asks(state: &Path, claude_pid: u32) -> Vec<AskRecord> {
    let mut found: Vec<(std::time::SystemTime, AskRecord)> = ask_files(state, claude_pid)
        .into_iter()
        .filter_map(|(id, path)| read_record(&path).filter(|(_, r)| r.tool_use_id == id))
        .collect();
    found.sort_by(|a, b| (a.0, &a.1.tool_use_id).cmp(&(b.0, &b.1.tool_use_id)));
    found.into_iter().map(|(_, r)| r).collect()
}

/// `claude_pid`'s record files in the private `asks` directory, with the id each is named for.
fn ask_files(state: &Path, claude_pid: u32) -> Vec<(String, PathBuf)> {
    let dir = state.join("asks");
    if !dir_is_private(&dir) {
        return Vec::new();
    }
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let prefix = format!("{claude_pid}.");
    rd.flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let id = name.strip_prefix(&prefix)?.strip_suffix(".json")?;
            Some((id.to_string(), e.path()))
        })
        .collect()
}

fn read_record(path: &Path) -> Option<(std::time::SystemTime, AskRecord)> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let md = f.metadata().ok()?;
    if !md.is_file() || md.len() > ASK_RECORD_MAX {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(ASK_RECORD_MAX).read_to_end(&mut bytes).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v["tool_input"]["questions"].as_array()?;
    let rec = AskRecord {
        tool_use_id: v["tool_use_id"].as_str()?.to_string(),
        tool_input: v["tool_input"].clone(),
        session_id: v["session_id"].as_str().map(str::to_string),
    };
    Some((md.modified().ok()?, rec))
}

/// Keeps what [`read_asks`] reads: a main-line AskUserQuestion's record is written at its
/// PreToolUse (before its dialog shows) and removed when that call ends; all of the process's are
/// removed when a prompt is submitted (a question dismissed with Esc or `Chat about this` gets no
/// PostToolUse; a new prompt means its dialog is gone) and when a Session starts in it.
fn record_ask(state: &Path, claude_pid: u32, event: &str, input: &Value) {
    let ask = input["tool_name"] == "AskUserQuestion" && input["agent_id"].is_null();
    let path = ask_path(
        state,
        claude_pid,
        input["tool_use_id"].as_str().unwrap_or_default(),
    );
    match event {
        "PreToolUse" if ask => {
            let rec = json!({"tool_use_id": input["tool_use_id"], "tool_input": input["tool_input"],
                "session_id": input["session_id"]});
            if let Some(p) = path {
                let _ = write_private(&p, rec.to_string().as_bytes());
            }
        }
        "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" if ask => {
            if let Some(p) = path.filter(|p| p.parent().is_some_and(dir_is_private)) {
                let _ = std::fs::remove_file(p);
            }
        }
        "UserPromptSubmit" | "SessionStart" => {
            for (_, p) in ask_files(state, claude_pid) {
                let _ = std::fs::remove_file(p);
            }
        }
        _ => {}
    }
}

/// Marker file created by `ccrpc new --subscribe-hooks` before launching `claude` and removed as
/// soon as `HookServer` binds (or `Engine` drops), so early hooks wait for the socket only during
/// startup when subscriptions are configured.
pub struct StartingMarker(PathBuf);

impl StartingMarker {
    pub fn create(state: &Path) -> Result<Self> {
        let path = state
            .join("s")
            .join(format!("starting.{}", std::process::id()));
        write_private(&path, b"1")?;
        Ok(Self(path))
    }
}

impl Drop for StartingMarker {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// How long an early hook from `ccrpc new --subscribe-hooks` waits for `HookServer` to bind.
const WAIT_SOCKET_MAX: Duration = Duration::from_secs(5);

/// Marker file listing active blocking hook subscriptions for `claude_pid`.
/// Absent when no blocking hooks are subscribed, so unsubscribed hooks exit immediately after
/// writing to the socket without waiting for the server.
pub fn blocking_marker_path(state: &Path, claude_pid: u32) -> PathBuf {
    socket_path(state, claude_pid).with_extension("blocking")
}

fn sync_blocking_marker(path: &Path, subs: &HookSubscriptions) -> Result<()> {
    let blocking: Vec<&HookSub> = subs
        .blocking_subs()
        .filter(|s| s.blocking && is_interceptable_hook(&s.event))
        .collect();
    if !blocking.is_empty() {
        return write_private(path, &serde_json::to_vec(&blocking)?);
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

fn blocking_marker_matches(marker: &Path, event: &str, input: &Value) -> bool {
    let Ok(bytes) = std::fs::read(marker) else {
        return false;
    };
    let Ok(subs) = serde_json::from_slice::<Vec<HookSub>>(&bytes) else {
        return false;
    };
    subs.iter().any(|s| s.blocking && s.matches(event, input))
}

/// Another ccrpc listens on the Session's hook socket.
pub fn socket_in_use(state: &Path, claude_pid: u32) -> bool {
    UnixStream::connect(socket_path(state, claude_pid)).is_ok()
}

/// What the plugin's SessionStart hook records for one Claude Code process.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CheckIn {
    pub hook_protocol: u32,
    pub plugin_version: String,
    pub claude_pid: u32,
    pub holder_id: String,
    pub session_id: String,
    pub transcript_path: String,
    /// `startup` / `resume` / `clear` / `compact` / `fork`.
    pub source: String,
    #[serde(default)]
    pub cwd: String,
    /// The model the Session had then, when SessionStart said (Claude Code may leave it out).
    #[serde(default)]
    pub model: Option<String>,
    /// Extra opt-in hook events registered via `--plugin-dir` when `ccrpc new --subscribe-hooks`
    /// started this Claude Code process (preserved across `ccrpc attach` reconnects).
    #[serde(default)]
    pub extra_hooks: Vec<String>,
    /// Unix seconds.
    pub at: u64,
}

/// The check-in of `claude_pid`, if its plugin checked in.
pub fn read_checkin(state: &Path, claude_pid: u32) -> Option<CheckIn> {
    let bytes = std::fs::read(checkin_path(state, claude_pid)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The claude processes that checked in from Holder `holder_id` (stale ones included).
pub fn checkin_pids(state: &Path, holder_id: &str) -> Vec<u32> {
    let Ok(rd) = std::fs::read_dir(state.join("sessions")) else {
        return Vec::new();
    };
    rd.flatten()
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.ends_with(".json")))
        .filter_map(|e| std::fs::read(e.path()).ok())
        .filter_map(|b| serde_json::from_slice::<CheckIn>(&b).ok())
        .filter(|c| c.holder_id == holder_id)
        .map(|c| c.claude_pid)
        .collect()
}

/// Why a Session cannot be controlled through its check-in, or `None` when it can.
pub fn checkin_problem(c: Option<&CheckIn>, process_session: Option<&str>) -> Option<String> {
    let Some(c) = c else {
        return Some(
            "这个 Claude Code 没有加载 ccrpc 插件：先运行 ccrpc plugin install，再重启 claude（如 claude --resume <sessionId>）".into(),
        );
    };
    if c.hook_protocol != HOOK_PROTOCOL {
        return Some(format!(
            "ccrpc 插件的 hook 协议是 {}，本 ccrpc 是 {HOOK_PROTOCOL}：重新运行 ccrpc plugin install 并重启 claude",
            c.hook_protocol
        ));
    }
    // A pid reused by another claude that never checked in still has the old record.
    if let Some(s) = process_session
        && s != c.session_id
    {
        return Some(format!(
            "进程文件的 sessionId（{s}）与 ccrpc 插件的报到（{}）不一致：这个 claude 可能没有加载插件，重启 claude 后再试",
            c.session_id
        ));
    }
    None
}

/// `dir` is a real directory of this user that nobody else can touch (0700): only then are files
/// in it trusted (the hook socket decides approvals).
pub fn dir_is_private(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let Ok(md) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    md.is_dir() && md.uid() == me && md.mode() & 0o077 == 0
}

/// Creates `dir` (0700) if missing and checks it is private.
pub(crate) fn private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("建不了 {}", dir.display()))?;
    if !dir_is_private(dir) {
        bail!("{} 不是只属于当前用户的目录（须为 0700）", dir.display());
    }
    Ok(())
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().context("路径没有上级目录")?;
    private_dir(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("f"),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ---- the hook side ---------------------------------------------------------------------------

/// `ccrpc hook [--protocol N]`: one hook event on stdin. Always exits 0; prints only a decision
/// ccrpc sent. `N` is the plugin's protocol, from its hooks.json (a plugin generated before
/// `--protocol` existed is 1): the check-in reports the plugin installed, not this binary.
pub fn run_hook(args: &[String]) {
    let protocol = match args {
        [flag, n, ..] if flag == "--protocol" => n.parse().unwrap_or(0),
        _ => 1,
    };
    // Outside a clay Pane there is nothing for ccrpc to do.
    let Some(holder_id) = std::env::var("TOH_HOLDER_ID")
        .ok()
        .filter(|v| !v.is_empty())
    else {
        return;
    };
    let mut raw = String::new();
    if std::io::stdin().read_to_string(&mut raw).is_err() {
        return;
    }
    let Ok(input) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    // Claude Code runs the hook command as its own child.
    let claude_pid = std::os::unix::process::parent_id();
    let state = state_dir();
    let event = input["hook_event_name"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    if event == "SessionStart" {
        let c = CheckIn {
            hook_protocol: protocol,
            plugin_version: env!("CARGO_PKG_VERSION").into(),
            claude_pid,
            holder_id,
            session_id: input["session_id"].as_str().unwrap_or_default().into(),
            transcript_path: input["transcript_path"].as_str().unwrap_or_default().into(),
            source: input["source"].as_str().unwrap_or_default().into(),
            cwd: input["cwd"].as_str().unwrap_or_default().into(),
            model: input["model"].as_str().map(str::to_string),
            extra_hooks: std::env::var("CCRPC_EXTRA_HOOKS")
                .ok()
                .map(|v| {
                    v.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        };
        if let Ok(b) = serde_json::to_vec(&c) {
            let _ = write_private(&checkin_path(&state, claude_pid), &b);
        }
    }
    record_ask(&state, claude_pid, &event, &input);
    if let Some(out) = forward(&socket_path(&state, claude_pid), &event, input) {
        let mut so = std::io::stdout();
        let _ = so.write_all(out.as_bytes());
        let _ = so.flush();
    }
}

/// Hook events already registered by the default ccrpc plugin (zero extra plugin overhead).
pub const CORE_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionDenied",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
];

/// Extra opt-in hook events registered only when requested via `--subscribe-hooks`.
pub const EXTRA_HOOK_EVENTS: &[&str] = &[
    "Notification",
    "SessionEnd",
    "PostCompact",
    "TeammateIdle",
    "TaskCompleted",
];

/// Hook events that may block and return a decision / output to Claude Code.
pub const INTERCEPTABLE_HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "UserPromptSubmit",
    "Stop",
    "SubagentStop",
];

/// Whether `event` is a known subscribable hook event (excludes `PermissionRequest` and
/// `MessageDisplay`, which have dedicated ccrpc mechanisms).
pub fn is_subscribable_hook(event: &str) -> bool {
    CORE_HOOK_EVENTS.contains(&event) || EXTRA_HOOK_EVENTS.contains(&event)
}

/// Whether `event` supports blocking interception (`answer_hook`).
pub fn is_interceptable_hook(event: &str) -> bool {
    INTERCEPTABLE_HOOK_EVENTS.contains(&event)
}

/// Whether `event` carries a `tool_name` that `matcher` can filter on.
pub fn is_tool_hook(event: &str) -> bool {
    matches!(event, "PreToolUse" | "PostToolUse" | "PostToolUseFailure")
}

/// One active hook subscription entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HookSub {
    pub event: String,
    pub blocking: bool,
    pub matcher: Option<String>,
}

impl HookSub {
    /// Whether this subscription matches `event` and `input` (for tool hooks, `matcher` filters
    /// by `tool_name` when present).
    pub fn matches(&self, event: &str, input: &Value) -> bool {
        if self.event != event {
            return false;
        }
        let Some(m) = self.matcher.as_deref() else {
            return true;
        };
        if m == "*" {
            return true;
        }
        input["tool_name"].as_str().is_some_and(|name| name == m)
    }
}

/// Active opt-in hook subscriptions shared between `Engine` and `HookServer`.
#[derive(Debug, Default, Clone)]
pub struct HookSubscriptions {
    subs: Vec<HookSub>,
    /// Internal blocking hooks required by ccrpc itself (e.g. `Stop` for `--output-schema`).
    /// Included in `.blocking` marker and `HookServer` socket hold check, but hidden from
    /// caller-visible `list()`, `matches()`, and `is_user_blocking()`.
    internal_blocking: Vec<HookSub>,
}

impl HookSubscriptions {
    pub fn new(subs: Vec<HookSub>) -> Self {
        Self {
            subs,
            internal_blocking: Vec::new(),
        }
    }

    pub fn list(&self) -> &[HookSub] {
        &self.subs
    }

    pub fn set(&mut self, subs: Vec<HookSub>) {
        self.subs = subs;
    }

    /// Sets internal blocking hooks required by ccrpc itself (preserved across `set()`).
    pub fn set_internal_blocking(&mut self, subs: Vec<HookSub>) {
        self.internal_blocking = subs;
    }

    fn blocking_subs(&self) -> impl Iterator<Item = &HookSub> {
        self.subs.iter().chain(self.internal_blocking.iter())
    }

    /// Whether any caller subscription matches `(event, input)`.
    pub fn matches(&self, event: &str, input: &Value) -> bool {
        self.subs.iter().any(|s| s.matches(event, input))
    }

    /// Whether any caller subscription is blocking for `(event, input)`.
    pub fn is_user_blocking(&self, event: &str, input: &Value) -> bool {
        is_interceptable_hook(event)
            && self
                .subs
                .iter()
                .any(|s| s.blocking && s.matches(event, input))
    }

    /// Whether `(event, input)` should hold the hook socket waiting for a reply (either a caller
    /// blocking subscription or an internal blocking hook).
    pub fn is_blocking(&self, event: &str, input: &Value) -> bool {
        is_interceptable_hook(event)
            && self
                .blocking_subs()
                .any(|s| s.blocking && s.matches(event, input))
    }
}

const VALID_PERMISSION_BEHAVIORS: &[&str] = &["allow", "deny", "ask"];
const VALID_PERMISSION_DESTINATIONS: &[&str] = &[
    "userSettings",
    "projectSettings",
    "localSettings",
    "session",
    "cliArg",
];

/// Strictly validates `updated_permissions` entries for `answer_permission`.
/// Rejects `setMode`, missing/unknown `type`, invalid or missing fields, and unknown keys.
pub fn validate_permission_updates(entries: &[Value]) -> std::result::Result<(), String> {
    if entries.is_empty() {
        return Err("answer_permission 的 updated_permissions 不能为空".into());
    }
    for (i, entry) in entries.iter().enumerate() {
        let Some(obj) = entry.as_object() else {
            return Err(format!(
                "answer_permission 的 updated_permissions[{i}] 必须是对象"
            ));
        };
        let Some(ty) = obj.get("type").and_then(Value::as_str) else {
            return Err(format!(
                "answer_permission 的 updated_permissions[{i}] 缺少字符串字段 type"
            ));
        };
        let Some(dest) = obj.get("destination").and_then(Value::as_str) else {
            return Err(format!(
                "answer_permission 的 updated_permissions[{i}] 缺少字符串字段 destination"
            ));
        };
        if !VALID_PERMISSION_DESTINATIONS.contains(&dest) {
            return Err(format!(
                "answer_permission 的 updated_permissions[{i}].destination 不合法"
            ));
        }
        match ty {
            "setMode" => {
                return Err(format!(
                    "answer_permission 的 updated_permissions[{i}] 不支持 setMode，请使用 set_mode 命令"
                ));
            }
            "addRules" | "replaceRules" | "removeRules" => {
                if obj
                    .keys()
                    .any(|k| !matches!(k.as_str(), "type" | "rules" | "behavior" | "destination"))
                {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}] 含有不支持的字段"
                    ));
                }
                let Some(behavior) = obj.get("behavior").and_then(Value::as_str) else {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}] 缺少 behavior"
                    ));
                };
                if !VALID_PERMISSION_BEHAVIORS.contains(&behavior) {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}].behavior 只能是 allow / deny / ask"
                    ));
                }
                let Some(rules) = obj.get("rules").and_then(Value::as_array) else {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}] 缺少 rules 数组"
                    ));
                };
                if rules.is_empty() {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}].rules 不能为空"
                    ));
                }
                for (j, rule) in rules.iter().enumerate() {
                    let Some(ro) = rule.as_object() else {
                        return Err(format!(
                            "answer_permission 的 updated_permissions[{i}].rules[{j}] 必须是对象"
                        ));
                    };
                    if ro
                        .keys()
                        .any(|k| !matches!(k.as_str(), "toolName" | "ruleContent"))
                    {
                        return Err(format!(
                            "answer_permission 的 updated_permissions[{i}].rules[{j}] 含有不支持的字段"
                        ));
                    }
                    let valid_tool = ro
                        .get("toolName")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    if !valid_tool {
                        return Err(format!(
                            "answer_permission 的 updated_permissions[{i}].rules[{j}] 缺少非空字符串 toolName"
                        ));
                    }
                    if let Some(rc) = ro.get("ruleContent")
                        && !rc.is_string()
                    {
                        return Err(format!(
                            "answer_permission 的 updated_permissions[{i}].rules[{j}].ruleContent 必须是字符串"
                        ));
                    }
                }
            }
            "addDirectories" | "removeDirectories" => {
                if obj
                    .keys()
                    .any(|k| !matches!(k.as_str(), "type" | "directories" | "destination"))
                {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}] 含有不支持的字段"
                    ));
                }
                let Some(dirs) = obj.get("directories").and_then(Value::as_array) else {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}] 缺少 directories 数组"
                    ));
                };
                if dirs.is_empty() {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}].directories 不能为空"
                    ));
                }
                if dirs
                    .iter()
                    .any(|d| d.as_str().is_none_or(|s| s.trim().is_empty()))
                {
                    return Err(format!(
                        "answer_permission 的 updated_permissions[{i}].directories 必须都是非空字符串"
                    ));
                }
            }
            other => {
                return Err(format!(
                    "answer_permission 的 updated_permissions[{i}] 不支持 type: {other}"
                ));
            }
        }
    }
    Ok(())
}

/// Connects to `sock`, waiting up to [`WAIT_SOCKET_MAX`] only when `CCRPC_WAIT_SOCKET` names a
/// live `ccrpc new --subscribe-hooks` process whose startup marker still exists.
fn connect_hook_socket(sock: &Path) -> Option<UnixStream> {
    if let Ok(s) = UnixStream::connect(sock) {
        return Some(s);
    }
    let pid: u32 = std::env::var("CCRPC_WAIT_SOCKET")
        .ok()
        .and_then(|v| v.parse().ok())?;
    let marker = sock.parent()?.join(format!("starting.{pid}"));
    if !marker.exists() || !transcript::live::pid_exists(pid) {
        return None;
    }
    let deadline = std::time::Instant::now() + WAIT_SOCKET_MAX;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
        if let Ok(s) = UnixStream::connect(sock) {
            return Some(s);
        }
        if !marker.exists() || !transcript::live::pid_exists(pid) {
            return UnixStream::connect(sock).ok();
        }
    }
    UnixStream::connect(sock).ok()
}

/// Sends the event to the listening ccrpc; waits for a reply only for `PermissionRequest` or when
/// the private blocking-subscription marker matches `(event, input)`. Unsubscribed hooks return
/// immediately after writing without waiting for the server.
fn forward(sock: &Path, event: &str, input: Value) -> Option<String> {
    // Only a socket in this user's private directory speaks for ccrpc.
    if !dir_is_private(sock.parent()?) {
        return None;
    }
    let mut s = connect_hook_socket(sock)?;
    let line = serde_json::to_string(&json!({"v": HOOK_PROTOCOL, "input": input})).ok()?;
    s.write_all(line.as_bytes()).ok()?;
    s.write_all(b"\n").ok()?;
    let wait = event == "PermissionRequest"
        || (is_interceptable_hook(event)
            && blocking_marker_matches(&sock.with_extension("blocking"), event, &input));
    if !wait {
        return None;
    }
    let mut reply = String::new();
    let n = BufReader::new(s).read_line(&mut reply).ok()?;
    if n == 0 {
        return None;
    }
    let v: Value = serde_json::from_str(reply.trim()).ok()?;
    let out = v.get("output").filter(|o| !o.is_null())?;
    let checked = if event == "PermissionRequest" {
        checked_decision(out)?
    } else {
        checked_hook_output(event, out)?
    };
    serde_json::to_string(&checked).ok()
}

/// Validates and rebuilds a non-PermissionRequest hook output from only allowed Claude Code hook
/// fields for `event`.
fn checked_hook_output(event: &str, out: &Value) -> Option<Value> {
    let obj = out.as_object()?;
    let mut clean = serde_json::Map::new();
    if let Some(c) = obj.get("continue").and_then(Value::as_bool) {
        clean.insert("continue".into(), Value::Bool(c));
    }
    if let Some(sr) = obj.get("stopReason").and_then(Value::as_str) {
        clean.insert("stopReason".into(), Value::String(sr.into()));
    }
    if let Some(sm) = obj.get("systemMessage").and_then(Value::as_str) {
        clean.insert("systemMessage".into(), Value::String(sm.into()));
    }
    if matches!(
        event,
        "Stop" | "SubagentStop" | "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure"
    ) && let Some(dec) = obj.get("decision").and_then(Value::as_str)
        && dec == "block"
    {
        clean.insert("decision".into(), Value::String("block".into()));
        if let Some(r) = obj.get("reason").and_then(Value::as_str) {
            clean.insert("reason".into(), Value::String(r.into()));
        }
    }
    if let Some(hso) = obj.get("hookSpecificOutput").and_then(Value::as_object)
        && hso.get("hookEventName").and_then(Value::as_str) == Some(event)
    {
        let mut h = serde_json::Map::new();
        h.insert("hookEventName".into(), Value::String(event.into()));
        match event {
            "PreToolUse" => {
                if let Some(pd) = hso.get("permissionDecision").and_then(Value::as_str)
                    && matches!(pd, "allow" | "deny" | "ask")
                {
                    h.insert("permissionDecision".into(), Value::String(pd.into()));
                }
                if let Some(r) = hso.get("permissionDecisionReason").and_then(Value::as_str) {
                    h.insert("permissionDecisionReason".into(), Value::String(r.into()));
                }
                if let Some(ui) = hso.get("updatedInput").filter(|v| v.is_object()) {
                    h.insert("updatedInput".into(), ui.clone());
                }
                if let Some(ac) = hso.get("additionalContext").and_then(Value::as_str) {
                    h.insert("additionalContext".into(), Value::String(ac.into()));
                }
            }
            "PostToolUse" | "PostToolUseFailure" | "UserPromptSubmit" => {
                if let Some(ac) = hso.get("additionalContext").and_then(Value::as_str) {
                    h.insert("additionalContext".into(), Value::String(ac.into()));
                }
            }
            _ => {}
        }
        if h.len() > 1 {
            clean.insert("hookSpecificOutput".into(), Value::Object(h));
        }
    }
    (!clean.is_empty()).then_some(Value::Object(clean))
}

/// The PermissionRequest output rebuilt from only the fields ccrpc ever sends: allow (with an
/// updated input, permission updates other than mode switches) or deny (message, interrupt).
/// Anything else is no decision.
fn checked_decision(out: &Value) -> Option<Value> {
    let d = out.get("hookSpecificOutput")?.get("decision")?;
    match d.get("behavior")?.as_str()? {
        "allow" => {
            let perms = d.get("updatedPermissions").map(|p| {
                Value::Array(
                    p.as_array()
                        .into_iter()
                        .flatten()
                        .filter(|r| r["type"].as_str().is_some_and(|t| t != "setMode"))
                        .cloned()
                        .collect(),
                )
            });
            let input = d.get("updatedInput").filter(|i| i.is_object()).cloned();
            Some(allow_output(perms, input))
        }
        "deny" => {
            let msg = d.get("message").and_then(Value::as_str);
            let interrupt = d.get("interrupt").and_then(Value::as_bool);
            Some(deny_output_with(msg, interrupt))
        }
        _ => None,
    }
}

// ---- ccrpc's side ----------------------------------------------------------------------------

/// One hook event received from the Session's plugin.
#[derive(Debug)]
pub struct HookMsg {
    pub event: String,
    pub input: Value,
    /// A PermissionRequest's connection: the hook waits on it for the reply.
    pub reply: Option<UnixStream>,
}

/// The waiting hook on the other end of `s` is gone (killed by Claude Code: answered in the
/// dialog, Escape, its timeout).
pub fn peer_gone(s: &UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let mut b = [0u8; 1];
    // SAFETY: a one-byte non-blocking peek into a local buffer on an fd `s` owns.
    let n = unsafe {
        libc::recv(
            s.as_raw_fd(),
            b.as_mut_ptr().cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    // 0: EOF. -1 with EAGAIN: still connected, nothing to read (the hook never writes again).
    n == 0 || (n < 0 && std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN))
}

/// Drops check-ins and question records of claude processes that are gone.
pub fn prune_checkins(state: &Path) {
    for dir in ["sessions", "asks"] {
        let dir = state.join(dir);
        if !dir_is_private(&dir) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        // `<pid>.json` check-ins, `<pid>.<tool_use_id>.json` question records.
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name();
            let pid = name
                .to_str()
                .filter(|n| n.ends_with(".json"))
                .and_then(|n| n.split('.').next())
                .and_then(|s| s.parse::<u32>().ok());
            if let Some(pid) = pid
                && !transcript::live::pid_exists(pid)
            {
                let _ = std::fs::remove_file(&p);
            }
        }
    }
}

/// The reply a waiting PermissionRequest hook prints (`None`: no decision, the person answers).
pub fn send_reply(mut s: UnixStream, output: Option<Value>) -> std::io::Result<()> {
    let line = json!({"output": output}).to_string();
    s.write_all(line.as_bytes())?;
    s.write_all(b"\n")?;
    s.flush()
}

/// PermissionRequest output allowing the call, optionally with permission updates or a changed
/// input (AskUserQuestion's answers).
pub fn allow_output(updated_permissions: Option<Value>, updated_input: Option<Value>) -> Value {
    let mut d = json!({"behavior": "allow"});
    if let Some(p) = updated_permissions {
        d["updatedPermissions"] = p;
    }
    if let Some(i) = updated_input {
        d["updatedInput"] = i;
    }
    json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": d}})
}

/// PermissionRequest output denying the call. Without a message it interrupts the turn, as the
/// dialog's No does; with one the model gets it as feedback and goes on.
pub fn deny_output(message: Option<&str>) -> Value {
    deny_output_with(message, None)
}

/// PermissionRequest output denying the call with optional explicit `interrupt`.
pub fn deny_output_with(message: Option<&str>, interrupt: Option<bool>) -> Value {
    let mut d = serde_json::Map::new();
    d.insert("behavior".into(), json!("deny"));
    if let Some(m) = message {
        d.insert("message".into(), json!(m));
    }
    match interrupt {
        Some(true) => {
            d.insert("interrupt".into(), json!(true));
        }
        Some(false) => {
            d.insert("interrupt".into(), json!(false));
        }
        None if message.is_none() => {
            d.insert("interrupt".into(), json!(true));
        }
        None => {}
    }
    json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": Value::Object(d)}})
}

/// Another ccrpc holds `claude_pid`'s lock (it is connected to that claude, or followed its
/// conversation into the background and still holds it).
pub fn session_locked(state: &Path, claude_pid: u32) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(f) = std::fs::File::open(socket_path(state, claude_pid).with_extension("lock")) else {
        return false;
    };
    // SAFETY: flock on an fd this function owns; closing it releases a lock taken here.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Listens on the Session's hook socket for as long as it lives.
pub struct HookServer {
    path: PathBuf,
    rx: Receiver<HookMsg>,
    /// `<pid>.lock`, flocked while this ccrpc owns the socket.
    lock: Option<std::fs::File>,
    /// Tells the listener thread to end (it is woken by a connection).
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl HookServer {
    /// Binds `<state>/s/<claude pid>.sock`; fails when another ccrpc already listens there.
    pub fn bind(state: &Path, claude_pid: u32, wake: Arc<Wake>) -> Result<HookServer> {
        Self::bind_with_subs(
            state,
            claude_pid,
            wake,
            Arc::new(RwLock::new(HookSubscriptions::default())),
        )
    }

    /// Binds `<state>/s/<claude pid>.sock` with shared opt-in hook subscriptions.
    /// Unsubscribed hooks get immediate EOF (zero waiting / zero polling).
    pub fn bind_with_subs(
        state: &Path,
        claude_pid: u32,
        wake: Arc<Wake>,
        subs: Arc<RwLock<HookSubscriptions>>,
    ) -> Result<HookServer> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::OpenOptionsExt;
        let path = socket_path(state, claude_pid);
        let dir = path.parent().context("socket 路径没有上级目录")?;
        private_dir(dir)?;
        // The lock, not the socket, says who owns the Session: two ccrpc starting at once cannot
        // both take a stale socket for theirs.
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW)
            .mode(0o600)
            .open(path.with_extension("lock"))
            .context("打不开 hook socket 的锁文件")?;
        // SAFETY: flock on an fd this function owns.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            bail!("已有 ccrpc 连着这个 Session（{}）", path.display());
        }
        let _ = std::fs::remove_file(&path);
        let marker_path = path.with_extension("blocking");
        if let Ok(guard) = subs.read() {
            sync_blocking_marker(&marker_path, &guard)?;
        }
        prune_checkins(state);
        let listener =
            UnixListener::bind(&path).with_context(|| format!("监听不了 {}", path.display()))?;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if stopped.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let Ok(mut s) = conn else { continue };
                let (tx, wake, subs) = (tx.clone(), wake.clone(), subs.clone());
                // Each connection on its own: a slow one cannot hold up the others.
                std::thread::spawn(move || {
                    let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
                    let Some(input) = read_msg(&mut s) else {
                        return;
                    };
                    let event = input["hook_event_name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string();
                    let hold = event == "PermissionRequest"
                        || subs
                            .read()
                            .ok()
                            .is_some_and(|sub| sub.is_blocking(&event, &input));
                    let reply = hold.then(|| {
                        let _ = s.set_read_timeout(None);
                        s
                    });
                    if tx
                        .send(HookMsg {
                            event,
                            input,
                            reply,
                        })
                        .is_ok()
                    {
                        wake.bump();
                    }
                });
            }
        });
        Ok(HookServer {
            path,
            rx,
            lock: Some(lock),
            stop,
        })
    }

    pub fn try_recv(&self) -> Option<HookMsg> {
        self.rx.try_recv().ok()
    }

    /// Updates the private blocking-subscription marker file after subscriptions change.
    pub fn sync_subscriptions(&self, subs: &HookSubscriptions) -> Result<()> {
        sync_blocking_marker(&self.path.with_extension("blocking"), subs)
    }

    /// Stops listening but keeps the lock: no other ccrpc can take this claude meanwhile.
    pub fn into_lock(mut self) -> Option<std::fs::File> {
        self.lock.take()
    }
}

impl Drop for HookServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        // Wakes the listener thread, which then ends (and closes the socket).
        let _ = UnixStream::connect(&self.path);
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension("blocking"));
    }
}

/// The hook input of one message (`{"v": …, "input": …}` on one line; the hook sends nothing
/// after it), within a few seconds.
fn read_msg(s: &mut UnixStream) -> Option<Value> {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let mut r = BufReader::new(Read::take(&mut *s, 8 << 20));
    let mut buf = Vec::new();
    loop {
        if std::time::Instant::now() > deadline {
            return None;
        }
        match r.read_until(b'\n', &mut buf) {
            Ok(0) => return None,
            Ok(_) if buf.ends_with(b"\n") => break,
            Ok(_) => return None,
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => return None,
        }
    }
    let v: Value = serde_json::from_slice(&buf).ok()?;
    if v["v"].as_u64() != Some(HOOK_PROTOCOL as u64) {
        return None;
    }
    Some(v["input"].clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deny_interrupts_unless_there_is_feedback() {
        assert_eq!(
            deny_output(None)["hookSpecificOutput"]["decision"],
            json!({"behavior": "deny", "interrupt": true})
        );
        assert_eq!(
            deny_output(Some("用 cargo"))["hookSpecificOutput"]["decision"],
            json!({"behavior": "deny", "message": "用 cargo"})
        );
    }

    /// Only check-ins written from this Holder name its claude.
    #[test]
    fn checkin_pids_are_the_holders() {
        let dir = tempfile::tempdir().unwrap();
        let write = |pid: u32, holder: &str| {
            let c = CheckIn {
                hook_protocol: HOOK_PROTOCOL,
                plugin_version: "0".into(),
                claude_pid: pid,
                holder_id: holder.into(),
                session_id: "s".into(),
                transcript_path: "t".into(),
                source: "startup".into(),
                cwd: String::new(),
                model: None,
                extra_hooks: Vec::new(),
                at: 0,
            };
            write_private(
                &checkin_path(dir.path(), pid),
                &serde_json::to_vec(&c).unwrap(),
            )
            .unwrap();
        };
        assert!(checkin_pids(dir.path(), "m1").is_empty());
        write(10, "m1");
        write(11, "m2");
        std::fs::write(dir.path().join("sessions/bad.json"), "{").unwrap();
        assert_eq!(checkin_pids(dir.path(), "m1"), vec![10]);
    }

    /// The main line's questions are kept from their PreToolUse until their call ends, a prompt
    /// is submitted or a Session starts; a Subagent's are not kept.
    #[test]
    fn the_main_lines_questions_are_kept_while_they_wait() {
        let st = tempfile::tempdir().unwrap();
        let state = st.path();
        let input = json!({"questions": [{"question": "Which color?"}]});
        let ask = |event: &str, id: &str, agent: Option<&str>| {
            let v = json!({"hook_event_name": event, "tool_name": "AskUserQuestion", "session_id": "s1",
                "tool_use_id": id, "tool_input": input, "agent_id": agent});
            record_ask(state, 7, event, &v);
        };
        let ids = |s: &Path| -> Vec<String> {
            read_asks(s, 7).into_iter().map(|r| r.tool_use_id).collect()
        };
        ask("PreToolUse", "repl_a", Some("a1"));
        assert!(read_asks(state, 7).is_empty());
        ask("PreToolUse", "repl_a", None);
        assert_eq!(
            read_asks(state, 7),
            vec![AskRecord {
                tool_use_id: "repl_a".into(),
                tool_input: input.clone(),
                session_id: Some("s1".into()),
            }]
        );
        assert!(read_asks(state, 8).is_empty());
        // Another tool's end, or a Subagent's question ending, leaves it.
        let bash = json!({"tool_name": "Bash", "tool_use_id": "repl_b"});
        record_ask(state, 7, "PostToolUse", &bash);
        ask("PostToolUse", "repl_a", Some("a1"));
        assert_eq!(ids(state), ["repl_a"]);
        // Two at once (code asking twice): each ends with its own call.
        ask("PreToolUse", "repl_b", None);
        assert_eq!(ids(state).len(), 2);
        ask("PermissionDenied", "repl_a", None);
        assert_eq!(ids(state), ["repl_b"]);
        ask("PostToolUseFailure", "repl_b", None);
        assert!(read_asks(state, 7).is_empty());
        // Dismissed with Esc: no PostToolUse, the next prompt or Session ends them.
        ask("PreToolUse", "toolu_c", None);
        ask("PreToolUse", "toolu_d", None);
        record_ask(state, 7, "UserPromptSubmit", &json!({"prompt": "go on"}));
        assert!(read_asks(state, 7).is_empty());
        ask("PreToolUse", "toolu_e", None);
        record_ask(state, 7, "SessionStart", &json!({"source": "clear"}));
        assert!(read_asks(state, 7).is_empty());
        // An id that is no file name is not kept.
        ask("PreToolUse", "../x", None);
        assert!(read_asks(state, 7).is_empty());
    }

    /// Only a regular file with its own id and questions is a record; a link is not followed.
    #[test]
    fn a_record_is_a_plain_file_with_questions() {
        let st = tempfile::tempdir().unwrap();
        let state = st.path();
        let path = ask_path(state, 7, "repl_a").unwrap();
        write_private(&path, br#"{"tool_use_id": "repl_a", "tool_input": {}}"#).unwrap();
        assert!(read_asks(state, 7).is_empty());
        write_private(
            &path,
            br#"{"tool_use_id": "repl_b", "tool_input": {"questions": []}}"#,
        )
        .unwrap();
        assert!(read_asks(state, 7).is_empty());
        let real = state.join("elsewhere.json");
        std::fs::write(
            &real,
            br#"{"tool_use_id": "repl_a", "tool_input": {"questions": []}}"#,
        )
        .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&real, &path).unwrap();
        assert!(read_asks(state, 7).is_empty());
    }

    /// Following a conversation into the background keeps the Pane's claude's lock without its
    /// socket: no other ccrpc takes that claude meanwhile.
    #[test]
    fn the_lock_outlives_the_socket_when_kept() {
        let st = tempfile::tempdir().unwrap();
        let (state, wake) = (st.path(), Wake::new());
        let h = HookServer::bind(state, 4242, wake.clone()).unwrap();
        assert!(socket_in_use(state, 4242));
        assert!(session_locked(state, 4242));
        let lock = h.into_lock();
        assert!(!socket_path(state, 4242).exists());
        assert!(!socket_in_use(state, 4242));
        assert!(session_locked(state, 4242));
        assert!(HookServer::bind(state, 4242, wake.clone()).is_err());
        drop(lock);
        assert!(!session_locked(state, 4242));
        drop(HookServer::bind(state, 4242, wake).unwrap());
        assert!(!socket_path(state, 4242).exists());
    }

    #[test]
    fn checkin_problems() {
        let c = CheckIn {
            hook_protocol: HOOK_PROTOCOL,
            plugin_version: "0.1.0".into(),
            claude_pid: 1,
            holder_id: "m1".into(),
            session_id: "s1".into(),
            transcript_path: "/t.jsonl".into(),
            source: "startup".into(),
            cwd: "/w".into(),
            model: None,
            extra_hooks: Vec::new(),
            at: 0,
        };
        assert!(checkin_problem(None, None).is_some());
        assert!(checkin_problem(Some(&c), Some("s1")).is_none());
        assert!(checkin_problem(Some(&c), None).is_none());
        assert!(checkin_problem(Some(&c), Some("s2")).is_some());
        let old = CheckIn {
            hook_protocol: 0,
            ..c
        };
        assert!(checkin_problem(Some(&old), Some("s1")).is_some());
    }

    #[test]
    fn only_decisions_ccrpc_sends_are_printed() {
        let allow = allow_output(
            Some(json!([{"type": "addDirectories", "directories": ["/w"]},
            {"type": "setMode", "mode": "bypassPermissions"}])),
            Some(json!({"answers": {}})),
        );
        let d = checked_decision(&allow).unwrap();
        assert_eq!(
            d["hookSpecificOutput"]["decision"]["updatedPermissions"],
            json!([{"type": "addDirectories", "directories": ["/w"]}]),
            "mode switches never get through"
        );
        assert_eq!(
            d["hookSpecificOutput"]["decision"]["updatedInput"],
            json!({"answers": {}})
        );
        assert_eq!(
            checked_decision(&deny_output(None)).unwrap(),
            deny_output(None)
        );
        assert_eq!(
            checked_decision(&deny_output(Some("no"))).unwrap(),
            deny_output(Some("no"))
        );
        let extra = json!({"hookSpecificOutput": {"decision": {"behavior": "allow", "extra": 1}},
            "systemMessage": "x"});
        assert_eq!(checked_decision(&extra).unwrap(), allow_output(None, None));
        assert!(
            checked_decision(&json!({"hookSpecificOutput": {"decision": {"behavior": "ask"}}}))
                .is_none()
        );
        assert!(checked_decision(&json!({"continue": false})).is_none());
    }

    #[test]
    fn hook_trusts_only_a_private_directory() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let s = d.path().join("s");
        private_dir(&s).unwrap();
        assert!(dir_is_private(&s));
        std::fs::set_permissions(&s, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!dir_is_private(&s));
        assert!(private_dir(&s).is_err());
        let link = d.path().join("link");
        std::os::unix::fs::symlink(d.path(), &link).unwrap();
        assert!(!dir_is_private(&link), "a symlink is not the directory");
    }

    /// A hook event reaches the server; a PermissionRequest gets the server's reply, and its
    /// connection closing without a reply means no decision.
    #[test]
    fn hook_channel_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let wake = Wake::new();
        let server = HookServer::bind(dir.path(), 4242, wake.clone()).unwrap();
        assert!(
            HookServer::bind(dir.path(), 4242, wake.clone()).is_err(),
            "one ccrpc per Session"
        );
        let sock = socket_path(dir.path(), 4242);

        assert_eq!(
            forward(
                &sock,
                "Stop",
                json!({"hook_event_name": "Stop", "prompt_id": "p"})
            ),
            None
        );
        let m = recv(&server);
        assert_eq!(
            (m.event.as_str(), m.input["prompt_id"].as_str()),
            ("Stop", Some("p"))
        );
        assert!(m.reply.is_none());

        let ask = |server: &HookServer, out: Option<Value>| {
            let sock = sock.clone();
            let h = std::thread::spawn(move || {
                forward(
                    &sock,
                    "PermissionRequest",
                    json!({"hook_event_name": "PermissionRequest"}),
                )
            });
            let m = recv(server);
            assert!(
                !peer_gone(m.reply.as_ref().unwrap()),
                "the hook still waits"
            );
            match out {
                Some(o) => send_reply(m.reply.unwrap(), Some(o)).unwrap(),
                None => drop(m.reply),
            }
            h.join().unwrap()
        };
        // A hook that went away while waiting.
        let h = {
            let sock = sock.clone();
            std::thread::spawn(move || {
                let mut c = UnixStream::connect(&sock).unwrap();
                let line =
                    json!({"v": HOOK_PROTOCOL, "input": {"hook_event_name": "PermissionRequest"}});
                c.write_all(format!("{line}\n").as_bytes()).unwrap();
            })
        };
        let m = recv(&server);
        h.join().unwrap();
        let r = m.reply.unwrap();
        for _ in 0..100 {
            if peer_gone(&r) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(peer_gone(&r));
        let printed = ask(&server, Some(allow_output(None, None))).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&printed).unwrap(),
            allow_output(None, None)
        );
        assert_eq!(
            ask(&server, None),
            None,
            "EOF releases the hook with no output"
        );

        drop(server);
        assert!(!sock.exists());
        assert_eq!(forward(&sock, "Stop", json!({})), None, "nobody listening");
    }

    fn recv(server: &HookServer) -> HookMsg {
        for _ in 0..200 {
            if let Some(m) = server.try_recv() {
                return m;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("no hook message");
    }

    #[test]
    fn validate_permission_updates_strictly_checks_entries() {
        assert!(
            validate_permission_updates(&[json!({
                "type": "addRules",
                "rules": [{"toolName": "Bash", "ruleContent": "echo *"}],
                "behavior": "allow",
                "destination": "session"
            })])
            .is_ok()
        );
        assert!(
            validate_permission_updates(&[json!({
                "type": "addDirectories",
                "directories": ["/tmp/work"],
                "destination": "localSettings"
            })])
            .is_ok()
        );
        for bad in [
            vec![],
            vec![json!("not-an-object")],
            vec![json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"})],
            vec![
                json!({"rules": [{"toolName": "Bash"}], "behavior": "allow", "destination": "session"}),
            ],
            vec![json!({"type": "unknownOp", "destination": "session"})],
            vec![
                json!({"type": "addRules", "rules": [], "behavior": "allow", "destination": "session"}),
            ],
            vec![
                json!({"type": "addRules", "rules": [{"toolName": ""}], "behavior": "allow", "destination": "session"}),
            ],
            vec![
                json!({"type": "addRules", "rules": [{"toolName": "Bash", "extra": 1}], "behavior": "allow", "destination": "session"}),
            ],
            vec![
                json!({"type": "addRules", "rules": [{"toolName": "Bash"}], "behavior": "nope", "destination": "session"}),
            ],
            vec![
                json!({"type": "addRules", "rules": [{"toolName": "Bash"}], "behavior": "allow", "destination": "badDest"}),
            ],
            vec![json!({"type": "addRules", "rules": [{"toolName": "Bash"}], "behavior": "allow"})],
            vec![json!({"type": "addDirectories", "directories": ["/tmp/work"]})],
            vec![
                json!({"type": "addRules", "rules": [{"toolName": "Bash"}], "behavior": "allow", "destination": "session", "extra": true}),
            ],
            vec![json!({"type": "addDirectories", "directories": [], "destination": "session"})],
            vec![json!({"type": "addDirectories", "directories": [""], "destination": "session"})],
        ] {
            assert!(
                validate_permission_updates(&bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    #[test]
    fn deny_output_with_preserves_explicit_interrupt() {
        let def_msg = deny_output_with(Some("no"), None);
        assert!(
            def_msg["hookSpecificOutput"]["decision"]
                .get("interrupt")
                .is_none()
        );
        let def_empty = deny_output_with(None, None);
        assert_eq!(
            def_empty["hookSpecificOutput"]["decision"]["interrupt"],
            json!(true)
        );
        let hard = deny_output_with(Some("stop"), Some(true));
        assert_eq!(
            hard["hookSpecificOutput"]["decision"]["interrupt"],
            json!(true)
        );
        let soft = deny_output_with(None, Some(false));
        assert_eq!(
            soft["hookSpecificOutput"]["decision"]["interrupt"],
            json!(false)
        );
        // checked_decision must preserve explicit interrupt: false
        let checked = checked_decision(&soft).unwrap();
        assert_eq!(
            checked["hookSpecificOutput"]["decision"]["interrupt"],
            json!(false)
        );
    }

    #[test]
    fn hook_server_respects_blocking_subscriptions_and_unsubscribed_zero_overhead() {
        let dir = tempfile::tempdir().unwrap();
        let subs = Arc::new(RwLock::new(HookSubscriptions::default()));
        let server =
            HookServer::bind_with_subs(dir.path(), 7777, Wake::new(), subs.clone()).unwrap();
        let sock = socket_path(dir.path(), 7777);

        // Unsubscribed interceptable hook: immediate EOF (None), server receives reply: None.
        assert_eq!(
            forward(
                &sock,
                "Stop",
                json!({"hook_event_name": "Stop", "prompt_id": "p1"})
            ),
            None
        );
        let m = recv(&server);
        assert_eq!(m.event, "Stop");
        assert!(m.reply.is_none());

        // Subscribe to PreToolUse (blocking, matcher="Bash") and Stop (observe).
        let new_subs = HookSubscriptions::new(vec![
            HookSub {
                event: "PreToolUse".into(),
                blocking: true,
                matcher: Some("Bash".into()),
            },
            HookSub {
                event: "Stop".into(),
                blocking: false,
                matcher: None,
            },
        ]);
        *subs.write().unwrap() = new_subs.clone();
        server.sync_subscriptions(&new_subs).unwrap();

        // Observe-only Stop: immediate EOF on client, reply: None on server.
        assert_eq!(
            forward(
                &sock,
                "Stop",
                json!({"hook_event_name": "Stop", "prompt_id": "p2"})
            ),
            None
        );
        let m = recv(&server);
        assert!(m.reply.is_none());

        // Non-matching PreToolUse ("Read"): immediate EOF, reply: None.
        assert_eq!(
            forward(
                &sock,
                "PreToolUse",
                json!({"hook_event_name": "PreToolUse", "tool_name": "Read", "tool_input": {}})
            ),
            None
        );
        let m = recv(&server);
        assert!(m.reply.is_none());

        // Matching PreToolUse ("Bash"): held open until reply is written.
        let sock2 = sock.clone();
        let h = std::thread::spawn(move || {
            forward(
                &sock2,
                "PreToolUse",
                json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {"command": "ls"}}),
            )
        });
        let m = recv(&server);
        assert_eq!(m.event, "PreToolUse");
        let reply_json = json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "updatedInput": {"command": "ls -la"}
            }
        });
        send_reply(m.reply.unwrap(), Some(reply_json.clone())).unwrap();
        let out = h.join().unwrap().unwrap();
        assert_eq!(serde_json::from_str::<Value>(&out).unwrap(), reply_json);
    }

    #[test]
    fn unsubscribed_interceptable_hook_exits_immediately_even_if_server_hangs() {
        let dir = tempfile::tempdir().unwrap();
        let sock_dir = dir.path().join("s");
        private_dir(&sock_dir).unwrap();
        let sock = socket_path(dir.path(), 8888);
        let listener = UnixListener::bind(&sock).unwrap();

        // A server that accepts and holds the connection open without ever closing or replying.
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let srv = std::thread::spawn(move || {
            let mut held = Vec::new();
            for _ in 0..2 {
                if let Ok((s, _)) = listener.accept() {
                    held.push(s);
                }
            }
            let _ = done_rx.recv_timeout(Duration::from_secs(5));
            drop(held);
        });

        // No `.blocking` marker exists: Stop and PreToolUse must return None immediately.
        let start = std::time::Instant::now();
        assert_eq!(
            forward(
                &sock,
                "Stop",
                json!({"hook_event_name": "Stop", "prompt_id": "p1"})
            ),
            None
        );
        assert_eq!(
            forward(
                &sock,
                "PreToolUse",
                json!({"hook_event_name": "PreToolUse", "tool_name": "Bash", "tool_input": {}})
            ),
            None
        );
        assert!(
            start.elapsed() < Duration::from_secs(1),
            "unsubscribed hook blocked waiting for server: {:?}",
            start.elapsed()
        );
        let _ = done_tx.send(());
        srv.join().unwrap();
    }

    #[test]
    fn checkin_deserializes_with_and_without_extra_hooks() {
        let legacy = json!({
            "hook_protocol": HOOK_PROTOCOL,
            "plugin_version": "0.1.0",
            "claude_pid": 1,
            "holder_id": "h1",
            "session_id": "s1",
            "transcript_path": "/t.jsonl",
            "source": "startup",
            "cwd": "/w",
            "at": 0
        });
        let c: CheckIn = serde_json::from_value(legacy).unwrap();
        assert!(c.extra_hooks.is_empty());

        let with_extra = json!({
            "hook_protocol": HOOK_PROTOCOL,
            "plugin_version": "0.1.0",
            "claude_pid": 1,
            "holder_id": "h1",
            "session_id": "s1",
            "transcript_path": "/t.jsonl",
            "source": "startup",
            "cwd": "/w",
            "extra_hooks": ["SessionEnd", "Notification"],
            "at": 0
        });
        let c2: CheckIn = serde_json::from_value(with_extra).unwrap();
        assert_eq!(c2.extra_hooks, vec!["SessionEnd", "Notification"]);
    }

    #[test]
    fn a_marker_that_cannot_be_written_or_removed_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let server = HookServer::bind(dir.path(), 8889, Wake::new()).unwrap();
        let stop = HookSubscriptions::new(vec![HookSub {
            event: "Stop".into(),
            blocking: true,
            matcher: None,
        }]);
        let none = HookSubscriptions::default();
        let sock_dir = socket_path(dir.path(), 8889).parent().unwrap().to_owned();
        let mode = |m| {
            std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(m)).unwrap();
        };
        // Nothing to remove is fine.
        server.sync_subscriptions(&none).unwrap();
        mode(0o500);
        assert!(server.sync_subscriptions(&stop).is_err());
        mode(0o700);
        server.sync_subscriptions(&stop).unwrap();
        mode(0o500);
        assert!(server.sync_subscriptions(&none).is_err());
        mode(0o700);
    }

    #[test]
    fn internal_blocking_stop_sets_marker_without_exposing_user_sub() {
        let dir = tempfile::tempdir().unwrap();
        // Without internal_blocking or user blocking subs, no `.blocking` marker is created.
        let empty = Arc::new(RwLock::new(HookSubscriptions::default()));
        let s1 = HookServer::bind_with_subs(dir.path(), 8890, Wake::new(), empty).unwrap();
        assert!(!blocking_marker_path(dir.path(), 8890).exists());
        drop(s1);

        // With internal_blocking Stop, `.blocking` marker is written and preserved across set().
        let mut subs = HookSubscriptions::default();
        subs.set_internal_blocking(vec![HookSub {
            event: "Stop".into(),
            blocking: true,
            matcher: None,
        }]);
        assert!(subs.list().is_empty());
        assert!(!subs.matches("Stop", &json!({})));
        assert!(!subs.is_user_blocking("Stop", &json!({})));
        assert!(subs.is_blocking("Stop", &json!({})));

        let shared = Arc::new(RwLock::new(subs.clone()));
        let s2 = HookServer::bind_with_subs(dir.path(), 8891, Wake::new(), shared).unwrap();
        let marker = blocking_marker_path(dir.path(), 8891);
        assert!(marker.exists());
        assert!(blocking_marker_matches(&marker, "Stop", &json!({})));

        // Clearing user subscriptions via `set(vec![])` preserves internal_blocking Stop.
        subs.set(Vec::new());
        s2.sync_subscriptions(&subs).unwrap();
        assert!(marker.exists());
        assert!(blocking_marker_matches(&marker, "Stop", &json!({})));
    }
}
