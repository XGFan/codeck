use serde::{Deserialize, Serialize};
use specta::Type;
use specta_typescript::Number;

use super::common::{AgentId, BranchChoice, NodeId, SessionId, TokenTotals, TranscriptScope};

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptRequest {
    pub session_id: SessionId,
    pub scope: TranscriptScope,
    pub branch_choices: Vec<BranchChoice>,
    pub include_hidden: bool,
}

/// The whole selected path of a Session (or Subagent Run) with capped content.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Transcript {
    pub session_id: SessionId,
    pub scope: TranscriptScope,
    /// A fingerprint of what is shown: the same revision, the same content (`TranscriptChanges`).
    #[specta(type = Number)]
    pub revision: f64,
    pub nodes: Vec<Node>,
    pub branch_points: Vec<BranchPoint>,
    pub hidden_count: u32,
    pub inherited: Option<InheritedRange>,
    pub subagents: Vec<SubagentRun>,
    pub workflows: Vec<WorkflowRun>,
    pub orphan_subagent_ids: Vec<AgentId>,
}

/// What makes a `Transcript` the client has the current one (ADR-0022): its first `keep` nodes stay, but for
/// `changed`, and `added` come after them. `None`: that field is as it was.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptChanges {
    #[specta(type = Number)]
    pub revision: f64,
    pub keep: u32,
    /// By their index.
    pub changed: Vec<(u32, Node)>,
    pub added: Vec<Node>,
    pub hidden_count: u32,
    pub inherited: Option<InheritedRange>,
    pub branch_points: Option<Vec<BranchPoint>>,
    pub subagents: Option<Vec<SubagentRun>>,
    pub workflows: Option<Vec<WorkflowRun>>,
    pub orphan_subagent_ids: Option<Vec<AgentId>>,
}

/// Fork-inherited prefix of the transcript.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InheritedRange {
    pub origin_session_id: SessionId,
    pub origin_title: Option<String>,
    pub last_inherited_id: NodeId,
    pub count: u32,
}

/// UI renders `‹ i/n ›` before the node `selected_head_id`.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BranchPoint {
    pub anchor_key: String,
    pub selected_head_id: NodeId,
    pub options: Vec<BranchOption>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BranchOption {
    pub head_id: NodeId,
    pub preview: String,
    #[specta(type = Option<Number>)]
    pub timestamp_ms: Option<f64>,
    pub reply_count: u32,
    pub is_main_line: bool,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    pub id: NodeId,
    #[specta(type = Option<Number>)]
    pub timestamp_ms: Option<f64>,
    pub hidden: bool,
    pub inherited: bool,
    pub body: NodeBody,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NodeBody {
    UserPrompt {
        text: String,
        images: Vec<ImageRef>,
        origin: PromptOrigin,
        /// The messages a prompt relayed from other agents holds, in order (`origin` `Teammate` or
        /// `Peer`); empty for any other prompt. `text` keeps the prompt as recorded.
        relayed: Vec<RelayedMessage>,
    },
    Assistant {
        message_id: Option<String>,
        model: Option<String>,
        blocks: Vec<AssistantBlock>,
        usage: Option<TokenTotals>,
        is_api_error: bool,
    },
    CompactBoundary {
        trigger: Option<String>,
        #[specta(type = Option<Number>)]
        pre_tokens: Option<f64>,
    },
    CompactSummary {
        text: String,
    },
    System {
        subtype: String,
        level: Option<String>,
        /// Empty when the entry carries nothing beyond its envelope (e.g. `agents_killed`); the
        /// viewer then words it by `subtype`.
        text: String,
    },
    /// A tool result not absorbed into its call (the call is not on the shown path).
    ToolResult {
        text: String,
    },
    Attachment {
        attachment_type: String,
        text: String,
    },
    Unknown {
        entry_type: String,
        raw_json: String,
    },
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum PromptOrigin {
    Human,
    /// `<command-name>name</command-name>…<command-args>args</command-args>`.
    Command {
        name: String,
        args: String,
        /// Claude Code recorded it as a `system` / `local_command` entry (`/context`,
        /// `/rename`…; `/model`, `/effort` and `!` commands are `user` entries): the terminal's
        /// Rewind list has only what is recorded as `user` entries, so not this one (2.1.329).
        system: bool,
    },
    CommandOutput,
    /// A background task's notice (`<task-notification>`): an agent, a shell command, a Monitor,
    /// a Workflow…; `summary` is unescaped.
    TaskNotification {
        task_id: Option<String>,
        tool_use_id: Option<String>,
        status: Option<String>,
        summary: Option<String>,
    },
    /// A message from another Claude session of an agent team
    /// (`<teammate-message teammate_id="…" color="…" summary="…">`); not typed by the user.
    Teammate {
        teammate_id: Option<String>,
        color: Option<String>,
        summary: Option<String>,
    },
    /// In a Subagent Run: a message its parent sent it (SendMessage) while it worked or after it
    /// stopped (`origin.kind` `coordinator`); not typed by the user. The text has Claude Code's
    /// wrapper sentences removed.
    Coordinator,
    /// A message another agent sent with SendMessage, or a plugin's; not typed by the user.
    /// Claude Code marks one that arrives while the Session is idle as meta and records one that
    /// arrives while it works as a queued command; both are shown.
    Peer {
        source: PeerSource,
        /// The sender: the other Session's name, the agent's, the plugin's.
        from: Option<String>,
    },
    Meta,
}

/// One message of a prompt relayed from other agents: a `<teammate-message>`, a
/// `<cross-session-message>` or `<agent-message>` block, or a plugin's text.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RelayedMessage {
    /// The sender: the teammate's id, the other Session's name (else its address), the agent's
    /// id, the plugin's name.
    pub from: Option<String>,
    /// A `<cross-session-message>`'s `from` (`uds:…`): what a SendMessage to that Session names.
    pub address: Option<String>,
    pub color: Option<String>,
    /// The tag's `summary`.
    pub summary: Option<String>,
    /// What is inside the tag (for a plugin: after its opening line), trimmed.
    pub body: String,
    /// One line for it: its `summary`; a JSON message's `summary`, else its `type`; else its
    /// first line.
    pub preview: String,
    /// What a teammate's JSON message says, for the kinds known here; any other is a report.
    pub event: Option<TeammateEvent>,
}

/// What a teammate's JSON message says. `who`: the message's `from`, else the tag's teammate.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TeammateEvent {
    /// Its round ended with a result (`idle_notification` with `result`, since claude 2.1.251);
    /// `failed`: `idleReason` `failed`.
    Done {
        who: Option<String>,
        result: String,
        failed: bool,
    },
    /// Its round ended, nothing more said.
    Idle { who: Option<String> },
    /// Its round failed without a result (`failureReason`).
    Failed {
        who: Option<String>,
        reason: Option<String>,
    },
    /// It shut down: `shutdown_approved` from it, or (`system`) `teammate_terminated` from
    /// `system` naming it ("X has shut down.").
    Exited { who: Option<String>, system: bool },
    /// A task was assigned (`task_assignment`); `who`: who assigned it.
    Task {
        who: Option<String>,
        task_id: Option<String>,
        subject: Option<String>,
    },
}

/// Where a [`PromptOrigin::Peer`] message came from.
#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PeerSource {
    /// Another claude Session (`<cross-session-message from-name="…">`).
    Session,
    /// A Subagent or Teammate of this Session (`<agent-message from="…">`).
    Agent,
    /// A plugin (`The <name> plugin sent a message:`).
    Plugin,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
// Tool calls are the most common block, so boxing them would not save memory.
#[allow(clippy::large_enum_variant)]
pub enum AssistantBlock {
    Text {
        text: String,
    },
    /// Omitted when empty.
    Thinking {
        text: String,
    },
    ToolCall(ToolCall),
    Unknown {
        block_type: String,
        raw_json: String,
    },
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_use_id: String,
    pub name: String,
    /// Tool input with string values capped at 4 KB each.
    pub input_json: String,
    pub input_truncated: bool,
    pub result: Option<ToolResult>,
    pub subagent_id: Option<AgentId>,
    pub workflow_run_id: Option<String>,
    pub notification_node_id: Option<NodeId>,
    /// Code Mode: set on a `REPL` call (Claude's code).
    pub code: Option<CodeRun>,
    /// Code Mode: the `REPL` call whose code made this call. Such calls are blocks of that call's
    /// message, right after it and in the order the code made them.
    pub via_code: Option<String>,
}

/// What a `REPL` call's code did (Code Mode, docs/spec.md「Code Mode」).
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodeRun {
    /// How many tool calls the code made: the blocks after it that name it in `via_code`.
    pub call_count: u32,
    /// What the code returned or threw; `None` until it is sent back.
    pub outcome: Option<CodeOutcome>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CodeOutcome {
    /// The code threw: `text` is the error.
    pub is_error: bool,
    /// The returned value (as the REPL prints it) or the error; capped at 2 KB / 40 lines.
    pub text: String,
    /// `<log>` lines; capped like `text`.
    pub log: String,
    /// `text` or `log` was capped.
    pub truncated: bool,
    /// How long the code ran.
    #[specta(type = Option<Number>)]
    pub duration_ms: Option<f64>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolResult {
    pub is_error: bool,
    #[specta(type = Option<Number>)]
    pub timestamp_ms: Option<f64>,
    /// Capped at 2 KB / 40 lines.
    pub text: String,
    pub images: Vec<ImageRef>,
    #[specta(type = Number)]
    pub total_bytes: f64,
    pub truncated: bool,
    pub persisted: Option<PersistedRef>,
    /// Capped (≤ 8 KB, whole fields dropped) subset of `toolUseResult`:
    /// Bash {stdout,stderr,interrupted,returnCodeInterpretation,backgroundTaskId},
    /// AskUserQuestion {questions,answers,annotations}, Task* {task,statusChange}, Edit {structuredPatch?}.
    pub extra_json: Option<String>,
}

/// Output offloaded to `<session dir>/tool-results/<file_name>`.
#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersistedRef {
    pub file_name: String,
    #[specta(type = Number)]
    pub size_bytes: f64,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    pub node_id: NodeId,
    pub ordinal: u32,
    pub media_type: String,
    #[specta(type = Number)]
    pub bytes: f64,
    pub tool_use_id: Option<String>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SubagentRun {
    pub agent_id: AgentId,
    pub agent_type: Option<String>,
    pub description: Option<String>,
    pub name: Option<String>,
    pub parent_agent_id: Option<AgentId>,
    pub spawn_depth: u32,
    pub tool_use_id: Option<String>,
    pub workflow_run_id: Option<String>,
    pub is_async: bool,
    pub status: Option<String>,
    pub model: Option<String>,
    pub message_count: u32,
    pub tool_call_count: u32,
    pub tokens: TokenTotals,
    #[specta(type = Option<Number>)]
    pub started_ms: Option<f64>,
    #[specta(type = Option<Number>)]
    pub ended_ms: Option<f64>,
    pub prompt_preview: Option<String>,
    /// Agent tool_result text, else the task-notification summary; for a background run, the
    /// task-notification's result, else its summary (`None` until it arrives); for a teammate, its
    /// latest result or report on the Main Line.
    pub final_text: Option<String>,
    /// A teammate (an Agent call with `name` that joined the agent team): it goes idle between
    /// messages instead of ending; `status` is `running`, `idle` or `exited`.
    pub teammate: bool,
    /// A teammate's color (as Claude Code names it, e.g. `blue`).
    pub color: Option<String>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowPhase {
    pub index: u32,
    pub title: String,
    pub detail: Option<String>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowAgent {
    pub agent_id: AgentId,
    pub label: Option<String>,
    pub phase_index: Option<u32>,
    pub state: Option<String>,
    pub model: Option<String>,
    #[specta(type = Number)]
    pub tokens: f64,
    pub tool_calls: u32,
    #[specta(type = Number)]
    pub duration_ms: f64,
    pub result_preview: Option<String>,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowRun {
    pub run_id: String,
    pub name: Option<String>,
    pub summary: Option<String>,
    pub status: Option<String>,
    pub tool_use_id: Option<String>,
    pub phases: Vec<WorkflowPhase>,
    pub agents: Vec<WorkflowAgent>,
    #[specta(type = Option<Number>)]
    pub duration_ms: Option<f64>,
    #[specta(type = Option<Number>)]
    pub total_tokens: Option<f64>,
}

#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ToolPart {
    Input,
    Output,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolDetailRequest {
    pub session_id: SessionId,
    pub scope: TranscriptScope,
    pub tool_use_id: String,
    pub part: ToolPart,
}

#[derive(Serialize, Deserialize, Type, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum DetailSource {
    Inline,
    PersistedFile,
    Missing,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ToolDetail {
    pub text: String,
    /// Capped at 8 MB.
    pub truncated: bool,
    #[specta(type = Number)]
    pub total_bytes: f64,
    pub source: DetailSource,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImageRequest {
    pub session_id: SessionId,
    pub scope: TranscriptScope,
    pub image: ImageRef,
}

#[derive(Serialize, Deserialize, Type, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ImageData {
    pub media_type: String,
    pub data_base64: String,
}
