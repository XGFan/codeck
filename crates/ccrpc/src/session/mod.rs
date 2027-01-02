//! The Controlled Session: one engine thread owns the Holder connection, the Process File view
//! and the transcript tail; it executes commands in order and emits events. Commands that wait
//! keep ticking, so events keep flowing while they wait, and stdin is still read: commands that
//! neither write to the Pane nor wait are answered at once, `abort` runs once the waiting command
//! has pressed its last key, the rest run after it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::analysis_records::{self, Outcome, Record};
use crate::analyze::{self, Analyzer};
use crate::history::{self, HistoryWorker};
use crate::hook::{self, HookMsg, HookServer};
use crate::layout::{self, Layout, LayoutKind, Library, Meaning, Select};
use crate::locate::{self, Roots};
use crate::procfile::{self, ProcessFile};
use crate::pty::{self, HolderConn, key};
use crate::recognize::{self, PermissionDialog};
use crate::rpc::{self, Answer, Command, Decision, Out, Request, RpcError};
use crate::screen::Screen;
use crate::tail::{self, BgTask, BlockKind, QueueItem, Queued, Tailer, TaskKind, TxEvent};
use crate::toh::{self, Pane};
use crate::wake::{FsWatch, Wake};

mod announce;
mod btw;
mod code_calls;
mod drive;
mod fork;
mod guardrails;
mod hooks;
mod mcp;
mod model;
mod pending_texts;
mod reported;
mod requests;
mod rewind;
mod startup;
mod tasks;
mod turn;

use self::announce::Announced;
pub use self::fork::ForkJob;
use self::guardrails::GuardrailLedger;
use self::model::Model;
use self::requests::{HookPrompt, HookRequest, PreTool};
use self::rewind::RewindReq;
pub use self::startup::{Reported, cmd_attach, cmd_new, resolve_target};
use self::turn::{Marks, TurnTracker, Typed};

pub const PROTOCOL: u32 = 6;
/// Longest wait between two looks while a command waits.
const TICK: Duration = Duration::from_millis(50);
/// Longest wait between two looks when idle (file, Holder and stdin events wake earlier).
const IDLE_TICK: Duration = Duration::from_millis(250);
/// A turn whose Session went idle without a Stop (Escape, a deny that interrupts) ends as aborted
/// after this long (Stop arrives before idle).
const ABORT_GRACE: Duration = Duration::from_millis(1500);
/// The same for a turn moved to a background claude (agents page): a claimed spare reads idle
/// until it takes the interrupted reply up again.
const MOVED_GRACE: Duration = Duration::from_secs(5);
/// After Stop, how long to wait for the transcript to catch up (the turn's last message and its
/// `turn_duration` marker are written around the same moment) before `turn_end`.
const STOP_CATCH_UP: Duration = Duration::from_secs(2);
/// `settled` is said only after the Session has been idle this long: right after Stop, Claude
/// Code starts a turn of its own for what it queued (a background task's notification).
const STOP_SETTLE: Duration = Duration::from_secs(1);
/// A `prompt` that is a slash command and left the input box is a command without a record
/// (a panel) when neither a record nor a turn shows up this long after.
const COMMAND_QUIET: Duration = Duration::from_secs(2);
/// How long `compact` waits for the compact boundary (a long conversation takes a while to sum up).
const COMPACT_TIMEOUT: Duration = Duration::from_secs(600);
/// Idle this long without a compact boundary: the compaction failed or was aborted.
const COMPACT_IDLE: Duration = Duration::from_secs(5);
/// `edit_queue` is done this long after the last item `↑` took back (all are written at once).
const POP_SETTLE: Duration = Duration::from_millis(300);
/// `input needed` without an AskUserQuestion from the plugin becomes `dialog` after this long.
const CLASSIFY_GRACE: Duration = Duration::from_millis(500);
/// How often the plugin's record of a question is read while the Process File says `input needed`.
const RECORD_REREAD: Duration = Duration::from_millis(500);
/// After `exit` dismissed Claude Code's question about running tasks, the Process File still says
/// `waiting` for a moment (its writes are throttled): not reported as waiting for this long.
const EXIT_QUESTION_GRACE: Duration = Duration::from_secs(2);
/// A permission prompt whose dialog matches no request is reported as `dialog` (or analyzed)
/// after this long.
const MATCH_GRACE: Duration = Duration::from_secs(1);
/// How long a main-line permission request waits for its dialog's options to be read off the
/// screen before it is announced without them.
const OPTIONS_GRACE: Duration = Duration::from_secs(1);
/// After an answer went back through a hook, the Process File and the screen still show the
/// closing dialog for a moment: nothing is announced or reclassified meanwhile.
const ANSWER_SETTLE: Duration = Duration::from_millis(1500);
/// claude's Process File is there but its plugin never checked in: not controllable.
const CHECKIN_GRACE: Duration = Duration::from_secs(5);
/// The layout ids of the startup trust dialogs, for the folder claude starts in and for an
/// `--add-dir` one (built into the recognizer, not the library).
const TRUST_LAYOUT: &str = "trust_folder";
const TRUST_ADD_DIR_LAYOUT: &str = "trust_add_dir";
/// A dialog ignores keys for a moment after it appears (against accidental answers): keys that
/// answer one wait until it has been up this long.
const DIALOG_SETTLE: Duration = Duration::from_millis(500);
/// No Process File yet while claude runs: report the startup screen after this long.
const STARTUP_DIALOG_AFTER: Duration = Duration::from_secs(3);
/// The same while claude has drawn nothing: something is wrong by then.
const STARTUP_BLANK_AFTER: Duration = Duration::from_secs(20);
/// Keys are written apart so Claude Code reads each one on its own: at least this long, and up to
/// [`KEY_SETTLE`] while the screen has not reacted yet.
const KEY_MIN_GAP: Duration = Duration::from_millis(50);
const KEY_SETTLE: Duration = Duration::from_millis(80);
/// PTY size ccrpc switches to when the screen cannot be read or written at the size people's
/// Clients set (a typical terminal, the size Claude Code is laid out for), and starts new Panes at
/// (ADR-0001).
pub const WORK_SIZE: (u16, u16) = (120, 40);
/// After switching to [`WORK_SIZE`], screens are not taken for anything until Claude Code has had
/// this long to redraw.
const GROW_SETTLE: Duration = Duration::from_millis(800);
/// The oldest and newest Claude Code the built-in layouts and the end-to-end tests passed on. What
/// a version in between showed is still recognized (older wordings are kept). The newest is raised
/// at the end of an adaptation: docs/adapt-claude.md.
pub const TESTED_CLAUDE_VERSIONS: (&str, &str) = ("2.1.316", "2.1.358");

/// Whether `version` is within [`TESTED_CLAUDE_VERSIONS`].
pub fn tested_claude(version: &str) -> bool {
    let (oldest, newest) = TESTED_CLAUDE_VERSIONS;
    let v = version_parts(version);
    v.len() == 3 && v >= version_parts(oldest) && v <= version_parts(newest)
}

/// `2.1.357` as numbers; what follows a part that is not one is left out.
fn version_parts(version: &str) -> Vec<u32> {
    version.split('.').map_while(|p| p.parse().ok()).collect()
}
/// At most this many analyses an hour.
const MAX_ANALYSES_PER_HOUR: usize = 10;

/// A feedback draft as the caller gets it: `title`, `tool_use_id`, `input` (the `SendFeedback`
/// call, null when the transcript has none for the card).
fn public_draft(d: &Value) -> Value {
    json!({"title": d["title"], "tool_use_id": d["tool_use_id"], "input": d["input"]})
}

/// Tools that never ask for permission themselves (their inner tools do).
const NO_PERMISSION_TOOLS: &[&str] = &["AskUserQuestion", "Agent", "Task"];
/// Tools whose approval is a menu of ways to go on, answered as a choice.
const CHOICE_TOOLS: &[&str] = &["ExitPlanMode"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WaitKind {
    Permission,
    Question,
    Dialog,
}

impl WaitKind {
    fn name(&self) -> &'static str {
        match self {
            WaitKind::Permission => "permission",
            WaitKind::Question => "question",
            WaitKind::Dialog => "dialog",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Starting,
    Idle,
    Busy,
    Waiting { kind: WaitKind, waiting_for: String },
    Exited,
}

impl State {
    fn name(&self) -> &'static str {
        match self {
            State::Starting => "starting",
            State::Idle => "idle",
            State::Busy => "busy",
            State::Waiting { .. } => "waiting",
            State::Exited => "exited",
        }
    }

    fn to_json(&self) -> Value {
        match self {
            State::Waiting { kind, waiting_for } => {
                json!({"state": "waiting", "waiting": {"kind": kind.name(), "waiting_for": waiting_for}})
            }
            s => json!({"state": s.name(), "waiting": null}),
        }
    }
}

/// Failure of a command: `(code, message)`.
type CmdErr = (&'static str, String);
/// An analysis's layout (or why there is none) and its record.
type AnalysisDone = (std::result::Result<Layout, String>, Record);
type CmdResult = std::result::Result<Value, CmdErr>;

fn err<T>(code: &'static str, msg: impl Into<String>) -> std::result::Result<T, CmdErr> {
    Err((code, msg.into()))
}

pub struct Engine {
    roots: Roots,
    /// ccrpc's state directory (check-ins, hook sockets).
    state_dir: PathBuf,
    /// The Session's hook socket, bound once claude is found.
    hooks: Option<HookServer>,
    /// Startup marker removed as soon as `hooks` binds (only set by `new --subscribe-hooks`).
    pub(super) starting_marker: Option<hook::StartingMarker>,
    /// Shared hook subscriptions read by the HookServer accept thread.
    hook_subs: Arc<RwLock<hook::HookSubscriptions>>,
    /// Extra hook events (outside `plugin::EVENTS`) registered via a companion plugin at launch.
    extra_hook_events: HashSet<String>,
    /// Blocking non-PermissionRequest hooks currently awaiting `answer_hook`.
    pending_hooks: Vec<hooks::PendingHook>,
    pending_hook_seq: u64,
    /// Opt-in MCP custom tool bridge (only present when launched with `--mcp-bridge` / `--tool`).
    mcp_bridge: Option<crate::mcp::McpBridgeServer>,
    /// In-flight custom tool calls awaiting `answer_tool_call`.
    pending_tool_calls: mcp::PendingToolCalls,
    /// Monotonic counter incremented when a blocking `UserPromptSubmit` hook blocks a prompt.
    blocked_prompt_seq: u64,
    /// Something typed by hand was in the input box as that prompt was blocked: Claude Code adds the
    /// prompt to it, so the box is left alone.
    blocked_over_draft: bool,
    pre_tools: VecDeque<PreTool>,
    /// Code Mode: the code running and the calls it makes, from the plugin's hooks.
    code_calls: code_calls::CodeCalls,
    /// The main line's text the terminal shows and the transcript does not have yet, from the
    /// plugin's MessageDisplay hook.
    pending_texts: pending_texts::PendingTexts,
    requests: Vec<HookRequest>,
    hook_prompts: VecDeque<HookPrompt>,
    hook_seq: u64,
    /// Background tasks the plugin reported (started, ended) since ccrpc connected.
    hook_tasks: Vec<BgTask>,
    /// When the Session went idle (for a turn that never got its Stop).
    idle_at: Option<Instant>,
    /// When the Process File appeared without a check-in.
    no_checkin_since: Option<Instant>,
    /// An answer just went back through a hook: no announcing until then.
    answered_until: Option<Instant>,
    /// `exit` is running: the question it asks first is answered by ccrpc, not reported as waiting.
    exiting: bool,
    /// When `exit` dismissed that question and failed with `tasks_running` ([`EXIT_QUESTION_GRACE`]).
    exit_dismissed_at: Option<Instant>,
    /// `get_messages` pages (its own thread).
    history: HistoryWorker,
    /// `get_messages` asked and not answered yet, oldest first.
    pages: VecDeque<PendingPage>,
    /// Main line's last model and context size; the permission mode the plugin last saw.
    model: Option<Model>,
    /// The effort level: the TUI's `◉ xhigh · /effort` mark, what `/effort` said it set, else
    /// the last reply's; none for a model without effort levels.
    effort: Option<String>,
    /// The effort level last known for each model (by display name) it was switched away from.
    model_efforts: HashMap<String, String>,
    /// Used tokens from the transcript, independently of the hook's capacity.
    context_tokens: Option<u64>,
    /// The capacity the latest main-line hook reported; `/model` and a new Session clear it.
    context_window: Option<std::num::NonZeroU32>,
    hook_mode: Option<String>,
    /// The mode line last seen (a dialog may cover it).
    screen_mode: Option<String>,
    /// `session_info` last sent.
    info_sent: Option<Value>,
    /// The Session's title (the transcript's last `custom-title`, else `ai-title`), read on as
    /// the transcript grows (`len`: its length when last read).
    title: Option<String>,
    title_tail: transcript::assemble::skeleton::TitleTail,
    title_len: Option<u64>,
    /// The feedback draft card last reported (`feedback_draft`), and since when it has been off
    /// the screen.
    feedback: Option<Value>,
    feedback_gone_since: Option<Instant>,
    btw: btw::BtwWatch,
    /// Screen generation last looked at for the mode line and the spinner, and when.
    looked_gen: u64,
    looked_at: Option<Instant>,
    /// `progress` last sent: (text, when).
    progress_sent: Option<(String, Instant)>,
    /// The engine cannot go on (no plugin, another ccrpc): `run` returns this error.
    fatal: Option<String>,
    /// `fatal` was already told to the caller by another event (a failed Fork): `run` returns
    /// it as [`Reported`].
    fatal_reported: bool,
    /// `new` made the Pane for a claude of its own (no `--fork`): one that never gets its
    /// Session ends with `start_failed`.
    pub(super) made_pane: bool,
    /// `new`: a prompt among claude's arguments may have gone in before the hook socket was bound
    /// (see [`Engine::see_launch_prompt`]).
    pub(super) launch_prompt_due: bool,
    /// claude's arguments, that prompt among them.
    pub(super) launch_args: Vec<String>,
    /// claude was idle before any turn.
    launch_idle: bool,
    /// The running turn is that prompt's: it goes through the limits only now.
    launch_turn: bool,
    /// claude is gone, or never came, before its Session had an id: `run` ends with
    /// `start_failed`.
    launch_failed: bool,
    /// The failed launch is claude not showing up in the Pane (`no_claude`), not claude ending.
    launch_no_claude: bool,
    /// The last startup screen reported was a trust dialog, and it was not answered Yes here:
    /// claude ending now means it was declined (`untrusted`).
    startup_trust: bool,
    /// When `ready` went out.
    ready_at: Option<Instant>,
    /// When the screen of a Pane still without claude was last read for claude's error.
    launch_looked: Option<Instant>,
    holder_id: String,
    shell_pid: u32,
    conn: HolderConn,
    out: Out,
    wake: Arc<Wake>,
    fs: FsWatch,
    /// PTY size last seen (people's Clients set it; ccrpc only when an operation failed).
    size: (u16, u16),
    /// When ccrpc last switched the PTY to [`WORK_SIZE`].
    grown_at: std::cell::Cell<Option<Instant>>,
    /// The Pane's claude: its exit ends the Session.
    claude_pid: Option<u32>,
    /// The background claude followed once the Pane's claude moved its conversation to the
    /// background (agents page): hooks, Process File and transcript are its from then on.
    followed: Option<u32>,
    /// The Pane's claude's `parkedJobId`, as last read.
    parked_job: Option<String>,
    /// Metadata caches for the Pane's and followed background claude's `<pid>.json` files.
    pane_pf_cache: procfile::ProcfileCache,
    followed_pf_cache: procfile::ProcfileCache,
    /// The Pane's claude's lock, kept while its conversation is followed in the background: no
    /// other ccrpc attaches meanwhile (even while the background claude is stopped).
    pane_lock: Option<std::fs::File>,
    claude_seen_at: Option<Instant>,
    last_locate: Option<Instant>,
    /// Check-ins from this Holder already looked for in the process table.
    checkins_seen: HashSet<u32>,
    pf: Option<ProcessFile>,
    session_id: Option<String>,
    /// `ready` went out: a sessionId learned from now on is announced (`started`).
    ready_sent: bool,
    tailer: Option<Tailer>,
    state: State,
    /// Raw `(status, waitingFor)` last read, with when it was first seen.
    raw_since: Option<((String, Option<String>), Instant)>,
    /// The main line's AskUserQuestion calls as the plugin recorded them, while the Process File
    /// says `input needed` ([`Self::refresh_recorded_asks`]).
    recorded_asks: Vec<requests::RecordedAsk>,
    /// When the plugin's record was last read.
    recorded_read_at: Option<Instant>,
    /// Turns: opened and ended by the plugin's hooks, with what each did.
    turns: TurnTracker,
    guardrails: GuardrailLedger,
    library: Library,
    analyzer: Option<Analyzer>,
    /// The analysis in flight: dialog signature and where its result arrives.
    analysis: Option<(String, Receiver<AnalysisDone>)>,
    /// Dialog signatures already analyzed (never twice).
    analyzed: HashSet<String>,
    analyses: VecDeque<Instant>,
    /// Numbers the choices announced (`choice:N`).
    choice_seq: u64,
    /// A rewind under way (the Rewind picker or its confirm page), and the ones numbered so far.
    rewind: Option<RewindReq>,
    rewind_seq: u64,
    /// The prompt a conversation restore went back before: the TUI's conversation ends before it
    /// until the transcript shows the next prompt.
    rewound: Option<String>,
    /// `new --fork`: the Fork still to be made (or done).
    fork: Option<ForkJob>,
    /// What went out for the current waiting.
    announced: Option<Announced>,
    /// Requests reported and not ended (`request_end` goes out once each is over).
    reported: reported::Reported,
    /// Numbers the dialogs and unrecognized screens reported (`dialog:N`, `unrecognized:N`).
    screen_seq: u64,
    startup_checked: Option<Instant>,
    startup_last: Option<Vec<String>>,
    /// The startup screens' request id: one for the whole startup (until the folder trust dialog
    /// or the Process File).
    startup_dialog: Option<String>,
    /// What the person typed (or a steer sent) waiting in Claude Code's own queue, oldest first:
    /// the transcript's queue minus task notifications and Teammate messages.
    queue: Vec<QueueItem>,
    /// The image files of what ccrpc sent that waits in that queue, by queue id.
    queue_images: HashMap<u64, Vec<String>>,
    /// The image files of the prompt or steer being sent: given to the queue item it becomes.
    pending_images: Option<Vec<String>>,
    marks: Marks,
    /// Requests that are over (answered here or elsewhere): never matched to a dialog again.
    resolved: HashSet<String>,
    /// The background tasks last sent (`tasks`).
    tasks_sent: Option<Vec<BgTask>>,
    procfile_warned: bool,
    exited: bool,
    /// Events are suppressed (initial settle).
    quiet: bool,
    /// stdin's lines (set by `run`).
    input: Option<Receiver<String>>,
    /// Lines read while a command ran and not served then: run after it, in order.
    deferred: VecDeque<String>,
    /// The running command has pressed its last key and only waits: an `abort` may run now.
    abort_point: bool,
    /// Compactions the transcript recorded since ccrpc connected, and what the last one said
    /// (`compact`'s result).
    compactions: u64,
    compacted: Option<Value>,
    /// A turn ended since the last `settled`: one goes out once the Session stays quiet.
    settle_armed: bool,
    /// When a command that may write to the Pane last ran : a turn it
    /// starts may not show yet.
    commanded_at: Option<Instant>,
}

/// How long after `ready` a `new` Pane may go without a claude process before `start_failed`.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);
/// From this long after `ready`, a `new` Pane without a claude process whose screen shows claude's
/// own error has failed: the shell needs a moment to start claude at all.
const LAUNCH_ERROR_AFTER: Duration = Duration::from_secs(5);
/// `start_failed` reads the Pane's screen once it has been still this long (the shell draws its
/// prompt after what claude left).
const LAUNCH_SCREEN_SETTLE: Duration = Duration::from_millis(300);

/// A `get_messages` being read on the history thread: answered once the page comes, in the order
/// the requests came (other commands go on meanwhile).
struct PendingPage {
    id: Option<String>,
    query: history::Query,
    path: PathBuf,
    rx: Receiver<Value>,
    /// Asked again after the Session changed (/clear) while it was read.
    tries: u8,
    deadline: Instant,
    /// The deadline was cut short by a SIGTERM.
    quitting: bool,
    /// The response, once known (sent when every earlier one is out).
    done: Option<Value>,
}

/// How long a `get_messages` may take (a transcript of tens of MB is read whole the first time).
const PAGE_TIMEOUT: Duration = Duration::from_secs(120);

/// How long pages still being read may hold up leaving after a SIGTERM.
const QUIT_PAGE_WAIT: Duration = Duration::from_secs(5);

/// Commands answered even while another one waits: they neither write to the Pane nor wait.
fn serves_in_wait(c: &Command) -> bool {
    matches!(
        c,
        Command::GetState
            | Command::GetScreen
            | Command::GetTasks
            | Command::GetToolResult { .. }
            | Command::GetImage { .. }
            | Command::SetLimits { .. }
            | Command::SubscribeHooks { .. }
            | Command::AnswerHook { .. }
            | Command::RegisterTools { .. }
            | Command::UnregisterTools { .. }
            | Command::SetTools { .. }
            | Command::AnswerToolCall { .. }
    )
}

/// Commands that write nothing to the Pane and wait for nothing: answered while another one
/// waits. `get_messages` too (its page is answered later), except while a Fork is made (the
/// transcript may still be the Origin Session's then: [`serves_in_wait`] only).
fn reads_only(c: &Command) -> bool {
    serves_in_wait(c) || matches!(c, Command::GetMessages { .. })
}

/// Whether a parsed input line is an `answer_hook` command (including malformed ones whose
/// `type` is `"answer_hook"`, so their `bad_request` response is returned immediately instead of
/// queuing behind commands waiting on the hook).
fn is_answer_hook_line(parsed: &std::result::Result<Request, RpcError>) -> bool {
    match parsed {
        Ok(Request {
            command: Command::AnswerHook { .. },
            ..
        }) => true,
        Err(RpcError {
            command: Some(cmd), ..
        }) => cmd == "answer_hook",
        _ => false,
    }
}

/// Whether a parsed input line is an `answer_tool_call` command (including malformed ones whose
/// `type` is `"answer_tool_call"`, so replies never deadlock behind deferred commands).
fn is_answer_tool_call_line(parsed: &std::result::Result<Request, RpcError>) -> bool {
    match parsed {
        Ok(Request {
            command: Command::AnswerToolCall { .. },
            ..
        }) => true,
        Err(RpcError {
            command: Some(cmd), ..
        }) => cmd == "answer_tool_call",
        _ => false,
    }
}

impl Engine {
    /// Connects to `pane`'s Holder. The PTY keeps the size people's Clients set: shown in the
    /// caller's UI and on ToH at once, either side may type (ADR-0001).
    pub fn open(roots: Roots, pane: &Pane, out: Out) -> Result<Engine> {
        let conn = HolderConn::connect(&pane.socket)?;
        let size = conn.size();
        let wake = Wake::new();
        conn.set_wake(wake.clone());
        let fs = FsWatch::new(wake.clone());
        Ok(Engine {
            roots,
            state_dir: hook::state_dir(),
            hooks: None,
            starting_marker: None,
            hook_subs: Arc::new(RwLock::new(hook::HookSubscriptions::default())),
            extra_hook_events: HashSet::new(),
            pending_hooks: Vec::new(),
            pending_hook_seq: 0,
            mcp_bridge: None,
            pending_tool_calls: mcp::PendingToolCalls::default(),
            blocked_prompt_seq: 0,
            blocked_over_draft: false,
            pre_tools: VecDeque::new(),
            code_calls: code_calls::CodeCalls::default(),
            pending_texts: pending_texts::PendingTexts::default(),
            requests: Vec::new(),
            hook_prompts: VecDeque::new(),
            hook_seq: 0,
            hook_tasks: Vec::new(),
            idle_at: None,
            no_checkin_since: None,
            answered_until: None,
            exiting: false,
            exit_dismissed_at: None,
            history: HistoryWorker::start(wake.clone()),
            pages: VecDeque::new(),
            model: None,
            effort: None,
            model_efforts: HashMap::new(),
            context_tokens: None,
            context_window: None,
            hook_mode: None,
            screen_mode: None,
            info_sent: None,
            title: None,
            title_tail: Default::default(),
            title_len: None,
            feedback: None,
            feedback_gone_since: None,
            btw: btw::BtwWatch::default(),
            looked_gen: u64::MAX,
            looked_at: None,
            progress_sent: None,
            fatal: None,
            fatal_reported: false,
            made_pane: false,
            launch_prompt_due: false,
            launch_args: Vec::new(),
            launch_idle: false,
            launch_turn: false,
            launch_failed: false,
            launch_no_claude: false,
            startup_trust: false,
            ready_at: None,
            launch_looked: None,
            holder_id: pane.id.clone(),
            shell_pid: pane.shell_pid,
            conn,
            out,
            wake,
            fs,
            size,
            grown_at: std::cell::Cell::new(None),
            claude_pid: None,
            followed: None,
            parked_job: None,
            pane_pf_cache: procfile::ProcfileCache::default(),
            followed_pf_cache: procfile::ProcfileCache::default(),
            pane_lock: None,
            claude_seen_at: None,
            last_locate: None,
            checkins_seen: HashSet::new(),
            pf: None,
            session_id: None,
            ready_sent: false,
            tailer: None,
            state: State::Starting,
            raw_since: None,
            recorded_asks: Vec::new(),
            recorded_read_at: None,
            turns: TurnTracker::new(),
            guardrails: GuardrailLedger::new(),
            library: Library::load(layout::library_dir()),
            analyzer: Analyzer::from_env(),
            analysis: None,
            analyzed: HashSet::new(),
            analyses: VecDeque::new(),
            choice_seq: 0,
            rewind: None,
            rewind_seq: 0,
            rewound: None,
            fork: None,
            announced: None,
            reported: Default::default(),
            screen_seq: 0,
            startup_checked: None,
            startup_last: None,
            startup_dialog: None,
            queue: Vec::new(),
            queue_images: HashMap::new(),
            pending_images: None,
            marks: Marks::default(),
            resolved: HashSet::new(),
            tasks_sent: None,
            procfile_warned: false,
            exited: false,
            quiet: false,
            input: None,
            deferred: VecDeque::new(),
            abort_point: false,
            compactions: 0,
            compacted: None,
            settle_armed: false,
            commanded_at: None,
        })
    }

    /// `new`'s `--max-turns` / `--max-budget-usd`.
    pub fn set_initial_limits(&mut self, max_turns: Option<u64>, max_budget_usd: Option<f64>) {
        self.guardrails
            .set_initial_limits(max_turns, max_budget_usd);
    }

    fn emit(&self, v: Value) {
        if self.quiet {
            return;
        }
        if crate::log::enabled() {
            let s = v.to_string();
            let short = if v["type"] == "block" {
                format!("block {} {}", v["kind"], v["uuid"])
            } else {
                s.chars().take(400).collect()
            };
            crate::clog!("out {short}");
            // Events carrying a screen: the whole of it, for looking into what was not recognized.
            if let Some(lines) = v["lines"].as_array() {
                crate::log::screen(lines.iter().filter_map(Value::as_str));
            }
        }
        self.out.send(&v);
    }

    /// A request event (`request_id` set): kept among the reported requests, so that its
    /// `request_end` goes out once it is over. One answered here is not reported again.
    pub(super) fn emit_request(&mut self, ev: Value) {
        self.sync_requests();
        if ev["request_id"]
            .as_str()
            .is_some_and(|id| self.reported.is_answered(id))
        {
            return;
        }
        for e in self.reported.upsert(ev.clone()) {
            self.emit(e);
        }
        self.emit(ev);
    }

    /// `request_end` for each reported request that is over now.
    fn sync_requests(&mut self) {
        let facts = reported::Facts {
            open: self.requests.iter().map(|r| r.id.clone()).collect(),
            open_hooks: self.pending_hooks.iter().map(|h| h.id.clone()).collect(),
            open_tool_calls: self
                .pending_tool_calls
                .iter()
                .map(|c| c.id.clone())
                .collect(),
            screen_question: self
                .pending_ask()
                .map(|p| p.id.clone())
                .filter(|id| !self.resolved.contains(id)),
            asked: self.pending_ask().map(|p| p.id.clone()),
            announced: match &self.announced {
                Some(Announced::Choice { id, .. } | Announced::Dialog(id)) => Some(id.clone()),
                _ => None,
            },
            startup_dialog: self.startup_dialog.clone().filter(|_| self.pf.is_none()),
            rewind: self.rewind.as_ref().and_then(|r| r.id.clone()),
            btw: self.btw.is_open(),
            waiting: matches!(self.state, State::Waiting { .. }),
        };
        for e in self.reported.sync(&facts, Instant::now()) {
            self.emit(e);
        }
    }

    /// A new `dialog:N` / `unrecognized:N` request id.
    pub(super) fn next_screen_id(&mut self, kind: &str) -> String {
        self.screen_seq += 1;
        format!("{kind}:{}", self.screen_seq)
    }

    /// Ends the reported `unrecognized` screens (the state moved on, or keys were sent since).
    fn end_unrecognized(&mut self) {
        for e in self.reported.end_type("unrecognized") {
            self.emit(e);
        }
    }

    fn locate_claude(&mut self) {
        if self.claude_pid.is_some() {
            return;
        }
        // A check-in from this Holder (its SessionStart ran): look now, not at the next scan.
        let checked_in = hook::checkin_pids(&self.state_dir, &self.holder_id)
            .into_iter()
            .fold(false, |new, pid| self.checkins_seen.insert(pid) || new);
        if !checked_in
            && self
                .last_locate
                .is_some_and(|t| t.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        self.last_locate = Some(Instant::now());
        if let Ok(table) = locate::process_table()
            && let Some(p) = locate::find_claude_under(&table, self.shell_pid)
        {
            self.claude_pid = Some(p.pid);
            self.pane_pf_cache.invalidate();
            self.followed_pf_cache.invalidate();
            self.claude_seen_at = Some(Instant::now());
            // Listen before reading the check-in: a SessionStart in between still reaches us.
            match HookServer::bind_with_subs(
                &self.state_dir,
                p.pid,
                self.wake.clone(),
                self.hook_subs.clone(),
            ) {
                Ok(h) => self.hooks = Some(h),
                Err(e) => self.fatal = Some(format!("{e:#}")),
            }
            self.starting_marker = None;
        }
    }

    /// Follows the plugin's check-in to the Session's transcript until one is found.
    fn follow_checkin(&mut self) {
        if self.tailer.is_some() {
            return;
        }
        let Some(pid) = self.followed.or(self.claude_pid) else {
            return;
        };
        let Some(c) = hook::read_checkin(&self.state_dir, pid) else {
            // Startup screens come before the Process File (and SessionStart may come after
            // them): only a Process File without a check-in means no plugin.
            if self.pf.is_some() {
                let since = *self.no_checkin_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= CHECKIN_GRACE && self.fatal.is_none() {
                    self.fatal = hook::checkin_problem(None, None);
                }
            }
            return;
        };
        // A check-in left by an earlier claude with the same pid (another Pane, or another
        // Session): wait for this one's.
        if c.holder_id != self.holder_id
            || self
                .pf
                .as_ref()
                .and_then(|p| p.session_id.as_deref())
                .is_some_and(|s| s != c.session_id)
        {
            let since = *self.no_checkin_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= CHECKIN_GRACE && self.fatal.is_none() {
                self.fatal = hook::checkin_problem(
                    Some(&c),
                    self.pf.as_ref().and_then(|p| p.session_id.as_deref()),
                )
                .or_else(|| hook::checkin_problem(None, None));
            }
            return;
        }
        if let Some(problem) = hook::checkin_problem(Some(&c), None) {
            self.fatal = Some(problem);
            return;
        }
        let mut path = PathBuf::from(&c.transcript_path);
        // The check-in is written at SessionStart: the files may have moved since (EnterWorktree).
        if !path.exists() {
            let cwd = self.pf.as_ref().and_then(|p| p.cwd.as_deref());
            if let Some(found) = locate::find_transcript(&self.roots, &c.session_id, cwd) {
                path = found;
            }
        }
        if !locate::is_transcript_path(&self.roots, &path) {
            self.fatal = Some(format!(
                "ccrpc 插件报到的 transcript 不在 Claude Code 的 projects 目录里：{}",
                path.display()
            ));
            return;
        }
        let history = path.exists();
        let cwd = Some(c.cwd).filter(|d| !d.is_empty());
        self.extra_hook_events.extend(c.extra_hooks);
        self.note_start_model(c.model.as_deref());
        self.switch_to(c.session_id, &path, history, HashSet::new(), cwd);
    }

    /// The Pane's claude moved its conversation to the background (agents page, docs/probes.md):
    /// it stays as the front end and shows the background claude running the job. Hooks, Process
    /// File and transcript are that claude's from then on (`session_changed` to its Session); keys
    /// still go to the Pane. A background claude that is gone (stopped) stays followed until its
    /// job runs again (opened again: another pid, the same Session).
    fn follow_moved(&mut self) {
        let Some(pane_pid) = self.claude_pid else {
            return;
        };
        if let (Some(b), Some(job)) = (self.followed, self.parked_job.as_deref())
            && let Some((changed, pf)) = self.followed_pf_cache.job_process_at(&self.roots, b, job)
        {
            if changed || self.pf.is_none() {
                self.pf = Some(pf.clone());
            }
            return;
        }
        let (pid, pf, sid, path) =
            match locate::moved(&self.roots, &self.state_dir, self.parked_job.as_deref()) {
                locate::Moved::In { pf, checkin } => {
                    let Some(pid) = pf.pid else { return };
                    if self.followed == Some(pid) {
                        return;
                    }
                    (
                        Some(pid),
                        Some(pf),
                        checkin.session_id,
                        PathBuf::from(checkin.transcript_path),
                    )
                }
                // Not seen so far: the conversation came back to the Pane's claude.
                locate::Moved::No if self.followed.is_some() => {
                    let Some(c) = hook::read_checkin(&self.state_dir, pane_pid) else {
                        return;
                    };
                    let pf = procfile::read(&self.roots, pane_pid);
                    (None, pf, c.session_id, PathBuf::from(c.transcript_path))
                }
                _ => return,
            };
        if !locate::is_transcript_path(&self.roots, &path) {
            return;
        }
        crate::clog!(
            "follow {} → claude {} session {sid}",
            self.followed.unwrap_or(pane_pid),
            pid.unwrap_or(pane_pid)
        );
        // What came before is reported first: the old transcript's last entries, the hook events
        // still queued on the old socket.
        loop {
            let evs = self.tailer.as_mut().map(|t| t.poll()).unwrap_or_default();
            for ev in evs {
                self.on_tx(ev);
            }
            if !self.tailer.as_ref().is_some_and(Tailer::behind) {
                break;
            }
        }
        if let Some(old) = self.hooks.take() {
            while let Some(m) = old.try_recv() {
                self.on_hook(m);
            }
            if self.followed.is_none() {
                self.pane_lock = old.into_lock();
            }
        }
        // The new Session's transcript starts with a copy of the one the Pane's claude ran (the
        // same job opened again is the same Session: nothing to switch).
        let mut copied = HashSet::new();
        if pid.is_none() {
            self.pane_lock = None;
        } else if self.followed.is_none()
            && let Some(c) = hook::read_checkin(&self.state_dir, pane_pid)
        {
            let old = PathBuf::from(c.transcript_path);
            if locate::is_transcript_path(&self.roots, &old) {
                copied = tail::entry_uuids(&old);
            }
        }
        match HookServer::bind_with_subs(
            &self.state_dir,
            pid.unwrap_or(pane_pid),
            self.wake.clone(),
            self.hook_subs.clone(),
        ) {
            Ok(h) => self.hooks = Some(h),
            Err(e) => {
                self.fatal = Some(format!("{e:#}"));
                return;
            }
        }
        self.followed = pid;
        self.followed_pf_cache.invalidate();
        self.pane_pf_cache.invalidate();
        if pf.is_some() {
            self.pf = pf;
        }
        // A turn running when the conversation moved goes on there.
        self.turns.moved();
        // Seen as it happens, the new transcript is read live: past the copy it holds only what
        // the background claude wrote since (the rest of a reply moved mid-turn). Found later
        // (attach), it is history.
        let history = path.exists() && (copied.is_empty() || !self.ready_sent);
        self.switch_to(sid, &path, history, copied, None);
    }

    /// Switches to the Session `sid` whose transcript is `path`. A transcript that already existed
    /// is read once as history: its blocks are not emitted, but prompts / enqueues still confirm
    /// commands and pending tools are known. One created afterwards (a new Session's first prompt,
    /// after /clear) is live and read by `tick`.
    /// `copied`: the uuids of the entries it starts with, copied from the Session it continues;
    /// they produce no events. `cwd`: where claude runs, as the check-in or hook says, for
    /// `session_changed` while there is no Process File yet (`new`).
    fn switch_to(
        &mut self,
        sid: String,
        path: &Path,
        history: bool,
        copied: HashSet<String>,
        cwd: Option<String>,
    ) {
        if self.session_id.as_deref() == Some(sid.as_str()) && self.tailer.is_some() {
            return;
        }
        // A Fork's first Session (from its check-in or its SessionStart) starts with a copy of
        // the Origin Session's entries.
        let copied = if copied.is_empty() && self.session_id.is_none() {
            self.fork_copied()
        } else {
            copied
        };
        let prev = self.session_id.replace(sid.clone());
        // A question recorded for the Session before is not this one's.
        self.recorded_asks.clear();
        self.recorded_read_at = None;
        // The first one after `ready` is `started` (`new`: the plugin checks in after the startup
        // screens).
        if prev.as_deref() != Some(sid.as_str()) && (prev.is_some() || self.ready_sent) {
            self.rewound = None;
            let cwd = self.pf.as_ref().and_then(|p| p.cwd.clone()).or(cwd);
            // Every request of the Session before is over, and the caller starts afresh: the
            // tasks and the queue go out again.
            if prev.is_some() {
                // A new Session has neither the old one's usage nor its hook-reported capacity.
                self.context_tokens = None;
                self.context_window = None;
                self.info_sent = None;
                self.clear_pending_hooks();
                self.clear_pending_tool_calls();
                self.reported.clear();
                self.announced = None;
                self.tasks_sent = None;
                self.queue.clear();
                self.queue_images.clear();
                self.emit(
                    json!({"type": "session_changed", "session_id": sid, "previous": prev,
                    "cwd": cwd}),
                );
            } else {
                self.emit(json!({"type": "started", "session_id": sid, "cwd": cwd}));
            }
        }
        self.title_tail = Default::default();
        self.code_calls = Default::default();
        self.pending_texts = Default::default();
        self.title_len = None;
        self.title = None;
        let mut t = Tailer::new(path);
        t.copied_from(copied);
        if history {
            // The first Session's history counts toward the limits (`attach`, `--resume`; not what
            // a Fork copied). One switched to later continues the ledger as it is.
            let seed_ledger = prev.is_none();
            loop {
                for ev in t.poll() {
                    match ev {
                        TxEvent::UserPrompt { uuid, text, images } => {
                            self.guardrails.seed_prompt();
                            self.marks.prompt(uuid, text, images)
                        }
                        TxEvent::Block(b)
                            if seed_ledger
                                && b.agent_id.is_none()
                                && b.kind == BlockKind::User
                                && b.text
                                    .as_deref()
                                    .is_some_and(transcript::assemble::prompt::is_interruption) =>
                        {
                            self.guardrails.seed_interruption();
                        }
                        TxEvent::Enqueued { id, content } => self.marks.enqueue(id, content),
                        TxEvent::Block(b) if b.agent_id.is_none() && b.kind == BlockKind::Text => {
                            self.turns.note_history_text(b.text.clone());
                        }
                        TxEvent::TurnEnd { .. } if seed_ledger => {
                            self.guardrails.seed_turn_end();
                        }
                        TxEvent::Usage {
                            main,
                            model,
                            effort,
                            usage,
                            logged_cost,
                            ..
                        } => {
                            if seed_ledger {
                                self.guardrails.record_usage(
                                    main,
                                    model.as_deref(),
                                    &usage,
                                    logged_cost,
                                );
                            }
                            if main {
                                self.note_main_usage(model.as_deref(), effort.as_deref(), &usage);
                            }
                        }
                        TxEvent::Setting { model, effort } => self.note_setting(model, effort),
                        _ => {}
                    }
                }
                if !t.behind() {
                    break;
                }
            }
        }
        // `get_messages` reads the history on its own thread: start now.
        self.history.warm(path);
        self.set_queue(t.queue());
        self.tailer = Some(t);
    }

    /// Hooks name the transcript where it is now. EnterWorktree and ExitWorktree move the Session's
    /// files to the project folder of the new directory, with no SessionStart and no new Session.
    pub(super) fn follow_relocated(&mut self, sid: Option<String>, path: Option<String>) {
        let (Some(sid), Some(path)) = (sid, path) else {
            return;
        };
        let path = PathBuf::from(path);
        if self.session_id.as_deref() != Some(sid.as_str())
            || self.tailer.as_ref().is_none_or(|t| t.main_path() == path)
            || !path.is_file()
            || !locate::is_transcript_path(&self.roots, &path)
        {
            return;
        }
        crate::clog!("transcript moved to {}", path.display());
        if let Some(t) = self.tailer.as_mut() {
            t.moved_to(&path);
        }
        self.history.warm(&path);
    }

    pub fn tick(&mut self) {
        // Pages are answered after the Session ended too (the transcript is still there).
        self.poll_pages();
        if self.exited || self.launch_failed {
            return;
        }
        if self.conn.poll_closed() {
            self.gone();
            return;
        }
        self.size = self.conn.size();
        self.locate_claude();
        if launch_timed_out(
            self.made_pane,
            self.claude_pid.is_some(),
            self.ready_at.map(|t| t.elapsed()),
        ) {
            self.launch_failed = true;
            self.launch_no_claude = true;
            return;
        }
        // claude that ended before ccrpc saw its process (a `--resume` of a Session that is not
        // there is over within a moment) left its error on the screen: that is not waited out.
        if self.made_pane
            && self.claude_pid.is_none()
            && self
                .ready_at
                .is_some_and(|t| t.elapsed() >= LAUNCH_ERROR_AFTER)
            && self
                .launch_looked
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.launch_looked = Some(Instant::now());
            if self
                .screen()
                .ok()
                .is_some_and(|s| fork::claude_error_line(&s).is_some())
            {
                self.launch_failed = true;
                return;
            }
        }
        if let Some(pid) = self.claude_pid {
            if !transcript::live::pid_exists(pid) {
                self.gone();
                return;
            }
            if let Some((changed, pf, job)) = self.pane_pf_cache.read_with_job(&self.roots, pid) {
                if changed {
                    if self.parked_job != job.parked_job_id {
                        self.parked_job = job.parked_job_id.clone();
                        self.followed_pf_cache.invalidate();
                    }
                    if self.followed.is_none() {
                        self.pf = Some(pf.clone());
                    }
                } else if self.followed.is_none() && self.pf.is_none() {
                    self.pf = Some(pf.clone());
                }
            }
            self.follow_moved();
        }
        self.follow_checkin();
        self.update_watches();
        let evs = self.tailer.as_mut().map(|t| t.poll()).unwrap_or_default();
        for ev in evs {
            self.on_tx(ev);
        }
        self.read_title();
        let defer_early_hooks =
            self.quiet && self.hook_subs.read().is_ok_and(|g| !g.list().is_empty());
        if !defer_early_hooks {
            while let Some(m) = self.hooks.as_ref().and_then(HookServer::try_recv) {
                self.on_hook(m);
            }
        }
        // A held hook Claude Code killed (answered in the dialog, timed out): the request, if
        // still on screen, is answered with keys from now on.
        let waiting = matches!(self.state, State::Waiting { .. });
        for r in &mut self.requests {
            if r.reply.as_ref().is_some_and(hook::peer_gone) {
                r.reply = None;
            }
            // Answered in the TUI (its hook is not killed then): the Session went on without it
            // for a while — not a flicker.
            if r.reply.is_some() {
                if waiting {
                    r.away_since = None;
                } else if r.away_since.get_or_insert_with(Instant::now).elapsed()
                    >= Duration::from_secs(1)
                {
                    r.reply = None;
                }
            }
        }
        if self.answered_until.is_some_and(|t| Instant::now() >= t) {
            self.answered_until = None;
        }
        self.prune_dead_hooks();
        self.poll_mcp_bridge();
        self.update_state();
        if !defer_early_hooks {
            self.see_launch_prompt();
        }
        let idle_since = self
            .idle_at
            .filter(|_| self.state == State::Idle && !self.has_pending_blocking_hook("Stop"));
        let out = self.turns.poll(Instant::now(), idle_since);
        self.apply_turns(out);
        self.refresh_announcement();
        self.watch_rewind();
        self.see_btw();
        self.end_stopped_agent_requests();
        self.sync_requests();
        self.announce_requests();
        self.look_at_screen();
        self.sync_requests();
        self.sync_tasks();
    }

    /// The permission mode: the mode line under the input box, else what the plugin last saw.
    fn mode(&self) -> Option<String> {
        if let Some(m) = &self.screen_mode {
            return Some(m.clone());
        }
        self.hook_mode.as_deref().map(|m| {
            match m {
                "default" => "manual",
                "acceptEdits" => "accept_edits",
                "bypassPermissions" => "bypass",
                "dontAsk" => "dont_ask",
                other => other,
            }
            .to_string()
        })
    }

    /// The feedback draft card on a new screen, judged only while idle: Claude Code hides it during
    /// a turn and a dialog covers it, while the draft stays. Reported when it appears or stands for
    /// another draft; gone only once the input box shows without it. With the `SendFeedback` call
    /// behind it: the transcript's last one, titled as the card (or starting so when the card cuts
    /// the title).
    fn see_feedback_draft(&mut self, s: &Screen) {
        if self.state != State::Idle {
            self.feedback_gone_since = None;
            return;
        }
        let Some(card) = recognize::feedback_draft(&s.lines) else {
            if recognize::input_box(&s.lines).is_some() {
                self.feedback_gone_since.get_or_insert_with(Instant::now);
            } else {
                self.feedback_gone_since = None;
            }
            return;
        };
        self.feedback_gone_since = None;
        let squeeze = |t: &str| -> String { t.chars().filter(|c| !c.is_whitespace()).collect() };
        let cut = card.title.ends_with('…');
        let want = squeeze(card.title.trim_end_matches('…'));
        let call = self
            .tailer
            .as_ref()
            .and_then(|t| t.last_feedback())
            .filter(|(_, input)| {
                let title = squeeze(input["title"].as_str().unwrap_or_default());
                !want.is_empty() && (title == want || (cut && title.starts_with(&want)))
            });
        let id = call.map(|(id, _)| id.clone());
        // The same card: reported again only when its call is found now. A later draft (queued
        // behind it) or a new transcript (/clear) does not take back the details found before.
        if self.feedback.as_ref().is_some_and(|d| {
            d["shown"].as_str() == Some(card.title.as_str())
                && (id.is_none() || d["tool_use_id"].as_str() == id.as_deref())
        }) {
            return;
        }
        let draft = json!({
            "title": call.and_then(|(_, i)| i["title"].as_str()).unwrap_or(&card.title),
            "tool_use_id": id,
            "input": call.map(|(_, i)| i),
            "shown": card.title,
        });
        crate::clog!("recognize feedback draft {:?}", draft["title"]);
        self.emit(json!({"type": "feedback_draft", "draft": public_draft(&draft)}));
        self.feedback = Some(draft);
    }

    /// The input box has shown without the card for a second while idle: `feedback_draft` null.
    fn feedback_draft_gone(&mut self) {
        if self.state == State::Idle
            && self.feedback.is_some()
            && self
                .feedback_gone_since
                .is_some_and(|t| t.elapsed() >= Duration::from_secs(1))
        {
            self.feedback = None;
            self.feedback_gone_since = None;
            self.emit(json!({"type": "feedback_draft", "draft": null}));
        }
    }

    /// Dismisses the feedback draft card (its `0`; the draft stays in `/feedback` until it expires).
    /// Only while idle (the card is hidden during a turn), with the card on a fresh Snapshot and
    /// the empty input box under it holding the cursor: there the key is the card's, anywhere else
    /// it would be typed. Done once the card is gone (or shows another draft) and the box is still
    /// empty.
    fn dismiss_feedback_draft(&mut self) -> CmdResult {
        self.require(self.state == State::Idle, "not_idle")?;
        let mut s = self.fresh_screen()?;
        let Some(mut card) = recognize::feedback_draft(&s.lines) else {
            return err("no_feedback_draft", "屏幕上没有反馈草稿卡片");
        };
        // A short Pane pushes the input box off the screen: look again at WORK_SIZE.
        if recognize::input_empty_below(&s, card.bottom).is_none() && self.grow() {
            self.grow_settle();
            s = self.fresh_screen()?;
            card = recognize::feedback_draft(&s.lines)
                .ok_or(("no_feedback_draft", "屏幕上没有反馈草稿卡片".to_string()))?;
        }
        match recognize::input_empty_below(&s, card.bottom) {
            Some(true) => {}
            Some(false) => return err("input_not_empty", "输入框里有字，0 会被当作输入"),
            None => {
                return err(
                    "unrecognized_screen",
                    "卡片下方看不到输入框（窗格太矮），没有按键",
                );
            }
        }
        self.keys(b"0")?;
        let title = card.title.clone();
        let done = self.wait_screen(
            Duration::from_secs(3),
            |_, s| match recognize::feedback_draft(&s.lines) {
                Some(c) if c.title == title => None,
                other => Some(other.is_none()),
            },
        );
        let Some((gone, after)) = done else {
            return err("timeout", "按 0 后反馈草稿卡片仍在");
        };
        if recognize::input_text(&after).is_none_or(|t| !t.is_empty()) {
            return err(
                "input_not_empty",
                "按 0 后输入框里多了字，卡片没有收到这个键",
            );
        }
        if gone && self.feedback.take().is_some() {
            self.feedback_gone_since = None;
            self.emit(json!({"type": "feedback_draft", "draft": null}));
        }
        Ok(json!({}))
    }

    fn session_info(&self) -> Value {
        json!({"mode": self.mode(), "model": self.model.as_ref(), "effort": self.effort,
            "context_tokens": self.context_tokens,
            "context_window_size": self.context_window,
            "title": self.title})
    }

    /// The title, once the transcript grew (titles are appended like everything else).
    fn read_title(&mut self) {
        let Some((path, len)) = self
            .tailer
            .as_ref()
            .and_then(|t| Some((t.main_path().to_path_buf(), t.main_len()?)))
        else {
            return;
        };
        if Some(len) == self.title_len {
            return;
        }
        self.title_len = Some(len);
        self.title = self.title_tail.read(&path);
    }

    /// On a new screen: `session_info` when mode / model / context changed, `progress` while
    /// busy (the spinner line; at most once a second unless its verb changed).
    fn look_at_screen(&mut self) {
        let gen_now = self.conn.generation();
        // A spinner redraws the screen ~10 times a second: look at most every 300ms.
        let fresh = gen_now != self.looked_gen
            && self
                .looked_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(300));
        let screen = if fresh { self.screen().ok() } else { None };
        if let Some(s) = screen.as_ref() {
            if let Some(m) = recognize::permission_mode(&s.lines) {
                self.screen_mode = Some(m.name().to_string());
            }
            if let Some(e) = recognize::effort(&s.lines) {
                self.effort = Some(e);
            }
            self.see_feedback_draft(s);
        }
        self.feedback_draft_gone();
        let info = self.session_info();
        if self.info_sent.as_ref() != Some(&info)
            && (info["mode"].is_string()
                || info["model"].is_object()
                || info["context_window_size"].is_number())
        {
            let mut v = info.clone();
            v["type"] = json!("session_info");
            self.emit(v);
            self.info_sent = Some(info);
        }
        if !fresh {
            return;
        }
        self.looked_gen = gen_now;
        self.looked_at = Some(Instant::now());
        if self.state != State::Busy {
            self.progress_sent = None;
            return;
        }
        let Some(sp) = screen
            .as_ref()
            .and_then(|s| recognize::spinner(&s.lines))
            // The `/btw` panel's own, not the turn's.
            .filter(|sp| sp.verb != "Answering")
        else {
            return;
        };
        let send = match &self.progress_sent {
            None => true,
            Some((text, at)) => {
                *text != sp.text
                    && (at.elapsed() >= Duration::from_secs(1)
                        || text.split('…').next() != Some(sp.verb.as_str()))
            }
        };
        if send {
            self.progress_sent = Some((sp.text.clone(), Instant::now()));
            self.emit(json!({"type": "progress", "text": sp.text, "verb": sp.verb,
                "elapsed_s": sp.elapsed_s, "tokens": sp.tokens}));
        }
    }

    /// File changes that matter wake the loop: Process Files, and the transcript with its
    /// Subagent / Workflow / tool-results files.
    fn update_watches(&mut self) {
        use notify::RecursiveMode::{NonRecursive, Recursive};
        let sessions = self.roots.sessions_dir();
        let checkins = self.state_dir.join("sessions");
        let main = self.tailer.as_ref().map(|t| t.main_path().to_path_buf());
        let mut paths = vec![(sessions.as_path(), NonRecursive)];
        // Until claude is found: its check-in wakes the loop (`locate_claude`).
        if self.claude_pid.is_none() {
            paths.push((checkins.as_path(), NonRecursive));
        }
        let (dir, sdir);
        if let Some(m) = &main {
            dir = m.parent().map(|p| p.to_path_buf());
            sdir = m.with_extension("");
            if let Some(d) = &dir {
                paths.push((d.as_path(), NonRecursive));
            }
            paths.push((sdir.as_path(), Recursive));
        }
        self.fs.set(&paths);
    }

    /// claude is gone, or the Holder is: the Session ended, or (a `new` whose Session had no id
    /// yet) never started.
    fn gone(&mut self) {
        if self.made_pane && self.session_id.is_none() {
            self.launch_failed = true;
        } else {
            self.set_exited();
        }
    }

    fn set_exited(&mut self) {
        if self.exited {
            return;
        }
        self.exited = true;
        self.clear_pending_hooks();
        self.clear_pending_tool_calls();
        // Every request is over with the Session: no `request_end` for each.
        self.reported.clear();
        self.set_state(State::Exited);
        self.emit(json!({"type": "session_exit"}));
    }

    fn set_state(&mut self, s: State) {
        if self.state == s {
            return;
        }
        self.end_unrecognized();
        // Leaving the waiting does not end a request (the Process File may flicker): the plugin's
        // PostToolUse / PermissionDenied or going idle does.
        if matches!(
            self.state,
            State::Waiting {
                kind: WaitKind::Permission | WaitKind::Question,
                ..
            }
        ) && let Some(Announced::Request(id)) = self.announced.take()
            && self.open_request(&id).is_none()
        {
            self.resolved.insert(id);
        }
        self.announced = None;
        // Nothing of the main line waits for an answer once the Session is idle (an Escape kills
        // waiting hooks). A background Subagent's request may show its dialog only now.
        if s == State::Idle {
            self.idle_at = Some(Instant::now());
            // The screen may have settled before the Process File said idle: look at it again
            // (the feedback draft card is judged only while idle).
            self.looked_gen = u64::MAX;
            // A background one whose tool is no longer pending (its Subagent was stopped) is over
            // too; a new one may not have its tool_use in the transcript yet.
            let pending = |id: &str| {
                self.tailer
                    .as_ref()
                    .is_some_and(|t| t.pending().iter().any(|p| p.id == id))
            };
            let ids: Vec<String> = self
                .requests
                .iter()
                .filter(|r| {
                    r.agent_id.is_none()
                        || r.reply.is_some()
                        || (r.at.elapsed() >= Duration::from_secs(3) && !pending(&r.id))
                })
                .map(|r| r.id.clone())
                .collect();
            for id in ids {
                self.resolve(&id);
            }
        } else {
            self.idle_at = None;
        }
        crate::clog!(
            "state {:?} (raw {:?})",
            s,
            self.raw_since.as_ref().map(|r| &r.0)
        );
        self.state = s;
        let mut v = self.state.to_json();
        v["type"] = json!("state");
        self.emit(v);
    }

    fn update_state(&mut self) {
        let Some(pf) = self.pf.clone() else {
            self.report_startup_screen();
            if !self.procfile_warned
                && self
                    .claude_seen_at
                    .is_some_and(|t| t.elapsed() >= STARTUP_BLANK_AFTER)
            {
                self.procfile_warned = true;
                eprintln!(
                    "ccrpc: claude 已运行 20 秒，仍没有它的进程文件 {}/sessions/<pid>.json；若不是停在启动界面，可能是配置目录不对，用 --claude-config-dir 指定",
                    self.roots.claude_config.display()
                );
            }
            return;
        };
        let status = pf.status.clone().unwrap_or_default();
        let raw = (status.clone(), pf.waiting_for.clone());
        let since = match &self.raw_since {
            Some((r, t)) if *r == raw => *t,
            _ => {
                let now = Instant::now();
                self.raw_since = Some((raw.clone(), now));
                now
            }
        };
        self.refresh_recorded_asks(&raw);
        let next = match status.as_str() {
            "busy" => State::Busy,
            "waiting" => {
                let wf = pf.waiting_for.clone().unwrap_or_default();
                let kind = match wf.as_str() {
                    "permission prompt" => WaitKind::Permission,
                    "input needed" => {
                        let has_ask = self
                            .requests
                            .iter()
                            .any(|r| r.tool_name == "AskUserQuestion");
                        if has_ask {
                            WaitKind::Question
                        } else if since.elapsed() < CLASSIFY_GRACE || self.answered_until.is_some()
                        {
                            return; // the plugin's PermissionRequest may still be on its way
                        } else if self.pending_ask().is_some() {
                            // Asked while no ccrpc held the hook (attached later): answered on the screen.
                            WaitKind::Question
                        } else if !self.recorded_asks.is_empty()
                            && since.elapsed() < CLASSIFY_GRACE + MATCH_GRACE
                        {
                            return; // the plugin recorded a question: its dialog may still be drawing
                        } else {
                            WaitKind::Dialog
                        }
                    }
                    _ => WaitKind::Dialog,
                };
                State::Waiting {
                    kind,
                    waiting_for: wf,
                }
            }
            _ => State::Idle,
        };
        let dismissed = self
            .exit_dismissed_at
            .is_some_and(|t| t.elapsed() < EXIT_QUESTION_GRACE);
        if (self.exiting || dismissed) && matches!(next, State::Waiting { .. }) {
            return;
        }
        self.set_state(next);
    }

    /// Claude Code's queue changed: keep the person's part, and tell the caller.
    fn set_queue(&mut self, items: &[Queued]) {
        let mine = queue_view(items, &self.queue_images);
        self.queue_images
            .retain(|id, _| items.iter().any(|q| q.id == *id));
        if mine != self.queue {
            self.queue = mine;
            self.emit(json!({"type": "queue", "items": self.queue}));
        }
    }

    /// A prompt or steer being sent was enqueued as `id`: its images are the item's.
    pub(super) fn note_queue_images(&mut self, id: u64, content: &str) {
        // A send without images leaves the files of an item typed elsewhere meanwhile unknown.
        if content.contains("[Image #")
            && let Some(images) = self.pending_images.take_if(|i| !i.is_empty())
        {
            self.queue_images.insert(id, images);
        }
    }

    /// What `get_state` and `ready` say about the Session now.
    fn snapshot(&self) -> Snapshot<'_> {
        Snapshot {
            state: &self.state,
            requests: self.reported.events(),
            holder_id: &self.holder_id,
            session_id: self.session_id.as_deref(),
            cwd: self.pf.as_ref().and_then(|p| p.cwd.as_deref()),
            size: self.size,
            info: self.session_info(),
            queue: &self.queue,
            tasks: self.tasks(),
            code_calls: self.code_calls.open(),
            pending_texts: self.pending_texts.open(),
            feedback_draft: self.feedback.as_ref().map_or(Value::Null, public_draft),
            input_ready: self.state != State::Exited
                && self
                    .screen()
                    .ok()
                    .is_some_and(|s| recognize::input_text(&s).is_some()),
            settled: self.settled_now(),
        }
    }

    /// `get_state.settled`: nothing runs by itself now. What [`Self::check_settled`] waits for, with
    /// the `settled` of the last turn out (or no turn ended since connecting).
    fn settled_now(&self) -> bool {
        !self.settle_armed
            && self.state == State::Idle
            && !self.turns.active()
            && self.pending_hooks.is_empty()
            && self.pending_tool_calls.is_empty()
            && self.queue.is_empty()
            && self.deferred.is_empty()
    }

    fn get_state(&self) -> Value {
        self.snapshot().to_json()
    }

    /// `get_messages`: the page is read on the history thread and answered by [`poll_pages`]
    /// once it comes; commands after it do not wait for it.
    ///
    /// [`poll_pages`]: Engine::poll_pages
    fn get_messages(&mut self, id: Option<String>, query: history::Query) {
        let empty = json!({"blocks": [], "cursor": 0, "first": null, "more": false});
        let (path, rx, done) = match self.tailer.as_ref().map(|t| t.main_path().to_path_buf()) {
            Some(path) => {
                let rx = self.history.page(&path, query);
                (path, rx, None)
            }
            // No transcript yet: nothing to read (still answered after the earlier pages).
            None => (
                PathBuf::new(),
                mpsc::channel().1,
                Some(rpc::response_ok(id.as_deref(), "get_messages", empty)),
            ),
        };
        self.pages.push_back(PendingPage {
            id,
            query,
            path,
            rx,
            tries: 0,
            deadline: Instant::now() + PAGE_TIMEOUT,
            quitting: false,
            done,
        });
        self.poll_pages();
    }

    /// Pages read since: each one answered, in the order asked. The Session may have changed
    /// while one was read (/clear): it is read again from the new transcript (up to 3 times).
    fn poll_pages(&mut self) {
        let current = self.tailer.as_ref().map(|t| t.main_path().to_path_buf());
        for i in 0..self.pages.len() {
            let p = &mut self.pages[i];
            if p.done.is_some() {
                continue;
            }
            let fail = |p: &PendingPage, msg: &str| {
                rpc::response_err(p.id.as_deref(), "get_messages", "timeout", msg)
            };
            match p.rx.try_recv() {
                Ok(mut v) if current.as_ref() == Some(&p.path) => {
                    if let Some(m) = v.as_object_mut() {
                        m.remove("path");
                    }
                    p.done = Some(rpc::response_ok(p.id.as_deref(), "get_messages", v));
                }
                Ok(_) | Err(TryRecvError::Disconnected) => match &current {
                    Some(path) if p.tries < 2 => {
                        p.tries += 1;
                        p.path = path.clone();
                        p.rx = self.history.page(path, p.query);
                    }
                    _ => p.done = Some(fail(p, "读的期间 Session 一直在换")),
                },
                Err(TryRecvError::Empty) if Instant::now() >= p.deadline => {
                    let msg = if p.quitting {
                        "收到 SIGTERM，5 秒内没读完 transcript"
                    } else {
                        "120 秒内没读完 transcript"
                    };
                    p.done = Some(fail(p, msg));
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        while self.pages.front().is_some_and(|p| p.done.is_some()) {
            if let Some(v) = self.pages.pop_front().and_then(|p| p.done) {
                self.emit(v);
            }
        }
    }

    pub fn execute(&mut self, c: &Command) -> CmdResult {
        let res = match c {
            Command::Prompt {
                input,
                if_busy,
                keep_draft,
            } => self.prompt_cmd(input, *if_busy, *keep_draft),
            Command::SetMode { mode } => self.set_mode(*mode),
            Command::GetTasks => Ok(json!({"tasks": self.tasks()})),
            Command::StopTask { task_id } => self.stop_task(task_id),
            Command::DismissFeedbackDraft => self.dismiss_feedback_draft(),
            Command::AnswerChoice {
                request_id,
                option_id,
            } => self.answer_choice(request_id, option_id),
            Command::Rewind { uuid } => self.rewind(uuid),
            Command::AnswerRewind { request_id, option } => {
                self.answer_rewind_cmd(request_id, *option)
            }
            Command::SetLimits {
                max_turns,
                max_budget_usd,
            } => Ok(self.guardrails.set_limits(*max_turns, *max_budget_usd)),
            Command::Steer { input } => self.steer_input(input),
            Command::Abort => self.abort(),
            Command::CloseBtw => self.close_btw(),
            Command::SendNow => self.send_now(),
            Command::EditQueue => self.edit_queue(),
            Command::CancelQueue { id } => self.cancel_queue(id),
            Command::AnswerPermission {
                request_id,
                decision,
                message,
                interrupt,
                updated_input,
                updated_permissions,
            } => {
                // The message is a steer or the next prompt: refused before the answer goes out.
                if message.is_some() {
                    self.guardrails.check_before_input(self.turns.active())?;
                }
                self.answer_permission(
                    request_id,
                    decision,
                    message.as_deref(),
                    *interrupt,
                    updated_input.as_ref(),
                    updated_permissions.as_deref(),
                )
            }
            Command::SubscribeHooks { events } => self.subscribe_hooks(events.as_deref()),
            Command::AnswerHook {
                request_id,
                decision,
                reason,
                updated_input,
                additional_context,
                r#continue,
                stop_reason,
                system_message,
            } => self.answer_hook(
                request_id,
                *decision,
                reason.as_deref(),
                updated_input.as_ref(),
                additional_context.as_deref(),
                *r#continue,
                stop_reason.as_deref(),
                system_message.as_deref(),
            ),
            Command::RegisterTools { tools } => self.register_tools(tools),
            Command::UnregisterTools { names } => self.unregister_tools(names),
            Command::SetTools { tools } => self.set_tools(tools.as_deref()),
            Command::AnswerToolCall {
                request_id,
                content,
                is_error,
            } => self.answer_tool_call(request_id, content, *is_error),
            Command::AnswerQuestion {
                request_id,
                answers,
            } => self.answer_question(request_id, answers),
            Command::ChatAboutQuestion {
                request_id,
                answers,
            } => self.chat_about_question(request_id, answers),
            // Any command may start a turn (`/init`), as `compact` costs a request.
            Command::Slash { command } => self
                .guardrails
                .check_before_input(self.turns.active())
                .and_then(|()| self.slash(command)),
            Command::Rename { title } => self.rename(title),
            Command::SetModel { model } => self.slash(&format!("model {model}")),
            Command::SetEffort { level } => self.slash(&format!("effort {level}")),
            Command::Compact { instructions } => self
                .guardrails
                .check_before_input(self.turns.active())
                .and_then(|()| self.compact(instructions.as_deref())),
            Command::Clear => self.slash("clear"),
            Command::SendKeys { keys } => self.send_keys(keys),
            Command::GetState => Ok(self.get_state()),
            // Answered later, by `poll_pages` (see `handle_line`).
            Command::GetMessages { .. } => err("io", "get_messages 由 handle_line 处理"),
            Command::Exit {
                close_pane,
                stop_tasks,
            } => self.exit(*close_pane, *stop_tasks),
            Command::GetScreen => {
                let s = self.screen().map_err(|e| ("io", format!("{e:#}")))?;
                Ok(json!({"lines": s.lines, "cursor": [s.cursor.0, s.cursor.1]}))
            }
            Command::GetToolResult { tool_use_id } => {
                let found = self
                    .tailer
                    .as_ref()
                    .and_then(|t| t.tool_result(tool_use_id));
                match found {
                    Some((content, persisted)) => {
                        Ok(json!({"content": content, "persisted": persisted}))
                    }
                    None => err(
                        "unknown_request",
                        format!("找不到 {tool_use_id} 的工具结果"),
                    ),
                }
            }
            Command::GetImage { uuid, index } => {
                match self.tailer.as_ref().and_then(|t| t.image(uuid, *index)) {
                    Some((media_type, data)) => Ok(json!({"media_type": media_type, "data": data})),
                    None => err(
                        "unknown_request",
                        format!("找不到 {uuid} 的第 {index} 张图片"),
                    ),
                }
            }
        };
        self.pending_images = None;
        if matches!(c, Command::SendKeys { .. } | Command::Abort) {
            self.end_unrecognized();
        }
        res
    }

    fn ready(&mut self) {
        self.ready_sent = true;
        self.ready_at = Some(Instant::now());
        let version = self.pf.as_ref().and_then(|p| p.version.clone());
        crate::clog!(
            "ccrpc {} holder={} session={} claude={} size={}x{}",
            env!("CARGO_PKG_VERSION"),
            self.holder_id,
            self.session_id.as_deref().unwrap_or("-"),
            version.as_deref().unwrap_or("-"),
            self.size.0,
            self.size.1
        );
        let mut warnings = Vec::new();
        if let Some(ver) = &version
            && !tested_claude(ver)
        {
            warnings.push(format!(
                "Claude Code {ver} 不是实测过的版本，认不出的界面会交给分析器或报 unrecognized"
            ));
        }
        // Seen by the first look, before events went out.
        let snapshot = self.snapshot();
        let tasks = snapshot.tasks.clone();
        let v = ready_event(snapshot.to_json(), version, warnings);
        self.tasks_sent = Some(tasks);
        self.emit(v);
    }

    /// Runs until stdin closes.
    pub fn run(mut self, input: Receiver<String>) -> Result<()> {
        self.input = Some(input);
        self.settle();
        if let Some(f) = self.fatal.take() {
            return Err(self.end_with(f));
        }
        self.ready();
        // Gone before `ready` (its `session_exit` went out to nobody): said now, so that ccrpc
        // never ends without a word.
        if self.exited {
            self.emit(json!({"type": "session_exit"}));
        }
        // Workflow Runs already there are reported once after `ready`.
        if let Some(t) = self.tailer.as_mut() {
            t.forget_workflows();
        }
        loop {
            if let Some(f) = self.fatal.take() {
                return Err(self.end_with(f));
            }
            if self.launch_failed {
                return Err(self.fail_launch());
            }
            // Between commands only: a command in progress is never cut off.
            if startup::terminated() {
                crate::clog!("SIGTERM: detaching");
                if self.fork_unfinished() {
                    self.end_fork_pane();
                }
                break;
            }
            // `new --fork`: nothing that writes runs before the Fork is made. Disconnected
            // before it is: its claude and Pane end (a Fork not made is not left behind).
            if self.fork_holding() {
                let seen = self.wake.seen();
                self.tick();
                self.step_fork();
                if self.fork_holding() {
                    if !self.take_input_while_forking() {
                        self.end_fork_pane();
                        break;
                    }
                    self.wake.wait(seen, IDLE_TICK);
                }
                continue;
            }
            // Lines read while the last command ran come first, in order.
            if let Some(line) = self.deferred.pop_front() {
                self.handle_line(&line);
                self.enforce_budget();
                continue;
            }
            // Taken before looking at stdin: a line arriving now still wakes the wait below.
            let seen = self.wake.seen();
            let next = self
                .input
                .as_ref()
                .map_or(Err(TryRecvError::Disconnected), Receiver::try_recv);
            match next {
                Ok(line) => {
                    self.handle_line(&line);
                    self.enforce_budget();
                }
                Err(TryRecvError::Empty) => {
                    self.tick();
                    self.enforce_budget();
                    // The Session ended and what was read has been answered.
                    if self.exited {
                        break;
                    }
                    // A SIGTERM during the tick: no queued prompt goes out after it.
                    if !startup::terminated() {
                        self.check_settled();
                    }
                    self.wake.wait(seen, IDLE_TICK);
                }
                Err(TryRecvError::Disconnected) => break,
            }
        }
        // Pages asked before stdin closed (or SIGTERM) are still answered; after a SIGTERM (also
        // one coming while they are read) only those read within QUIT_PAGE_WAIT.
        let mut hurried = false;
        while !self.pages.is_empty() {
            if !hurried && startup::terminated() {
                hurried = true;
                let by = Instant::now() + QUIT_PAGE_WAIT;
                for p in &mut self.pages {
                    if p.deadline > by {
                        p.deadline = by;
                        p.quitting = true;
                    }
                }
            }
            let seen = self.wake.seen();
            self.tick();
            if !self.pages.is_empty() {
                self.wake.wait(seen, TICK);
            }
        }
        self.conn.detach();
        Ok(())
    }

    /// Detaches and makes the error `run` returns for `fatal`.
    fn end_with(&mut self, fatal: String) -> anyhow::Error {
        self.conn.detach();
        if self.fatal_reported {
            Reported(fatal).into()
        } else {
            anyhow::anyhow!(fatal)
        }
    }

    /// `start_failed` for a `new` whose claude never got a Session (gone, or not there after
    /// [`LAUNCH_TIMEOUT`]): says why from the Pane's screen, answers what was read with `exited`,
    /// ends the Pane's shell and returns the error that ends ccrpc.
    fn fail_launch(&mut self) -> anyhow::Error {
        let mut last = (self.conn.generation(), Instant::now());
        let deadline = Instant::now() + Duration::from_secs(3);
        while last.1.elapsed() < LAUNCH_SCREEN_SETTLE && Instant::now() < deadline {
            self.conn.wait_change(last.0, TICK);
            let generation = self.conn.generation();
            if generation != last.0 {
                last = (generation, Instant::now());
            }
        }
        let screen = self.screen().ok();
        let claude_error = screen
            .as_ref()
            .is_some_and(|s| fork::claude_error_line(s).is_some());
        let screen_line = screen.as_ref().and_then(fork::exit_line);
        let (code, message) = start_failure(
            self.launch_no_claude && !claude_error,
            self.startup_trust,
            screen_line,
        );
        crate::clog!("start failed ({code}): {message}");
        self.emit(json!({"type": "start_failed", "code": code, "message": message}));
        let mut lines: Vec<String> = self.deferred.drain(..).collect();
        if let Some(rx) = &self.input {
            lines.extend(std::iter::from_fn(|| rx.try_recv().ok()));
        }
        for line in lines {
            if let Ok(r) = rpc::parse_line(&line) {
                let name = rpc::command_name(&r.command);
                self.emit(rpc::response_err(
                    r.id.as_deref(),
                    name,
                    "exited",
                    "Session 没有启动，ccrpc 已结束",
                ));
            }
        }
        // claude is gone (or never was): what is left is the Pane's login shell.
        let _ = self.keys(&[b"exit".as_slice(), key::ENTER].concat());
        self.conn.detach();
        Reported(message).into()
    }

    /// `settled` once nothing more runs by itself after a turn ended: idle for
    /// [`STOP_SETTLE`] (Claude Code starts a turn for what waits in its own queue right after
    /// Stop), no turn open, its queue empty, no command lately. Only between commands.
    fn check_settled(&mut self) {
        let quiet = |t: Option<Instant>| t.is_none_or(|t| t.elapsed() >= STOP_SETTLE);
        if !self.settle_armed
            || self.state != State::Idle
            || self.turns.active()
            || !self.pending_hooks.is_empty()
            || !self.pending_tool_calls.is_empty()
            || !self.queue.is_empty()
            || !self.deferred.is_empty()
            || self.idle_at.is_none_or(|t| t.elapsed() < STOP_SETTLE)
            || !quiet(self.commanded_at)
        {
            return;
        }
        self.settle_armed = false;
        let running = self.running_tasks();
        self.emit(json!({"type": "settled", "background_tasks": running}));
    }

    /// First observation without events (they would describe the past); a turn already running
    /// stays open so its end is still reported.
    fn settle(&mut self) {
        self.quiet = true;
        self.last_locate = None;
        self.tick();
        self.quiet = false;
        // A turn already running is adopted: its Stop (whatever its prompt id) ends it. The
        // Process File says so even while its waiting is not classified yet.
        let raw = self.pf.as_ref().and_then(|p| p.status.as_deref());
        if matches!(self.state, State::Busy | State::Waiting { .. })
            || matches!(raw, Some("busy" | "waiting"))
        {
            self.turns.adopt_running();
        } else {
            self.turns.idle_at_connect();
        }
        // What the first look reported went out to nobody: `ready` says what is pending, and
        // it is announced after it.
        self.announced = None;
        self.reported.clear();
        self.startup_checked = None;
        self.startup_last = None;
        self.startup_dialog = None;
    }

    /// While a command waits: lines from stdin that neither write to the Pane nor wait (reads) and bad lines are answered at once; at an abort point (the command pressed
    /// its last key) an `abort` runs now, once there is a turn to abort. Never ahead of a line
    /// that came earlier: once one waits for the command to end, the ones after it wait too.
    /// Everything else runs after the command, in order. Only the `abort` waits (up to 10 s for
    /// the turn to stop), nesting one level: `abort_point` is off meanwhile, so its own wait
    /// answers reads but runs no second abort.
    pub(super) fn serve_input(&mut self) {
        let mut fresh = Vec::new();
        if let Some(rx) = &self.input {
            while let Ok(line) = rx.try_recv() {
                fresh.push(line);
            }
        }
        // While a Fork is made, `get_messages` waits for it (the transcript is not the Fork's yet).
        let forking = self.fork_unfinished();
        let early = |c: &Command| {
            if forking {
                serves_in_wait(c)
            } else {
                reads_only(c)
            }
        };
        for line in fresh {
            let parsed = rpc::parse_line(&line);
            // `answer_hook` and `answer_tool_call` (even when malformed) must never deadlock
            // behind deferred commands waiting on a hook or custom tool call.
            let bypass_deferred = is_answer_hook_line(&parsed) || is_answer_tool_call_line(&parsed);
            let now = bypass_deferred
                || (self.deferred.is_empty() && !matches!(parsed, Ok(r) if !early(&r.command)));
            if now {
                self.handle_line(&line);
            } else {
                self.deferred.push_back(line);
            }
        }
        if self.abort_point
            && !self.fork_unfinished()
            && matches!(self.state, State::Busy | State::Waiting { .. })
            && self.deferred.front().is_some_and(|l| {
                // Checked every tick while a command waits: a long line (an image) is parsed only
                // when it may be an abort.
                l.contains("abort") && rpc::parse_line(l).is_ok_and(|r| r.command == Command::Abort)
            })
            && let Some(line) = self.deferred.pop_front()
        {
            // Its own wait is no abort point: a second abort waits for it.
            self.abort_point = false;
            self.handle_line(&line);
            self.abort_point = true;
        }
    }

    fn handle_line(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        match rpc::parse_line(line) {
            Ok(Request { id, command }) => {
                if !reads_only(&command) {
                    self.commanded_at = Some(Instant::now());
                }
                let name = rpc::command_name(&command);
                crate::clog!("command {name} id={}", id.as_deref().unwrap_or("-"));
                if let Command::GetMessages {
                    since,
                    before,
                    limit,
                    subagents,
                } = command
                {
                    let query = history::Query {
                        since: since.unwrap_or(0),
                        before,
                        limit,
                        subagents,
                    };
                    self.get_messages(id, query);
                    return;
                }
                // A snapshot the command returns (`get_state`, `get_tasks`) is of what is live now.
                self.sync_requests();
                self.sync_tasks();
                let v = match self.execute(&command) {
                    Ok(data) => rpc::response_ok(id.as_deref(), name, data),
                    Err((code, msg)) => rpc::response_err(id.as_deref(), name, code, &msg),
                };
                // What the command ended is said before its response.
                self.sync_requests();
                self.sync_tasks();
                self.emit(v);
            }
            Err(RpcError {
                id,
                command,
                code,
                message,
            }) => {
                self.emit(rpc::response_err(
                    id.as_deref(),
                    command.as_deref().unwrap_or(""),
                    code,
                    &message,
                ));
            }
        }
    }
}

/// The Session as `get_state` and `ready` give it: every field there, `null` when unknown.
struct Snapshot<'a> {
    state: &'a State,
    /// The requests reported and not ended, as their events.
    requests: Vec<Value>,
    holder_id: &'a str,
    session_id: Option<&'a str>,
    cwd: Option<&'a str>,
    size: (u16, u16),
    /// `session_info`'s fields.
    info: Value,
    queue: &'a [QueueItem],
    tasks: Vec<BgTask>,
    /// Code Mode: the calls reported with `code_call` and not ended.
    code_calls: Vec<Value>,
    /// The main line's text shown and not written yet (`pending_text`).
    pending_texts: Vec<Value>,
    feedback_draft: Value,
    /// The prompt input box is on the screen (no dialog or panel has it).
    input_ready: bool,
    /// Nothing runs by itself now ([`Engine::settled_now`]).
    settled: bool,
}

impl Snapshot<'_> {
    fn to_json(&self) -> Value {
        let mut v = self.state.to_json();
        v["requests"] = json!(self.requests);
        v["holder_id"] = json!(self.holder_id);
        v["session_id"] = json!(self.session_id);
        v["cwd"] = json!(self.cwd);
        v["size"] = json!([self.size.0, self.size.1]);
        for k in [
            "mode",
            "model",
            "effort",
            "context_tokens",
            "context_window_size",
            "title",
        ] {
            v[k] = self.info[k].clone();
        }
        v["queue"] = json!(self.queue);
        v["tasks"] = json!(self.tasks);
        v["code_calls"] = json!(self.code_calls);
        v["pending_texts"] = json!(self.pending_texts);
        v["feedback_draft"] = self.feedback_draft.clone();
        v["input_ready"] = json!(self.input_ready);
        v["settled"] = json!(self.settled);
        v
    }
}

/// A `new` Pane has had no claude process for [`LAUNCH_TIMEOUT`] since `ready`.
fn launch_timed_out(made_pane: bool, has_claude: bool, since_ready: Option<Duration>) -> bool {
    made_pane && !has_claude && since_ready.is_some_and(|t| t >= LAUNCH_TIMEOUT)
}

/// `start_failed`'s `code` and `message`: `no_claude` when claude never showed up in the Pane,
/// `untrusted` when it ended right after a trust dialog was the last screen reported,
/// else `exited` (claude that ended before ccrpc saw its process, leaving its own error on the
/// screen, is this too: the caller passes `no_claude` only without such an error). `screen_line` is what the Pane's screen says went wrong.
fn start_failure(
    no_claude: bool,
    trust_shown: bool,
    screen_line: Option<String>,
) -> (&'static str, String) {
    let line = || {
        screen_line
            .clone()
            .unwrap_or_else(|| "claude 没有启动".into())
    };
    if no_claude {
        ("no_claude", line())
    } else if trust_shown {
        ("untrusted", "没有信任这个目录".into())
    } else {
        ("exited", line())
    }
}

/// `ready`: the snapshot, with the protocol, Claude Code's version and warnings.
fn ready_event(
    mut snapshot: Value,
    claude_version: Option<String>,
    warnings: Vec<String>,
) -> Value {
    snapshot["type"] = json!("ready");
    snapshot["protocol"] = json!(PROTOCOL);
    snapshot["claude_version"] = json!(claude_version);
    snapshot["warnings"] = json!(warnings);
    snapshot
}

/// The `queue` a caller sees of Claude Code's `items`. An item enqueued without its text shows
/// only when ccrpc sent it, with what it typed; any other is left out, nothing of it being known
/// (it shows in the conversation once it leaves the queue).
fn queue_view(items: &[Queued], images: &HashMap<u64, Vec<String>>) -> Vec<QueueItem> {
    items
        .iter()
        .filter_map(|q| {
            let text = q.text.as_deref().or(q.sent.as_deref())?;
            if !in_queue(text) {
                return None;
            }
            let mut item = tail::queue_item(q.id, text);
            if item.images.is_none() {
                item.images = images.get(&q.id).cloned();
            }
            Some(item)
        })
        .collect()
}

/// Whether a queued item is part of the `queue` a caller sees: what a person typed or steered and
/// messages from other Sessions and agents, as the TUI lists them. Not a task notification, a
/// Teammate message, or a harness event of Code Mode (`<event nonce="…" kind="repl-eval" …>`:
/// every result of a script is queued until a Poll takes it, a moment later).
fn in_queue(item: &str) -> bool {
    let t = item.trim_start();
    let harness_event = t
        .strip_prefix("<event ")
        .and_then(|rest| rest.split_once('>'))
        .is_some_and(|(attrs, _)| attrs.contains("kind=\""));
    !t.starts_with("<task-notification>") && !t.contains("<teammate-message") && !harness_event
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_counts_as_tested_within_the_range() {
        let (oldest, newest) = TESTED_CLAUDE_VERSIONS;
        assert!(tested_claude(oldest) && tested_claude(newest));
        assert!(tested_claude("2.1.330"));
        for v in [
            "2.1.99", "2.1.9999", "2.2.0", "1.9.330", "2.1", "garbage", "",
        ] {
            assert!(!tested_claude(v), "{v}");
        }
    }

    /// The fields `get_state` and `ready` share.
    const SNAPSHOT_FIELDS: &[&str] = &[
        "state",
        "waiting",
        "requests",
        "holder_id",
        "session_id",
        "cwd",
        "size",
        "mode",
        "model",
        "effort",
        "context_tokens",
        "context_window_size",
        "title",
        "queue",
        "tasks",
        "code_calls",
        "pending_texts",
        "feedback_draft",
        "input_ready",
        "settled",
    ];

    #[test]
    fn a_pane_without_claude_times_out_after_thirty_seconds() {
        let at = |s: u64| Some(Duration::from_secs(s));
        assert!(!launch_timed_out(true, false, at(29)));
        assert!(launch_timed_out(true, false, at(30)));
        // Not before `ready`, not with claude there, not for a Pane that was not made here.
        assert!(!launch_timed_out(true, false, None));
        assert!(!launch_timed_out(true, true, at(60)));
        assert!(!launch_timed_out(false, false, at(60)));
    }

    #[test]
    fn start_failure_codes() {
        let line = || Some("No conversation found with session ID: x".to_string());
        assert_eq!(
            start_failure(false, false, line()),
            ("exited", "No conversation found with session ID: x".into())
        );
        assert_eq!(
            start_failure(false, true, line()),
            ("untrusted", "没有信任这个目录".into())
        );
        assert_eq!(
            start_failure(true, false, None),
            ("no_claude", "claude 没有启动".into())
        );
        assert_eq!(start_failure(true, false, line()).1, line().unwrap());
    }

    #[test]
    fn ready_and_get_state_say_every_field() {
        let state = State::Idle;
        let info = json!({"mode": null, "model": null, "effort": null, "context_tokens": 7200,
            "context_window_size": 512000, "title": null});
        let s = Snapshot {
            state: &state,
            requests: Vec::new(),
            holder_id: "h1",
            session_id: None,
            cwd: None,
            size: (120, 40),
            info,
            queue: &[],
            tasks: Vec::new(),
            code_calls: Vec::new(),
            pending_texts: Vec::new(),
            feedback_draft: Value::Null,
            input_ready: false,
            settled: true,
        };
        let keys =
            |v: &Value| -> HashSet<String> { v.as_object().unwrap().keys().cloned().collect() };
        let fields: HashSet<String> = SNAPSHOT_FIELDS.iter().map(|k| k.to_string()).collect();
        let state = s.to_json();
        assert_eq!(keys(&state), fields);
        assert!(state["waiting"].is_null());
        assert_eq!(state["context_tokens"], 7200);
        assert_eq!(state["context_window_size"], 512000);
        let ready = ready_event(state, None, Vec::new());
        let mut want = fields;
        want.extend(["type", "protocol", "claude_version", "warnings"].map(String::from));
        assert_eq!(keys(&ready), want);
        assert_eq!(ready["protocol"], 6);
        assert_eq!(ready["context_window_size"], 512000);
    }

    #[test]
    fn harness_events_and_notifications_are_not_in_the_queue() {
        assert!(in_queue("fix the test first"));
        assert!(in_queue(
            "<cross-session-message from=\"a\">\nhi\n</cross-session-message>"
        ));
        // As Claude Code 2.1.327 queues them (Code Mode).
        assert!(!in_queue(
            "<event nonce=\"-oHXZixt\" kind=\"repl-eval\" at=\"2026-11-20T15:17:47.676Z\" eval=\"1\" ms=\"176\" status=\"settled\">\n<result>ok</result>\n</event>"
        ));
        assert!(!in_queue(
            "<event nonce=\"a1\" kind=\"repl-status\" at=\"x\">\n#3 still running\n</event>"
        ));
        assert!(!in_queue(
            "<task-notification>\n<task-id>b1</task-id>\n</task-notification>"
        ));
        assert!(!in_queue(
            "<teammate-message teammate_id=\"w\">\ndone\n</teammate-message>"
        ));
        // Typed words that only look like a tag stay.
        assert!(in_queue("<event listeners leak> in the modal, look there"));
    }

    #[test]
    fn an_item_without_its_text_shows_only_when_ccrpc_sent_it() {
        let q = |id: u64, text: Option<&str>, sent: Option<&str>| Queued {
            id,
            text: text.map(str::to_owned),
            sent: sent.map(str::to_owned),
        };
        let items = [
            q(1, None, None),
            q(2, Some("steer"), None),
            q(3, None, Some("[Image #1] sent as the turn began")),
        ];
        let images = HashMap::from([(3, vec!["/tmp/a.png".to_owned()])]);
        let view = queue_view(&items, &images);
        let shown: Vec<_> = view
            .iter()
            .map(|i| (i.id.as_str(), i.text.as_str(), i.editable))
            .collect();
        assert_eq!(
            shown,
            [
                ("q2", "steer", true),
                ("q3", "[Image #1] sent as the turn began", true)
            ]
        );
        assert_eq!(view[1].images, Some(vec!["/tmp/a.png".to_owned()]));
    }

    #[test]
    fn malformed_answer_hook_is_recognized_for_immediate_dispatch() {
        let ok = rpc::parse_line(
            r#"{"id":"1","type":"answer_hook","request_id":"hook:1","decision":"allow"}"#,
        );
        assert!(is_answer_hook_line(&ok));

        // Misspelled decision: parse fails with bad_request, but command is still "answer_hook".
        let bad_decision = rpc::parse_line(
            r#"{"id":"2","type":"answer_hook","request_id":"hook:1","decision":"alow"}"#,
        );
        assert!(bad_decision.is_err());
        assert!(is_answer_hook_line(&bad_decision));

        // Missing request_id on answer_hook: also immediate.
        let missing_id = rpc::parse_line(r#"{"id":"3","type":"answer_hook","decision":"allow"}"#);
        assert!(missing_id.is_err());
        assert!(is_answer_hook_line(&missing_id));

        // Other malformed commands or valid non-answer_hook commands are NOT answer_hook.
        let other_bad = rpc::parse_line(r#"{"id":"4","type":"prompt"}"#);
        assert!(other_bad.is_err());
        assert!(!is_answer_hook_line(&other_bad));
        let steer = rpc::parse_line(r#"{"id":"5","type":"steer","text":"hi"}"#);
        assert!(!is_answer_hook_line(&steer));
    }

    #[test]
    fn answer_tool_call_valid_and_malformed_bypass_deferred() {
        let ok = rpc::parse_line(
            r#"{"id":"1","type":"answer_tool_call","request_id":"mcp:1","text":"done"}"#,
        );
        assert!(is_answer_tool_call_line(&ok));
        assert!(serves_in_wait(&ok.as_ref().unwrap().command));

        // Malformed answer_tool_call (missing content/text) still bypasses deferred.
        let missing_body =
            rpc::parse_line(r#"{"id":"2","type":"answer_tool_call","request_id":"mcp:1"}"#);
        assert!(missing_body.is_err());
        assert!(is_answer_tool_call_line(&missing_body));

        // Malformed answer_tool_call (missing request_id) still bypasses deferred.
        let missing_id = rpc::parse_line(r#"{"id":"3","type":"answer_tool_call","text":"ok"}"#);
        assert!(missing_id.is_err());
        assert!(is_answer_tool_call_line(&missing_id));

        // Other malformed commands or valid non-answer_tool_call commands do NOT bypass.
        let other_bad = rpc::parse_line(r#"{"id":"4","type":"prompt"}"#);
        assert!(other_bad.is_err());
        assert!(!is_answer_tool_call_line(&other_bad));
        let steer = rpc::parse_line(r#"{"id":"5","type":"steer","text":"hi"}"#);
        assert!(!is_answer_tool_call_line(&steer));
    }

    #[derive(Clone, Default)]
    struct CaptureBuf(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CaptureBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl CaptureBuf {
        fn events(&self) -> Vec<Value> {
            let bytes = self.0.lock().unwrap();
            String::from_utf8_lossy(&bytes)
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        }
    }

    fn test_engine(
        roots: Roots,
        state_dir: PathBuf,
        vt: crate::screen::Vt,
    ) -> (Engine, CaptureBuf) {
        let cap = CaptureBuf::default();
        let out = Out::new(Box::new(cap.clone()));
        let conn = HolderConn::for_test(vt);
        let size = conn.size();
        let wake = Wake::new();
        let fs = FsWatch::new(wake.clone());
        let engine = Engine {
            roots,
            state_dir,
            hooks: None,
            starting_marker: None,
            hook_subs: Arc::new(RwLock::new(hook::HookSubscriptions::default())),
            extra_hook_events: HashSet::new(),
            pending_hooks: Vec::new(),
            pending_hook_seq: 0,
            mcp_bridge: None,
            pending_tool_calls: mcp::PendingToolCalls::default(),
            blocked_prompt_seq: 0,
            blocked_over_draft: false,
            pre_tools: VecDeque::new(),
            code_calls: code_calls::CodeCalls::default(),
            pending_texts: pending_texts::PendingTexts::default(),
            requests: Vec::new(),
            hook_prompts: VecDeque::new(),
            hook_seq: 0,
            hook_tasks: Vec::new(),
            idle_at: None,
            no_checkin_since: None,
            answered_until: None,
            exiting: false,
            exit_dismissed_at: None,
            history: HistoryWorker::start(wake.clone()),
            pages: VecDeque::new(),
            model: None,
            effort: None,
            model_efforts: HashMap::new(),
            context_tokens: None,
            context_window: None,
            hook_mode: None,
            screen_mode: None,
            info_sent: None,
            title: None,
            title_tail: Default::default(),
            title_len: None,
            feedback: None,
            feedback_gone_since: None,
            btw: btw::BtwWatch::default(),
            looked_gen: u64::MAX,
            looked_at: None,
            progress_sent: None,
            fatal: None,
            fatal_reported: false,
            made_pane: false,
            launch_prompt_due: false,
            launch_args: Vec::new(),
            launch_idle: false,
            launch_turn: false,
            launch_failed: false,
            launch_no_claude: false,
            startup_trust: false,
            ready_at: None,
            launch_looked: None,
            holder_id: "h1".into(),
            shell_pid: 1,
            conn,
            out,
            wake,
            fs,
            size,
            grown_at: std::cell::Cell::new(None),
            claude_pid: None,
            followed: None,
            parked_job: None,
            pane_pf_cache: procfile::ProcfileCache::default(),
            followed_pf_cache: procfile::ProcfileCache::default(),
            pane_lock: None,
            claude_seen_at: None,
            last_locate: None,
            checkins_seen: HashSet::new(),
            pf: None,
            session_id: None,
            ready_sent: false,
            tailer: None,
            state: State::Starting,
            raw_since: None,
            recorded_asks: Vec::new(),
            recorded_read_at: None,
            turns: TurnTracker::new(),
            guardrails: GuardrailLedger::new(),
            library: Library::load(PathBuf::new()),
            analyzer: None,
            analysis: None,
            analyzed: HashSet::new(),
            analyses: VecDeque::new(),
            choice_seq: 0,
            rewind: None,
            rewind_seq: 0,
            rewound: None,
            fork: None,
            announced: None,
            reported: Default::default(),
            screen_seq: 0,
            startup_checked: None,
            startup_last: None,
            startup_dialog: None,
            queue: Vec::new(),
            queue_images: HashMap::new(),
            pending_images: None,
            marks: Marks::default(),
            resolved: HashSet::new(),
            tasks_sent: None,
            procfile_warned: false,
            exited: false,
            quiet: false,
            input: None,
            deferred: VecDeque::new(),
            abort_point: false,
            compactions: 0,
            compacted: None,
            settle_armed: false,
            commanded_at: None,
        };
        (engine, cap)
    }

    #[test]
    fn look_at_screen_extracts_vt_once_per_fresh_window_while_busy() {
        let dir = tempfile::tempdir().unwrap();
        let roots = Roots {
            toh_state: None,
            claude_config: dir.path().to_path_buf(),
        };
        let mut vt = crate::screen::Vt::new(120, 40);
        vt.feed(
            concat!(
                "✻ Thinking… (12s · 1.2k tokens)\r\n",
                "────────────────────────────────────────\r\n",
                "❯ \r\n",
                "⏵⏵ accept edits on (shift+tab to cycle) · ◉ high · /effort"
            )
            .as_bytes(),
        );
        let (mut engine, cap) = test_engine(roots, dir.path().join("state"), vt);
        engine.state = State::Busy;

        // First fresh window: extracts VT exactly once, updating mode/effort AND emitting progress.
        engine.look_at_screen();
        assert_eq!(engine.conn.screen_calls(), 1);
        let evs = cap.events();
        assert!(
            evs.iter().any(|e| e["type"] == "session_info"),
            "expected session_info in {evs:?}"
        );
        assert!(
            evs.iter()
                .any(|e| e["type"] == "progress" && e["verb"] == "Thinking"),
            "expected progress event in {evs:?}"
        );

        // Within the 300ms window, even if PTY generation advances, VT is not extracted again.
        engine.conn.bump_generation();
        engine.look_at_screen();
        assert_eq!(engine.conn.screen_calls(), 1);

        // Once 300ms elapses and generation changed, extracts VT exactly once again.
        engine.looked_at = Some(Instant::now() - Duration::from_millis(350));
        engine.look_at_screen();
        assert_eq!(engine.conn.screen_calls(), 2);
    }

    #[test]
    fn follow_moved_detects_restarted_background_job_on_new_pid() {
        let cc = tempfile::tempdir().unwrap();
        let st = tempfile::tempdir().unwrap();
        let sessions = cc.path().join("sessions");
        let proj = cc.path().join("projects/-w");
        let st_sessions = st.path().join("sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::fs::create_dir_all(&st_sessions).unwrap();

        let tx_path = proj.join("job-sid.jsonl");
        std::fs::write(&tx_path, "").unwrap();

        let me = std::process::id();
        let dead_pid = 999_999u32;

        // Write a dead procfile for the old followed PID, and a live procfile + check-in for the
        // restarted PID (`me`).
        std::fs::write(
            sessions.join(format!("{dead_pid}.json")),
            json!({
                "pid": dead_pid,
                "sessionId": "job-sid",
                "status": "busy",
                "kind": "bg",
                "jobId": "job-sid"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            sessions.join(format!("{me}.json")),
            json!({
                "pid": me,
                "sessionId": "job-sid",
                "status": "busy",
                "kind": "bg",
                "jobId": "job-sid"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            st_sessions.join(format!("{me}.json")),
            serde_json::to_string(&hook::CheckIn {
                hook_protocol: hook::HOOK_PROTOCOL,
                plugin_version: "0.1.0".into(),
                claude_pid: me,
                holder_id: "other-pane".into(),
                session_id: "job-sid".into(),
                transcript_path: tx_path.display().to_string(),
                source: "resume".into(),
                cwd: "/w".into(),
                model: None,
                extra_hooks: Vec::new(),
                at: 0,
            })
            .unwrap(),
        )
        .unwrap();

        let roots = Roots {
            toh_state: None,
            claude_config: cc.path().to_path_buf(),
        };
        let (mut engine, _cap) = test_engine(
            roots,
            st.path().to_path_buf(),
            crate::screen::Vt::new(80, 24),
        );
        engine.claude_pid = Some(12345);
        engine.parked_job = Some("job-sid".into());
        engine.followed = Some(dead_pid);

        // Old followed PID is dead: direct check fails, falls back to sessions/ scan, and switches
        // to the restarted PID (`me`).
        engine.follow_moved();
        assert_eq!(engine.followed, Some(me));
        assert_eq!(engine.pf.as_ref().and_then(|p| p.pid), Some(me));
        assert_eq!(engine.session_id.as_deref(), Some("job-sid"));

        // Steady-state follow_moved() on live `me` stays on `me` via direct check and updates pf
        // when `<me>.json` changes.
        let tmp = sessions.join(format!("{me}.json.tmp"));
        std::fs::write(
            &tmp,
            json!({
                "pid": me,
                "sessionId": "job-sid",
                "status": "idle",
                "kind": "bg",
                "jobId": "job-sid"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::rename(&tmp, sessions.join(format!("{me}.json"))).unwrap();
        engine.follow_moved();
        assert_eq!(engine.followed, Some(me));
        assert_eq!(
            engine.pf.as_ref().and_then(|p| p.status.as_deref()),
            Some("idle")
        );
    }
}
