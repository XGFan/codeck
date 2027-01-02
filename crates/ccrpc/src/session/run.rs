//! `ccrpc run`: one-shot unattended (or shared-pane) runner built on top of [`Engine`] and ToH
//! clay Panes (never `claude -p` / `--print`).

use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use crate::launch::{OutputFormat, RunOptions};
use crate::locate::Roots;
use crate::pty::key;
use crate::rpc::{Command, Decision, Input, Out};
use crate::toh::{self, Pane};
use crate::wake::Wake;

use super::btw::is_btw;
use super::startup::{configure_engine, prepare_launch};
use super::turn::shows_prompt;
use super::{Engine, IDLE_TICK, State, TICK, TRUST_ADD_DIR_LAYOUT, TRUST_LAYOUT};

/// Grace period for `dialog` with `waiting_for == "startup"` before failing with `needs_input`
/// (slow login shells can briefly show a startup screen before Claude writes its Process File).
const STARTUP_DIALOG_GRACE: Duration = Duration::from_secs(5);

/// How long after the last Agent ended its result may still start a turn.
const AGENTS_GONE_GRACE: Duration = Duration::from_secs(3);

/// Grace period when the Session is `idle` with a `session_id` but the prompt input box cannot be
/// recognized on screen (e.g. TUI layout changed) before failing with `needs_input`.
const INPUT_READY_GRACE: Duration = Duration::from_secs(5);

const RUN_HELP: &str = "用法：ccrpc run [选项] [--prompt 提示词 | <提示词 | ->] [-- claude 选项…]

一次性在 clay Pane 里运行交互式 Claude Code（绝不调用 claude -p），执行单条提示词并清理 Pane。

run 专用选项：
  --auto-approve                    自动批准工具权限请求（permission_request）；不会自动信任目录
  --trust-dir                       自动通过启动时的目录信任确认框（trust_folder / trust_add_dir）
  --timeout <秒>                    总超时时间（从创建 Pane 起算，含等待后台 Agent/Workflow）
  --output-format <格式>            输出格式：text（默认）、json、stream-json
  --keep-pane                       正常结束后保留 Pane（默认关闭）
  --prompt <提示词>                 指定提示词（也可作为位置参数，传 - 从 stdin 读取）
  -h, --help                        显示此帮助信息

共享启动选项（与 ccrpc new 相同）：
  --cwd DIR                         工作目录
  --size COLSxROWS                  初始 PTY 尺寸
  --hidden                          在隐藏窗口中启动 Pane
  --log FILE                        写入调试日志
  --model MODEL                     模型名
  --fallback-model MODEL            备用模型名
  --permission-mode MODE            权限模式（default/acceptEdits/plan/auto/bypassPermissions/dontAsk）
  --effort LEVEL                    思考强度（low/medium/high/xhigh/max）
  --system-prompt TEXT              替换系统提示词（或 --system-prompt-file FILE）
  --append-system-prompt TEXT       追加系统提示词（或 --append-system-prompt-file FILE）
  --allowed-tools LIST              允许的工具列表（逗号分隔，可重复）
  --disallowed-tools LIST           禁止的工具列表（逗号分隔，可重复）
  --tools LIST                      可用工具集
  --add-dir DIR                     额外工作目录（可重复）
  --mcp-config PATH|JSON            额外 MCP 配置（可重复），配合 --strict-mcp-config
  --setting-sources LIST            配置来源列表
  --agents JSON|@FILE               自定义子 Agent 定义
  --max-turns N                     最大轮次上限
  --max-budget-usd USD              最大费用上限（美元）
  --output-schema JSON|@FILE        结构化输出 JSON Schema（别名 --json-schema）
  -- <claude 选项…>                 透传给 claude 的额外选项（须以 - 开头，不支持 -p/--print）

不支持的交互选项：--fork*、--subscribe-hooks、--mcp-bridge、--tool、--tool-file。
行为说明：
  - 拒绝 ! 命令与斜杠命令（含 /btw）；遇未批准的权限/信任框、提问或未知界面报 needs_input 并清理 Pane。
  - 本轮派出的后台 Agent 或 Workflow 会等到回报，用量与花费按各轮累加；后台 shell 不等待。
  - 若检测到人工接管或输入框里有未发送的草稿，会停止自动审批并保留 Pane。
  - --output-format json 在清理完成后统一输出单个 JSON（含 ok、holder_id、session_id，失败时带 error: {code, message}）。";

/// Set by the async-signal-safe `SIGINT` / `SIGTERM` handler during `ccrpc run`.
static RUN_INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_run_signal(_: libc::c_int) {
    RUN_INTERRUPTED.store(true, Ordering::SeqCst);
}

fn run_interrupted() -> bool {
    RUN_INTERRUPTED.load(Ordering::SeqCst)
}

fn install_signal_handlers() {
    RUN_INTERRUPTED.store(false, Ordering::SeqCst);
    // SAFETY: `on_run_signal` only stores to an `AtomicBool`, which is async-signal-safe.
    let handler: extern "C" fn(libc::c_int) = on_run_signal;
    let ptr = handler as *const () as libc::sighandler_t;
    unsafe {
        libc::signal(libc::SIGINT, ptr);
        libc::signal(libc::SIGTERM, ptr);
    }
}

/// Structured error carried through `ccrpc run` so `--output-format json` always emits a uniform
/// `error: {code, message}` after pane cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RunError {
    code: &'static str,
    message: String,
}

impl RunError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

/// Validates and cleans a prompt for `ccrpc run` before creating any Pane.
///
/// Checked without the whitespace around it (`echo /status | ccrpc run -`): what gives no
/// `turn_end` of its own would be waited for in vain.
fn validate_run_prompt(raw: &str) -> std::result::Result<String, RunError> {
    let clean = Engine::clean_text(raw)
        .map_err(|(_, msg)| RunError::new("bad_request", format!("bad_request: {msg}")))?;
    let trimmed = clean.trim();
    Engine::no_bang(trimmed)
        .map_err(|(_, msg)| RunError::new("bad_request", format!("bad_request: {msg}")))?;
    if is_btw(trimmed) || runs_slash_command(trimmed) {
        return Err(RunError::new(
            "bad_request",
            format!("bad_request: ccrpc run 不支持斜杠命令（不会产生 turn_end）：{trimmed}"),
        ));
    }
    Ok(clean)
}

/// Whether Claude Code takes `text` for a slash command, whatever lines follow; a path first
/// (`/etc/hosts …`) is a prompt.
fn runs_slash_command(text: &str) -> bool {
    text.strip_prefix('/')
        .and_then(|rest| rest.split(char::is_whitespace).next())
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

/// Resolves the raw prompt (reading stdin when `"-"`), then validates it.
fn resolve_prompt(raw: &str) -> std::result::Result<String, RunError> {
    let text = if raw == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| RunError::new("bad_request", format!("读取 stdin 提示词失败：{e}")))?;
        buf
    } else {
        raw.to_string()
    };
    validate_run_prompt(&text)
}

/// The Agents and Workflows among `tasks`: whether there is any, and whether one is at work (a
/// Teammate waiting for a message stays `running`, with `idle`). Shells and Monitors do not count.
fn agents_in(tasks: &Value) -> (bool, bool) {
    let mut agents = tasks
        .as_array()
        .into_iter()
        .flatten()
        .filter(|t| matches!(t["kind"].as_str(), Some("agent" | "workflow")))
        .peekable();
    let any = agents.peek().is_some();
    let working = agents.any(|t| t["status"] == "running" && t["idle"] != true);
    (any, working)
}

/// Accumulates usage, API cost, and duration across the initial turn and any follow-up
/// `task_notification` turns while keeping the latest turn's `last_text` and structured output.
#[derive(Debug, Clone)]
struct TurnAccumulator {
    prompt_id: Value,
    last_text: Value,
    aborted: bool,
    error: Value,
    stop_reason: Option<Value>,
    structured_output: Option<Value>,
    structured_output_error: Option<Value>,
    duration_ms: Option<u64>,
    has_usage: bool,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_input_tokens: u64,
    cache_creation_input_tokens: u64,
    has_cost: bool,
    api_cost: Option<f64>,
}

impl TurnAccumulator {
    fn from_first(ev: &Value) -> Self {
        let mut acc = Self {
            prompt_id: ev["prompt_id"].clone(),
            last_text: Value::Null,
            aborted: false,
            error: Value::Null,
            stop_reason: None,
            structured_output: None,
            structured_output_error: None,
            duration_ms: None,
            has_usage: false,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_input_tokens: 0,
            cache_creation_input_tokens: 0,
            has_cost: false,
            api_cost: Some(0.0),
        };
        acc.push_turn(ev);
        acc
    }

    fn push_turn(&mut self, ev: &Value) {
        self.last_text = ev["last_text"].clone();
        self.aborted = ev["aborted"] == Value::Bool(true);
        self.error = ev["error"].clone();
        self.stop_reason = ev.get("stop_reason").filter(|v| !v.is_null()).cloned();
        self.structured_output = ev
            .get("structured_output")
            .filter(|v| !v.is_null())
            .cloned();
        self.structured_output_error = ev
            .get("structured_output_error")
            .filter(|v| !v.is_null())
            .cloned();
        if let Some(ms) = ev["duration_ms"].as_u64() {
            self.duration_ms = Some(self.duration_ms.unwrap_or(0).saturating_add(ms));
        }
        if let Some(u) = ev["usage"].as_object() {
            self.has_usage = true;
            self.input_tokens = self
                .input_tokens
                .saturating_add(u.get("input_tokens").and_then(Value::as_u64).unwrap_or(0));
            self.output_tokens = self
                .output_tokens
                .saturating_add(u.get("output_tokens").and_then(Value::as_u64).unwrap_or(0));
            self.cache_read_input_tokens = self.cache_read_input_tokens.saturating_add(
                u.get("cache_read_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
            self.cache_creation_input_tokens = self.cache_creation_input_tokens.saturating_add(
                u.get("cache_creation_input_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
            );
        }
        if let Some(cost_val) = ev.get("api_cost") {
            self.has_cost = true;
            match cost_val.as_f64() {
                Some(c) => {
                    if let Some(sum) = self.api_cost.as_mut() {
                        *sum += c;
                    }
                }
                None => {
                    self.api_cost = None;
                }
            }
        }
    }

    fn into_turn_end(self) -> Value {
        let usage = if self.has_usage {
            json!({
                "input_tokens": self.input_tokens,
                "output_tokens": self.output_tokens,
                "cache_read_input_tokens": self.cache_read_input_tokens,
                "cache_creation_input_tokens": self.cache_creation_input_tokens,
            })
        } else {
            Value::Null
        };
        let api_cost = if self.has_cost {
            self.api_cost
                .map(|c| json!((c * 1e6).round() / 1e6))
                .unwrap_or(Value::Null)
        } else {
            Value::Null
        };
        let mut obj = json!({
            "prompt_id": self.prompt_id,
            "last_text": self.last_text,
            "aborted": self.aborted,
            "error": self.error,
            "duration_ms": self.duration_ms,
            "usage": usage,
            "api_cost": api_cost,
        });
        if let Some(so) = self.structured_output {
            obj["structured_output"] = so;
        }
        if let Some(se) = self.structured_output_error {
            obj["structured_output_error"] = se;
        }
        if let Some(sr) = self.stop_reason {
            obj["stop_reason"] = sr;
        }
        obj
    }
}

/// Action decided by [`RunTracker`] after observing an [`Engine`] event.
#[derive(Debug, Clone, PartialEq)]
enum RunEventAction {
    Continue,
    ApprovePermission(String),
    ApproveTrust(String),
    Completed(Value),
    HumanTakeover(String),
    Fail { code: &'static str, message: String },
}

/// Pending approval collected while draining a batch of events.
enum PendingApproval {
    Permission(String),
    Trust(String),
}

/// Pure state machine driving `ccrpc run` event decisions (unit-tested without PTY/IO).
struct RunTracker {
    holder_id: String,
    session_id: Option<String>,
    auto_approve: bool,
    trust_dir: bool,
    prompt_sent: bool,
    expected_prompt_id: Option<String>,
    human_takeover: bool,
    takeover_reason: Option<String>,
    /// The prompt went into an input box seen empty and is not confirmed yet: it may still show there.
    typing_prompt: bool,
    /// Our own turn, once it ended, plus the `task_notification` turns after it.
    accumulated: Option<TurnAccumulator>,
    /// An Agent or Workflow was started: done only once the Session settled without one at work.
    agents_seen: bool,
    agents_working: bool,
    /// Since when none is at work any more, until a turn starts (with its result, as a rule).
    agents_gone: Option<Instant>,
    startup_dialog_id: Option<String>,
    startup_dialog_since: Option<Instant>,
}

impl RunTracker {
    fn new(holder_id: String, auto_approve: bool, trust_dir: bool) -> Self {
        Self {
            holder_id,
            session_id: None,
            auto_approve,
            trust_dir,
            prompt_sent: false,
            expected_prompt_id: None,
            human_takeover: false,
            takeover_reason: None,
            typing_prompt: false,
            accumulated: None,
            agents_seen: false,
            agents_working: false,
            agents_gone: None,
            startup_dialog_id: None,
            startup_dialog_since: None,
        }
    }

    fn mark_prompt_sent(&mut self, prompt_id: String) {
        self.prompt_sent = true;
        self.typing_prompt = false;
        self.expected_prompt_id = Some(prompt_id);
        self.startup_dialog_since = None;
        self.startup_dialog_id = None;
    }

    fn trigger_takeover(&mut self, reason: impl Into<String>) -> RunEventAction {
        let reason = reason.into();
        self.human_takeover = true;
        if self.takeover_reason.is_none() {
            self.takeover_reason = Some(reason.clone());
        }
        RunEventAction::HumanTakeover(format!(
            "human_takeover: {}（Holder {}，已停止自动审批并保留 Pane）",
            reason, self.holder_id
        ))
    }

    fn note_agents(&mut self, tasks: &Value, now: Instant) {
        let (any, working) = agents_in(tasks);
        self.agents_seen |= any;
        if self.agents_working != working {
            self.agents_gone = (!working).then_some(now);
        }
        self.agents_working = working;
    }

    /// The result, once the Session settled with no Agent at work. One that just ended has
    /// [`AGENTS_GONE_GRACE`] to start a turn with its result (stopped, it starts none).
    fn take_settled(&mut self, now: Instant, settled: bool) -> Option<Value> {
        if !settled
            || self.agents_working
            || self
                .agents_gone
                .is_some_and(|t| now.saturating_duration_since(t) < AGENTS_GONE_GRACE)
        {
            return None;
        }
        self.accumulated.take().map(TurnAccumulator::into_turn_end)
    }

    fn check_startup_dialog_timeout(&self, now: Instant) -> Option<RunEventAction> {
        if self.human_takeover || self.prompt_sent {
            return None;
        }
        let since = self.startup_dialog_since?;
        if now.saturating_duration_since(since) >= STARTUP_DIALOG_GRACE {
            Some(RunEventAction::Fail {
                code: "needs_input",
                message: "needs_input: 启动界面需要人工输入（startup dialog）".into(),
            })
        } else {
            None
        }
    }

    /// Processes one event. `limit_aborted` is true ONLY when `Engine::enforce_budget` actually
    /// sent an abort for this `turn_end`'s turn.
    fn on_event(&mut self, ev: &Value, now: Instant, limit_aborted: bool) -> RunEventAction {
        let Some(kind) = ev["type"].as_str() else {
            return RunEventAction::Continue;
        };
        match kind {
            "ready" | "started" => {
                if let Some(sid) = ev["session_id"].as_str().filter(|s| !s.is_empty()) {
                    self.session_id = Some(sid.to_string());
                    self.startup_dialog_since = None;
                    self.startup_dialog_id = None;
                }
                RunEventAction::Continue
            }
            "start_failed" => {
                let msg = ev["message"]
                    .as_str()
                    .unwrap_or("Claude Code 启动失败")
                    .to_string();
                RunEventAction::Fail {
                    code: "start_failed",
                    message: format!("start_failed: {msg}"),
                }
            }
            "session_exit" => RunEventAction::Fail {
                code: "exited",
                message: "exited: Session 在轮次结束前已退出".into(),
            },
            "session_changed" => self.trigger_takeover("检测到人工切换 Session（session_changed）"),
            "btw" => self.trigger_takeover("检测到人工打开 /btw 面板"),
            "rewind" => self.trigger_takeover("检测到人工打开 Rewind 界面"),
            "queue" => {
                let has_typed = ev["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|i| i["kind"] == "typed"));
                if has_typed {
                    self.trigger_takeover("检测到人工在输入框排队发送消息")
                } else {
                    RunEventAction::Continue
                }
            }
            "turn_start" => {
                if ev["trigger"] == "prompt" {
                    let pid = ev["prompt_id"].as_str().filter(|s| !s.is_empty());
                    if !self.prompt_sent {
                        return self.trigger_takeover("检测到人工在 Pane 里发起了提示词");
                    }
                    if let (Some(exp), Some(got)) = (self.expected_prompt_id.as_deref(), pid)
                        && got != exp
                    {
                        return self.trigger_takeover("检测到人工在 Pane 里发起了另一轮提示词");
                    }
                }
                self.agents_gone = None;
                RunEventAction::Continue
            }
            "permission_request" => {
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                let rid = ev["request_id"].as_str().unwrap_or("").to_string();
                if self.auto_approve && !rid.is_empty() {
                    RunEventAction::ApprovePermission(rid)
                } else {
                    let tool = ev["tool_name"].as_str().unwrap_or("unknown");
                    RunEventAction::Fail {
                        code: "needs_input",
                        message: format!(
                            "needs_input: 工具审批请求 ({tool})，如需自动批准工具权限请传 --auto-approve"
                        ),
                    }
                }
            }
            "choice" => {
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                let rid = ev["request_id"].as_str().unwrap_or("").to_string();
                let layout = ev["layout"].as_str().unwrap_or("");
                if layout == TRUST_LAYOUT || layout == TRUST_ADD_DIR_LAYOUT {
                    if self.trust_dir && !rid.is_empty() {
                        RunEventAction::ApproveTrust(rid)
                    } else {
                        RunEventAction::Fail {
                            code: "needs_input",
                            message: format!(
                                "needs_input: 目录信任确认 ({layout})，如需自动信任目录请传 --trust-dir（--auto-approve 不会自动信任目录）"
                            ),
                        }
                    }
                } else {
                    let title = ev["title"].as_str().unwrap_or("choice");
                    RunEventAction::Fail {
                        code: "needs_input",
                        message: format!("needs_input: 交互选择框 ({title})"),
                    }
                }
            }
            "question" => {
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                RunEventAction::Fail {
                    code: "needs_input",
                    message: "needs_input: Claude Code 发起了交互提问（AskUserQuestion）".into(),
                }
            }
            "dialog" => {
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                let rid = ev["request_id"].as_str().unwrap_or("").to_string();
                let wf = ev["waiting_for"].as_str().unwrap_or("dialog");
                if wf == "startup" && !self.prompt_sent {
                    self.startup_dialog_id = Some(rid);
                    self.startup_dialog_since.get_or_insert(now);
                    RunEventAction::Continue
                } else {
                    RunEventAction::Fail {
                        code: "needs_input",
                        message: format!("needs_input: 未预期的对话框 ({wf})"),
                    }
                }
            }
            "unrecognized" => {
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                let ctx = ev["context"].as_str().unwrap_or("screen");
                RunEventAction::Fail {
                    code: "needs_input",
                    message: format!("needs_input: 无法识别的界面 ({ctx})"),
                }
            }
            "request_end" => {
                if let Some(rid) = ev["request_id"].as_str().filter(|s| !s.is_empty())
                    && self.startup_dialog_id.as_deref() == Some(rid)
                {
                    self.startup_dialog_id = None;
                    self.startup_dialog_since = None;
                }
                RunEventAction::Continue
            }
            "turn_end" => {
                let Some(exp) = self.expected_prompt_id.as_deref() else {
                    return RunEventAction::Continue;
                };
                let is_ours = ev["prompt_id"].as_str() == Some(exp);
                let is_bg_followup =
                    self.accumulated.is_some() && ev["trigger"] == "task_notification";
                if !is_ours && !is_bg_followup {
                    return RunEventAction::Continue;
                }
                // Only treat an aborted turn as a guardrail abort if Engine actually sent an abort
                // for this turn; otherwise a human pressed Escape (even when `--max-turns 1` also
                // stamps `stop_reason: "max_turns"`).
                if ev["aborted"] == Value::Bool(true) && !limit_aborted && ev["error"].is_null() {
                    return self.trigger_takeover("检测到人工在 Pane 里中止了当前轮次");
                }
                match self.accumulated.as_mut() {
                    Some(acc) => acc.push_turn(ev),
                    None => self.accumulated = Some(TurnAccumulator::from_first(ev)),
                }
                // On error or guardrail abort, stop immediately instead of waiting for background tasks.
                if !ev["error"].is_null() || ev["aborted"] == Value::Bool(true) {
                    return RunEventAction::Completed(
                        self.accumulated.take().unwrap().into_turn_end(),
                    );
                }
                self.note_agents(&ev["background_tasks"], now);
                // Not done before the Session settled, even with no Agent at work: one that finished
                // during this turn has its result queued, and Claude Code starts a turn with it next.
                if self.agents_seen {
                    return RunEventAction::Continue;
                }
                RunEventAction::Completed(self.accumulated.take().unwrap().into_turn_end())
            }
            "tasks" => {
                self.note_agents(&ev["tasks"], now);
                RunEventAction::Continue
            }
            _ => RunEventAction::Continue,
        }
    }
}

/// Validates the `Command::Prompt` response payload returned by [`Engine`].
fn extract_prompt_id(data: &Value) -> std::result::Result<String, RunError> {
    let delivered = data["delivered_as"].as_str().unwrap_or("");
    if delivered != "prompt" {
        return Err(RunError::new(
            "bad_request",
            format!(
                "bad_request: 提示词未作为普通轮次发出（delivered_as={delivered:?}），不会产生 turn_end"
            ),
        ));
    }
    let Some(pid) = data["prompt_id"].as_str().filter(|s| !s.is_empty()) else {
        return Err(RunError::new(
            "bad_request",
            "bad_request: 提示词缺少 prompt_id，无法匹配 turn_end",
        ));
    };
    Ok(pid.to_string())
}

/// Formats a pane cleanup error so the caller always receives `holder_id`.
fn cleanup_error(holder_id: &str, reason: &str) -> anyhow::Error {
    anyhow!("cleanup_failed: 清理 Pane {holder_id} 失败：{reason}（请手动关闭 Holder {holder_id}）")
}

/// Combines the primary run error and the pane cleanup result: cleanup failure always forces a
/// non-zero exit (and includes `holder_id`).
fn merge_run_and_cleanup_error(
    run_err: Option<RunError>,
    cleanup_res: Result<()>,
) -> Option<RunError> {
    match (run_err, cleanup_res) {
        (None, Ok(())) => None,
        (None, Err(c)) => Some(RunError::new("cleanup_failed", format!("{c:#}"))),
        (Some(r), Ok(())) => Some(r),
        (Some(r), Err(c)) => Some(RunError::new(r.code, format!("{}；{c:#}", r.message))),
    }
}

/// Guards a newly created clay Pane from the moment `toh::new_pane_isolated` returns.
///
/// Handles cleanup across `Engine::open_with_wake` errors, startup failures, `SIGINT`/`SIGTERM`,
/// timeouts, non-idle `exit`, and normal completion. Disarmed when human takeover / draft is
/// detected or `--keep-pane` is set on normal completion.
struct PaneGuard {
    roots: Roots,
    pane: Pane,
    claude_pid: Option<u32>,
    armed: bool,
}

impl PaneGuard {
    fn new(roots: Roots, pane: Pane) -> Self {
        Self {
            roots,
            pane,
            claude_pid: None,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    /// Checks whether the Pane is still alive. Returns `Err` if `toh ls` fails so we never mistake
    /// a `toh ls` failure for "the pane is gone".
    fn pane_still_alive(&self) -> Result<bool> {
        let shell_alive =
            self.pane.shell_pid > 1 && transcript::live::pid_exists(self.pane.shell_pid);
        if shell_alive {
            return Ok(true);
        }
        let panes = toh::list(&self.roots)
            .with_context(|| format!("toh ls 失败，无法确认 Pane {} 是否已关闭", self.pane.id))?;
        Ok(panes.iter().any(|p| p.id == self.pane.id))
    }

    fn wait_gone(&self, timeout: Duration) -> Result<bool> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if matches!(self.pane_still_alive(), Ok(false)) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(!self.pane_still_alive()?)
    }

    /// Cleans up the Pane (gracefully via `engine` when available, escalating to `SIGHUP`/`SIGKILL`
    /// if needed) and verifies it disappeared. Returns an error containing `holder_id` if cleanup
    /// fails or cannot be confirmed.
    fn cleanup(&mut self, engine: Option<&mut Engine>) -> Result<()> {
        if !self.armed {
            if let Some(e) = engine {
                e.conn.detach();
            }
            return Ok(());
        }
        self.armed = false;

        if let Some(e) = engine {
            // Clear run deadline/interrupt so cleanup waits can run to completion.
            e.stop_at = None;
            e.stop_flag = None;
            self.claude_pid = e.claude_pid;

            if !e.exited && !e.conn.poll_closed() {
                if e.state == State::Idle {
                    let _ = e.exit(true, true);
                } else {
                    // Non-idle exit: interrupt/cancel first, then exit cleanly or via double Ctrl-C.
                    let _ = e.keys(key::ESC);
                    e.wait_until(Duration::from_millis(500), |eng| {
                        eng.state == State::Idle || eng.exited
                    });
                    if e.state == State::Idle {
                        let _ = e.exit(true, true);
                    } else if !e.exited {
                        for _ in 0..2 {
                            let _ = e.keys(key::CTRL_C);
                            e.wait_until(Duration::from_millis(400), |eng| eng.exited);
                            if e.exited {
                                break;
                            }
                        }
                        if !e.exited {
                            e.wait_until(Duration::from_secs(2), |eng| eng.exited);
                        }
                    }
                }
            }
            // Only send shell `exit` once `claude` is confirmed exited; otherwise skip straight to
            // SIGHUP so we never type `exit` into a still-running Claude confirmation/input box.
            if e.exited && !e.conn.poll_closed() {
                let _ = e.keys(&[b"exit".as_slice(), key::ENTER].concat());
                let wait_end = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < wait_end && !e.conn.poll_closed() {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            e.conn.detach();
        }

        if matches!(self.pane_still_alive(), Ok(false)) {
            return Ok(());
        }

        // Escalate to SIGHUP on the Pane's shell (the Pane ends with its shell).
        if self.pane.shell_pid > 1 {
            // SAFETY: signaling only the shell PID of the Pane created by this `ccrpc run`.
            unsafe { libc::kill(self.pane.shell_pid as i32, libc::SIGHUP) };
        }
        if matches!(self.wait_gone(Duration::from_secs(2)), Ok(true)) {
            return Ok(());
        }

        // Final escalation: SIGKILL claude (if known) and shell.
        if let Some(cpid) = self.claude_pid
            && cpid > 1
        {
            // SAFETY: signaling only the claude PID observed under this Pane.
            unsafe { libc::kill(cpid as i32, libc::SIGKILL) };
        }
        if self.pane.shell_pid > 1 {
            // SAFETY: signaling only the shell PID of the Pane created by this `ccrpc run`.
            unsafe { libc::kill(self.pane.shell_pid as i32, libc::SIGKILL) };
        }
        match self.wait_gone(Duration::from_millis(1500)) {
            Ok(true) => Ok(()),
            Ok(false) => Err(cleanup_error(&self.pane.id, "Pane 仍在运行")),
            Err(e) => Err(cleanup_error(&self.pane.id, &format!("{e:#}"))),
        }
    }
}

impl Drop for PaneGuard {
    fn drop(&mut self) {
        if self.armed && self.pane.shell_pid > 1 {
            // SAFETY: last-resort unwind cleanup of the Pane created by this `ccrpc run`.
            unsafe { libc::kill(self.pane.shell_pid as i32, libc::SIGHUP) };
        }
    }
}

fn wants_help(args: &[String]) -> bool {
    for a in args {
        if a == "--" {
            break;
        }
        if a == "-h" || a == "--help" {
            return true;
        }
    }
    false
}

/// Entry point for `ccrpc run`.
pub fn cmd_run(roots: &Roots, args: &[String]) -> Result<()> {
    if wants_help(args) {
        println!("{RUN_HELP}");
        return Ok(());
    }
    let opts = RunOptions::parse_run(args)?;
    let output_format = opts.output_format;
    let expect_structured = opts.launch.output_schema.is_some();

    // Before the Engine runs there is no Session and no result to report.
    let fail = |holder_id: Option<&str>, err: Option<RunError>| {
        finish_run(
            output_format,
            holder_id,
            None,
            None,
            false,
            None,
            expect_structured,
            err,
        )
    };
    let internal = |e: anyhow::Error| RunError::new("internal", format!("{e:#}"));

    let prompt = match resolve_prompt(&opts.prompt) {
        Ok(p) => p,
        Err(e) => return fail(None, Some(e)),
    };
    install_signal_handlers();

    let prep = match prepare_launch(roots, &opts.launch) {
        Ok(p) => p,
        Err(e) => return fail(None, Some(internal(e))),
    };
    let pane = match toh::new_pane_isolated(roots, &prep.toh_args) {
        Ok(p) => p,
        Err(e) => return fail(None, Some(internal(e))),
    };
    // Deadline starts at pane creation (not after startup), and PaneGuard owns cleanup from here.
    let deadline = opts.timeout.map(|d| Instant::now() + d);
    let mut guard = PaneGuard::new(roots.clone(), pane.clone());

    let wake = Wake::new();
    let (ev_tx, ev_rx) = mpsc::channel();
    let out = Out::channel(
        ev_tx,
        wake.clone(),
        output_format == OutputFormat::StreamJson,
    );
    let opened = check_stop(deadline)
        .and_then(|()| Engine::open_with_wake(roots.clone(), &pane, out, wake).map_err(internal));
    let mut engine = match opened {
        Ok(e) => e,
        Err(e) => {
            let cleanup_res = guard.cleanup(None);
            return fail(
                Some(&pane.id),
                merge_run_and_cleanup_error(Some(e), cleanup_res),
            );
        }
    };

    configure_engine(&mut engine, opts.launch, prep, false);
    engine.stop_at = deadline;
    engine.stop_flag = Some(&RUN_INTERRUPTED);

    let mut tracker = RunTracker::new(pane.id.clone(), opts.auto_approve, opts.trust_dir);
    let (turn_end, run_err) = match drive_run(&mut engine, &ev_rx, &mut tracker, &prompt, deadline)
    {
        Ok(te) => {
            let err = turn_end_failure(&te, expect_structured);
            (Some(te), err)
        }
        Err(e) => (None, Some(e)),
    };

    // Inspect the input box before deciding to close the Pane so a human's half-typed draft is
    // never lost. If the turn already completed normally, still output its result and exit 0.
    let mut pane_kept = false;
    let mut pane_kept_reason: Option<String> = None;
    if tracker.human_takeover {
        guard.disarm();
        pane_kept = true;
        pane_kept_reason = tracker
            .takeover_reason
            .clone()
            .or_else(|| Some("检测到人工接管".into()));
    } else if engine.input_draft_fresh().is_some_and(|draft| {
        !(tracker.typing_prompt
            && (draft.contains("[Pasted text") || shows_prompt(&draft, &prompt)))
    }) {
        guard.disarm();
        pane_kept = true;
        pane_kept_reason = Some("输入框里有未发送的草稿".into());
    } else if opts.keep_pane && run_err.is_none() {
        guard.disarm();
        pane_kept = true;
        pane_kept_reason = Some("--keep-pane".into());
    }

    let cleanup_res = guard.cleanup(Some(&mut engine));
    let final_err = merge_run_and_cleanup_error(run_err, cleanup_res);

    finish_run(
        output_format,
        Some(&pane.id),
        tracker.session_id.as_deref(),
        turn_end.as_ref(),
        pane_kept,
        pane_kept_reason.as_deref(),
        expect_structured,
        final_err,
    )
}

fn check_stop(deadline: Option<Instant>) -> std::result::Result<(), RunError> {
    if run_interrupted() {
        return Err(RunError::new(
            "interrupted",
            "interrupted: 收到 SIGINT/SIGTERM，已中止",
        ));
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        return Err(RunError::new("timeout", "timeout: 运行超时"));
    }
    Ok(())
}

/// Drains ALL currently queued events from `ev_rx` through `tracker` before deciding whether to
/// auto-approve or finish, so a human takeover event in the same batch (e.g. right after
/// `turn_end` or `permission_request`) is never missed.
fn drain_events(
    engine: &mut Engine,
    ev_rx: &Receiver<Value>,
    tracker: &mut RunTracker,
) -> std::result::Result<Option<Value>, RunError> {
    let now = Instant::now();
    let mut approvals = Vec::new();
    let mut completed: Option<Value> = None;
    let mut takeover: Option<RunError> = None;
    let mut fail: Option<RunError> = None;

    while let Ok(ev) = ev_rx.try_recv() {
        let limit_aborted = if ev["type"] == "turn_end" {
            engine.take_limit_aborted(ev["prompt_id"].as_str())
        } else {
            false
        };
        match tracker.on_event(&ev, now, limit_aborted) {
            RunEventAction::Continue => {}
            RunEventAction::ApprovePermission(rid) => {
                approvals.push(PendingApproval::Permission(rid));
            }
            RunEventAction::ApproveTrust(rid) => {
                approvals.push(PendingApproval::Trust(rid));
            }
            RunEventAction::Completed(turn_end) => {
                completed = Some(turn_end);
            }
            RunEventAction::HumanTakeover(msg) => {
                if takeover.is_none() {
                    takeover = Some(RunError::new("human_takeover", msg));
                }
            }
            RunEventAction::Fail { code, message } => {
                if fail.is_none() {
                    fail = Some(RunError::new(code, message));
                }
            }
        }
    }

    // If our turn already finished in this batch, return it (if a human also started typing or
    // took over right after `turn_end`, `tracker.human_takeover` is already set so `cmd_run` will
    // keep the Pane open while still outputting this turn's result).
    if let Some(turn_end) = completed {
        return Ok(Some(turn_end));
    }
    if let Some(err) = takeover.or(fail) {
        return Err(err);
    }

    for approval in approvals {
        // Check the input box before every auto-approval: if a human is typing a draft, stop
        // approving immediately and preserve the Pane.
        if engine.has_input_draft() {
            if let RunEventAction::HumanTakeover(msg) =
                tracker.trigger_takeover("输入框里有未发送的草稿")
            {
                return Err(RunError::new("human_takeover", msg));
            }
            unreachable!();
        }
        match approval {
            PendingApproval::Permission(request_id) => {
                let res = engine.execute(&Command::AnswerPermission {
                    request_id,
                    decision: Decision::Allow,
                    message: None,
                    interrupt: None,
                    updated_input: None,
                    updated_permissions: None,
                });
                if let Err((code, msg)) = res
                    && code != "unknown_request"
                    && code != "not_waiting"
                {
                    return Err(RunError::new(
                        "internal",
                        format!("answer_permission 失败 ({code}): {msg}"),
                    ));
                }
            }
            PendingApproval::Trust(request_id) => {
                let res = engine.execute(&Command::AnswerChoice {
                    request_id,
                    option_id: "1".into(),
                });
                if let Err((code, msg)) = res
                    && code != "unknown_request"
                    && code != "not_waiting"
                {
                    return Err(RunError::new(
                        "internal",
                        format!("answer_choice 失败 ({code}): {msg}"),
                    ));
                }
            }
        }
    }

    if let Some(RunEventAction::Fail { code, message }) = tracker.check_startup_dialog_timeout(now)
    {
        return Err(RunError::new(code, message));
    }
    Ok(None)
}

fn drive_run(
    engine: &mut Engine,
    ev_rx: &Receiver<Value>,
    tracker: &mut RunTracker,
    prompt: &str,
    deadline: Option<Instant>,
) -> std::result::Result<Value, RunError> {
    engine.settle();
    if let Some(f) = engine.fatal.take() {
        return Err(RunError::new("internal", f));
    }
    engine.ready();
    if engine.exited {
        return Err(RunError::new("exited", "exited: Session 启动后立即退出"));
    }

    // Phase 1: wait for Claude Code to become idle with its input box ready (handling startup
    // trust dialogs if `--trust-dir` was explicitly enabled).
    let mut idle_without_input_since: Option<Instant> = None;
    loop {
        check_stop(deadline)?;
        if let Some(f) = engine.fatal.take() {
            return Err(RunError::new("internal", f));
        }
        if engine.launch_failed {
            let err = engine.fail_launch();
            return Err(RunError::new("start_failed", format!("{err:#}")));
        }
        let seen = engine.wake.seen();
        engine.tick();
        engine.enforce_budget();
        let _ = drain_events(engine, ev_rx, tracker)?;
        if engine.state == State::Idle && engine.session_id.is_some() {
            if engine.input_ready() {
                break;
            }
            let since = idle_without_input_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= INPUT_READY_GRACE {
                return Err(RunError::new(
                    "needs_input",
                    "needs_input: Session 已空闲但无法识别输入框",
                ));
            }
        } else {
            idle_without_input_since = None;
        }
        if engine.exited {
            return Err(RunError::new("exited", "exited: Session 在就绪前已退出"));
        }
        let wait = deadline
            .map(|d| d.saturating_duration_since(Instant::now()).min(TICK))
            .unwrap_or(TICK);
        engine.wake.wait(seen, wait);
    }

    // Phase 2: send the prompt with `keep_draft: true` so we never clobber a human's draft.
    check_stop(deadline)?;
    tracker.typing_prompt = true;
    let prompt_data = match engine.execute(&Command::Prompt {
        input: Input::text(prompt),
        if_busy: None,
        keep_draft: true,
    }) {
        Ok(data) => data,
        Err(("has_draft", _)) => {
            if let RunEventAction::HumanTakeover(msg) =
                tracker.trigger_takeover("输入框里已有人工输入的内容")
            {
                return Err(RunError::new("human_takeover", msg));
            }
            unreachable!();
        }
        Err((code, msg)) => {
            check_stop(deadline)?;
            return Err(RunError::new("bad_request", format!("{code}: {msg}")));
        }
    };
    let prompt_id = extract_prompt_id(&prompt_data)?;
    tracker.mark_prompt_sent(prompt_id);

    // Phase 3: wait for the matching `turn_end` (and any running background Agent/Workflow tasks
    // until `settled`), draining all queued events before each decision.
    loop {
        check_stop(deadline)?;
        if let Some(f) = engine.fatal.take() {
            return Err(RunError::new("internal", f));
        }
        if let Some(done) = drain_events(engine, ev_rx, tracker)? {
            return Ok(done);
        }
        let seen = engine.wake.seen();
        engine.tick();
        engine.enforce_budget();
        engine.check_settled();
        if let Some(done) = drain_events(engine, ev_rx, tracker)? {
            return Ok(done);
        }
        if engine.exited {
            return Err(RunError::new(
                "exited",
                "exited: Session 在收到 turn_end 前已退出",
            ));
        }
        if let Some(done) = tracker.take_settled(Instant::now(), engine.settled_now()) {
            return Ok(done);
        }
        let wait = deadline
            .map(|d| d.saturating_duration_since(Instant::now()).min(IDLE_TICK))
            .unwrap_or(IDLE_TICK);
        engine.wake.wait(seen, wait);
    }
}

/// Emits final output AFTER pane cleanup has completed, then returns `Err` when `final_err` is
/// `Some` so the process exits non-zero.
#[allow(clippy::too_many_arguments)]
fn finish_run(
    format: OutputFormat,
    holder_id: Option<&str>,
    session_id: Option<&str>,
    turn_end: Option<&Value>,
    pane_kept: bool,
    pane_kept_reason: Option<&str>,
    expect_structured: bool,
    final_err: Option<RunError>,
) -> Result<()> {
    // A takeover that ends the run says so itself.
    if pane_kept
        && final_err
            .as_ref()
            .is_none_or(|e| e.code != "human_takeover")
        && pane_kept_reason != Some("--keep-pane")
        && let Some(hid) = holder_id
    {
        let reason = pane_kept_reason.unwrap_or("检测到人工操作");
        eprintln!("ccrpc: {reason}，已保留 Pane {hid}");
    }

    match format {
        OutputFormat::StreamJson => {}
        OutputFormat::Json => {
            let summary = build_json_output(
                holder_id,
                session_id,
                turn_end,
                pane_kept,
                pane_kept_reason,
                final_err.as_ref(),
            );
            let mut out = std::io::stdout().lock();
            writeln!(out, "{summary}")?;
            out.flush()?;
        }
        OutputFormat::Text => {
            if final_err.is_none()
                && let Some(te) = turn_end
            {
                let text = format_text_output(te, expect_structured);
                if !text.is_empty() {
                    let mut out = std::io::stdout().lock();
                    writeln!(out, "{text}")?;
                    out.flush()?;
                }
            }
        }
    }

    match final_err {
        Some(e) => Err(anyhow!(e.message)),
        None => Ok(()),
    }
}

fn format_text_output(turn_end: &Value, expect_structured: bool) -> String {
    if expect_structured && let Some(v) = turn_end.get("structured_output") {
        return v.to_string();
    }
    turn_end["last_text"].as_str().unwrap_or("").to_string()
}

/// Evaluates whether a finished `turn_end` should be reported as a failure.
///
/// - Any `error` -> failure.
/// - `aborted == true` -> failure (e.g. `error_max_budget_usd`); normal completion with
///   `stop_reason == "max_turns"` and `aborted == false` is NOT a failure.
/// - `structured_output_error` or missing `structured_output` when `expect_structured` -> failure.
fn turn_end_failure(turn_end: &Value, expect_structured: bool) -> Option<RunError> {
    if !turn_end["error"].is_null() {
        return Some(RunError::new(
            "turn_error",
            format!("turn_error: {}", turn_end["error"]),
        ));
    }
    if turn_end["aborted"] == Value::Bool(true) {
        let (code, detail) = match turn_end["stop_reason"].as_str() {
            Some("max_budget_usd") => ("error_max_budget_usd", "达到费用上限，轮次被中止"),
            Some("budget_unknown_pricing") => (
                "error_budget_unknown_pricing",
                "模型定价未知无法核算费用上限，轮次被中止",
            ),
            Some("max_turns") => ("error_max_turns", "达到轮次上限，轮次被中止"),
            Some(other) => ("aborted", other),
            None => ("aborted", "轮次被中止"),
        };
        return Some(RunError::new(code, format!("{code}: {detail}")));
    }
    if let Some(err) = turn_end["structured_output_error"].as_str() {
        return Some(RunError::new(
            "structured_output_error",
            format!("structured_output_error: {err}"),
        ));
    }
    if expect_structured && turn_end.get("structured_output").is_none() {
        return Some(RunError::new(
            "structured_output_error",
            "structured_output_error: 缺少结构化输出",
        ));
    }
    None
}

/// Builds the `--output-format json` summary object (intentionally omits any `"type"` field so
/// protocol schema checks stay strictly scoped to JSONL RPC events).
fn build_json_output(
    holder_id: Option<&str>,
    session_id: Option<&str>,
    turn_end: Option<&Value>,
    pane_kept: bool,
    pane_kept_reason: Option<&str>,
    error: Option<&RunError>,
) -> Value {
    let mut obj = json!({
        "ok": error.is_none(),
        "holder_id": holder_id,
        "session_id": session_id,
        "error": error.map(|e| json!({"code": e.code, "message": e.message})),
    });
    if let Some(te) = turn_end {
        obj["prompt_id"] = te["prompt_id"].clone();
        obj["text"] = te["last_text"].clone();
        obj["aborted"] = te["aborted"].clone();
        obj["duration_ms"] = te["duration_ms"].clone();
        obj["usage"] = te["usage"].clone();
        obj["api_cost"] = te["api_cost"].clone();
        if let Some(so) = te.get("structured_output") {
            obj["structured_output"] = so.clone();
        }
        if let Some(se) = te.get("structured_output_error") {
            obj["structured_output_error"] = se.clone();
        }
        if let Some(sr) = te.get("stop_reason") {
            obj["stop_reason"] = sr.clone();
        }
    }
    if pane_kept {
        obj["pane_kept"] = json!(true);
        if let Some(reason) = pane_kept_reason {
            obj["pane_kept_reason"] = json!(reason);
        }
    }
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_prompt_rejecting_bang_slash_whitespace_and_empty() {
        assert_eq!(validate_run_prompt("hello world").unwrap(), "hello world");
        assert_eq!(
            validate_run_prompt("line 1\n/status on second line").unwrap(),
            "line 1\n/status on second line"
        );
        for path in ["/etc/hosts 里写了什么", "/etc/hosts\nwhat is it"] {
            assert_eq!(validate_run_prompt(path).unwrap(), path);
        }
        // `!` prompts rejected via Engine::no_bang (including with leading/trailing whitespace)
        for bang in ["!echo hi", "  !echo hi\n"] {
            let err = validate_run_prompt(bang).unwrap_err();
            assert_eq!(err.code, "bad_request", "{bang:?}: {err:?}");
        }
        // Slash commands and /btw rejected cleanly even with trailing newline or leading spaces
        for slash in [
            "/status",
            "/status\n",
            "  /status  \n",
            "/cost",
            "/btw why?",
            "  /btw why",
            "/btw\nsecond line",
            "/clear",
            "/exit\n",
            "/review PR\nwith care",
        ] {
            let err = validate_run_prompt(slash).unwrap_err();
            assert_eq!(
                err.code, "bad_request",
                "expected {slash:?} to fail with bad_request: {err:?}"
            );
        }
        // Empty / control-only prompt rejected
        assert!(validate_run_prompt("   ").is_err());
        assert!(validate_run_prompt("\x07\x1b").is_err());
    }

    #[test]
    fn extract_prompt_id_rejects_non_prompt_deliveries() {
        assert_eq!(
            extract_prompt_id(&json!({"delivered_as": "prompt", "prompt_id": "p-1"})).unwrap(),
            "p-1"
        );
        for bad in [
            json!({"delivered_as": "command", "prompt_id": null}),
            json!({"delivered_as": "btw", "prompt_id": null}),
            json!({"delivered_as": "queued", "prompt_id": null}),
            json!({"delivered_as": "prompt", "prompt_id": null}),
            json!({"delivered_as": "prompt", "prompt_id": ""}),
        ] {
            assert!(extract_prompt_id(&bad).is_err(), "expected {bad} to fail");
        }
    }

    #[test]
    fn approval_separation_auto_approve_only_approves_permissions_not_trust_dialogs() {
        let now = Instant::now();
        // --auto-approve ON, --trust-dir OFF:
        let mut t = RunTracker::new("h1".into(), true, false);
        assert_eq!(
            t.on_event(
                &json!({"type": "permission_request", "request_id": "toolu_1", "tool_name": "Bash"}),
                now,
                false,
            ),
            RunEventAction::ApprovePermission("toolu_1".into())
        );
        // Trust folder dialog MUST fail with needs_input even with --auto-approve!
        let trust = t.on_event(
            &json!({"type": "choice", "request_id": "choice:1", "layout": "trust_folder", "title": "Trust"}),
            now,
            false,
        );
        assert!(
            matches!(
                trust,
                RunEventAction::Fail {
                    code: "needs_input",
                    ..
                }
            ),
            "{trust:?}"
        );
        // Trust add_dir dialog MUST also fail with needs_input!
        let add_dir = t.on_event(
            &json!({"type": "choice", "request_id": "choice:2", "layout": "trust_add_dir", "title": "Add dir"}),
            now,
            false,
        );
        assert!(
            matches!(
                add_dir,
                RunEventAction::Fail {
                    code: "needs_input",
                    ..
                }
            ),
            "{add_dir:?}"
        );

        // --auto-approve OFF, --trust-dir ON:
        let mut t2 = RunTracker::new("h2".into(), false, true);
        assert_eq!(
            t2.on_event(
                &json!({"type": "choice", "request_id": "choice:1", "layout": "trust_folder", "title": "Trust"}),
                now,
                false,
            ),
            RunEventAction::ApproveTrust("choice:1".into())
        );
        assert_eq!(
            t2.on_event(
                &json!({"type": "choice", "request_id": "choice:2", "layout": "trust_add_dir", "title": "Add dir"}),
                now,
                false,
            ),
            RunEventAction::ApproveTrust("choice:2".into())
        );
        // Tool permission MUST fail with needs_input when --auto-approve is off!
        let perm = t2.on_event(
            &json!({"type": "permission_request", "request_id": "toolu_2", "tool_name": "Edit"}),
            now,
            false,
        );
        assert!(
            matches!(
                perm,
                RunEventAction::Fail {
                    code: "needs_input",
                    ..
                }
            ),
            "{perm:?}"
        );
    }

    #[test]
    fn unrecognized_dialogs_questions_and_other_choices_fail_with_needs_input() {
        let now = Instant::now();
        let events = [
            json!({"type": "question", "request_id": "toolu_q"}),
            json!({"type": "choice", "request_id": "choice:3", "layout": "exit_plan", "title": "Plan"}),
            json!({"type": "dialog", "request_id": "dialog:1", "waiting_for": "dialog open"}),
            json!({"type": "unrecognized", "request_id": "unrecognized:1", "context": "输入框"}),
        ];
        for ev in events {
            let mut t = RunTracker::new("h1".into(), true, true);
            let act = t.on_event(&ev, now, false);
            assert!(
                matches!(
                    act,
                    RunEventAction::Fail {
                        code: "needs_input",
                        ..
                    }
                ),
                "expected needs_input for {ev}: got {act:?}"
            );
        }

        // Startup dialog gets a brief grace period, then fails with needs_input.
        let mut t = RunTracker::new("h1".into(), true, true);
        assert_eq!(
            t.on_event(
                &json!({"type": "dialog", "request_id": "dialog:1", "waiting_for": "startup"}),
                now,
                false,
            ),
            RunEventAction::Continue
        );
        assert!(
            t.check_startup_dialog_timeout(now + Duration::from_secs(2))
                .is_none()
        );
        assert!(matches!(
            t.check_startup_dialog_timeout(now + STARTUP_DIALOG_GRACE),
            Some(RunEventAction::Fail {
                code: "needs_input",
                ..
            })
        ));
    }

    #[test]
    fn startup_dialog_cleared_by_started_and_request_end_is_not_human_takeover() {
        let now = Instant::now();
        let mut t = RunTracker::new("h-slow".into(), true, false);
        assert_eq!(
            t.on_event(
                &json!({"type": "dialog", "request_id": "dialog:1", "waiting_for": "startup"}),
                now,
                false,
            ),
            RunEventAction::Continue
        );
        assert_eq!(
            t.on_event(&json!({"type": "started", "session_id": "s-1"}), now, false,),
            RunEventAction::Continue
        );
        assert_eq!(
            t.on_event(
                &json!({"type": "request_end", "request_id": "dialog:1"}),
                now,
                false,
            ),
            RunEventAction::Continue
        );
        assert!(!t.human_takeover);
    }

    #[test]
    fn matches_turn_end_and_waits_for_background_agent_or_workflow() {
        let now = Instant::now();
        let mut t = RunTracker::new("h1".into(), true, false);
        t.mark_prompt_sent("pid-ours".into());

        // `task_notification` turn_start does NOT count as human takeover.
        assert_eq!(
            t.on_event(
                &json!({"type": "turn_start", "prompt_id": "pid-bg", "trigger": "task_notification"}),
                now,
                false,
            ),
            RunEventAction::Continue
        );
        assert!(!t.human_takeover);

        // Our turn ends while a background Agent is still running -> keep waiting.
        assert_eq!(
            t.on_event(
                &json!({
                    "type": "turn_end",
                    "prompt_id": "pid-ours",
                    "trigger": "prompt",
                    "last_text": "Agent is running",
                    "aborted": false,
                    "error": null,
                    "duration_ms": 1000,
                    "usage": {"input_tokens": 100, "output_tokens": 20, "cache_read_input_tokens": 5, "cache_creation_input_tokens": 1},
                    "api_cost": 0.001,
                    "background_tasks": [{"id": "a1", "kind": "agent", "status": "running"}]
                }),
                now,
                false,
            ),
            RunEventAction::Continue
        );

        // Still at work.
        assert!(t.take_settled(now, true).is_none());

        // Background Agent reports back via task_notification turn -> not takeover, accumulates usage & cost.
        assert_eq!(
            t.on_event(
                &json!({"type": "turn_start", "prompt_id": "pid-notif", "trigger": "task_notification"}),
                now,
                false,
            ),
            RunEventAction::Continue
        );
        assert_eq!(
            t.on_event(
                &json!({
                    "type": "turn_end",
                    "prompt_id": "pid-notif",
                    "trigger": "task_notification",
                    "last_text": "Final agent result",
                    "structured_output": {"result": "real"},
                    "aborted": false,
                    "error": null,
                    "duration_ms": 2500,
                    "usage": {"input_tokens": 50, "output_tokens": 30, "cache_read_input_tokens": 10, "cache_creation_input_tokens": 2},
                    "api_cost": 0.002,
                    "background_tasks": []
                }),
                now,
                false,
            ),
            RunEventAction::Continue
        );
        assert!(!t.human_takeover);

        // Settled, once the Agent has been gone for a moment -> final text and accumulated totals.
        let done = t.take_settled(now + AGENTS_GONE_GRACE, true).unwrap();
        assert_eq!(done["prompt_id"], "pid-ours");
        assert_eq!(done["last_text"], "Final agent result");
        assert_eq!(done["structured_output"], json!({"result": "real"}));
        assert_eq!(done["duration_ms"], 3500);
        assert_eq!(done["usage"]["input_tokens"], 150);
        assert_eq!(done["usage"]["output_tokens"], 50);
        assert_eq!(done["usage"]["cache_read_input_tokens"], 15);
        assert_eq!(done["usage"]["cache_creation_input_tokens"], 3);
        assert_eq!(done["api_cost"], 0.003);

        // Background shell alone does NOT keep `run` waiting.
        let mut t2 = RunTracker::new("h2".into(), true, false);
        t2.mark_prompt_sent("pid-shell".into());
        let act = t2.on_event(
            &json!({
                "type": "turn_end",
                "prompt_id": "pid-shell",
                "trigger": "prompt",
                "last_text": "started shell",
                "aborted": false,
                "error": null,
                "background_tasks": [{"id": "s1", "kind": "shell", "status": "running"}]
            }),
            now,
            false,
        );
        assert!(matches!(act, RunEventAction::Completed(_)), "{act:?}");
    }

    #[test]
    fn an_agent_that_finished_before_our_turn_did_is_still_waited_for() {
        let now = Instant::now();
        let turn = |pid: &str, trigger: &str, text: &str| json!({"type": "turn_end", "prompt_id": pid, "trigger": trigger, "last_text": text, "aborted": false, "error": null, "background_tasks": []});
        let mut t = RunTracker::new("h1".into(), true, false);
        t.mark_prompt_sent("pid-ours".into());

        for ev in [
            json!({"type": "tasks", "tasks": [{"id": "a1", "kind": "agent", "status": "completed"}]}),
            turn("pid-ours", "prompt", "still waiting"),
            json!({"type": "turn_start", "prompt_id": "pid-n", "trigger": "task_notification"}),
            turn("pid-n", "task_notification", "the result"),
        ] {
            assert_eq!(t.on_event(&ev, now, false), RunEventAction::Continue);
            assert!(t.take_settled(now, false).is_none());
        }
        let done = t.take_settled(now, true).unwrap();
        assert_eq!(done["last_text"], "the result");
    }

    #[test]
    fn agents_that_end_without_a_turn_or_only_idle_do_not_keep_run_waiting() {
        let now = Instant::now();
        let agent = |status: &str, idle: bool| json!([{"id": "a1", "kind": "agent", "status": status, "idle": idle}]);
        let ours = |tasks: Value| json!({"type": "turn_end", "prompt_id": "p1", "trigger": "prompt", "last_text": "done", "aborted": false, "error": null, "background_tasks": tasks});
        let started = |tasks: Value| {
            let mut t = RunTracker::new("h1".into(), true, false);
            t.mark_prompt_sent("p1".into());
            let act = t.on_event(&ours(tasks), now, false);
            assert_eq!(act, RunEventAction::Continue);
            t
        };

        // A Teammate that waits for a message is still `running`.
        let mut t = started(agent("running", true));
        assert!(t.take_settled(now, true).is_some());

        // Stopped: no turn comes of it.
        let stopped = json!({"type": "tasks", "tasks": agent("killed", false)});
        let later = now + AGENTS_GONE_GRACE;
        let mut t = started(agent("running", false));
        assert!(t.take_settled(later, true).is_none());
        t.on_event(&stopped, now, false);
        assert!(t.take_settled(now, true).is_none());
        assert!(t.take_settled(later, false).is_none());
        assert_eq!(t.take_settled(later, true).unwrap()["last_text"], "done");

        // Its result starts a turn instead: that one is waited for.
        let mut t = started(agent("running", false));
        t.on_event(
            &json!({"type": "tasks", "tasks": agent("completed", false)}),
            now,
            false,
        );
        let turn = json!({"type": "turn_start", "prompt_id": "n", "trigger": "task_notification"});
        t.on_event(&turn, now, false);
        assert!(t.take_settled(later, false).is_none());
        let end = json!({"type": "turn_end", "prompt_id": "n", "trigger": "task_notification", "last_text": "result", "aborted": false, "error": null, "background_tasks": []});
        t.on_event(&end, now, false);
        assert_eq!(t.take_settled(now, true).unwrap()["last_text"], "result");
    }

    #[test]
    fn human_takeover_distinguishes_engine_limit_abort_from_human_esc_with_max_turns() {
        let now = Instant::now();

        // 1. Human typed item in queue -> HumanTakeover, and subsequent permissions are NOT approved.
        let mut t = RunTracker::new("h-take".into(), true, true);
        t.mark_prompt_sent("p1".into());
        let act = t.on_event(
            &json!({"type": "queue", "items": [{"id": "q1", "kind": "typed", "text": "wait"}]}),
            now,
            false,
        );
        assert!(matches!(act, RunEventAction::HumanTakeover(ref m) if m.contains("h-take")));
        assert!(t.human_takeover);
        assert_eq!(
            t.on_event(
                &json!({"type": "permission_request", "request_id": "toolu_9", "tool_name": "Bash"}),
                now,
                false,
            ),
            RunEventAction::Continue
        );

        // 2. Foreign prompt turn_start -> HumanTakeover.
        let mut t = RunTracker::new("h-take2".into(), true, true);
        t.mark_prompt_sent("p1".into());
        assert!(matches!(
            t.on_event(
                &json!({"type": "turn_start", "prompt_id": "p2", "trigger": "prompt"}),
                now,
                false,
            ),
            RunEventAction::HumanTakeover(_)
        ));

        // 3. Human pressed Esc even when `--max-turns 1` stamped `stop_reason: "max_turns"`
        // (`limit_aborted == false`) -> MUST be HumanTakeover so the Pane is preserved!
        let mut t = RunTracker::new("h-esc".into(), true, true);
        t.mark_prompt_sent("p1".into());
        assert!(matches!(
            t.on_event(
                &json!({"type": "turn_end", "prompt_id": "p1", "aborted": true, "stop_reason": "max_turns", "error": null}),
                now,
                false,
            ),
            RunEventAction::HumanTakeover(_)
        ));
        assert!(t.human_takeover);

        // 4. Engine actually aborted the turn for budget (`limit_aborted == true`) -> Completed
        // (NOT takeover), and turn_end_failure marks it as failure!
        let mut t = RunTracker::new("h-guard".into(), true, true);
        t.mark_prompt_sent("p1".into());
        let guard_ev = json!({"type": "turn_end", "prompt_id": "p1", "aborted": true, "stop_reason": "max_budget_usd", "error": null});
        let done = match t.on_event(&guard_ev, now, true) {
            RunEventAction::Completed(v) => v,
            other => panic!("expected Completed, got {other:?}"),
        };
        assert!(!t.human_takeover);
        let err = turn_end_failure(&done, false).expect("aborted turn must fail");
        assert_eq!(err.code, "error_max_budget_usd");

        // 5. /btw, rewind, session_changed -> HumanTakeover.
        for ev in [
            json!({"type": "btw"}),
            json!({"type": "rewind"}),
            json!({"type": "session_changed", "session_id": "s2", "previous": "s1"}),
        ] {
            let mut t = RunTracker::new("h-ui".into(), true, true);
            assert!(
                matches!(
                    t.on_event(&ev, now, false),
                    RunEventAction::HumanTakeover(_)
                ),
                "expected takeover for {ev}"
            );
        }
    }

    #[test]
    fn aborted_fails_while_max_turns_normal_completion_succeeds() {
        // `--max-budget-usd` aborted mid-turn -> MUST fail!
        let budget_aborted = json!({
            "prompt_id": "p1",
            "last_text": null,
            "aborted": true,
            "stop_reason": "max_budget_usd",
            "error": null
        });
        let err = turn_end_failure(&budget_aborted, false).unwrap();
        assert_eq!(err.code, "error_max_budget_usd");
        let summary = build_json_output(
            Some("h1"),
            Some("s1"),
            Some(&budget_aborted),
            false,
            None,
            Some(&err),
        );
        assert_eq!(summary["ok"], false);
        assert_eq!(summary["error"]["code"], "error_max_budget_usd");

        // `--max-turns 1` finished normally (`aborted: false, stop_reason: "max_turns"`) -> MUST succeed!
        let max_turns_ok = json!({
            "prompt_id": "p2",
            "last_text": "all done",
            "aborted": false,
            "stop_reason": "max_turns",
            "error": null
        });
        assert!(turn_end_failure(&max_turns_ok, false).is_none());
        let summary_ok = build_json_output(
            Some("h1"),
            Some("s1"),
            Some(&max_turns_ok),
            false,
            None,
            None,
        );
        assert_eq!(summary_ok["ok"], true);
        assert!(summary_ok["error"].is_null());
        assert_eq!(summary_ok["stop_reason"], "max_turns");
    }

    #[test]
    fn cleanup_error_reports_holder_id_and_unified_json_error() {
        let ce = cleanup_error("m9523c50cf1", "Pane 仍在运行");
        assert!(format!("{ce:#}").contains("m9523c50cf1"));
        assert!(format!("{ce:#}").contains("cleanup_failed"));

        // Run succeeded, cleanup failed -> overall error with cleanup_failed and holder_id.
        let err =
            merge_run_and_cleanup_error(None, Err(cleanup_error("h-dead", "kill failed"))).unwrap();
        assert_eq!(err.code, "cleanup_failed");
        assert!(err.message.contains("h-dead"), "{}", err.message);

        // Timeout with no turn_end -> unified JSON still includes ok=false, holder_id, error.code.
        let timeout_err = RunError::new("timeout", "timeout: 运行超时");
        let j = build_json_output(
            Some("h-to"),
            Some("s-to"),
            None,
            false,
            None,
            Some(&timeout_err),
        );
        assert_eq!(j["ok"], false);
        assert_eq!(j["holder_id"], "h-to");
        assert_eq!(j["session_id"], "s-to");
        assert_eq!(j["error"]["code"], "timeout");
        assert!(j.get("type").is_none());
    }

    #[test]
    fn output_formatting_handles_text_structured_and_pane_kept() {
        let te = json!({
            "prompt_id": "p1",
            "last_text": "hello",
            "aborted": false,
            "error": null,
            "duration_ms": 120,
            "usage": {"input_tokens": 10, "output_tokens": 5},
            "api_cost": 0.001,
            "structured_output": {"answer": "42"}
        });
        assert_eq!(format_text_output(&te, false), "hello");
        assert_eq!(format_text_output(&te, true), r#"{"answer":"42"}"#);
        assert!(turn_end_failure(&te, true).is_none());

        let summary = build_json_output(
            Some("h1"),
            Some("s1"),
            Some(&te),
            true,
            Some("输入框里有未发送的草稿"),
            None,
        );
        assert_eq!(summary["ok"], true);
        assert_eq!(summary["pane_kept"], true);
        assert_eq!(summary["pane_kept_reason"], "输入框里有未发送的草稿");
        assert_eq!(summary["structured_output"], json!({"answer": "42"}));
        assert!(summary.get("type").is_none());

        // Missing structured_output when expect_structured == true -> failure.
        let missing_so = json!({
            "prompt_id": "p3",
            "last_text": "no schema",
            "aborted": false,
            "error": null
        });
        let err = turn_end_failure(&missing_so, true).unwrap();
        assert_eq!(err.code, "structured_output_error");
        assert_eq!(
            build_json_output(
                Some("h1"),
                Some("s1"),
                Some(&missing_so),
                false,
                None,
                Some(&err)
            )["ok"],
            false
        );
    }
}
