//! `ccrpc run`: one-shot unattended (or shared-pane) runner built on top of [`Engine`] and ToH
//! clay Panes (never `claude -p` / `--print`).

use std::collections::HashSet;
use std::io::{Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};

use crate::launch::{OutputFormat, RunOptions};
use crate::locate::Roots;
use crate::pty::key;
use crate::rpc::{Command, Decision, Input, Out};
use crate::toh::{self, Pane};
use crate::wake::Wake;

use super::drive::is_slash_command;
use super::startup::{configure_engine, prepare_launch};
use super::{Engine, IDLE_TICK, State, TICK, TRUST_ADD_DIR_LAYOUT, TRUST_LAYOUT};

/// Grace period for `dialog` with `waiting_for == "startup"` before failing with `needs_input`
/// (slow login shells can briefly show a startup screen before Claude writes its Process File).
const STARTUP_DIALOG_GRACE: Duration = Duration::from_secs(5);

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

/// Validates and cleans a prompt for `ccrpc run` before creating any Pane.
///
/// Uses [`Engine::clean_text`], [`Engine::no_bang`], and [`is_slash_command`] so `!` commands and
/// slash commands (e.g. `/status`, `/btw`, `/exit`) that do not produce a `turn_end` are rejected
/// cleanly instead of hanging.
pub(super) fn validate_run_prompt(raw: &str) -> Result<String> {
    let clean = Engine::clean_text(raw).map_err(|(_, msg)| anyhow!("bad_request: {msg}"))?;
    Engine::no_bang(&clean).map_err(|(_, msg)| anyhow!("bad_request: {msg}"))?;
    if is_slash_command(&clean) {
        bail!("bad_request: ccrpc run 不支持斜杠命令（不会产生 turn_end）：{clean}");
    }
    Ok(clean)
}

/// Resolves the raw prompt (reading stdin when `"-"`), then validates it.
fn resolve_prompt(raw: &str) -> Result<String> {
    let text = if raw == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .context("读取 stdin 提示词失败")?;
        buf
    } else {
        raw.to_string()
    };
    validate_run_prompt(&text)
}

/// Captures [`Engine`] JSONL events into an in-process channel (and optionally tees them to stdout
/// for `--output-format stream-json`).
struct EventSink {
    buf: Vec<u8>,
    tx: Sender<Value>,
    wake: Arc<Wake>,
    stream_stdout: bool,
}

impl Write for EventSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            if self.stream_stdout {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(&line);
                let _ = out.flush();
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                let _ = self.tx.send(v);
                self.wake.bump();
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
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

/// Pure state machine driving `ccrpc run` event decisions (unit-tested without PTY/IO).
struct RunTracker {
    holder_id: String,
    session_id: Option<String>,
    auto_approve: bool,
    trust_dir: bool,
    prompt_sent: bool,
    expected_prompt_id: Option<String>,
    human_takeover: bool,
    open_requests: HashSet<String>,
    answered_requests: HashSet<String>,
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
            open_requests: HashSet::new(),
            answered_requests: HashSet::new(),
            startup_dialog_id: None,
            startup_dialog_since: None,
        }
    }

    fn mark_prompt_sent(&mut self, prompt_id: String) {
        self.prompt_sent = true;
        self.expected_prompt_id = Some(prompt_id);
        self.startup_dialog_since = None;
        self.startup_dialog_id = None;
    }

    fn trigger_takeover(&mut self, reason: impl Into<String>) -> RunEventAction {
        self.human_takeover = true;
        RunEventAction::HumanTakeover(format!(
            "human_takeover: {}（Holder {}，已停止自动审批并保留 Pane）",
            reason.into(),
            self.holder_id
        ))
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

    fn on_event(&mut self, ev: &Value, now: Instant) -> RunEventAction {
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
                RunEventAction::Continue
            }
            "permission_request" => {
                let rid = ev["request_id"].as_str().unwrap_or("").to_string();
                if !rid.is_empty() {
                    self.open_requests.insert(rid.clone());
                }
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                if self.auto_approve && !rid.is_empty() {
                    self.answered_requests.insert(rid.clone());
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
                let rid = ev["request_id"].as_str().unwrap_or("").to_string();
                if !rid.is_empty() {
                    self.open_requests.insert(rid.clone());
                }
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                let layout = ev["layout"].as_str().unwrap_or("");
                if layout == TRUST_LAYOUT || layout == TRUST_ADD_DIR_LAYOUT {
                    if self.trust_dir && !rid.is_empty() {
                        self.answered_requests.insert(rid.clone());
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
                if let Some(rid) = ev["request_id"].as_str().filter(|s| !s.is_empty()) {
                    self.open_requests.insert(rid.to_string());
                }
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
                RunEventAction::Fail {
                    code: "needs_input",
                    message: "needs_input: Claude Code 发起了交互提问（AskUserQuestion）".into(),
                }
            }
            "dialog" => {
                let rid = ev["request_id"].as_str().unwrap_or("").to_string();
                if !rid.is_empty() {
                    self.open_requests.insert(rid.clone());
                }
                if self.human_takeover {
                    return RunEventAction::Continue;
                }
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
                if let Some(rid) = ev["request_id"].as_str().filter(|s| !s.is_empty()) {
                    self.open_requests.insert(rid.to_string());
                }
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
                let Some(rid) = ev["request_id"].as_str().filter(|s| !s.is_empty()) else {
                    return RunEventAction::Continue;
                };
                let was_open = self.open_requests.remove(rid);
                let we_answered = self.answered_requests.remove(rid);
                let was_startup_dialog = self.startup_dialog_id.as_deref() == Some(rid);
                if was_startup_dialog {
                    self.startup_dialog_id = None;
                    self.startup_dialog_since = None;
                }
                if was_open && !we_answered && !was_startup_dialog {
                    return self.trigger_takeover("检测到人工在 Pane 里作答了挂起请求");
                }
                RunEventAction::Continue
            }
            "turn_end" => {
                let Some(exp) = self.expected_prompt_id.as_deref() else {
                    return RunEventAction::Continue;
                };
                if ev["prompt_id"].as_str() != Some(exp) {
                    return RunEventAction::Continue;
                }
                // A turn aborted without a guardrail `stop_reason` or error was aborted by a human
                // pressing Escape in the shared Pane (ccrpc run never calls `Abort` here).
                if ev["aborted"] == Value::Bool(true)
                    && ev["stop_reason"].is_null()
                    && ev["error"].is_null()
                {
                    return self.trigger_takeover("检测到人工在 Pane 里中止了当前轮次");
                }
                RunEventAction::Completed(ev.clone())
            }
            _ => RunEventAction::Continue,
        }
    }
}

/// Validates the `Command::Prompt` response payload returned by [`Engine`].
fn extract_prompt_id(data: &Value) -> Result<String> {
    let delivered = data["delivered_as"].as_str().unwrap_or("");
    if delivered != "prompt" {
        bail!(
            "bad_request: 提示词未作为普通轮次发出（delivered_as={delivered:?}），不会产生 turn_end"
        );
    }
    let pid = data["prompt_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .context("bad_request: 提示词缺少 prompt_id，无法匹配 turn_end")?;
    Ok(pid.to_string())
}

/// Formats a pane cleanup error so the caller always receives `holder_id`.
fn cleanup_error(holder_id: &str, reason: &str) -> anyhow::Error {
    anyhow!("cleanup_failed: 清理 Pane {holder_id} 失败：{reason}（请手动关闭 Holder {holder_id}）")
}

/// Combines the primary run result and the pane cleanup result: cleanup failure always forces a
/// non-zero exit (and includes `holder_id`).
fn finalize_run_and_cleanup(run_res: Result<()>, cleanup_res: Result<()>) -> Result<()> {
    match (run_res, cleanup_res) {
        (Ok(()), Ok(())) => Ok(()),
        (Ok(()), Err(c)) => Err(c),
        (Err(r), Ok(())) => Err(r),
        (Err(r), Err(c)) => Err(anyhow!("{r:#}；{c:#}")),
    }
}

/// Guards a newly created clay Pane from the moment `toh::new_pane` returns.
///
/// Handles cleanup across `Engine::open_with_wake` errors, startup failures, `SIGINT`/`SIGTERM`,
/// timeouts, non-idle `exit`, and normal completion. Disarmed when human takeover is detected or
/// `--keep-pane` is set on normal completion.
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

    fn pane_still_alive(&self) -> bool {
        let shell_alive =
            self.pane.shell_pid > 1 && transcript::live::pid_exists(self.pane.shell_pid);
        let listed = toh::list(&self.roots)
            .map(|ps| ps.iter().any(|p| p.id == self.pane.id))
            .unwrap_or(false);
        shell_alive || listed
    }

    fn wait_gone(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !self.pane_still_alive() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        !self.pane_still_alive()
    }

    /// Cleans up the Pane (gracefully via `engine` when available, escalating to `SIGHUP`/`SIGKILL`
    /// if needed) and verifies it disappeared. Returns an error containing `holder_id` if cleanup
    /// fails.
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
            if !e.conn.poll_closed() {
                let _ = e.keys(&[b"exit".as_slice(), key::ENTER].concat());
                let wait_end = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < wait_end && !e.conn.poll_closed() {
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            e.conn.detach();
        }

        if !self.pane_still_alive() {
            return Ok(());
        }

        // Escalate to SIGHUP on the Pane's shell (the Pane ends with its shell).
        if self.pane.shell_pid > 1 {
            // SAFETY: signaling only the shell PID of the Pane created by this `ccrpc run`.
            unsafe { libc::kill(self.pane.shell_pid as i32, libc::SIGHUP) };
        }
        if self.wait_gone(Duration::from_secs(2)) {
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
        if self.wait_gone(Duration::from_millis(1500)) {
            return Ok(());
        }

        Err(cleanup_error(&self.pane.id, "Pane 仍在运行"))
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

/// Entry point for `ccrpc run`.
pub fn cmd_run(roots: &Roots, args: &[String]) -> Result<()> {
    let opts = RunOptions::parse_run(args)?;
    let prompt = resolve_prompt(&opts.prompt)?;
    install_signal_handlers();

    let prep = prepare_launch(roots, &opts.launch)?;
    let pane = toh::new_pane(roots, &prep.toh_args)?;
    // Deadline starts at pane creation (not after startup), and PaneGuard owns cleanup from here.
    let deadline = opts.timeout.map(|d| Instant::now() + d);
    let mut guard = PaneGuard::new(roots.clone(), pane.clone());

    if run_interrupted() {
        let cleanup_res = guard.cleanup(None);
        return finalize_run_and_cleanup(
            Err(anyhow!("interrupted: 收到 SIGINT/SIGTERM，已中止")),
            cleanup_res,
        );
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        let cleanup_res = guard.cleanup(None);
        return finalize_run_and_cleanup(Err(anyhow!("timeout: 启动前已超时")), cleanup_res);
    }

    let wake = Wake::new();
    let (ev_tx, ev_rx) = mpsc::channel();
    let sink = EventSink {
        buf: Vec::new(),
        tx: ev_tx,
        wake: wake.clone(),
        stream_stdout: opts.output_format == OutputFormat::StreamJson,
    };
    let out = Out::new(Box::new(sink));

    let mut engine = match Engine::open_with_wake(roots.clone(), &pane, out, wake) {
        Ok(e) => e,
        Err(open_err) => {
            let cleanup_res = guard.cleanup(None);
            return finalize_run_and_cleanup(Err(open_err), cleanup_res);
        }
    };

    let expect_structured = opts.launch.output_schema.is_some();
    configure_engine(&mut engine, opts.launch, prep, false);
    engine.stop_at = deadline;
    engine.stop_flag = Some(&RUN_INTERRUPTED);

    let mut tracker = RunTracker::new(pane.id.clone(), opts.auto_approve, opts.trust_dir);
    let run_res = drive_run(
        &mut engine,
        &ev_rx,
        &mut tracker,
        &prompt,
        deadline,
        opts.output_format,
        expect_structured,
    );

    if tracker.human_takeover || (opts.keep_pane && run_res.is_ok()) {
        guard.disarm();
    }
    let cleanup_res = guard.cleanup(Some(&mut engine));
    finalize_run_and_cleanup(run_res, cleanup_res)
}

fn check_stop(deadline: Option<Instant>, timeout_secs: Option<f64>) -> Result<()> {
    if run_interrupted() {
        bail!("interrupted: 收到 SIGINT/SIGTERM，已中止");
    }
    if deadline.is_some_and(|d| Instant::now() >= d) {
        match timeout_secs {
            Some(s) => bail!("timeout: 运行超过 {s} 秒"),
            None => bail!("timeout: 运行超时"),
        }
    }
    Ok(())
}

/// Processes all currently queued events from `ev_rx`, executing auto-approvals when permitted.
/// Returns `Ok(Some(turn_end))` once the matching `turn_end` completes.
fn drain_events(
    engine: &mut Engine,
    ev_rx: &Receiver<Value>,
    tracker: &mut RunTracker,
) -> Result<Option<Value>> {
    let now = Instant::now();
    while let Ok(ev) = ev_rx.try_recv() {
        match tracker.on_event(&ev, now) {
            RunEventAction::Continue => {}
            RunEventAction::ApprovePermission(request_id) => {
                let res = engine.execute(&Command::AnswerPermission {
                    request_id: request_id.clone(),
                    decision: Decision::Allow,
                    message: None,
                    interrupt: None,
                    updated_input: None,
                    updated_permissions: None,
                });
                if let Err((code, msg)) = res {
                    // If the request disappeared right as we answered, a human likely answered it.
                    if code == "unknown_request" || code == "not_waiting" {
                        if let RunEventAction::HumanTakeover(m) =
                            tracker.trigger_takeover("审批请求在自动批准前已被人工处理")
                        {
                            bail!(m);
                        }
                    } else {
                        bail!("answer_permission 失败 ({code}): {msg}");
                    }
                }
            }
            RunEventAction::ApproveTrust(request_id) => {
                let res = engine.execute(&Command::AnswerChoice {
                    request_id,
                    option_id: "1".into(),
                });
                if let Err((code, msg)) = res {
                    if code == "unknown_request" || code == "not_waiting" {
                        if let RunEventAction::HumanTakeover(m) =
                            tracker.trigger_takeover("目录信任框在自动确认前已被人工处理")
                        {
                            bail!(m);
                        }
                    } else {
                        bail!("answer_choice 失败 ({code}): {msg}");
                    }
                }
            }
            RunEventAction::Completed(turn_end) => return Ok(Some(turn_end)),
            RunEventAction::HumanTakeover(msg) => bail!(msg),
            RunEventAction::Fail { message, .. } => bail!(message),
        }
    }
    if let Some(RunEventAction::Fail { message, .. }) = tracker.check_startup_dialog_timeout(now) {
        bail!(message);
    }
    Ok(None)
}

fn drive_run(
    engine: &mut Engine,
    ev_rx: &Receiver<Value>,
    tracker: &mut RunTracker,
    prompt: &str,
    deadline: Option<Instant>,
    output_format: OutputFormat,
    expect_structured: bool,
) -> Result<()> {
    engine.settle();
    if let Some(f) = engine.fatal.take() {
        bail!(f);
    }
    engine.ready();
    if engine.exited {
        bail!("exited: Session 启动后立即退出");
    }

    // Phase 1: wait for Claude Code to become idle with its input box ready (handling startup
    // trust dialogs if `--trust-dir` was explicitly enabled).
    loop {
        check_stop(deadline, None)?;
        if let Some(f) = engine.fatal.take() {
            bail!(f);
        }
        if engine.launch_failed {
            return Err(engine.fail_launch());
        }
        let seen = engine.wake.seen();
        engine.tick();
        engine.enforce_budget();
        let _ = drain_events(engine, ev_rx, tracker)?;
        if engine.state == State::Idle && engine.session_id.is_some() && engine.input_ready() {
            break;
        }
        if engine.exited {
            bail!("exited: Session 在就绪前已退出");
        }
        let wait = deadline
            .map(|d| d.saturating_duration_since(Instant::now()).min(TICK))
            .unwrap_or(TICK);
        engine.wake.wait(seen, wait);
    }

    // Phase 2: send the prompt with `keep_draft: true` so we never clobber a human's draft.
    check_stop(deadline, None)?;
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
                bail!(msg);
            }
            unreachable!();
        }
        Err((code, msg)) => {
            check_stop(deadline, None)?;
            bail!("{code}: {msg}");
        }
    };
    let prompt_id = extract_prompt_id(&prompt_data)?;
    tracker.mark_prompt_sent(prompt_id.clone());

    // Phase 3: wait for the matching `turn_end` (by `prompt_id`), draining any events that already
    // arrived while `Command::Prompt` was confirming.
    let turn_end = loop {
        check_stop(deadline, None)?;
        if let Some(f) = engine.fatal.take() {
            bail!(f);
        }
        if let Some(done) = drain_events(engine, ev_rx, tracker)? {
            break done;
        }
        let seen = engine.wake.seen();
        engine.tick();
        engine.enforce_budget();
        if let Some(done) = drain_events(engine, ev_rx, tracker)? {
            break done;
        }
        if engine.exited {
            bail!("exited: Session 在收到 turn_end 前已退出");
        }
        let wait = deadline
            .map(|d| d.saturating_duration_since(Instant::now()).min(IDLE_TICK))
            .unwrap_or(IDLE_TICK);
        engine.wake.wait(seen, wait);
    };

    emit_final_output(
        output_format,
        &tracker.holder_id,
        tracker.session_id.as_deref(),
        &turn_end,
        expect_structured,
    )
}

/// Formats and writes the final output for `text` and `json` modes (`stream-json` already wrote
/// every protocol event live) and returns `Err` when the turn itself failed.
fn emit_final_output(
    format: OutputFormat,
    holder_id: &str,
    session_id: Option<&str>,
    turn_end: &Value,
    expect_structured: bool,
) -> Result<()> {
    let summary = build_json_summary(holder_id, session_id, turn_end, expect_structured);
    let turn_err = turn_end_failure(turn_end, expect_structured);

    match format {
        OutputFormat::StreamJson => {}
        OutputFormat::Json => {
            let mut out = std::io::stdout().lock();
            writeln!(out, "{summary}")?;
            out.flush()?;
        }
        OutputFormat::Text => {
            if turn_err.is_none() {
                let text = format_text_output(turn_end, expect_structured);
                if !text.is_empty() {
                    let mut out = std::io::stdout().lock();
                    writeln!(out, "{text}")?;
                    out.flush()?;
                }
            }
        }
    }

    match turn_err {
        Some(msg) => bail!(msg),
        None => Ok(()),
    }
}

fn format_text_output(turn_end: &Value, expect_structured: bool) -> String {
    if expect_structured && let Some(v) = turn_end.get("structured_output") {
        return v.to_string();
    }
    turn_end["last_text"].as_str().unwrap_or("").to_string()
}

fn turn_end_failure(turn_end: &Value, expect_structured: bool) -> Option<String> {
    if !turn_end["error"].is_null() {
        return Some(format!("turn_error: {}", turn_end["error"]));
    }
    if let Some(err) = turn_end["structured_output_error"].as_str() {
        return Some(format!("structured_output_error: {err}"));
    }
    if expect_structured && turn_end.get("structured_output").is_none() {
        return Some("structured_output_error: 缺少结构化输出".into());
    }
    None
}

/// Builds the `--output-format json` summary object (intentionally omits any `"type"` field so
/// protocol schema checks stay strictly scoped to JSONL RPC events).
fn build_json_summary(
    holder_id: &str,
    session_id: Option<&str>,
    turn_end: &Value,
    expect_structured: bool,
) -> Value {
    let ok = turn_end_failure(turn_end, expect_structured).is_none();
    let mut obj = json!({
        "ok": ok,
        "holder_id": holder_id,
        "session_id": session_id,
        "prompt_id": turn_end["prompt_id"],
        "text": turn_end["last_text"],
        "aborted": turn_end["aborted"],
        "error": turn_end["error"],
        "duration_ms": turn_end["duration_ms"],
        "usage": turn_end["usage"],
        "api_cost": turn_end["api_cost"],
    });
    if let Some(so) = turn_end.get("structured_output") {
        obj["structured_output"] = so.clone();
    }
    if let Some(se) = turn_end.get("structured_output_error") {
        obj["structured_output_error"] = se.clone();
    }
    if let Some(sr) = turn_end.get("stop_reason") {
        obj["stop_reason"] = sr.clone();
    }
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_prompt_rejecting_bang_slash_and_empty() {
        assert_eq!(validate_run_prompt("hello world").unwrap(), "hello world");
        assert_eq!(
            validate_run_prompt("line 1\n/status on second line").unwrap(),
            "line 1\n/status on second line"
        );
        // `!` prompts rejected via Engine::no_bang
        let bang = validate_run_prompt("!echo hi").unwrap_err();
        assert!(format!("{bang:#}").contains("bad_request"), "{bang:#}");
        // Slash commands rejected cleanly
        for slash in ["/status", "/cost", "/btw why?", "/clear", "/exit"] {
            let err = validate_run_prompt(slash).unwrap_err();
            assert!(
                format!("{err:#}").contains("bad_request"),
                "expected {slash} to fail: {err:#}"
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
                now
            ),
            RunEventAction::ApprovePermission("toolu_1".into())
        );
        // Trust folder dialog MUST fail with needs_input even with --auto-approve!
        let trust = t.on_event(
            &json!({"type": "choice", "request_id": "choice:1", "layout": "trust_folder", "title": "Trust"}),
            now,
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
            ),
            RunEventAction::ApproveTrust("choice:1".into())
        );
        assert_eq!(
            t2.on_event(
                &json!({"type": "choice", "request_id": "choice:2", "layout": "trust_add_dir", "title": "Add dir"}),
                now,
            ),
            RunEventAction::ApproveTrust("choice:2".into())
        );
        // Tool permission MUST fail with needs_input when --auto-approve is off!
        let perm = t2.on_event(
            &json!({"type": "permission_request", "request_id": "toolu_2", "tool_name": "Edit"}),
            now,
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
            let act = t.on_event(&ev, now);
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
                now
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
    fn matches_turn_end_strictly_by_prompt_id() {
        let now = Instant::now();
        let mut t = RunTracker::new("h1".into(), true, false);
        t.mark_prompt_sent("pid-ours".into());

        // Background task notification or different prompt_id is ignored.
        assert_eq!(
            t.on_event(
                &json!({"type": "turn_end", "prompt_id": "pid-other", "trigger": "task_notification", "last_text": "bg", "aborted": false, "error": null}),
                now
            ),
            RunEventAction::Continue
        );
        assert_eq!(
            t.on_event(
                &json!({"type": "turn_end", "prompt_id": null, "trigger": "task_notification", "last_text": "bg", "aborted": false, "error": null}),
                now
            ),
            RunEventAction::Continue
        );

        // Matching prompt_id completes the run.
        let ours = json!({"type": "turn_end", "prompt_id": "pid-ours", "trigger": "prompt", "last_text": "done", "aborted": false, "error": null});
        assert_eq!(t.on_event(&ours, now), RunEventAction::Completed(ours));
    }

    #[test]
    fn human_takeover_stops_auto_approve_and_distinguishes_guardrail_abort() {
        let now = Instant::now();

        // 1. Human typed item in queue -> HumanTakeover, and subsequent permissions are NOT approved.
        let mut t = RunTracker::new("h-take".into(), true, true);
        t.mark_prompt_sent("p1".into());
        let act = t.on_event(
            &json!({"type": "queue", "items": [{"id": "q1", "kind": "typed", "text": "wait"}]}),
            now,
        );
        assert!(matches!(act, RunEventAction::HumanTakeover(ref m) if m.contains("h-take")));
        assert!(t.human_takeover);
        assert_eq!(
            t.on_event(
                &json!({"type": "permission_request", "request_id": "toolu_9", "tool_name": "Bash"}),
                now
            ),
            RunEventAction::Continue
        );

        // 2. Foreign prompt turn_start -> HumanTakeover.
        let mut t = RunTracker::new("h-take2".into(), true, true);
        t.mark_prompt_sent("p1".into());
        assert!(matches!(
            t.on_event(
                &json!({"type": "turn_start", "prompt_id": "p2", "trigger": "prompt"}),
                now
            ),
            RunEventAction::HumanTakeover(_)
        ));

        // 3. Human-aborted turn_end (aborted=true, stop_reason=null) -> HumanTakeover.
        let mut t = RunTracker::new("h-take3".into(), true, true);
        t.mark_prompt_sent("p1".into());
        assert!(matches!(
            t.on_event(
                &json!({"type": "turn_end", "prompt_id": "p1", "aborted": true, "stop_reason": null, "error": null}),
                now
            ),
            RunEventAction::HumanTakeover(_)
        ));

        // 4. Guardrail-aborted turn_end (aborted=true, stop_reason="max_budget_usd") -> Completed (NOT takeover).
        let mut t = RunTracker::new("h-guard".into(), true, true);
        t.mark_prompt_sent("p1".into());
        let guard_ev = json!({"type": "turn_end", "prompt_id": "p1", "aborted": true, "stop_reason": "max_budget_usd", "error": null});
        assert_eq!(
            t.on_event(&guard_ev, now),
            RunEventAction::Completed(guard_ev)
        );
        assert!(!t.human_takeover);

        // 5. /btw, rewind, session_changed -> HumanTakeover.
        for ev in [
            json!({"type": "btw"}),
            json!({"type": "rewind"}),
            json!({"type": "session_changed", "session_id": "s2", "previous": "s1"}),
        ] {
            let mut t = RunTracker::new("h-ui".into(), true, true);
            assert!(
                matches!(t.on_event(&ev, now), RunEventAction::HumanTakeover(_)),
                "expected takeover for {ev}"
            );
        }

        // 6. Own answered request_end is NOT takeover, but externally answered request_end IS.
        let mut t = RunTracker::new("h-req".into(), true, false);
        assert_eq!(
            t.on_event(
                &json!({"type": "permission_request", "request_id": "toolu_a", "tool_name": "Bash"}),
                now
            ),
            RunEventAction::ApprovePermission("toolu_a".into())
        );
        assert_eq!(
            t.on_event(
                &json!({"type": "request_end", "request_id": "toolu_a"}),
                now
            ),
            RunEventAction::Continue
        );
        assert!(!t.human_takeover);

        let mut t = RunTracker::new("h-req2".into(), false, false);
        let _ = t.on_event(
            &json!({"type": "permission_request", "request_id": "toolu_b", "tool_name": "Bash"}),
            now,
        );
        assert!(matches!(
            t.on_event(
                &json!({"type": "request_end", "request_id": "toolu_b"}),
                now
            ),
            RunEventAction::HumanTakeover(_)
        ));
    }

    #[test]
    fn cleanup_error_reports_holder_id_and_forces_nonzero_exit() {
        let ce = cleanup_error("m9523c50cf1", "Pane 仍在运行");
        assert!(format!("{ce:#}").contains("m9523c50cf1"));
        assert!(format!("{ce:#}").contains("cleanup_failed"));

        // Run succeeded, cleanup failed -> overall Err with holder_id.
        let res = finalize_run_and_cleanup(Ok(()), Err(cleanup_error("h-dead", "kill failed")));
        let msg = format!("{:#}", res.unwrap_err());
        assert!(msg.contains("h-dead"), "{msg}");

        // Both run and cleanup failed -> error includes both messages and holder_id.
        let res = finalize_run_and_cleanup(
            Err(anyhow!("timeout: 运行超时")),
            Err(cleanup_error("h-leak", "still listed")),
        );
        let msg = format!("{:#}", res.unwrap_err());
        assert!(msg.contains("timeout") && msg.contains("h-leak"), "{msg}");
    }

    #[test]
    fn output_formatting_handles_text_structured_and_json_summary() {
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

        let summary = build_json_summary("h1", Some("s1"), &te, true);
        assert_eq!(summary["ok"], true);
        assert_eq!(summary["holder_id"], "h1");
        assert_eq!(summary["session_id"], "s1");
        assert_eq!(summary["structured_output"], json!({"answer": "42"}));
        assert!(summary.get("type").is_none());

        let bad_so = json!({
            "prompt_id": "p2",
            "last_text": "oops",
            "aborted": false,
            "error": null,
            "structured_output_error": "invalid schema"
        });
        assert!(
            turn_end_failure(&bad_so, true)
                .unwrap()
                .contains("invalid schema")
        );
        assert_eq!(build_json_summary("h1", None, &bad_so, true)["ok"], false);

        // Missing structured_output when expect_structured == true (e.g. guardrail stopped turn early):
        let missing_so = json!({
            "prompt_id": "p3",
            "last_text": "stopped early",
            "aborted": true,
            "stop_reason": "max_turns",
            "error": null
        });
        assert!(
            turn_end_failure(&missing_so, true)
                .unwrap()
                .contains("structured_output_error")
        );
        assert_eq!(
            build_json_summary("h1", Some("s1"), &missing_so, true)["ok"],
            false
        );
        assert!(turn_end_failure(&missing_so, false).is_none());
        assert_eq!(
            build_json_summary("h1", Some("s1"), &missing_so, false)["ok"],
            true
        );
    }
}
