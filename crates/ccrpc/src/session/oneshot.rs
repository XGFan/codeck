//! One-shot `ccrpc run` / `ccrpc query` subcommand (ADR-0007).
//!
//! Launches a hidden (by default) interactive Claude Code session inside a ToH clay Pane —
//! NEVER using `claude -p` / `--print` (ADR-0003) — sends a single prompt, optionally
//! auto-approves permissions and validates structured output, prints the result in `json`,
//! `stream-json`, or `text` format, and cleanly exits/closes the Pane unless `--keep-pane` is set.

use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde_json::{Value, json};

use crate::launch::{LaunchOptions, parse_shared_flag};
use crate::locate::Roots;
use crate::rpc::{Decision, Input, Out};
use crate::session::{Engine, State, TICK, TRUST_ADD_DIR_LAYOUT, TRUST_LAYOUT, guardrails};
use crate::{hook, toh};

/// Output format for `ccrpc run` / `ccrpc query`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputFormat {
    Json,
    StreamJson,
    Text,
}

impl OutputFormat {
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "json" => Ok(Self::Json),
            "stream-json" => Ok(Self::StreamJson),
            "text" => Ok(Self::Text),
            other => bail!("--output-format 只支持 json、stream-json 或 text，收到 {other}"),
        }
    }
}

/// Parsed options for `ccrpc run` / `ccrpc query`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOptions {
    pub launch: LaunchOptions,
    pub prompt: String,
    pub output_format: OutputFormat,
    pub auto_approve: bool,
    pub timeout: Option<Duration>,
    pub keep_pane: bool,
}

const RUN_USAGE: &str = "用法：ccrpc run|query [选项] <提示词 | - | --prompt-file FILE> [-- claude 参数…]
  默认在隐藏的 clay Pane 中运行交互式 Claude Code（绝不使用 claude -p）。
  --visible                     显示 clay Pane（默认隐藏）
  --keep-pane                   结束后保留 clay Pane（便于人工接管或调试）
  --output-format FMT           json（默认）| stream-json | text
  --auto-approve                自动同意工具权限请求
  --timeout SECS                超时秒数（超时后中止并退出）
  --prompt-file FILE            从文件读取提示词
  --json-schema JSON|@FILE      要求结构化 JSON 输出并做 JSON Schema 校验
  （同时支持 ccrpc new 的所有启动选项：--cwd/--model/--permission-mode/--effort/--max-turns/--max-budget-usd/--tool 等）";

impl RunOptions {
    pub fn parse(args: &[String]) -> Result<Self> {
        Self::parse_with_stdin(args, || {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .context("从 stdin 读提示词失败")?;
            Ok(buf)
        })
    }

    fn parse_with_stdin<F>(args: &[String], read_stdin: F) -> Result<Self>
    where
        F: FnOnce() -> Result<String>,
    {
        let (flag_args, extra) = match args.iter().position(|a| a == "--") {
            Some(i) => (&args[..i], &args[i + 1..]),
            None => (args, &[][..]),
        };
        let mut launch = LaunchOptions {
            hidden: true,
            ..LaunchOptions::default()
        };
        let mut output_format = OutputFormat::Json;
        let mut auto_approve = false;
        let mut timeout: Option<Duration> = None;
        let mut keep_pane = false;
        let mut prompt_file: Option<String> = None;
        let mut positional_prompt: Option<String> = None;
        let mut read_from_stdin = false;

        let mut it = flag_args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "-h" | "--help" => bail!("{RUN_USAGE}"),
                "--visible" => launch.hidden = false,
                "--keep-pane" => keep_pane = true,
                "--auto-approve" => auto_approve = true,
                "--output-format" => {
                    let v = it
                        .next()
                        .context("--output-format 需要 json / stream-json / text")?;
                    output_format = OutputFormat::parse(v)?;
                }
                "--timeout" => {
                    let raw = it.next().context("--timeout 需要秒数")?;
                    let secs: f64 = raw.parse().context("--timeout 必须是正数")?;
                    if !secs.is_finite() || secs <= 0.0 {
                        bail!("--timeout 必须是大于 0 的有限数字");
                    }
                    timeout = Some(Duration::from_secs_f64(secs));
                }
                "--prompt-file" => {
                    prompt_file = Some(it.next().context("--prompt-file 需要文件路径")?.clone());
                }
                "-" if positional_prompt.is_none() && prompt_file.is_none() => {
                    read_from_stdin = true;
                }
                _ => {
                    if parse_shared_flag(&mut launch, a, &mut it)? {
                        continue;
                    }
                    if !a.starts_with('-') && positional_prompt.is_none() && prompt_file.is_none() {
                        positional_prompt = Some(a.clone());
                    } else {
                        bail!("未知参数：{a}\n{RUN_USAGE}");
                    }
                }
            }
        }
        launch.extra_claude_args = extra.to_vec();
        launch.validate_no_print_mode()?;

        let prompt = if let Some(path) = prompt_file {
            std::fs::read_to_string(Path::new(&path))
                .with_context(|| format!("读不了提示词文件 {path}"))?
        } else if read_from_stdin {
            read_stdin()?
        } else if let Some(p) = positional_prompt {
            p
        } else {
            bail!("缺少提示词\n{RUN_USAGE}");
        };
        if prompt.trim().is_empty() {
            bail!("提示词不能为空");
        }

        Ok(Self {
            launch,
            prompt,
            output_format,
            auto_approve,
            timeout,
            keep_pane,
        })
    }
}

/// Typed summary object emitted by `ccrpc run --output-format json`.
#[derive(Debug, Clone, Serialize)]
pub struct RunSummary {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub ok: bool,
    pub session_id: Option<String>,
    pub holder_id: String,
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structured_output_error: Option<String>,
    pub stop_reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub usage: Value,
    pub api_cost: Option<f64>,
    pub duration_ms: Option<u64>,
}

/// Determines whether a one-shot run succeeded based on its stop reason and error fields.
pub(crate) fn is_run_ok(
    stop_reason: &str,
    error: Option<&str>,
    structured_output_error: Option<&str>,
) -> bool {
    error.is_none()
        && structured_output_error.is_none()
        && matches!(stop_reason, "end_turn" | "max_turns")
}

/// Picks the `"allow"` option id from a startup trust `choice` event (falling back to `"1"`).
fn trust_allow_option_id(ev: &Value) -> &str {
    ev["options"]
        .as_array()
        .and_then(|opts| {
            opts.iter()
                .find(|o| o["meaning"].as_str() == Some("allow"))
                .and_then(|o| o["id"].as_str())
        })
        .unwrap_or("1")
}

/// Formats the final run summary for `json` or `text` output modes.
pub fn format_summary(fmt: OutputFormat, summary: &RunSummary) -> Option<String> {
    match fmt {
        OutputFormat::Json => serde_json::to_string(summary).ok(),
        OutputFormat::StreamJson => None,
        OutputFormat::Text => {
            if let Some(so) = &summary.structured_output {
                serde_json::to_string_pretty(so).ok()
            } else {
                summary.text.clone()
            }
        }
    }
}

/// `Write` sink plugged into `Out` so `cmd_run` can observe Engine events in-process.
struct EventSink {
    buf: Vec<u8>,
    tx: Sender<Value>,
    stream_stdout: bool,
}

impl Write for EventSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line = self.buf.drain(..=pos).collect::<Vec<u8>>();
            if self.stream_stdout {
                let stdout = std::io::stdout();
                let mut out = stdout.lock();
                let _ = out.write_all(&line);
                let _ = out.flush();
            }
            if let Ok(s) = std::str::from_utf8(&line)
                && let Ok(v) = serde_json::from_str::<Value>(s.trim())
            {
                let _ = self.tx.send(v);
            }
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub fn cmd_run(roots: &Roots, args: &[String]) -> Result<()> {
    let opts = RunOptions::parse(args)?;
    if let Some(log) = &opts.launch.log {
        crate::log::open(log)?;
    }
    if !opts
        .launch
        .extra_claude_args
        .iter()
        .any(|a| a == "--plugin-dir")
        && !crate::plugin::enabled(roots)
    {
        bail!("ccrpc 插件未启用：先运行 ccrpc plugin install");
    }

    let wake = crate::wake::Wake::new();
    let mcp = if opts.launch.mcp_bridge
        || !opts.launch.tool_defs.is_empty()
        || opts.launch.json_schema.is_some()
    {
        Some(crate::mcp::McpBridgeServer::start(
            &hook::state_dir(),
            wake.clone(),
            opts.launch.tool_defs.clone(),
        )?)
    } else {
        None
    };

    let extra_mcp: Vec<String> = mcp
        .as_ref()
        .map(|m| vec![m.mcp_config_path().to_string_lossy().into_owned()])
        .unwrap_or_default();
    let claude_args = opts.launch.build_claude_args(&extra_mcp)?;

    let mut toh_args = Vec::new();
    if let Some(d) = &opts.launch.cwd {
        toh_args.extend(["--cwd".to_string(), d.clone()]);
    }
    toh_args.extend([
        "--size".to_string(),
        format!("{}x{}", opts.launch.size.0, opts.launch.size.1),
    ]);
    if opts.launch.hidden {
        toh_args.extend(["--window".to_string(), "hidden".to_string()]);
    }
    toh_args.push("--".into());
    toh_args.push("command".into());
    let mut env = Vec::new();
    if roots.claude_config != Roots::default_claude_config() {
        env.push(format!(
            "CLAUDE_CONFIG_DIR={}",
            roots.claude_config.display()
        ));
    }
    if let Some(d) = std::env::var_os("CCRPC_STATE_DIR").filter(|v| !v.is_empty()) {
        env.push(format!(
            "CCRPC_STATE_DIR={}",
            std::path::PathBuf::from(d).display()
        ));
    }
    if !env.is_empty() {
        toh_args.push("env".into());
        toh_args.extend(env);
    }
    toh_args.push("claude".into());
    toh_args.extend(claude_args);

    let pane = toh::new_pane(roots, &toh_args)?;
    let holder_id = pane.id.clone();

    let (tx, rx): (Sender<Value>, Receiver<Value>) = mpsc::channel();
    let sink = EventSink {
        buf: Vec::new(),
        tx,
        stream_stdout: opts.output_format == OutputFormat::StreamJson,
    };
    let mut e = Engine::open_with_wake(roots.clone(), &pane, Out::new(Box::new(sink)), wake)?;
    e.made_pane = true;
    e.guardrails = guardrails::Guardrails::new(opts.launch.max_turns, opts.launch.max_budget_usd);
    e.subscribed_hooks = opts.launch.subscribe_hooks.into_iter().collect();
    e.default_output_schema = opts.launch.json_schema.clone();
    e.mcp = mcp;

    let deadline = opts.timeout.map(|d| Instant::now() + d);
    let mut session_id: Option<String> = None;
    let mut ready = false;
    let mut fatal_msg: Option<String> = None;

    // 1. Settle, emit `ready`, and wait until the Session is actually idle with its input box ready.
    e.settle();
    if let Some(f) = e.fatal.take() {
        if !opts.keep_pane && !e.exited {
            let _ = e.exit(true, true);
        }
        bail!("{f}");
    }
    e.ready();

    while !(ready && matches!(e.state, State::Idle) && e.input_ready())
        && !e.exited
        && !e.launch_failed
        && fatal_msg.is_none()
    {
        if deadline.is_some_and(|dl| Instant::now() >= dl) {
            fatal_msg = Some("等待 Claude Code 启动超时".into());
            break;
        }
        let seen = e.wake.seen();
        e.tick();
        if let Some(f) = e.fatal.take() {
            fatal_msg = Some(f);
            break;
        }
        if e.launch_failed {
            let err = e.fail_launch();
            fatal_msg = Some(format!("{err:#}"));
            break;
        }
        while let Ok(ev) = rx.try_recv() {
            match ev["type"].as_str() {
                Some("ready") => {
                    if let Some(sid) = ev["session_id"].as_str() {
                        session_id = Some(sid.to_string());
                    }
                    ready = true;
                }
                Some("started") | Some("session_changed") => {
                    if let Some(sid) = ev["session_id"].as_str() {
                        session_id = Some(sid.to_string());
                    }
                }
                Some("choice") if opts.auto_approve => {
                    if matches!(
                        ev["layout"].as_str(),
                        Some(TRUST_LAYOUT | TRUST_ADD_DIR_LAYOUT)
                    ) && let Some(req_id) = ev["request_id"].as_str()
                    {
                        let opt_id = trust_allow_option_id(&ev);
                        let _ = e.answer_choice(req_id, opt_id);
                    }
                }
                Some("start_failed") | Some("fatal") => {
                    fatal_msg = Some(ev["message"].as_str().unwrap_or("启动失败").to_string());
                }
                _ => {}
            }
        }
        if !(ready && matches!(e.state, State::Idle) && e.input_ready())
            && !e.exited
            && !e.launch_failed
            && fatal_msg.is_none()
        {
            e.wake.wait(seen, TICK);
        }
    }

    if let Some(msg) = fatal_msg {
        if !opts.keep_pane && !e.exited && !e.launch_failed {
            let _ = e.exit(true, true);
        }
        bail!("{msg}");
    }
    if e.exited {
        bail!("Claude Code 在就绪前已退出");
    }

    // 2. Send the prompt.
    let input = Input::Text {
        text: opts.prompt.clone(),
        images: Vec::new(),
    };
    if let Err((code, msg)) = e.prompt_cmd(&input, None, false, None) {
        if !opts.keep_pane && !e.exited {
            let _ = e.exit(true, true);
        }
        bail!("发送提示词失败（{code}）：{msg}");
    }

    // 3. Drive until `turn_end` (or exit / timeout / fatal).
    let mut turn_end: Option<Value> = None;
    let mut timed_out = false;
    while turn_end.is_none() && !e.exited && fatal_msg.is_none() {
        if deadline.is_some_and(|dl| Instant::now() >= dl) {
            timed_out = true;
            let _ = e.abort();
            break;
        }
        let seen = e.wake.seen();
        e.tick();
        if let Some(f) = e.fatal.take() {
            fatal_msg = Some(f);
            break;
        }
        while let Ok(ev) = rx.try_recv() {
            match ev["type"].as_str() {
                Some("permission_request") if opts.auto_approve => {
                    if let Some(req_id) = ev["request_id"].as_str() {
                        let _ = e.answer_permission(req_id, &Decision::Allow, None, None, None);
                    }
                }
                Some("started") | Some("session_changed") => {
                    if let Some(sid) = ev["session_id"].as_str() {
                        session_id = Some(sid.to_string());
                    }
                }
                Some("turn_end") => {
                    turn_end = Some(ev);
                }
                Some("fatal") => {
                    fatal_msg = Some(ev["message"].as_str().unwrap_or("运行出错").to_string());
                }
                _ => {}
            }
        }
        if turn_end.is_none() && !e.exited && fatal_msg.is_none() {
            e.wake.wait(seen, TICK);
        }
    }

    // 4. Cleanly exit and close the hidden Pane unless `--keep-pane`.
    if !opts.keep_pane && !e.exited {
        let _ = e.exit(true, true);
    }

    // 5. Build and emit summary.
    let (
        text,
        structured_output,
        structured_output_error,
        stop_reason,
        error,
        usage,
        api_cost,
        duration_ms,
    ) = if let Some(te) = turn_end {
        (
            te["last_text"].as_str().map(str::to_string),
            te.get("structured_output")
                .filter(|v| !v.is_null())
                .cloned(),
            te["structured_output_error"].as_str().map(str::to_string),
            te["stop_reason"].as_str().unwrap_or("end_turn").to_string(),
            te["error"].as_str().map(str::to_string),
            te.get("usage").cloned().unwrap_or_else(|| json!({})),
            te["api_cost"].as_f64(),
            te["duration_ms"].as_u64(),
        )
    } else {
        (
            None,
            None,
            None,
            if timed_out {
                "timeout".to_string()
            } else {
                "error".to_string()
            },
            fatal_msg.or_else(|| {
                timed_out
                    .then(|| "执行超时".to_string())
                    .or_else(|| Some("Session 在本轮结束前退出".to_string()))
            }),
            json!({}),
            None,
            None,
        )
    };

    let ok = is_run_ok(
        &stop_reason,
        error.as_deref(),
        structured_output_error.as_deref(),
    );

    let summary = RunSummary {
        kind: "result",
        ok,
        session_id: session_id.or_else(|| e.session_id.clone()),
        holder_id,
        text,
        structured_output,
        structured_output_error,
        stop_reason,
        error: error.clone(),
        usage,
        api_cost,
        duration_ms,
    };

    if let Some(out_str) = format_summary(opts.output_format, &summary) {
        println!("{out_str}");
    }

    if !ok {
        let reason = error
            .or(summary.structured_output_error)
            .unwrap_or_else(|| format!("stop_reason={}", summary.stop_reason));
        bail!("{reason}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parses_run_options_defaults_and_overrides() {
        let opts = RunOptions::parse(&s(&[
            "--model",
            "sonnet",
            "--max-turns",
            "3",
            "--auto-approve",
            "--timeout",
            "30",
            "--output-format",
            "text",
            "--json-schema",
            r#"{"type":"object","properties":{"ok":{"type":"boolean"}}}"#,
            "say hello",
        ]))
        .unwrap();
        assert!(opts.launch.hidden, "run defaults to hidden clay Pane");
        assert_eq!(opts.launch.model.as_deref(), Some("sonnet"));
        assert_eq!(opts.launch.max_turns, Some(3));
        assert!(opts.launch.json_schema.is_some());
        assert!(opts.launch.mcp_bridge);
        assert!(opts.auto_approve);
        assert_eq!(opts.timeout, Some(Duration::from_secs(30)));
        assert_eq!(opts.output_format, OutputFormat::Text);
        assert_eq!(opts.prompt, "say hello");
    }

    #[test]
    fn run_visible_and_stdin_prompt() {
        let opts = RunOptions::parse_with_stdin(&s(&["--visible", "--keep-pane", "-"]), || {
            Ok("from stdin".into())
        })
        .unwrap();
        assert!(!opts.launch.hidden);
        assert!(opts.keep_pane);
        assert_eq!(opts.prompt, "from stdin");

        // Still rejects -p / --print (ADR-0003).
        assert!(RunOptions::parse(&s(&["hi", "--", "-p"])).is_err());
    }

    #[test]
    fn formats_summary_by_mode() {
        let summary = RunSummary {
            kind: "result",
            ok: true,
            session_id: Some("s1".into()),
            holder_id: "h1".into(),
            text: Some("hello".into()),
            structured_output: Some(json!({"answer": 42})),
            structured_output_error: None,
            stop_reason: "end_turn".into(),
            error: None,
            usage: json!({}),
            api_cost: Some(0.01),
            duration_ms: Some(1200),
        };
        let j: Value =
            serde_json::from_str(&format_summary(OutputFormat::Json, &summary).unwrap()).unwrap();
        assert_eq!(j["type"], "result");
        assert_eq!(j["structured_output"]["answer"], 42);
        assert!(format_summary(OutputFormat::StreamJson, &summary).is_none());
        let txt = format_summary(OutputFormat::Text, &summary).unwrap();
        assert!(txt.contains("\"answer\": 42"));
    }

    #[test]
    fn run_ok_logic_covers_stop_reasons_and_errors() {
        assert!(is_run_ok("end_turn", None, None));
        assert!(is_run_ok("max_turns", None, None));
        assert!(!is_run_ok("max_budget_usd", None, None));
        assert!(!is_run_ok("aborted", None, None));
        assert!(!is_run_ok("error", None, None));
        assert!(!is_run_ok("timeout", None, None));
        assert!(!is_run_ok("end_turn", Some("boom"), None));
        assert!(!is_run_ok("max_turns", None, Some("schema mismatch")));
    }

    #[test]
    fn trust_allow_option_id_picks_allow_or_defaults_to_1() {
        let ev = json!({
            "options": [
                {"id": "2", "label": "No", "meaning": "deny"},
                {"id": "1", "label": "Yes", "meaning": "allow"}
            ]
        });
        assert_eq!(trust_allow_option_id(&ev), "1");
        let custom = json!({
            "options": [
                {"id": "yes_opt", "label": "Trust", "meaning": "allow"}
            ]
        });
        assert_eq!(trust_allow_option_id(&custom), "yes_opt");
        assert_eq!(trust_allow_option_id(&json!({})), "1");
    }
}
