//! First-class launch options for `ccrpc new` (and `ccrpc run`): maps Claude Agent SDK-style
//! configuration flags cleanly to interactive `claude` CLI arguments (never `-p`) plus
//! ccrpc-enforced guardrails (`--max-turns`, `--max-budget-usd`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use crate::rpc::RewindOption;
use crate::session::WORK_SIZE;

/// Parsed launch configuration shared by `ccrpc new` and `ccrpc run`.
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
    // Execution guardrails enforced by ccrpc (ADR-0004)
    pub max_turns: Option<u64>,
    pub max_budget_usd: Option<f64>,
    // Opt-in hook forwarding (ADR-0005)
    pub subscribe_hooks: Vec<String>,
    // JSONL-bridged custom tool MCP server (ADR-0006)
    pub mcp_bridge: bool,
    pub tool_defs: Vec<crate::mcp::ToolDef>,
    // Structured output JSON Schema (ADR-0007)
    pub json_schema: Option<serde_json::Value>,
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
            tool_defs: Vec::new(),
            json_schema: None,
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

fn push_tool_list(dst: &mut Vec<String>, raw: &str) {
    if raw.is_empty() {
        // Explicit empty string (e.g. `--tools ""`) disables all built-in tools.
        dst.push(String::new());
        return;
    }
    for item in raw.split(',') {
        let trimmed = item.trim();
        if !trimmed.is_empty() {
            dst.push(trimmed.to_string());
        }
    }
}

/// Parses a single shared launch option from `it`. Returns `Ok(true)` if `flag` was consumed,
/// `Ok(false)` if `flag` is not a shared launch option.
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
            push_tool_list(&mut opts.allowed_tools, v);
        }
        "--disallowed-tools" | "--disallowedTools" => {
            let v = it.next().context("--disallowed-tools 需要工具列表")?;
            push_tool_list(&mut opts.disallowed_tools, v);
        }
        "--tools" => {
            let v = it.next().context("--tools 需要工具列表")?;
            push_tool_list(&mut opts.tools, v);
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
            let v = it.next().context("--effort 需要等级")?.clone();
            if v.is_empty() || !v.chars().all(|c| c.is_ascii_alphanumeric()) {
                bail!("--effort 的值只能是字母或数字：{v:?}");
            }
            opts.effort = Some(v);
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
                bail!("--max-turns 必须大于 0");
            }
            opts.max_turns = Some(n);
        }
        "--max-budget-usd" => {
            let raw = it.next().context("--max-budget-usd 需要非负数字")?;
            let v: f64 = raw.parse().context("--max-budget-usd 必须是数字")?;
            if !v.is_finite() || v < 0.0 {
                bail!("--max-budget-usd 必须是非负有限数字");
            }
            opts.max_budget_usd = Some(v);
        }
        "--subscribe-hooks" => {
            let raw = it.next().context("--subscribe-hooks 需要 hook 事件名")?;
            for ev in raw.split(',') {
                let ev = ev.trim();
                if ev.is_empty() {
                    continue;
                }
                if !crate::hook::is_subscribable_event(ev) {
                    bail!(
                        "--subscribe-hooks 不支持事件 {ev}（可选：{}）",
                        crate::hook::SUBSCRIBABLE_EVENTS.join(" / ")
                    );
                }
                if !opts.subscribe_hooks.iter().any(|x| x == ev) {
                    opts.subscribe_hooks.push(ev.to_string());
                }
            }
        }
        "--mcp-bridge" => opts.mcp_bridge = true,
        "--tool" => {
            let raw = it.next().context("--tool 需要 JSON 或 @文件")?;
            let def = crate::mcp::ToolDef::parse_spec(raw)?;
            if let Some(existing) = opts.tool_defs.iter_mut().find(|t| t.name == def.name) {
                *existing = def;
            } else {
                opts.tool_defs.push(def);
            }
            opts.mcp_bridge = true;
        }
        "--json-schema" => {
            let raw = it.next().context("--json-schema 需要 JSON 或 @文件")?;
            let schema = crate::schema::parse_schema_arg(raw)?;
            let def = crate::schema::structured_output_tool_def(schema.clone());
            if let Some(existing) = opts.tool_defs.iter_mut().find(|t| t.name == def.name) {
                *existing = def;
            } else {
                opts.tool_defs.push(def);
            }
            opts.json_schema = Some(schema);
            opts.mcp_bridge = true;
        }
        _ => return Ok(false),
    }
    Ok(true)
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

    /// Builds the interactive `claude` CLI argument list (never includes `-p`).
    pub fn build_claude_args(&self, extra_mcp_configs: &[String]) -> Result<Vec<String>> {
        self.validate_no_print_mode()?;
        let mut out = Vec::new();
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
        match (&self.append_system_prompt, &self.json_schema) {
            (Some(asp), Some(schema)) => {
                out.extend([
                    "--append-system-prompt".into(),
                    format!(
                        "{asp}\n\n{}",
                        crate::schema::structured_output_instruction(schema)
                    ),
                ]);
            }
            (Some(asp), None) => {
                out.extend(["--append-system-prompt".into(), asp.clone()]);
            }
            (None, Some(schema)) => {
                out.extend([
                    "--append-system-prompt".into(),
                    crate::schema::structured_output_instruction(schema),
                ]);
            }
            (None, None) => {}
        }
        if let Some(spf) = &self.system_prompt_file {
            out.extend(["--system-prompt-file".into(), spf.clone()]);
        }
        if let Some(aspf) = &self.append_system_prompt_file {
            out.extend(["--append-system-prompt-file".into(), aspf.clone()]);
        }
        if !self.allowed_tools.is_empty() {
            out.push("--allowedTools".into());
            out.push(self.allowed_tools.join(","));
        }
        if !self.disallowed_tools.is_empty() {
            out.push("--disallowedTools".into());
            out.push(self.disallowed_tools.join(","));
        }
        if !self.tools.is_empty() {
            out.push("--tools".into());
            if self.tools.iter().all(String::is_empty) {
                out.push(String::new());
            } else {
                out.push(
                    self.tools
                        .iter()
                        .filter(|s| !s.is_empty())
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(","),
                );
            }
        }
        for d in &self.add_dirs {
            out.extend(["--add-dir".into(), d.clone()]);
        }
        for cfg in self.mcp_configs.iter().chain(extra_mcp_configs.iter()) {
            out.extend(["--mcp-config".into(), cfg.clone()]);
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
        out.extend(self.extra_claude_args.iter().cloned());
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|x| (*x).to_string()).collect()
    }

    #[test]
    fn parses_agent_sdk_launch_options_and_builds_claude_args() {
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
            "--max-turns",
            "5",
            "--max-budget-usd",
            "1.25",
            "--",
            "--verbose",
        ]))
        .unwrap();

        assert_eq!(opts.cwd.as_deref(), Some("/tmp/proj"));
        assert!(opts.hidden);
        assert_eq!(opts.size, (140, 45));
        assert_eq!(opts.max_turns, Some(5));
        assert_eq!(opts.max_budget_usd, Some(1.25));

        let claude = opts.build_claude_args(&[]).unwrap();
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
        assert_eq!(claude.last().map(String::as_str), Some("--verbose"));
        assert!(!claude.iter().any(|a| a == "-p" || a == "--print"));
    }

    #[test]
    fn rejects_print_mode_and_invalid_guardrails() {
        assert!(LaunchOptions::parse_new(&s(&["--", "-p", "hi"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--", "--print"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--max-turns", "0"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--max-budget-usd", "-1"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--max-budget-usd", "NaN"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--permission-mode", "bogus"])).is_err());
        assert!(LaunchOptions::parse_new(&s(&["--agents", "[1,2]"])).is_err());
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
    fn parses_mcp_bridge_and_tool_flags() {
        let opts = LaunchOptions::parse_new(&s(&[
            "--tool",
            r#"{"name":"lookup","description":"Find","input_schema":{"type":"object"}}"#,
        ]))
        .unwrap();
        assert!(opts.mcp_bridge);
        assert_eq!(opts.tool_defs.len(), 1);
        assert_eq!(opts.tool_defs[0].name, "lookup");

        let opts2 = LaunchOptions::parse_new(&s(&["--mcp-bridge"])).unwrap();
        assert!(opts2.mcp_bridge);
        assert!(opts2.tool_defs.is_empty());
    }
}
