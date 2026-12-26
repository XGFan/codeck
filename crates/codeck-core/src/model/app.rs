use serde::{Deserialize, Serialize};
use specta::Type;
use specta_typescript::Number;

#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DataRootSource {
    /// Override saved in the app's settings.json.
    Settings,
    /// `$CLAUDE_CONFIG_DIR`.
    Env,
    /// `~/.claude`.
    Default,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    pub data_root: String,
    pub data_root_source: DataRootSource,
    pub data_root_exists: bool,
    pub cache_dir: String,
    pub schema_version: u32,
    /// The zone the statistics' days are in (`Asia/Shanghai`); `None` when the system does not say.
    pub time_zone: Option<String>,
}

#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum IndexPhase {
    #[default]
    Idle,
    Scanning,
    IndexingText,
    Error,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub phase: IndexPhase,
    pub files_total: u32,
    pub files_done: u32,
    #[specta(type = Number)]
    pub bytes_total: f64,
    #[specta(type = Number)]
    pub bytes_done: f64,
    pub sessions_total: u32,
    /// Full-text backlog is empty; search results are complete.
    pub text_ready: bool,
    pub error: Option<String>,
}

/// Where a slash command comes from, as claude's `initialize` says.
#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SlashSource {
    /// Claude Code's own command or bundled skill.
    Builtin,
    /// The user's command or skill (`<data root>/commands`, `<data root>/skills`).
    User,
    /// The Project's (`<cwd>/.claude/commands`, `<cwd>/.claude/skills`).
    Project,
    /// An enabled plugin's.
    Plugin,
    /// A skill synced from claude.ai.
    Synced,
    /// Anything else (a dynamic workflow, an MCP prompt).
    Other,
}

/// What a built-in command's terminal panel shows, read-only (`/status`, `/hooks`, `/permissions`, `/skills`).
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlashView {
    pub sections: Vec<SlashViewSection>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlashViewSection {
    pub title: String,
    pub rows: Vec<SlashViewRow>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlashViewRow {
    pub label: String,
    pub value: String,
    /// Where it comes from (`User settings`, a plugin).
    pub note: Option<String>,
}

/// What CoDeck does with a slash command (see `codeck_core::slash::KNOWN`).
#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SlashHandling {
    /// Sent to the Session as typed.
    Text,
    /// CoDeck's own screen or command instead of the terminal's panel.
    Native,
    /// A read-only view of what the terminal's panel shows.
    View,
    /// Needs the terminal: refused here.
    Terminal,
    /// Only means something in a terminal: refused here.
    TerminalOnly,
}

/// A slash command offered for completion while driving.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlashCommand {
    /// As typed, without the slash: `compact`, `review`, `oh-my-claudecode:ask`.
    pub name: String,
    pub description: Option<String>,
    /// What to type after the name (`<model>`, `[on|off]`).
    pub argument_hint: Option<String>,
    /// Other names it runs under (`cost` for `usage`).
    pub aliases: Vec<String>,
    pub source: SlashSource,
    pub handling: SlashHandling,
    /// What CoDeck does when it is typed with arguments (`/fast on` runs where `/fast` opens a panel).
    pub args_handling: SlashHandling,
    /// For iPhone builds before `handling` (they refuse it while busy): a built-in not sent as text.
    pub interactive: bool,
}
