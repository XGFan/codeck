use serde::{Deserialize, Serialize};
use specta::Type;
use specta_typescript::Number;

use super::{
    FileRole, ForkOrigin, LiveState, ProjectId, SessionId, TimeRange, TitleSource, TokenTotals,
};

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectSummary {
    pub id: ProjectId,
    pub path: String,
    pub display_name: String,
    /// The project directory no longer exists on disk.
    pub missing: bool,
    pub session_count: u32,
    #[specta(type = Number)]
    pub last_active_ms: f64,
}

#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum SessionSort {
    #[default]
    LastActive,
    Created,
    Messages,
    /// Sorts by output tokens (main + subagents).
    Tokens,
    /// Sorts by API cost (main + subagents).
    Cost,
}

/// Stats drill-down filter; days are local calendar days.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Drill {
    /// `day` is `YYYY-MM-DD` (sessions with a billed request on that local day).
    Day { day: String },
    /// Sessions with a billed request of any listed model (empty matches none).
    Model { models: Vec<String> },
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionQuery {
    /// Sessions started in or editing any of these Projects; empty = all.
    pub project_ids: Vec<ProjectId>,
    pub sort: SessionSort,
    pub descending: bool,
    pub time_range: Option<TimeRange>,
    pub drill: Option<Drill>,
}

/// One completed haa Worker Task dispatched by a Main Session (`<haa_home>/usage.jsonl`).
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HaaTask {
    /// Worker name in haa.
    pub worker: Option<String>,
    /// Worker's session id in its backend (agy conversation, codex thread, pi session), when recorded.
    pub session_id: Option<SessionId>,
    /// Short task title, when provided.
    pub title: Option<String>,
    /// Opening excerpt of the task prompt sent to the Worker.
    pub task: Option<String>,
    /// Terminal task status (`done`, `failed`, `aborted`, etc.).
    pub status: Option<String>,
    /// Full model identifier used by the Worker.
    pub model: Option<String>,
    /// Backend that ran the Task: `agy`, `codex` or `pi`.
    pub backend: String,
    /// Task completion time in unix-epoch milliseconds (parsed from `ts`).
    #[specta(type = Number)]
    pub ended_ms: f64,
    /// Task duration in milliseconds, when recorded.
    #[specta(type = Option<Number>)]
    pub duration_ms: Option<f64>,
}

/// A haa Worker a Session dispatched, gathered from its Task records (`<haa_home>/usage.jsonl`): the sidebar
/// lists it under that Session, and opening it goes to where the Session launched it.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HaaWorkerRef {
    /// Worker name in haa.
    pub name: Option<String>,
    /// Worker's session id in its backend, when recorded.
    pub session_id: Option<SessionId>,
    /// Title of its first Task, else that Task's opening.
    pub title: Option<String>,
    /// Backend it ran on: `agy`, `codex` or `pi`.
    pub backend: String,
    /// When its first Task started (its end minus its duration; the end when no duration was recorded), in
    /// unix-epoch milliseconds: when the dispatching Session launched it.
    #[specta(type = Number)]
    pub started_ms: f64,
    /// How many of its Tasks are recorded.
    pub tasks: u32,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    pub id: SessionId,
    pub project_id: ProjectId,
    pub title: String,
    pub title_source: TitleSource,
    #[specta(type = Number)]
    pub created_ms: f64,
    #[specta(type = Number)]
    pub last_active_ms: f64,
    /// When the latest user input on the main conversation was sent (`created_ms` when there is none): unlike
    /// `last_active_ms`, replies and tool runs leave it alone. The sidebar orders by it.
    #[specta(type = Number)]
    pub last_prompt_ms: f64,
    pub message_count: u32,
    pub tool_call_count: u32,
    pub subagent_count: u32,
    /// Main + all subagents.
    pub tokens: TokenTotals,
    /// API cost in USD, main + all subagents (see `pricing`); unpriced messages count as 0.
    #[specta(type = Number)]
    pub cost: f64,
    /// Assistant messages whose model has no price.
    pub unpriced_messages: u32,
    pub git_branch: Option<String>,
    pub live: Option<LiveState>,
    pub fork_origin: Option<ForkOrigin>,
    pub primary_model: Option<String>,
    /// Projects whose files an edit tool (main or Subagent) wrote, `project_id` included if edited.
    pub edited_project_ids: Vec<ProjectId>,
    /// haa Workers this Session dispatched, latest launched first (filled by the Engine from haa's records).
    pub haa_workers: Vec<HaaWorkerRef>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SourceFile {
    pub path: String,
    #[specta(type = Number)]
    pub size: f64,
    pub role: FileRole,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForkChild {
    pub session_id: SessionId,
    pub title: String,
    #[specta(type = Number)]
    pub created_ms: f64,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub cwd: Option<String>,
    /// `cwd` is not a directory any more (a removed worktree): the Session cannot be resumed there.
    pub cwd_missing: bool,
    pub project_path: String,
    pub project_missing: bool,
    #[specta(type = Number)]
    pub duration_ms: f64,
    pub models: Vec<String>,
    pub tokens_main: TokenTotals,
    pub tokens_subagents: TokenTotals,
    /// Cost per model (main + subagents), most expensive first.
    pub model_costs: Vec<ModelCost>,
    /// Output tokens per second while replies were being written (main + subagents); `None` when no request was
    /// timed (only the claude CoDeck starts reports it).
    #[specta(type = Option<Number>)]
    pub output_speed: Option<f64>,
    /// The main conversation's turns with a timed request, oldest first.
    pub turn_speeds: Vec<TurnSpeed>,
    pub versions: Vec<String>,
    pub files: Vec<SourceFile>,
    pub forks: Vec<ForkChild>,
    /// The Session this one is carried on in (it was moved to the background and its whole
    /// conversation copied there): the app opens that one instead. `None` for a listed Session.
    pub superseded_by: Option<String>,
    pub failed_lines: u32,
    /// `claude --resume <id>`.
    pub resume_command: String,
    /// haa Worker Tasks owned by this Session, ordered by `ended_ms` ascending.
    pub haa_tasks: Vec<HaaTask>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TurnSpeed {
    pub prompt_id: String,
    #[specta(type = Number)]
    pub tokens_per_sec: f64,
}

/// What some messages of a main conversation took together (a turn's), as far as each is known.
#[derive(Serialize, Deserialize, Type, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TurnStats {
    /// The last message's.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// When the last message was complete.
    #[specta(type = Option<Number>)]
    pub ended_ms: Option<f64>,
    #[specta(type = Number)]
    pub output_tokens: f64,
    /// `None` when the model of one of them has no price.
    #[specta(type = Option<Number>)]
    pub cost: Option<f64>,
    /// From the first request to the first event of its reply.
    #[specta(type = Option<Number>)]
    pub first_response_ms: Option<f64>,
    /// Output tokens per second, as [`SessionDetail::output_speed`].
    #[specta(type = Option<Number>)]
    pub output_speed: Option<f64>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelCost {
    pub model: String,
    #[specta(type = Number)]
    pub cost: f64,
    /// Messages of this model without a price (all of them, or none).
    pub unpriced_messages: u32,
}
