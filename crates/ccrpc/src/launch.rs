//! First-class launch options for `ccrpc new`: maps Claude Agent SDK-style configuration flags
//! cleanly to interactive `claude` CLI arguments (never `-p` / `--print`).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::rpc::RewindOption;
use crate::session::WORK_SIZE;

/// Effort levels accepted by `claude --effort` (`claude --help`).
pub const EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// Parsed launch configuration for `ccrpc new`.
#[derive(Debug, Clone, PartialEq)]
pub struct LaunchOptions {
    pub cwd: Option<String>,
    pub hidden: bool,
    pub size: (u16, u16),
    pub log: Option<PathBuf>,
    // Fork options (`ccrpc new`)
    pub fork: Option<String>,
    pub fork_at: Option<String>,
    pub fork_restore: Option<RewindOption>,
    pub fork_title: Option<String>,
    // System prompt control
    pub system_prompt: Option<String>,
    pub append_system_prompt: Option<String>,
    pub system_prompt_file: Option<String>,
    pub append_system_prompt_file: Option<String>,
    // Tool access control
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    pub tools: Vec<String>,
    // Model, behavior & directories
    pub model: Option<String>,
    pub fallback_model: Option<String>,
    pub permission_mode: Option<String>,
    pub effort: Option<String>,
    pub add_dirs: Vec<String>,
    // MCP & settings isolation
    pub mcp_configs: Vec<String>,
    pub strict_mcp_config: bool,
    pub setting_sources: Option<String>,
    // Custom subagents (`--agents`)
    pub agents: Option<String>,
    // ccrpc-enforced guardrails (never forwarded to `claude`, never `-p`)
    pub max_turns: Option<u64>,
    pub max_budget_usd: Option<f64>,
    // Opt-in hook subscriptions (`--subscribe-hooks`)
    pub subscribe_hooks: Vec<crate::hook::HookSub>,
    // Opt-in MCP bridge & initial custom tools (`--mcp-bridge`, `--tool`, `--tool-file`)
    pub mcp_bridge: bool,
    pub custom_tools: Vec<crate::mcp::ToolDef>,
    // Opt-in structured output JSON Schema (`--output-schema` / `--json-schema`)
    pub output_schema: Option<crate::structured::CompiledSchema>,
    // Extra passthrough arguments after `--`
    pub extra_claude_args: Vec<String>,
}

impl Default for LaunchOptions {
    fn default() -> Self {
        Self {
            cwd: None,
            hidden: false,
            size: WORK_SIZE,
            log: None,
            fork: None,
            fork_at: None,
            fork_restore: None,
            fork_title: None,
            system_prompt: None,
            append_system_prompt: None,
            system_prompt_file: None,
            append_system_prompt_file: None,
            allowed_tools: Vec::new(),
            disallowed_tools: Vec::new(),
            tools: Vec::new(),
            model: None,
            fallback_model: None,
            permission_mode: None,
            effort: None,
            add_dirs: Vec::new(),
            mcp_configs: Vec::new(),
            strict_mcp_config: false,
            setting_sources: None,
            agents: None,
            max_turns: None,
            max_budget_usd: None,
            subscribe_hooks: Vec::new(),
            mcp_bridge: false,
            custom_tools: Vec::new(),
            output_schema: None,
            extra_claude_args: Vec::new(),
        }
    }
}

/// Parses `COLSxROWS`.
pub fn parse_size(s: &str) -> Result<(u16, u16)> {
    let (c, r) = s
        .split_once('x')
        .context("--size 的格式是 COLSxROWS，如 120x40")?;
    let (c, r): (u16, u16) = (
        c.parse().context("--size 的列数不对")?,
        r.parse().context("--size 的行数不对")?,
    );
    if c < 40 || r < 10 || c > 1000 || r > 500 {
        bail!("--size 须在 40x10 到 1000x500 之间");
    }
    Ok((c, r))
}

/// Normalizes ccrpc / Agent SDK permission mode names to Claude Code's `--permission-mode` value.
pub fn normalize_permission_mode(raw: &str) -> Result<String> {
    match raw {
        "manual" | "default" => Ok("default".into()),
        "accept_edits" | "acceptEdits" => Ok("acceptEdits".into()),
        "plan" => Ok("plan".into()),
        "auto" => Ok("auto".into()),
        "bypass" | "bypassPermissions" => Ok("bypassPermissions".into()),
        "dont_ask" | "dontAsk" => Ok("dontAsk".into()),
        other => bail!(
            "--permission-mode 不支持 {other}（可选 manual/default、accept_edits/acceptEdits、plan、auto、bypass/bypassPermissions、dont_ask/dontAsk）"
        ),
    }
}

/// Validates `--effort` against the levels listed by `claude --help`.
pub fn validate_effort(raw: &str) -> Result<String> {
    if EFFORT_LEVELS.contains(&raw) {
        Ok(raw.to_string())
    } else {
        bail!("--effort 不支持 {raw}（可选 {}）", EFFORT_LEVELS.join("、"))
    }
}

/// Parses an inline JSON object or `@path/to/file.json` into a compact JSON string.
pub fn resolve_json_object_arg(flag: &str, raw: &str) -> Result<String> {
    let text = if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(Path::new(path))
            .with_context(|| format!("{flag} 读不了文件 {path}"))?
    } else {
        raw.to_string()
    };
    let val: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("{flag} 不是合法的 JSON"))?;
    if !val.is_object() {
        bail!("{flag} 必须是 JSON 对象");
    }
    Ok(val.to_string())
}

/// Parses a single launch option from `it`. Returns `Ok(true)` if `flag` was consumed,
/// `Ok(false)` if `flag` is not recognized.
pub fn parse_shared_flag<'a>(
    opts: &mut LaunchOptions,
    flag: &str,
    it: &mut impl Iterator<Item = &'a String>,
) -> Result<bool> {
    match flag {
        "--cwd" => opts.cwd = Some(it.next().context("--cwd 需要目录")?.clone()),
        "--hidden" => opts.hidden = true,
        "--log" => opts.log = Some(PathBuf::from(it.next().context("--log 需要文件")?)),
        "--size" => opts.size = parse_size(it.next().context("--size 需要 COLSxROWS")?)?,
        "--fork" => opts.fork = Some(it.next().context("--fork 需要 sessionId")?.clone()),
        "--fork-at" => opts.fork_at = Some(it.next().context("--fork-at 需要 uuid")?.clone()),
        "--fork-restore" => {
            opts.fork_restore = Some(match it.next().map(String::as_str) {
                Some("conversation") => RewindOption::Conversation,
                Some("both") => RewindOption::Both,
                _ => bail!("--fork-restore 只能是 conversation 或 both"),
            });
        }
        "--fork-title" => {
            opts.fork_title = Some(it.next().context("--fork-title 需要标题")?.clone());
        }
        "--system-prompt" => {
            opts.system_prompt = Some(it.next().context("--system-prompt 需要文本")?.clone());
        }
        "--append-system-prompt" => {
            opts.append_system_prompt = Some(
                it.next()
                    .context("--append-system-prompt 需要文本")?
                    .clone(),
            );
        }
        "--system-prompt-file" => {
            opts.system_prompt_file = Some(
                it.next()
                    .context("--system-prompt-file 需要文件路径")?
                    .clone(),
            );
        }
        "--append-system-prompt-file" => {
            opts.append_system_prompt_file = Some(
                it.next()
                    .context("--append-system-prompt-file 需要文件路径")?
                    .clone(),
            );
        }
        "--allowed-tools" | "--allowedTools" => {
            let v = it.next().context("--allowed-tools 需要工具列表")?;
            opts.allowed_tools.push(v.clone());
        }
        "--disallowed-tools" | "--disallowedTools" => {
            let v = it.next().context("--disallowed-tools 需要工具列表")?;
            opts.disallowed_tools.push(v.clone());
        }
        "--tools" => {
            let v = it.next().context("--tools 需要工具列表")?;
            opts.tools.push(v.clone());
        }
        "--model" => opts.model = Some(it.next().context("--model 需要模型名")?.clone()),
        "--fallback-model" => {
            opts.fallback_model = Some(it.next().context("--fallback-model 需要模型名")?.clone());
        }
        "--permission-mode" => {
            let v = it.next().context("--permission-mode 需要模式名")?;
            opts.permission_mode = Some(normalize_permission_mode(v)?);
        }
        "--effort" => {
            let v = it.next().context("--effort 需要等级")?;
            opts.effort = Some(validate_effort(v)?);
        }
        "--add-dir" => {
            opts.add_dirs
                .push(it.next().context("--add-dir 需要目录")?.clone());
        }
        "--mcp-config" => {
            opts.mcp_configs
                .push(it.next().context("--mcp-config 需要文件或 JSON")?.clone());
        }
        "--strict-mcp-config" => opts.strict_mcp_config = true,
        "--setting-sources" => {
            opts.setting_sources =
                Some(it.next().context("--setting-sources 需要来源列表")?.clone());
        }
        "--agents" => {
            let raw = it.next().context("--agents 需要 JSON 或 @文件")?;
            opts.agents = Some(resolve_json_object_arg("--agents", raw)?);
        }
        "--max-turns" => {
            let raw = it.next().context("--max-turns 需要正整数")?;
            let n: u64 = raw.parse().context("--max-turns 必须是正整数")?;
            if n == 0 {
                bail!("--max-turns 必须是正整数");
            }
            opts.max_turns = Some(n);
        }
        "--max-budget-usd" => {
            let raw = it.next().context("--max-budget-usd 需要正数")?;
            let usd: f64 = raw.parse().context("--max-budget-usd 必须是正数")?;
            if !usd.is_finite() || usd <= 0.0 {
                bail!("--max-budget-usd 必须是正数");
            }
            opts.max_budget_usd = Some(usd);
        }
        "--subscribe-hooks" => {
            let raw = it.next().context("--subscribe-hooks 需要事件列表")?;
            parse_subscribe_hooks_arg(raw, &mut opts.subscribe_hooks)?;
        }
        "--mcp-bridge" => opts.mcp_bridge = true,
        "--tool" => {
            let raw = it.next().context("--tool 需要工具定义 JSON 或 @文件")?;
            let text = if let Some(path) = raw.strip_prefix('@') {
                std::fs::read_to_string(Path::new(path))
                    .with_context(|| format!("--tool 读不了文件 {path}"))?
            } else {
                raw.clone()
            };
            merge_custom_tools(
                &mut opts.custom_tools,
                crate::mcp::parse_tools_json(&text, "--tool")?,
            );
            opts.mcp_bridge = true;
        }
        "--tool-file" => {
            let path = it.next().context("--tool-file 需要 JSON 文件路径")?;
            let text = std::fs::read_to_string(Path::new(path))
                .with_context(|| format!("--tool-file 读不了文件 {path}"))?;
            merge_custom_tools(
                &mut opts.custom_tools,
                crate::mcp::parse_tools_json(&text, "--tool-file")?,
            );
            opts.mcp_bridge = true;
        }
        "--output-schema" | "--json-schema" => {
            let raw = it
                .next()
                .with_context(|| format!("{flag} 需要 JSON Schema 或 @文件"))?;
            let compiled = crate::structured::CompiledSchema::parse_arg(flag, raw)
                .map_err(anyhow::Error::msg)?;
            opts.output_schema = Some(compiled);
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Parses a comma-separated `--subscribe-hooks` argument (`Event[:observe|:intercept]`).
pub fn parse_subscribe_hooks_arg(raw: &str, out: &mut Vec<crate::hook::HookSub>) -> Result<()> {
    let mut added = 0;
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let (event, mode) = match part.split_once(':') {
            Some((e, m)) => (e.trim(), Some(m.trim())),
            None => (part, None),
        };
        if event == "PermissionRequest" {
            bail!(
                "--subscribe-hooks 不支持 PermissionRequest（请用 permission_request / answer_permission）"
            );
        }
        if !crate::hook::is_subscribable_hook(event) {
            bail!("--subscribe-hooks 不支持事件 {event}");
        }
        let interceptable = crate::hook::is_interceptable_hook(event);
        let blocking = match mode {
            None => interceptable,
            Some("observe") => false,
            Some("intercept") if interceptable => true,
            Some("intercept") => {
                bail!("--subscribe-hooks 的事件 {event} 只支持 observe，不支持 intercept")
            }
            Some(other) => {
                bail!("--subscribe-hooks 的模式只能是 observe 或 intercept，收到 {other}")
            }
        };
        let sub = crate::hook::HookSub {
            event: event.to_string(),
            blocking,
            matcher: None,
        };
        if let Some(existing) = out
            .iter_mut()
            .find(|s| s.event == sub.event && s.matcher == sub.matcher)
        {
            existing.blocking = sub.blocking;
        } else {
            out.push(sub);
        }
        added += 1;
    }
    if added == 0 {
        bail!("--subscribe-hooks 不能为空");
    }
    Ok(())
}

impl LaunchOptions {
    /// Parses `ccrpc new` arguments.
    pub fn parse_new(args: &[String]) -> Result<Self> {
        let (flag_args, extra) = match args.iter().position(|a| a == "--") {
            Some(i) => (&args[..i], &args[i + 1..]),
            None => (args, &[][..]),
        };
        let mut opts = LaunchOptions::default();
        let mut it = flag_args.iter();
        while let Some(a) = it.next() {
            if !parse_shared_flag(&mut opts, a, &mut it)? {
                bail!("new：不认识的参数 {a}；claude 的参数放在 -- 之后");
            }
        }
        opts.extra_claude_args = extra.to_vec();
        opts.validate_no_print_mode()?;
        Ok(opts)
    }

    /// Hard constraint (ADR-0003): ccrpc NEVER runs `claude -p` / `--print`.
    pub fn validate_no_print_mode(&self) -> Result<()> {
        if self
            .extra_claude_args
            .iter()
            .any(|a| a == "-p" || a == "--print")
        {
            bail!(
                "ccrpc 始终驱动 clay Pane 里的交互式 Claude Code，不支持 -p / --print（ADR-0003）"
            );
        }
        Ok(())
    }

    /// Whether the opt-in MCP bridge should be started for this session (custom tools or
    /// structured output).
    pub fn mcp_bridge_enabled(&self) -> bool {
        self.mcp_bridge || !self.custom_tools.is_empty() || self.output_schema.is_some()
    }

    /// Builds the interactive `claude` CLI argument list, optionally appending the private
    /// bridge `--mcp-config` path without dropping or overwriting user `--mcp-config` entries
    /// (including when `--strict-mcp-config` is passed).
    pub fn build_claude_args_with_bridge(
        &self,
        bridge_mcp_config: Option<&Path>,
    ) -> Result<Vec<String>> {
        self.validate_no_print_mode()?;
        // First: after `--add-dir`, `--tools` and the like, which take any number of values, a prompt among
        // these would be read as one more value.
        let mut out = self.extra_claude_args.clone();
        if let Some(m) = &self.model {
            out.extend(["--model".into(), m.clone()]);
        }
        if let Some(fm) = &self.fallback_model {
            out.extend(["--fallback-model".into(), fm.clone()]);
        }
        if let Some(pm) = &self.permission_mode {
            out.extend(["--permission-mode".into(), pm.clone()]);
        }
        if let Some(e) = &self.effort {
            out.extend(["--effort".into(), e.clone()]);
        }
        if let Some(sp) = &self.system_prompt {
            out.extend(["--system-prompt".into(), sp.clone()]);
        }
        if let Some(asp) = &self.append_system_prompt {
            out.extend(["--append-system-prompt".into(), asp.clone()]);
        }
        if let Some(spf) = &self.system_prompt_file {
            out.extend(["--system-prompt-file".into(), spf.clone()]);
        }
        if let Some(aspf) = &self.append_system_prompt_file {
            out.extend(["--append-system-prompt-file".into(), aspf.clone()]);
        }
        let mut allowed_tools = self.allowed_tools.clone();
        if self.output_schema.is_some()
            && !self
                .disallowed_tools
                .iter()
                .flat_map(|s| s.split(','))
                .any(|t| t.trim() == crate::mcp::STRUCTURED_OUTPUT_MCP_TOOL)
            && !allowed_tools
                .iter()
                .flat_map(|s| s.split(','))
                .any(|t| t.trim() == crate::mcp::STRUCTURED_OUTPUT_MCP_TOOL)
        {
            allowed_tools.push(crate::mcp::STRUCTURED_OUTPUT_MCP_TOOL.into());
        }
        if !allowed_tools.is_empty() {
            out.push("--allowedTools".into());
            out.push(allowed_tools.join(","));
        }
        if !self.disallowed_tools.is_empty() {
            out.push("--disallowedTools".into());
            out.push(self.disallowed_tools.join(","));
        }
        if !self.tools.is_empty() {
            out.push("--tools".into());
            out.push(self.tools.join(","));
        }
        for d in &self.add_dirs {
            out.extend(["--add-dir".into(), d.clone()]);
        }
        for cfg in &self.mcp_configs {
            out.extend(["--mcp-config".into(), cfg.clone()]);
        }
        if let Some(bridge) = bridge_mcp_config {
            out.extend(["--mcp-config".into(), bridge.display().to_string()]);
        }
        if self.strict_mcp_config {
            out.push("--strict-mcp-config".into());
        }
        if let Some(ss) = &self.setting_sources {
            out.extend(["--setting-sources".into(), ss.clone()]);
        }
        if let Some(agents) = &self.agents {
            out.extend(["--agents".into(), agents.clone()]);
        }
        Ok(out)
    }
}

/// Output format for `ccrpc run`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    #[default]
    Text,
    Json,
    StreamJson,
}

impl OutputFormat {
    pub fn parse(raw: &str) -> Result<Self> {
        match raw {
            "text" => Ok(Self::Text),
            "json" => Ok(Self::Json),
            "stream-json" => Ok(Self::StreamJson),
            other => bail!("--output-format 不支持 {other}（可选 text、json、stream-json）"),
        }
    }
}

/// Parsed options for `ccrpc run`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunOptions {
    pub launch: LaunchOptions,
    /// Prompt text (`"-"` means read from stdin).
    pub prompt: String,
    /// Auto-approve tool `permission_request` events ONLY (never directory-trust dialogs).
    pub auto_approve: bool,
    /// Auto-approve startup directory-trust dialogs (`trust_folder` / `trust_add_dir`).
    pub trust_dir: bool,
    /// Overall run timeout starting from pane creation.
    pub timeout: Option<Duration>,
    pub output_format: OutputFormat,
    /// Keep the Pane open on normal completion (default: close it).
    pub keep_pane: bool,
}

impl RunOptions {
    /// Parses `ccrpc run` arguments, reusing [`parse_shared_flag`] for launch options and
    /// rejecting interactive-only options (`--tool`, `--tool-file`, `--mcp-bridge`,
    /// `--subscribe-hooks`, `--fork*`).
    pub fn parse_run(args: &[String]) -> Result<Self> {
        let (flag_args, extra) = match args.iter().position(|a| a == "--") {
            Some(i) => (&args[..i], &args[i + 1..]),
            None => (args, &[][..]),
        };
        let mut launch = LaunchOptions::default();
        let mut prompt: Option<String> = None;
        let mut auto_approve = false;
        let mut trust_dir = false;
        let mut timeout = None;
        let mut output_format = OutputFormat::Text;
        let mut keep_pane = false;

        let mut it = flag_args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--tool" | "--tool-file" | "--mcp-bridge" | "--subscribe-hooks" => {
                    bail!(
                        "run：不支持 {a}（ccrpc run 没有交互式 RPC 调用方来回复 tool_call_request 或 hook_event）"
                    );
                }
                "--fork" | "--fork-at" | "--fork-restore" | "--fork-title" => {
                    bail!("run：不支持 {a}（请使用 ccrpc new {a}）");
                }
                "--auto-approve" => auto_approve = true,
                "--trust-dir" => trust_dir = true,
                "--keep-pane" => keep_pane = true,
                "--timeout" => {
                    let raw = it.next().context("--timeout 需要秒数（正数）")?;
                    let secs: f64 = raw.parse().context("--timeout 必须是正数（秒）")?;
                    if !secs.is_finite() || secs <= 0.0 || secs > 86_400.0 * 365.0 {
                        bail!("--timeout 必须是正数（秒）");
                    }
                    timeout = Some(Duration::from_secs_f64(secs));
                }
                "--output-format" => {
                    let raw = it.next().context("--output-format 需要格式名")?;
                    output_format = OutputFormat::parse(raw)?;
                }
                "--prompt" => {
                    if prompt.is_some() {
                        bail!("run：只能指定一条提示词");
                    }
                    prompt = Some(it.next().context("--prompt 需要提示词")?.clone());
                }
                _ => {
                    if parse_shared_flag(&mut launch, a, &mut it)? {
                        continue;
                    }
                    if a == "-" || !a.starts_with('-') {
                        if prompt.is_some() {
                            bail!("run：多余的参数 {a}；claude 的参数放在 -- 之后");
                        }
                        prompt = Some(a.clone());
                    } else {
                        bail!("run：不认识的参数 {a}；claude 的参数放在 -- 之后");
                    }
                }
            }
        }
        if let Some(first) = extra.first()
            && !first.starts_with('-')
        {
            bail!("run：-- 后面只能放 claude 选项（不能放提示词 {first:?}），提示词请放在 -- 之前");
        }
        launch.extra_claude_args = extra.to_vec();
        launch.validate_no_print_mode()?;
        let prompt = prompt.context("run：缺少提示词（用法：ccrpc run [选项] <提示词 | ->）")?;
        Ok(Self {
            launch,
            prompt,
            auto_approve,
            trust_dir,
            timeout,
            output_format,
            keep_pane,
        })
    }
}

fn merge_custom_tools(out: &mut Vec<crate::mcp::ToolDef>, incoming: Vec<crate::mcp::ToolDef>) {
    for tool in incoming {
        if let Some(existing) = out.iter_mut().find(|t| t.name == tool.name) {
            *existing = tool;
        } else {
            out.push(tool);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parses_launch_options_and_builds_claude_args() {
        let opts = LaunchOptions::parse_new(&s(&[
            "--cwd",
            "/tmp/proj",
            "--hidden",
            "--size",
            "140x45",
            "--system-prompt",
            "You are concise.",
            "--append-system-prompt",
            "Always cite paths.",
            "--system-prompt-file",
            "/tmp/sys.txt",
            "--append-system-prompt-file",
            "/tmp/append.txt",
            "--allowed-tools",
            "Read,Grep",
            "--allowed-tools",
            "Bash(cargo test:*)",
            "--disallowed-tools",
            "WebFetch",
            "--tools",
            "Read,Edit,Bash",
            "--model",
            "claude-sonnet-4-6",
            "--fallback-model",
            "claude-haiku-4-5",
            "--permission-mode",
            "accept_edits",
            "--effort",
            "high",
            "--add-dir",
            "/tmp/extra1",
            "--add-dir",
            "/tmp/extra2",
            "--mcp-config",
            "/tmp/mcp.json",
            "--strict-mcp-config",
            "--setting-sources",
            "project,local",
            "--agents",
            r#"{"reviewer":{"description":"Reviews code","prompt":"Check bugs"}}"#,
            "--",
            "修一下测试",
        ]))
        .unwrap();

        assert_eq!(opts.cwd.as_deref(), Some("/tmp/proj"));
        assert!(opts.hidden);
        assert_eq!(opts.size, (140, 45));

        let claude = opts.build_claude_args_with_bridge(None).unwrap();
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--model", "claude-sonnet-4-6"])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--fallback-model", "claude-haiku-4-5"])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--permission-mode", "acceptEdits"])
        );
        assert!(claude.windows(2).any(|w| w == ["--effort", "high"]));
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--system-prompt", "You are concise."])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--append-system-prompt", "Always cite paths."])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--system-prompt-file", "/tmp/sys.txt"])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--append-system-prompt-file", "/tmp/append.txt"])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--allowedTools", "Read,Grep,Bash(cargo test:*)"])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--disallowedTools", "WebFetch"])
        );
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--tools", "Read,Edit,Bash"])
        );
        assert!(claude.windows(2).any(|w| w == ["--add-dir", "/tmp/extra1"]));
        assert!(claude.windows(2).any(|w| w == ["--add-dir", "/tmp/extra2"]));
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--mcp-config", "/tmp/mcp.json"])
        );
        assert!(claude.contains(&"--strict-mcp-config".to_string()));
        assert!(
            claude
                .windows(2)
                .any(|w| w == ["--setting-sources", "project,local"])
        );
        assert!(claude.contains(&"--agents".to_string()));
        assert_eq!(claude.first().map(String::as_str), Some("修一下测试"));
        assert!(!claude.iter().any(|a| a == "-p" || a == "--print"));
    }

    #[test]
    fn validates_effort_against_claude_help_levels() {
        for level in ["low", "medium", "high", "xhigh", "max"] {
            let opts = LaunchOptions::parse_new(&s(&["--effort", level])).unwrap();
            assert_eq!(opts.effort.as_deref(), Some(level));
        }
        for bad in ["", "auto", "bogus", "HIGH", "123", "ultra"] {
            assert!(
                LaunchOptions::parse_new(&s(&["--effort", bad])).is_err(),
                "expected --effort {bad:?} to fail"
            );
        }
    }

    #[test]
    fn rejects_print_mode_and_invalid_options() {
        assert!(LaunchOptions::parse_new(&s(&["--", "-p", "hi"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--", "--print"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--permission-mode", "bogus"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--agents", "[1,2]"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--unknown-flag"])).is_err());
    }

    #[test]
    fn disables_builtin_tools_with_empty_tools_flag() {
        let opts = LaunchOptions::parse_new(&s(&["--tools", ""])).unwrap();
        let claude = opts.build_claude_args_with_bridge(None).unwrap();
        assert_eq!(claude, vec!["--tools", ""]);
    }

    #[test]
    fn loads_agents_from_at_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("agents.json");
        std::fs::write(&file, r#"{"helper":{"description":"d","prompt":"p"}}"#).unwrap();
        let arg = format!("@{}", file.display());
        let opts = LaunchOptions::parse_new(&s(&["--agents", &arg])).unwrap();
        let parsed: serde_json::Value =
            serde_json::from_str(opts.agents.as_deref().unwrap()).unwrap();
        assert_eq!(parsed["helper"]["description"], "d");
    }

    #[test]
    fn parses_guardrail_flags_without_forwarding_to_claude() {
        let opts = LaunchOptions::parse_new(&s(&["--max-turns", "3", "--max-budget-usd", "0.25"]))
            .unwrap();
        assert_eq!(opts.max_turns, Some(3));
        assert_eq!(opts.max_budget_usd, Some(0.25));
        let claude = opts.build_claude_args_with_bridge(None).unwrap();
        assert!(
            claude.is_empty(),
            "guardrails must stay in ccrpc: {claude:?}"
        );

        for bad in [
            &["--max-turns", "0"][..],
            &["--max-turns", "-1"][..],
            &["--max-turns", "abc"][..],
            &["--max-budget-usd", "0"][..],
            &["--max-budget-usd", "-0.1"][..],
            &["--max-budget-usd", "NaN"][..],
            &["--max-budget-usd", "inf"][..],
        ] {
            assert!(
                LaunchOptions::parse_new(&s(bad)).is_err(),
                "expected {bad:?} to fail"
            );
        }
    }

    #[test]
    fn parses_subscribe_hooks_flag_without_forwarding_to_claude() {
        let opts = LaunchOptions::parse_new(&s(&[
            "--subscribe-hooks",
            "PreToolUse:intercept,Stop:observe,Notification",
        ]))
        .unwrap();
        assert_eq!(
            opts.subscribe_hooks,
            vec![
                crate::hook::HookSub {
                    event: "PreToolUse".into(),
                    blocking: true,
                    matcher: None,
                },
                crate::hook::HookSub {
                    event: "Stop".into(),
                    blocking: false,
                    matcher: None,
                },
                crate::hook::HookSub {
                    event: "Notification".into(),
                    blocking: false,
                    matcher: None,
                },
            ]
        );
        assert!(opts.build_claude_args_with_bridge(None).unwrap().is_empty());

        for bad in [
            &["--subscribe-hooks", ""][..],
            &["--subscribe-hooks", "UnknownEvent"][..],
            &["--subscribe-hooks", "PermissionRequest:intercept"][..],
            &["--subscribe-hooks", "Notification:intercept"][..],
            &["--subscribe-hooks", "Stop:badmode"][..],
        ] {
            assert!(
                LaunchOptions::parse_new(&s(bad)).is_err(),
                "expected {bad:?} to fail"
            );
        }
    }

    #[test]
    fn parses_custom_tool_flags_and_coexists_with_user_mcp_config_and_strict() {
        let dir = tempfile::tempdir().unwrap();
        let tool_file = dir.path().join("tools.json");
        std::fs::write(
            &tool_file,
            r#"[{"name":"lookup","description":"Look up","input_schema":{"type":"object","properties":{"k":{"type":"string"}}}}]"#,
        )
        .unwrap();

        // Default: zero overhead, bridge disabled.
        let plain = LaunchOptions::parse_new(&s(&[])).unwrap();
        assert!(!plain.mcp_bridge_enabled());
        assert!(
            plain
                .build_claude_args_with_bridge(None)
                .unwrap()
                .is_empty()
        );

        // --mcp-bridge alone enables bridge with no initial tools.
        let empty_bridge = LaunchOptions::parse_new(&s(&["--mcp-bridge"])).unwrap();
        assert!(empty_bridge.mcp_bridge_enabled());
        assert!(empty_bridge.custom_tools.is_empty());

        // --tool + --tool-file + user --mcp-config + --strict-mcp-config
        let opts = LaunchOptions::parse_new(&s(&[
            "--tool",
            r#"{"name":"ping_tool","description":"Ping"}"#,
            "--tool-file",
            tool_file.to_str().unwrap(),
            "--mcp-config",
            "/tmp/user-a.json",
            "--mcp-config",
            "/tmp/user-b.json",
            "--strict-mcp-config",
        ]))
        .unwrap();
        assert!(opts.mcp_bridge_enabled());
        assert_eq!(opts.custom_tools.len(), 2);
        assert_eq!(opts.custom_tools[0].name, "ping_tool");
        assert_eq!(opts.custom_tools[1].name, "lookup");

        let bridge_cfg = Path::new("/tmp/state/s/mcp.123.0.json");
        let args = opts
            .build_claude_args_with_bridge(Some(bridge_cfg))
            .unwrap();
        let mcp_cfgs: Vec<&str> = args
            .windows(2)
            .filter_map(|w| (w[0] == "--mcp-config").then_some(w[1].as_str()))
            .collect();
        assert_eq!(
            mcp_cfgs,
            vec![
                "/tmp/user-a.json",
                "/tmp/user-b.json",
                "/tmp/state/s/mcp.123.0.json"
            ]
        );
        assert!(args.contains(&"--strict-mcp-config".to_string()));

        // Coexistence when user passes --mcp-config and --strict-mcp-config after `--`.
        let passthrough = LaunchOptions::parse_new(&s(&[
            "--mcp-bridge",
            "--",
            "--mcp-config",
            "/tmp/extra.json",
            "--strict-mcp-config",
        ]))
        .unwrap();
        let args2 = passthrough
            .build_claude_args_with_bridge(Some(bridge_cfg))
            .unwrap();
        let mcp_cfgs2: Vec<&str> = args2
            .windows(2)
            .filter_map(|w| (w[0] == "--mcp-config").then_some(w[1].as_str()))
            .collect();
        assert_eq!(
            mcp_cfgs2,
            vec!["/tmp/extra.json", "/tmp/state/s/mcp.123.0.json"]
        );
        assert!(args2.contains(&"--strict-mcp-config".to_string()));

        // Invalid tool definitions fail cleanly.
        for bad in [
            &["--tool", "not-json"][..],
            &["--tool", r#"{"name":""}"#][..],
            &["--tool", r#"{"name":"bad name"}"#][..],
            &["--tool", r#"{"name":"t","input_schema":123}"#][..],
            &["--tool", "[]"][..],
        ] {
            assert!(
                LaunchOptions::parse_new(&s(bad)).is_err(),
                "expected {bad:?} to fail"
            );
        }
    }

    #[test]
    fn parses_output_schema_flag_coexists_with_tools_and_keeps_default_zero_overhead() {
        // Default: zero overhead (no bridge, no --allowedTools, no --mcp-config).
        let plain = LaunchOptions::parse_new(&s(&[])).unwrap();
        assert!(plain.output_schema.is_none());
        assert!(!plain.mcp_bridge_enabled());
        assert!(
            plain
                .build_claude_args_with_bridge(None)
                .unwrap()
                .is_empty()
        );

        // --output-schema enables MCP bridge and auto-allows mcp__ccrpc__structured_output.
        let opts = LaunchOptions::parse_new(&s(&[
            "--output-schema",
            r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}"#,
            "--tool",
            r#"{"name":"lookup","description":"Look up"}"#,
            "--allowed-tools",
            "Read",
        ]))
        .unwrap();
        assert!(opts.output_schema.is_some());
        assert!(opts.mcp_bridge_enabled());
        assert_eq!(opts.custom_tools.len(), 1);
        let bridge_cfg = Path::new("/tmp/state/s/mcp.1.0.json");
        let args = opts
            .build_claude_args_with_bridge(Some(bridge_cfg))
            .unwrap();
        assert!(
            args.windows(2).any(|w| {
                w[0] == "--allowedTools" && w[1] == "Read,mcp__ccrpc__structured_output"
            })
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["--mcp-config", "/tmp/state/s/mcp.1.0.json"])
        );

        // --json-schema alias with @file works.
        let dir = tempfile::tempdir().unwrap();
        let schema_file = dir.path().join("out.json");
        std::fs::write(&schema_file, r#"{"type":"object","properties":{}}"#).unwrap();
        let at_arg = format!("@{}", schema_file.display());
        let alias = LaunchOptions::parse_new(&s(&["--json-schema", &at_arg])).unwrap();
        assert!(alias.output_schema.is_some());

        // Invalid schemas, non-object roots, external $ref, and reserved tool name are rejected immediately.
        for bad in [
            &["--output-schema", "not-json"][..],
            &["--output-schema", "[]"][..],
            &["--output-schema", r#"{"type":"bogus"}"#][..],
            &[
                "--output-schema",
                r#"{"type":"array","items":{"type":"string"}}"#,
            ][..],
            &[
                "--output-schema",
                r##"{"$ref":"#/$defs/A","$defs":{"A":{"type":"object"}}}"##,
            ][..],
            &["--output-schema", r#"{"$ref":"file:///etc/passwd"}"#][..],
            &[
                "--output-schema",
                r#"{"$ref":"https://example.invalid/x.json"}"#,
            ][..],
            &["--tool", r#"{"name":"structured_output"}"#][..],
        ] {
            assert!(
                LaunchOptions::parse_new(&s(bad)).is_err(),
                "expected {bad:?} to fail"
            );
        }
    }

    #[test]
    fn parses_run_options_with_shared_and_run_specific_flags() {
        let schema =
            r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}"#;
        let opts = RunOptions::parse_run(&s(&[
            "--cwd",
            "/tmp/proj",
            "--hidden",
            "--model",
            "claude-sonnet-4-6",
            "--effort",
            "high",
            "--permission-mode",
            "accept_edits",
            "--allowed-tools",
            "Read,Grep",
            "--add-dir",
            "/tmp/extra",
            "--max-turns",
            "4",
            "--max-budget-usd",
            "0.5",
            "--output-schema",
            schema,
            "--auto-approve",
            "--trust-dir",
            "--timeout",
            "45.5",
            "--output-format",
            "json",
            "--keep-pane",
            "Summarize this repo",
            "--",
            "--plugin-dir",
            "/tmp/plug",
        ]))
        .unwrap();

        assert_eq!(opts.launch.cwd.as_deref(), Some("/tmp/proj"));
        assert!(opts.launch.hidden);
        assert_eq!(opts.launch.model.as_deref(), Some("claude-sonnet-4-6"));
        assert_eq!(opts.launch.effort.as_deref(), Some("high"));
        assert_eq!(opts.launch.permission_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(opts.launch.max_turns, Some(4));
        assert_eq!(opts.launch.max_budget_usd, Some(0.5));
        assert!(opts.launch.output_schema.is_some());
        assert!(opts.launch.mcp_bridge_enabled());
        assert!(opts.auto_approve);
        assert!(opts.trust_dir);
        assert_eq!(opts.timeout, Some(Duration::from_secs_f64(45.5)));
        assert_eq!(opts.output_format, OutputFormat::Json);
        assert!(opts.keep_pane);
        assert_eq!(opts.prompt, "Summarize this repo");
        assert_eq!(
            opts.launch.extra_claude_args,
            vec!["--plugin-dir", "/tmp/plug"]
        );

        // `-` and `--prompt` both work.
        let stdin_opts =
            RunOptions::parse_run(&s(&["--output-format", "stream-json", "-"])).unwrap();
        assert_eq!(stdin_opts.prompt, "-");
        assert_eq!(stdin_opts.output_format, OutputFormat::StreamJson);
        assert!(!stdin_opts.auto_approve);
        assert!(!stdin_opts.trust_dir);

        let flag_prompt = RunOptions::parse_run(&s(&["--prompt", "-leading-dash"])).unwrap();
        assert_eq!(flag_prompt.prompt, "-leading-dash");
        assert_eq!(flag_prompt.output_format, OutputFormat::Text);
    }

    #[test]
    fn run_rejects_unsupported_combinations_and_invalid_args() {
        for bad in [
            // Interactive-only options rejected in `ccrpc run`
            &["--mcp-bridge", "hi"][..],
            &["--tool", r#"{"name":"t"}"#, "hi"][..],
            &["--tool-file", "/tmp/t.json", "hi"][..],
            &["--subscribe-hooks", "Stop:observe", "hi"][..],
            &["--fork", "abc", "hi"][..],
            &["--fork-at", "u1", "hi"][..],
            &["--fork-restore", "both", "hi"][..],
            &["--fork-title", "t", "hi"][..],
            // Never `-p` / `--print` or positional prompt after `--`
            &["hi", "--", "-p"][..],
            &["hi", "--", "--print"][..],
            &["hi", "--", "extra prompt"][..],
            // Missing or duplicate prompt
            &[][..],
            &["--hidden"][..],
            &["first", "second"][..],
            &["--prompt", "a", "b"][..],
            // Invalid run-specific values
            &["--timeout", "0", "hi"][..],
            &["--timeout", "-5", "hi"][..],
            &["--timeout", "NaN", "hi"][..],
            &["--timeout", "inf", "hi"][..],
            &["--timeout", "abc", "hi"][..],
            &["--output-format", "yaml", "hi"][..],
            &["--unknown", "hi"][..],
        ] {
            assert!(
                RunOptions::parse_run(&s(bad)).is_err(),
                "expected ccrpc run {bad:?} to fail"
            );
        }
    }
}
