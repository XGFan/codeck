//! Slash commands a Connected Session can run, for completion: what Claude Code's `initialize` lists
//! (asked of a headless claude started in the Session's directory by the Host, ADR-0016), with the
//! built-in commands it leaves out and what CoDeck does with each built-in panel ([`KNOWN`]); and
//! the paths to complete after `/add-dir` or `@`. Read-only (ADR-0002).

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::model::{SlashCommand, SlashHandling, SlashSource};

/// Descriptions are cut to this many characters.
const DESCRIPTION_CHARS: usize = 200;

/// A built-in command CoDeck knows: one `initialize` leaves out (it acts on the terminal or opens a
/// panel there), or one whose panel CoDeck handles another way. Its handling and description win
/// over `initialize`'s; its argument hint too, when it has one.
struct Known {
    name: &'static str,
    aliases: &'static [&'static str],
    argument_hint: &'static str,
    description: &'static str,
    handling: SlashHandling,
    /// How it is taken when typed with arguments (by default as without).
    args: SlashHandling,
}

const fn known(
    name: &'static str,
    aliases: &'static [&'static str],
    argument_hint: &'static str,
    description: &'static str,
    handling: SlashHandling,
) -> Known {
    Known {
        name,
        aliases,
        argument_hint,
        description,
        handling,
        args: handling,
    }
}

impl Known {
    /// Typed with arguments, it is taken as `h` (checked: `/fast on` answers without a panel).
    const fn with_args(mut self, h: SlashHandling) -> Self {
        self.args = h;
        self
    }
}

use SlashHandling::{Native, Terminal, TerminalOnly, Text, View};

/// Claude Code's built-in commands as CoDeck takes them (`slash_drift` checks this list
/// against the installed claude). Native: CoDeck's own screen or command instead of the terminal's
/// panel. View: a read-only view of what the panel shows. Terminal: needs the terminal (refused here).
/// TerminalOnly: only means something in a terminal (refused here). Text: sent as typed.
const KNOWN: &[Known] = &[
    known("help", &[], "", "帮助与命令列表", Native),
    known("usage", &["cost", "stats"], "", "用量、花费与额度", Native),
    known("tasks", &["bashes"], "", "后台任务", Native),
    known("resume", &["continue"], "", "恢复其他 Session", Native),
    known("model", &[], "[model]", "切换模型", Native),
    known("effort", &[], "", "切换思考等级", Native),
    known("plan", &[], "[open|<description>]", "计划模式", Native),
    known("rename", &[], "", "重命名 Session", Native),
    known(
        "exit",
        &["quit"],
        "",
        "退出 Claude Code，关闭 Session",
        Native,
    ),
    known(
        "rewind",
        &["checkpoint", "undo"],
        "",
        "回退到之前的提示词",
        Native,
    ),
    known("skills", &[], "", "可用的 skill", View),
    known("status", &[], "", "版本、账号、模型与 MCP 状态", View),
    known("hooks", &[], "", "hook 配置", View),
    known("permissions", &["allowed-tools"], "", "工具权限规则", View),
    // Its state needs the servers connected, which the probe (`slash_view`) never does.
    known("mcp", &[], "", "MCP 服务器", Terminal).with_args(Text),
    known("export", &[], "[filename]", "导出对话", View).with_args(Text),
    known("add-dir", &[], "<path>", "添加工作目录", Text),
    known(
        "btw",
        &[],
        "<question>",
        "问一个旁支问题，不打断当前工作",
        Text,
    ),
    known("copy", &[], "[N]", "把最近的回复复制到 Mac 的剪贴板", Text),
    // Since 2.1.345 both names open the searchable changelog, not a text reply.
    known(
        "changelog",
        &["release-notes"],
        "",
        "浏览和搜索更新说明",
        Terminal,
    ),
    known("version", &[], "", "Claude Code 的版本", Text),
    known("config", &["settings"], "", "设置", Terminal),
    known(
        "plugin",
        &["plugins", "marketplace"],
        "",
        "管理插件",
        Terminal,
    ),
    known("memory", &[], "", "编辑 CLAUDE.md 与记忆设置", Terminal),
    known("ide", &[], "[open]", "IDE 集成", Terminal),
    known("login", &[], "", "登录", Terminal),
    known("logout", &[], "", "退出登录", Terminal),
    known("privacy-settings", &[], "", "隐私设置", Terminal),
    known("upgrade", &[], "", "升级套餐", Terminal),
    known("usage-credits", &["extra-usage"], "", "用量额度", Terminal),
    known("feedback", &[], "[report]", "反馈问题", Terminal),
    known(
        "bug",
        &["share"],
        "[report]",
        "报告问题或分享 Session",
        Terminal,
    ),
    known(
        "branch",
        &[],
        "[name]",
        "从这里分出对话的一个分支",
        Terminal,
    ),
    known(
        "fork",
        &[],
        "<directive>",
        "带着完整对话起一个后台 Agent",
        Terminal,
    ),
    known(
        "subtask",
        &[],
        "<task>",
        "带着上下文派一个 Subagent",
        Terminal,
    ),
    known(
        "background",
        &["bg"],
        "[prompt]",
        "把 Session 转到后台",
        Terminal,
    ),
    known("cd", &[], "<path>", "把 Session 移到另一个目录", Terminal),
    known("workflows", &[], "", "查看 workflow", Terminal),
    known("daemon", &[], "", "后台服务与定时任务", Terminal),
    known("install", &[], "[options]", "安装原生构建", Terminal),
    known(
        "install-github-app",
        &[],
        "",
        "设置 Claude GitHub Actions",
        Terminal,
    ),
    known("install-slack-app", &[], "", "安装 Slack App", Terminal),
    known(
        "desktop",
        &["app"],
        "",
        "在 Claude Desktop 中继续",
        Terminal,
    ),
    known("session", &["remote"], "", "云端 Session 的地址", Terminal),
    known(
        "remote-control",
        &["rc"],
        "[<message>|off]",
        "开启远程控制并发送消息，或关闭远程控制",
        Terminal,
    ),
    known("remote-env", &[], "", "云端 Agent 的默认环境", Terminal),
    known("web-setup", &[], "", "设置云端 Session", Terminal),
    known("chrome", &[], "", "Claude in Chrome 设置", Terminal),
    known(
        "cloud-plugins",
        &[],
        "",
        "云端 Session 使用的插件",
        Terminal,
    ),
    known("design-login", &[], "", "授权设计系统访问", Terminal),
    known("access", &[], "", "账号参与的验证计划", Terminal),
    known("artifacts", &[], "", "已发布的 artifact", Terminal),
    known("autofix-pr", &[], "", "盯住当前 PR 并自动修复", Terminal),
    known("powerup", &[], "", "Claude Code 功能小课", Terminal),
    known("brief", &[], "", "只看摘要模式", Terminal),
    known("fast", &[], "[on|off]", "快速模式", Terminal).with_args(Text),
    known(
        "goal",
        &[],
        "<condition>",
        "设定目标，做到条件满足为止",
        Terminal,
    )
    .with_args(Text),
    known(
        "autocompact",
        &[],
        "[auto|<tokens>]",
        "自动压缩的阈值",
        Terminal,
    )
    .with_args(Text),
    known(
        "advisor",
        &[],
        "[fable|opus|sonnet|off]",
        "让 Claude 在关键处请教更强的模型",
        Terminal,
    )
    .with_args(Text),
    known(
        "auto-mode-setup",
        &[],
        "",
        "教自动模式了解你的环境",
        Terminal,
    ),
    known("diff", &[], "", "查看 git 改动", Terminal),
    known(
        "skill-doctor",
        &[],
        "",
        "哪些 skill 没用上、占了上下文",
        Terminal,
    ),
    known("import", &[], "", "从其他 AI 编程工具导入配置", Terminal),
    known("teleport", &[], "", "把云端 Session 接到本地", Terminal),
    known("ultraplan", &[], "", "在云端做计划", Terminal),
    known(
        "ultrareview",
        &[],
        "",
        "云端多 Agent 审查当前分支",
        Terminal,
    ),
    known("context", &[], "[all]", "上下文占用", Text),
    known("sandbox", &[], "", "沙箱设置", Terminal),
    known("limit-reset", &[], "", "使用限额重置", Terminal),
    known(
        "big-bets",
        &[],
        "[area or idea]",
        "找出最值得做的大任务",
        Terminal,
    ),
    known("stickers", &[], "", "领 Claude Code 贴纸", Text),
    known("theme", &[], "", "终端主题", TerminalOnly),
    known("statusline", &[], "", "终端的状态栏", TerminalOnly),
    known("radio", &[], "", "在浏览器里听 Claude FM", TerminalOnly),
    known(
        "tui",
        &[],
        "[classic|fullscreen]",
        "终端界面的渲染方式",
        TerminalOnly,
    ),
    known("color", &[], "", "输入框的颜色", TerminalOnly),
    known("focus", &[], "", "专注视图", TerminalOnly),
    known("scroll-speed", &[], "", "鼠标滚动速度", TerminalOnly),
    known("keybindings", &[], "", "快捷键配置文件", TerminalOnly),
    known("terminal-setup", &[], "", "终端按键设置", TerminalOnly),
    known(
        "mobile",
        &["ios", "android"],
        "",
        "手机 App 的下载二维码",
        TerminalOnly,
    ),
];

/// Terminal commands in claude's program left out of [`KNOWN`] on purpose: shown only to some accounts
/// or setups, or in a state CoDeck does not drive (checked by `slash_drift`).
pub const KNOWN_IGNORED: &[&str] = &[
    "pro-trial-expired",
    "rate-limit-options",
    "setup-bedrock",
    "setup-vertex",
    "use-case",
    "wellbeing",
    "stop",
    "passes",
];

/// The names of [`KNOWN`], without aliases (for `slash_drift`).
pub fn known_commands() -> impl Iterator<Item = &'static str> {
    KNOWN.iter().map(|k| k.name)
}

/// Every name of [`KNOWN`] and their aliases (for `slash_drift`).
pub fn known_names() -> impl Iterator<Item = &'static str> {
    KNOWN
        .iter()
        .flat_map(|k| std::iter::once(k.name).chain(k.aliases.iter().copied()))
}

impl Known {
    fn command(&self) -> SlashCommand {
        SlashCommand {
            name: self.name.to_owned(),
            description: Some(self.description.to_owned()),
            argument_hint: (!self.argument_hint.is_empty()).then(|| self.argument_hint.to_owned()),
            aliases: self.aliases.iter().map(|a| (*a).to_owned()).collect(),
            source: SlashSource::Builtin,
            handling: self.handling,
            args_handling: self.args,
            interactive: false,
        }
    }

    /// `listed` (from `initialize`) taken as this command.
    fn over(&self, mut listed: SlashCommand) -> SlashCommand {
        listed.description = Some(self.description.to_owned());
        if !self.argument_hint.is_empty() {
            listed.argument_hint = Some(self.argument_hint.to_owned());
        }
        for a in self.aliases {
            if *a != listed.name && !listed.aliases.iter().any(|x| x == a) {
                listed.aliases.push((*a).to_owned());
            }
        }
        listed.handling = self.handling;
        listed.args_handling = self.args;
        listed
    }
}

fn find_known(name: &str) -> Option<&'static Known> {
    KNOWN
        .iter()
        .find(|k| k.name == name || k.aliases.contains(&name))
}

/// The commands of a Session: `listed`, the `commands` of claude's `initialize` response (`None` when
/// it could not be asked), in its order, then the [`KNOWN`] ones it left out.
pub fn slash_commands(listed: Option<&[Value]>) -> Vec<SlashCommand> {
    let mut out: Vec<SlashCommand> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // The KNOWN commands claude listed, under whichever of their names.
    let mut known: HashSet<&'static str> = HashSet::new();
    let listed: Vec<SlashCommand> = listed
        .unwrap_or_default()
        .iter()
        .filter_map(from_listed)
        .collect();
    // Names a user's (or a plugin's…) command has: a built-in listed under its alias keeps that alias then.
    let theirs: HashSet<&str> = listed
        .iter()
        .filter(|c| c.source != SlashSource::Builtin)
        .map(|c| c.name.as_str())
        .collect();
    for c in listed.iter().cloned() {
        if seen.contains(&c.name) {
            continue;
        }
        // Built-in only: a user's command of the same name is theirs.
        let c = match find_known(&c.name).filter(|_| c.source == SlashSource::Builtin) {
            // The same command under another of its names (`extra-usage` for `usage-credits`): once.
            Some(k) if !known.insert(k.name) => continue,
            Some(k) => {
                let mut c = k.over(c);
                // Under its own name, what CoDeck takes over goes by (the alias typed still finds it).
                if c.name != k.name && !theirs.contains(k.name) {
                    let listed_as = std::mem::replace(&mut c.name, k.name.to_owned());
                    c.aliases.retain(|a| a != k.name);
                    if !c.aliases.contains(&listed_as) {
                        c.aliases.push(listed_as);
                    }
                }
                c
            }
            None => c,
        };
        seen.insert(c.name.clone());
        out.push(c);
    }
    for k in KNOWN {
        if known.contains(k.name) {
            continue;
        }
        let mut c = k.command();
        if seen.contains(k.name) {
            // A project /changelog doesn't turn the unclaimed /release-notes into a prompt.
            // Only terminal panels: native actions and views need their canonical name.
            if k.handling != Terminal {
                continue;
            }
            let Some(i) = c.aliases.iter().position(|a| !seen.contains(a)) else {
                continue;
            };
            c.name = c.aliases.remove(i);
        }
        seen.insert(c.name.clone());
        out.push(c);
    }
    for c in &mut out {
        // A name beats an alias in both clients. Don't advertise the shadowed alias in completion.
        if c.source == SlashSource::Builtin {
            c.aliases.retain(|a| !seen.contains(a));
        }
        c.interactive = c.source == SlashSource::Builtin && c.handling != Text;
    }
    out
}

/// One `initialize` command: where it comes from (`builtin`, the plugin's name, the source in
/// `descriptionEnding`), the description the terminal shows (`menuDescription` first) without that
/// source or a plugin's name in front. `None` for what cannot be typed as `/name`.
fn from_listed(v: &Value) -> Option<SlashCommand> {
    let name = v.get("name")?.as_str()?.trim();
    if name.is_empty() || name.starts_with('_') || name.contains(char::is_whitespace) {
        return None;
    }
    let str_of = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("");
    let ending = str_of("descriptionEnding");
    let builtin = v.get("builtin").and_then(Value::as_bool) == Some(true);
    let source = match ending.trim() {
        "(project)" => SlashSource::Project,
        "(user)" => SlashSource::User,
        "(claude.ai sync)" => SlashSource::Synced,
        _ if builtin => SlashSource::Builtin,
        _ if !str_of("plugin").is_empty() || name.contains(':') => SlashSource::Plugin,
        _ => SlashSource::Other,
    };
    let mut text = match str_of("menuDescription") {
        "" => str_of("description"),
        m => m,
    };
    if !ending.is_empty() {
        text = text.strip_suffix(ending).unwrap_or(text);
    }
    // A plugin's description starts with its name in parentheses.
    if source == SlashSource::Plugin
        && text.starts_with('(')
        && let Some(i) = text.find(") ")
    {
        text = &text[i + 2..];
    }
    let text = text.trim();
    let hint = str_of("argumentHint").trim();
    let aliases = v
        .get("aliases")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|a| !a.is_empty() && *a != name && !a.contains(char::is_whitespace))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    Some(SlashCommand {
        name: name.to_owned(),
        description: (!text.is_empty()).then(|| cut(text)),
        argument_hint: (!hint.is_empty()).then(|| hint.to_owned()),
        aliases,
        source,
        handling: Text,
        args_handling: Text,
        interactive: false,
    })
}

fn cut(s: &str) -> String {
    if s.chars().count() <= DESCRIPTION_CHARS {
        return s.to_owned();
    }
    let mut t: String = s.chars().take(DESCRIPTION_CHARS).collect();
    t.push('…');
    t
}

/// At most this many paths are offered for `/add-dir` or `@`.
const PATH_LIMIT: usize = 50;

/// Completions for a path being typed (`partial`, as typed): after `/add-dir` directories only, after `@` (`files`)
/// files too. Each is `partial` up to its last `/`, then the name of an entry there, and `/` for a directory. Relative
/// to the Session's `cwd`; `~/` is the home directory; `..` goes up (`../` is offered for `.` and `..`); hidden entries
/// only once the name typed starts with `.`; with `files`, names with white space are left out (`@` ends at a space).
/// Only lists (read-only); what cannot be read yields nothing.
pub fn complete_paths(cwd: Option<&Path>, partial: &str, files: bool) -> Vec<String> {
    if partial == "~" {
        return vec!["~/".to_owned()];
    }
    let (head, prefix) = match partial.rfind('/') {
        Some(i) => partial.split_at(i + 1),
        None => ("", partial),
    };
    let base = if head.starts_with('/') {
        PathBuf::from(head)
    } else if let Some(rest) = head.strip_prefix("~/") {
        match dirs::home_dir() {
            Some(h) => h.join(rest),
            None => return Vec::new(),
        }
    } else {
        match cwd {
            Some(c) => c.join(head),
            None => return Vec::new(),
        }
    };
    let Ok(rd) = fs::read_dir(&base) else {
        return Vec::new();
    };
    let lower = prefix.to_lowercase();
    let mut names: Vec<(String, bool)> = rd
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().into_string().ok()?;
            let wanted = (prefix.starts_with('.') || !n.starts_with('.'))
                && n.to_lowercase().starts_with(&lower)
                && !(files && n.contains(char::is_whitespace));
            if !wanted {
                return None;
            }
            // The type comes with the listing; only a link is followed (a link to a directory is one too).
            let t = e.file_type().ok()?;
            // A link to nothing is left out.
            let dir = if t.is_symlink() {
                fs::metadata(e.path()).ok()?.is_dir()
            } else {
                t.is_dir()
            };
            (dir || files).then_some((n, dir))
        })
        .collect();
    names.sort_by_key(|(n, _)| n.to_lowercase());
    if prefix == "." || prefix == ".." {
        names.insert(0, ("..".to_owned(), true));
    }
    names
        .into_iter()
        .take(PATH_LIMIT)
        .map(|(n, dir)| format!("{head}{n}{}", if dir { "/" } else { "" }))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn find<'a>(list: &'a [SlashCommand], name: &str) -> &'a SlashCommand {
        list.iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| panic!("没有 /{name}"))
    }

    /// Shaped like claude 2.1.337's `initialize` `commands` (names and texts made up).
    fn listed() -> Vec<Value> {
        serde_json::from_value(json!([
            {"name": "brainstorm", "description": "Explore ideas first. (user)", "argumentHint": "", "descriptionEnding": " (user)"},
            {"name": "greet", "description": "Say hi (project)", "argumentHint": "<name>", "descriptionEnding": " (project)"},
            {"name": "kit:lint", "description": "(kit) Lint the change", "argumentHint": ""},
            {"name": "kit:fmt", "description": "Format it", "argumentHint": "", "plugin": "kit"},
            {"name": "docs:pdf", "description": "Work with PDFs (claude.ai sync)", "argumentHint": "", "descriptionEnding": " (claude.ai sync)", "aliases": ["pdf"]},
            {"name": "deep-dive", "description": "Research harness (dynamic workflow)", "argumentHint": "", "descriptionEnding": " (dynamic workflow)"},
            {"name": "code-review", "description": "Use this when the model should review…", "menuDescription": "Review the current diff", "argumentHint": "[level]", "builtin": true, "aliases": ["review"]},
            {"name": "compact", "description": "Free up context", "argumentHint": "<instructions>", "builtin": true},
            {"name": "model", "description": "Set the AI model", "argumentHint": "<model>", "builtin": true},
            {"name": "effort", "description": "Set the effort", "argumentHint": "<low|high>", "builtin": true},
            {"name": "usage", "description": "Show session cost", "argumentHint": "", "builtin": true, "aliases": ["cost", "stats"]},
            {"name": "config", "description": "Set a setting by key", "argumentHint": "key=value", "builtin": true, "aliases": ["settings"]},
            {"name": "extra-usage", "description": "Renamed to /usage-credits", "argumentHint": "", "builtin": true},
            {"name": "__remote-workflow", "description": "internal", "builtin": true},
            {"name": "two words", "description": "x"},
            {"description": "no name"},
            {"name": "compact", "description": "a second row", "builtin": true}
        ]))
        .unwrap()
    }

    #[test]
    fn takes_initialize_and_adds_the_terminal_commands() {
        let list = slash_commands(Some(&listed()));

        let user = find(&list, "brainstorm");
        assert_eq!((user.source, user.handling), (SlashSource::User, Text));
        assert_eq!(user.description.as_deref(), Some("Explore ideas first."));
        let project = find(&list, "greet");
        assert_eq!(project.source, SlashSource::Project);
        assert_eq!(project.description.as_deref(), Some("Say hi"));
        assert_eq!(project.argument_hint.as_deref(), Some("<name>"));
        // A plugin's name in front of its description goes.
        let lint = find(&list, "kit:lint");
        assert_eq!(lint.source, SlashSource::Plugin);
        assert_eq!(lint.description.as_deref(), Some("Lint the change"));
        assert_eq!(find(&list, "kit:fmt").source, SlashSource::Plugin);
        let synced = find(&list, "docs:pdf");
        assert_eq!(synced.source, SlashSource::Synced);
        assert_eq!(synced.aliases, ["pdf"]);
        assert_eq!(find(&list, "deep-dive").source, SlashSource::Other);
        // What the terminal shows, not what the model reads.
        let review = find(&list, "code-review");
        assert_eq!(
            review.description.as_deref(),
            Some("Review the current diff")
        );
        assert_eq!(
            (review.source, review.handling),
            (SlashSource::Builtin, Text)
        );
        assert_eq!(review.aliases, ["review"]);

        // A built-in CoDeck knows: its handling and description, `initialize`'s hint unless it has one.
        let model = find(&list, "model");
        assert_eq!(model.handling, Native);
        assert_eq!(model.argument_hint.as_deref(), Some("[model]"));
        assert_eq!(
            find(&list, "effort").argument_hint.as_deref(),
            Some("<low|high>")
        );
        let usage = find(&list, "usage");
        assert_eq!(
            (usage.handling, usage.description.as_deref()),
            (Native, Some("用量、花费与额度"))
        );
        assert_eq!(usage.aliases, ["cost", "stats"]);
        assert_eq!(find(&list, "config").handling, Terminal);
        assert_eq!(find(&list, "config").args_handling, Terminal);
        let fast = find(&list, "fast");
        assert_eq!((fast.handling, fast.args_handling), (Terminal, Text));
        assert_eq!(find(&list, "brainstorm").args_handling, Text);
        // Known by an alias: `extra-usage` is `usage-credits`'s, under that name.
        assert_eq!(find(&list, "usage-credits").handling, Terminal);
        assert!(!list.iter().any(|c| c.name == "extra-usage"));
        assert_eq!(find(&list, "compact").handling, Text);

        // Left out by `initialize`: added from the table.
        let rewind = find(&list, "rewind");
        assert_eq!(
            (rewind.source, rewind.handling),
            (SlashSource::Builtin, Native)
        );
        assert_eq!(rewind.aliases, ["checkpoint", "undo"]);
        assert_eq!(find(&list, "theme").handling, TerminalOnly);
        assert_eq!(find(&list, "skills").handling, View);

        // Nothing that cannot be typed, nothing twice.
        assert!(
            !list
                .iter()
                .any(|c| c.name.starts_with('_') || c.name.contains(' '))
        );
        let mut names: Vec<&str> = list.iter().map(|c| c.name.as_str()).collect();
        let n = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), n);
        // `initialize`'s order first.
        assert_eq!(list[0].name, "brainstorm");
    }

    /// claude 2.1.337's real `initialize` response, its user, Project, plugin and synced commands made up.
    #[test]
    fn reads_a_real_initialize_response() {
        let v: Value =
            serde_json::from_str(include_str!("../tests/fixtures/initialize.response.json"))
                .unwrap();
        let listed = v["response"]["response"]["commands"].as_array().unwrap();
        let list = slash_commands(Some(listed));
        let count = |s: SlashSource| list.iter().filter(|c| c.source == s).count();
        assert_eq!(count(SlashSource::User), 2);
        assert_eq!(count(SlashSource::Project), 2);
        assert_eq!(count(SlashSource::Plugin), 1);
        assert_eq!(count(SlashSource::Synced), 1);
        assert_eq!(count(SlashSource::Other), 1);
        // Every name once, none with a source suffix left in its description.
        let names: HashSet<&str> = list.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names.len(), list.len());
        let endings = [
            " (user)",
            " (project)",
            " (claude.ai sync)",
            " (dynamic workflow)",
        ];
        assert!(list.iter().all(|c| {
            let d = c.description.as_deref().unwrap_or("");
            !endings.iter().any(|e| d.ends_with(e))
        }));
        assert!(!names.contains("__remote-workflow"));
        let usage = find(&list, "usage");
        assert_eq!(usage.handling, Native);
        assert!(usage.aliases.iter().any(|a| a == "cost"));
        assert_eq!(find(&list, "config").handling, Terminal);
        assert_eq!(find(&list, "compact").handling, Text);
        assert_eq!(
            find(&list, "greet").argument_hint.as_deref(),
            Some("<name>")
        );
        // The legacy flag old iPhone builds refuse while busy.
        assert!(find(&list, "config").interactive);
        assert!(!find(&list, "compact").interactive);
        assert!(!find(&list, "greet").interactive);
    }

    #[test]
    fn listed_under_another_name_it_is_there_once() {
        let names = |listed: Value| {
            let list = slash_commands(listed.as_array().map(Vec::as_slice));
            let n: Vec<String> = list
                .iter()
                .filter(|c| c.name.contains("usage") && c.name != "usage")
                .map(|c| format!("{}:{:?}", c.name, c.source))
                .collect();
            (list, n)
        };
        let alias = json!({"name": "extra-usage", "description": "x", "builtin": true});
        let canonical = json!({"name": "usage-credits", "description": "x", "builtin": true});
        let (list, n) = names(json!([alias]));
        assert_eq!(n, ["usage-credits:Builtin"]);
        let c = find(&list, "usage-credits");
        assert_eq!(c.handling, Terminal);
        assert!(c.aliases.iter().any(|a| a == "extra-usage"));
        // Both names listed, in either order: one command.
        assert_eq!(
            names(json!([canonical, alias])).1,
            ["usage-credits:Builtin"]
        );
        assert_eq!(
            names(json!([alias, canonical])).1,
            ["usage-credits:Builtin"]
        );
        // A user's command named like it stays theirs, and the built-in keeps the name it was listed under.
        let users = json!({"name": "usage-credits", "description": "mine (user)", "descriptionEnding": " (user)"});
        assert_eq!(
            names(json!([alias, users])).1,
            ["extra-usage:Builtin", "usage-credits:User"]
        );
        // A command CoDeck takes over, listed under an alias: by its name, so it is taken over.
        let stats = json!({"name": "stats", "description": "x", "builtin": true});
        let list = slash_commands(json!([stats]).as_array().map(Vec::as_slice));
        let usage = find(&list, "usage");
        assert_eq!(usage.handling, Native);
        assert!(usage.aliases.iter().any(|a| a == "stats"));
        assert!(!list.iter().any(|c| c.name == "stats"));
    }

    #[test]
    fn changelog_is_one_terminal_panel_under_both_names() {
        let old = json!({"name": "release-notes", "builtin": true});
        let new = json!({"name": "changelog", "aliases": ["release-notes"], "builtin": true});
        for listed in [
            Value::Null,
            json!([old]),
            json!([new]),
            json!([old, new]),
            json!([new, old]),
        ] {
            let list = slash_commands(listed.as_array().map(Vec::as_slice));
            let c = find(&list, "changelog");
            assert_eq!(c.aliases, ["release-notes"]);
            assert_eq!((c.handling, c.args_handling), (Terminal, Terminal));
            assert!(c.interactive);
            assert!(!list.iter().any(|c| c.name == "release-notes"));
        }
    }

    #[test]
    fn project_commands_only_shadow_the_name_they_claim() {
        for (project, panel) in [
            ("changelog", "release-notes"),
            ("release-notes", "changelog"),
        ] {
            let listed = [json!({"name": project, "descriptionEnding": " (project)"})];
            let list = slash_commands(Some(&listed));
            let custom = find(&list, project);
            assert_eq!(
                (custom.source, custom.handling),
                (SlashSource::Project, Text)
            );
            let builtin = find(&list, panel);
            assert_eq!(
                (builtin.source, builtin.handling),
                (SlashSource::Builtin, Terminal)
            );
            assert!(builtin.aliases.is_empty());
        }
    }

    #[test]
    fn remote_control_stays_in_the_terminal_and_eval_builder_needs_discovery() {
        let list = slash_commands(None);
        let rc = find(&list, "remote-control");
        assert_eq!(rc.aliases, ["rc"]);
        assert_eq!((rc.handling, rc.args_handling), (Terminal, Terminal));
        assert!(!list.iter().any(|c| c.name == "eval-builder"));
        let listed =
            [json!({"name": "eval-builder", "builtin": true, "argumentHint": "[question]"})];
        let list = slash_commands(Some(&listed));
        let eval = find(&list, "eval-builder");
        assert_eq!((eval.handling, eval.args_handling), (Text, Text));
        assert_eq!(eval.argument_hint.as_deref(), Some("[question]"));
    }

    #[test]
    fn a_users_command_with_a_known_name_stays_theirs() {
        let listed = vec![
            json!({"name": "status", "description": "Team status (user)", "descriptionEnding": " (user)"}),
        ];
        let list = slash_commands(Some(&listed));
        let status = find(&list, "status");
        assert_eq!((status.source, status.handling), (SlashSource::User, Text));
        assert_eq!(status.description.as_deref(), Some("Team status"));
    }

    #[test]
    fn without_initialize_the_known_commands_remain() {
        let list = slash_commands(None);
        assert_eq!(list.len(), KNOWN.len());
        assert!(list.iter().all(|c| c.source == SlashSource::Builtin));
        assert_eq!(find(&list, "config").handling, Terminal);
    }

    #[test]
    fn known_names_and_aliases_are_unique() {
        let mut seen = HashSet::new();
        for n in known_names().chain(KNOWN_IGNORED.iter().copied()) {
            assert!(seen.insert(n), "/{n} 出现了两次");
        }
    }

    #[test]
    fn completes_paths_relative_to_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        for d in ["proj/src", "proj/Docs", "proj/.git", "sibling", "Shared"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("proj/notes.md"), "x").unwrap();
        // A link to a directory is listed; one to a file, or to nothing, is not.
        std::os::unix::fs::symlink(root.join("Shared"), root.join("proj/linked")).unwrap();
        std::os::unix::fs::symlink(root.join("proj/notes.md"), root.join("proj/note-link"))
            .unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("proj/broken")).unwrap();
        let cwd = root.join("proj");
        let at = |p: &str| complete_paths(Some(&cwd), p, false);
        // Directories only, case-insensitive order; hidden ones once a `.` is typed.
        assert_eq!(at(""), ["Docs/", "linked/", "src/"]);
        assert_eq!(at("d"), ["Docs/"]);
        assert_eq!(at(".g"), [".git/"]);
        // Up a level, as typed.
        assert_eq!(at(".."), ["../"]);
        assert_eq!(at("../"), ["../proj/", "../Shared/", "../sibling/"]);
        assert_eq!(at("../s"), ["../Shared/", "../sibling/"]);
        assert_eq!(at("../proj/s"), ["../proj/src/"]);
        // Absolute paths; nothing for what is not there, or a relative path with no cwd.
        let abs = format!("{}/s", root.display());
        assert_eq!(
            complete_paths(None, &abs, false),
            [
                format!("{}/Shared/", root.display()),
                format!("{}/sibling/", root.display())
            ]
        );
        assert!(at("nope/").is_empty());
        assert!(complete_paths(None, "src", false).is_empty());
        assert_eq!(at("~"), ["~/"]);
        // After `@`: files too (a link to a file is one), directories still end in `/`; none with a space.
        fs::write(root.join("proj/src/main.rs"), "x").unwrap();
        fs::write(root.join("proj/my notes.md"), "x").unwrap();
        let files = |p: &str| complete_paths(Some(&cwd), p, true);
        assert_eq!(files("n"), ["note-link", "notes.md"]);
        assert_eq!(files("src/"), ["src/main.rs"]);
        assert_eq!(files("../proj/s"), ["../proj/src/"]);
        assert!(!files("").iter().any(|p| p.contains(' ') || p == "broken"));
    }
}
