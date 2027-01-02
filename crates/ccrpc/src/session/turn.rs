//! Turns: the plugin's hook events and the transcript's events opening and ending them, with
//! what each turn did (`turn_end`) ([`TurnTracker`], no IO), and the markers that confirm
//! commands.

use super::*;

/// The input box shows `prompt`: whole, or (a long one) at least its first 20 characters;
/// whitespace aside (the box wraps).
pub(super) fn shows_prompt(shown: &str, prompt: &str) -> bool {
    let squeeze = |t: &str| t.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let (shown, whole) = (squeeze(shown), squeeze(prompt));
    !shown.is_empty()
        && (shown == whole || (shown.chars().count() >= 20 && whole.starts_with(&shown)))
}

/// What one turn did, reported with its `turn_end`.
#[derive(Default)]
pub(super) struct TurnStats {
    pub(super) started: Option<Instant>,
    pub(super) duration_ms: Option<u64>,
    pub(super) input: f64,
    pub(super) output: f64,
    pub(super) cache_read: f64,
    pub(super) cache_creation: f64,
    /// Estimated API cost; `None` once a message's model has no price.
    pub(super) cost: Option<f64>,
    pub(super) error: Option<Value>,
    pub(super) aborted: bool,
    /// Claude Code's id of the prompt (`None`: a turn already running when ccrpc connected).
    pub(super) prompt_id: Option<String>,
    /// The prompt's text, from UserPromptSubmit.
    pub(super) prompt_text: Option<String>,
    /// `prompt`, or `task_notification` for a background task's result.
    pub(super) trigger: &'static str,
    /// The transcript wrote the turn's `turn_duration` marker.
    pub(super) marker_seen: bool,
    /// Opened for a steer expected to run after the previous Stop: dropped without `turn_end` if
    /// nothing comes of it.
    pub(super) provisional: bool,
    /// Goes on in a background claude (the conversation moved there): ended by its next Stop,
    /// whatever the prompt id.
    pub(super) moved: bool,
    /// `turn_start` went out (or never will: the turn was running at connect).
    pub(super) announced: bool,
}

impl TurnStats {
    pub(super) fn start(prompt_id: Option<String>, trigger: &'static str) -> TurnStats {
        TurnStats {
            started: Some(Instant::now()),
            cost: Some(0.0),
            prompt_id,
            trigger,
            ..Default::default()
        }
    }

    pub(super) fn to_json(&self) -> Value {
        let measured = self.started.map(|t| t.elapsed().as_millis() as u64);
        json!({
            "prompt_id": self.prompt_id,
            "trigger": self.trigger,
            "error": self.error,
            "aborted": self.aborted,
            "duration_ms": self.duration_ms.or(measured),
            "usage": {
                "input_tokens": self.input as u64,
                "output_tokens": self.output as u64,
                "cache_read_input_tokens": self.cache_read as u64,
                "cache_creation_input_tokens": self.cache_creation as u64,
            },
            "api_cost": self.cost.map(|c| (c * 1e6).round() / 1e6),
        })
    }
}

/// Transcript markers used to confirm commands, each with a monotonic sequence number (compare by
/// sequence, never by list length: the lists are bounded).
#[derive(Default)]
pub(super) struct Marks {
    pub(super) seq: u64,
    /// Sequence, uuid, text and image count of each user prompt.
    pub(super) prompts: VecDeque<(u64, String, String, usize)>,
    /// Sequence, queue id and text of each item that was enqueued.
    pub(super) enqueued: VecDeque<(u64, u64, String)>,
    /// Items `↑` took back out of Claude Code's queue (`popAll`), oldest first, with their queue ids.
    pub(super) popped: VecDeque<(u64, u64, String)>,
}

impl Marks {
    pub(super) fn prompt(&mut self, uuid: String, text: String, images: usize) {
        self.seq += 1;
        self.prompts.push_back((self.seq, uuid, text, images));
        if self.prompts.len() > 64 {
            self.prompts.pop_front();
        }
    }

    pub(super) fn enqueue(&mut self, id: u64, text: String) {
        self.seq += 1;
        self.enqueued.push_back((self.seq, id, text));
        if self.enqueued.len() > 64 {
            self.enqueued.pop_front();
        }
    }

    pub(super) fn pop(&mut self, id: u64, text: String) {
        self.seq += 1;
        self.popped.push_back((self.seq, id, text));
        if self.popped.len() > 64 {
            self.popped.pop_front();
        }
    }

    /// What was taken back out of the queue after `after`, in order.
    pub(super) fn popped_after(&self, after: u64) -> Vec<(u64, String)> {
        self.popped
            .iter()
            .filter(|(s, ..)| *s > after)
            .map(|(_, id, t)| (*id, t.clone()))
            .collect()
    }

    /// Whitespace does not count (Claude Code records a Tab as 4 spaces). A slash or `!` command's
    /// record is rebuilt as `/name args` / `! cmd`: spaces typed in it
    /// need not match, nor a plugin's name the command was typed without (see [`same_command`]).
    pub(super) fn prompt_after(&self, after: u64, text: &str) -> Option<&str> {
        let slash = text.trim_start().starts_with(['/', '!']);
        self.prompts
            .iter()
            .rev()
            .find(|(s, _, t, _)| {
                *s > after && (recognize::same_text(t, text) || (slash && same_command(t, text)))
            })
            .map(|(_, u, _, _)| u.as_str())
    }

    /// The uuid of the latest prompt recorded with this text (the prompt a turn's `restored_text`
    /// puts back), whitespace and image tags aside.
    pub(super) fn prompt_uuid(&self, text: &str) -> Option<&str> {
        self.prompts
            .iter()
            .rev()
            .find(|(_, _, t, _)| parts_match(t, text, None) || ends_with_text(t, text))
            .map(|(_, u, _, _)| u.as_str())
    }

    /// A prompt sent with images: its recorded text may carry the `[Image #n]` placeholders.
    pub(super) fn prompt_with_images_after(&self, after: u64, text: &str) -> Option<&str> {
        self.prompts
            .iter()
            .rev()
            .find(|(s, _, t, _)| *s > after && ends_with_text(t, text))
            .map(|(_, u, _, _)| u.as_str())
    }

    /// A prompt sent as `parts` with images: it carries that many images, its text has an
    /// `[Image #n]` where each went (see [`parts_match`]).
    pub(super) fn parts_prompt_after(&self, after: u64, text: &str, images: usize) -> Option<&str> {
        self.prompts
            .iter()
            .rev()
            .find(|(s, _, t, n)| *s > after && *n == images && parts_match(t, text, Some(images)))
            .map(|(_, u, _, _)| u.as_str())
    }

    /// A prompt sent as `parts` with images that went into Claude Code's queue: the queued text
    /// shows each image as its `[Image #n]`. The queue id of the item.
    pub(super) fn parts_enqueued_after(
        &self,
        after: u64,
        text: &str,
        images: usize,
    ) -> Option<u64> {
        self.enqueued
            .iter()
            .find(|(s, _, t)| *s > after && parts_match(t, text, Some(images)))
            .map(|(_, id, _)| *id)
    }

    /// A prompt that went into Claude Code's queue: its text, or (sent with images) ending with it.
    /// The queue id of the item.
    pub(super) fn prompt_enqueued_after(
        &self,
        after: u64,
        text: &str,
        images: bool,
    ) -> Option<u64> {
        self.enqueued
            .iter()
            .find(|(s, _, t)| {
                *s > after
                    && if images {
                        ends_with_text(t, text)
                    } else {
                        recognize::same_text(t, text)
                    }
            })
            .map(|(_, id, _)| *id)
    }

    /// The queue ids of the enqueues recorded without their text after `after`: input submitted
    /// just as a turn began, or a message from elsewhere (a plugin, another Claude Code session).
    pub(super) fn blank_enqueues_after(&self, after: u64) -> impl Iterator<Item = u64> + '_ {
        self.enqueued
            .iter()
            .filter(move |(s, _, t)| *s > after && t.trim().is_empty())
            .map(|(_, id, _)| *id)
    }
}

/// What a `prompt` or `steer` typed, to find it in the transcript and the input box.
pub(super) struct Typed {
    /// The text without control characters: `text`, or the parts' text joined.
    pub(super) text: String,
    pub(super) images: usize,
    /// Sent as `parts` with images: the record has them among the text.
    pub(super) parts: bool,
    /// As claude keeps it queued: `[Image #n]` where each image goes (numbered from 1 here,
    /// claude numbers them within the Session).
    pub(super) queued: String,
    /// The start of its first text (or an image tag): still in the input box after Enter, it
    /// was not submitted.
    pub(super) needle: String,
}

impl Typed {
    /// `text` after `images` images.
    pub(super) fn plain(text: String, images: usize) -> Typed {
        let needle = Self::start(&text);
        let queued = (1..=images)
            .map(|n| format!("[Image #{n}] "))
            .chain([text.clone()])
            .collect();
        Typed {
            text,
            images,
            parts: false,
            queued,
            needle,
        }
    }

    /// Checked `parts` with at least one image.
    pub(super) fn parts(parts: &[rpc::Part]) -> Typed {
        let input = rpc::Input::Parts(parts.to_vec());
        let first = parts.iter().find_map(|p| match p {
            rpc::Part::Text(t) if !t.trim().is_empty() => Some(t.as_str()),
            _ => None,
        });
        let mut n = 0;
        let queued = parts
            .iter()
            .map(|p| match p {
                rpc::Part::Text(t) => t.clone(),
                rpc::Part::Image(_) => {
                    n += 1;
                    format!("[Image #{n}]")
                }
            })
            .collect();
        Typed {
            text: input.typed_text(),
            images: n,
            parts: true,
            queued,
            needle: first.map_or_else(|| "[Image #".to_string(), Self::start),
        }
    }

    fn start(text: &str) -> String {
        text.trim()
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(20)
            .collect()
    }

    /// The prompt the plugin's UserPromptSubmit reported is this one.
    pub(super) fn hook_matches(&self, reported: &str) -> bool {
        if self.parts {
            parts_match(reported, &self.text, None)
        } else {
            ends_with_text(reported, &self.text)
        }
    }
}

impl Marks {
    /// The user prompt `typed` sent, recorded after `after`.
    pub(super) fn typed_after(&self, after: u64, typed: &Typed) -> Option<&str> {
        if typed.parts {
            self.parts_prompt_after(after, &typed.text, typed.images)
        } else if typed.images > 0 {
            self.prompt_with_images_after(after, &typed.text)
        } else {
            self.prompt_after(after, &typed.text)
        }
    }

    /// `typed` went into Claude Code's queue after `after`: the queue id of the item.
    pub(super) fn typed_enqueued_after(&self, after: u64, typed: &Typed) -> Option<u64> {
        if typed.parts {
            self.parts_enqueued_after(after, &typed.text, typed.images)
        } else {
            self.prompt_enqueued_after(after, &typed.text, typed.images > 0)
        }
    }
}

/// `recorded` ends with `typed`, whitespace left out as in [`recognize::same_text`].
fn ends_with_text(recorded: &str, typed: &str) -> bool {
    let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    squeeze(recorded).ends_with(&squeeze(typed))
}

/// A command's record (`recorded`, as `/name args` or `! cmd`) and what was typed: the same once
/// whitespace runs are folded, or a plugin's command typed by its bare name, which Claude Code
/// records with the plugin's (`/autopilot x` as `/oh-my-claudecode:autopilot x`).
fn same_command(recorded: &str, typed: &str) -> bool {
    let (r, t) = (
        recognize::collapse_ws(recorded),
        recognize::collapse_ws(typed),
    );
    if r == t {
        return true;
    }
    let (Some(r), Some(t)) = (r.strip_prefix('/'), t.strip_prefix('/')) else {
        return false;
    };
    let (r_name, r_args) = r.split_once(' ').unwrap_or((r, ""));
    let (t_name, t_args) = t.split_once(' ').unwrap_or((t, ""));
    r_args == t_args
        && !t_name.contains(':')
        && r_name
            .rsplit_once(':')
            .is_some_and(|(plugin, name)| !plugin.is_empty() && name == t_name)
}

/// Text recorded for a prompt sent as `parts` (`typed`: the parts' text joined): the same once its
/// `[Image #n]` tags and all whitespace are left out (Claude Code numbers the tags itself and may
/// set long pastes apart with blank lines). With `images`, the record has that many tags more
/// than the typed text.
pub(super) fn parts_match(recorded: &str, typed: &str, images: Option<usize>) -> bool {
    let (r, rn) = recognize::without_image_tags(recorded);
    let (t, tn) = recognize::without_image_tags(typed);
    images.is_none_or(|n| rn == tn + n) && recognize::same_text(&r, &t)
}

/// A main-line reply's usage read before its turn opened: `(model, usage, logged cost)`.
type EarlyUsage = (Option<String>, transcript::pricing::Usage, Option<f64>);

/// What turn bookkeeping asks of the engine, in order.
#[derive(Debug, PartialEq)]
pub(super) enum TurnOut {
    /// A turn opened: idle time before now is not its.
    Opened,
    /// A `turn_start` event to emit: always before its turn's `turn_end`, once per turn.
    Started(Value),
    /// A Stop was taken as the running turn's: the background tasks it lists.
    Stopped(Value),
    /// A `turn_end` event to emit, with the turn's prompt (as the plugin reported it).
    End(Value, Option<String>),
}

/// How soon a `!` command ccrpc ran shows in the transcript (it is written as the command starts).
const BANG_RECORD: Duration = Duration::from_secs(10);

/// A Stop or StopFailure from the plugin, as kept while it waits for its turn.
struct Stop {
    prompt_id: Option<String>,
    failure: bool,
    error: Option<String>,
    last_message: Option<String>,
    background_tasks: Value,
}

/// A matched Stop waiting for its transcript marker. Keep the hook's id as well as the
/// caller-visible id: a turn moved to a background process can have both.
struct PendingStop {
    at: Instant,
    prompt_id: Option<String>,
    last: Option<String>,
    failure: bool,
}

/// Turns without IO: fed the plugin's hook events and the transcript's events (with the time they
/// are handled), it yields what the engine does next ([`TurnOut`]). A turn opens on
/// UserPromptSubmit or is recovered at a previously unseen main-line Stop / StopFailure. A
/// stopped turn ends once the transcript catches up; without a Stop it may end as aborted.
pub(super) struct TurnTracker {
    /// A turn is running (opened by UserPromptSubmit, or running at connect) and has not ended.
    active: bool,
    stats: TurnStats,
    /// The main line's last text (a Stop's `last_assistant_message` takes over).
    last_text: Option<String>,
    /// Input queued during the turn (steers) not yet delivered within it: delivered after its
    /// Stop as a turn of its own, which has no UserPromptSubmit.
    pending_steers: Vec<String>,
    /// The turn before this one was interrupted with input queued ([`Self::abort_into_queue`]): the
    /// next interruption record, written late, is that turn's.
    interruption_due: bool,
    stop_pending: Option<PendingStop>,
    /// Subsequent Stops that arrive before this turn's transcript catches up, in hook order.
    deferred_stops: VecDeque<Stop>,
    /// Completed ids for this attachment, so a stale hook cannot recover a second turn.
    ended_prompts: HashSet<String>,
    /// When ccrpc ran a `!` command (its turn already open): its transcript record, coming within
    /// [`BANG_RECORD`], opens nothing.
    bang_sent: Option<Instant>,
    /// Main-line usage read before its turn opened (the transcript ran ahead of UserPromptSubmit),
    /// with the prompt it answers `(model, usage, logged cost)`: counted once that turn opens.
    early_usage: Option<(String, Vec<EarlyUsage>)>,
    prices: transcript::pricing::PriceTable,
}

impl TurnTracker {
    pub(super) fn new() -> TurnTracker {
        TurnTracker {
            active: false,
            stats: TurnStats::default(),
            last_text: None,
            pending_steers: Vec::new(),
            interruption_due: false,
            stop_pending: None,
            deferred_stops: VecDeque::new(),
            ended_prompts: HashSet::new(),
            bang_sent: None,
            early_usage: None,
            prices: transcript::pricing::PriceTable::embedded(),
        }
    }

    /// A turn is running (opened by UserPromptSubmit, or running at connect) and has not ended.
    pub(super) fn active(&self) -> bool {
        self.active
    }

    /// [`Self::active`], and its Stop has not come.
    pub(super) fn running(&self) -> bool {
        self.active && self.stop_pending.is_none()
    }

    /// Whether the turn for `prompt_id` has already ended.
    pub(super) fn prompt_ended(&self, prompt_id: &str) -> bool {
        !prompt_id.is_empty() && self.ended_prompts.contains(prompt_id)
    }

    /// Whether a Stop for `prompt_id` is one of a turn's, running or not seen yet. Otherwise it is
    /// late (e.g. killed by abort while a queued turn opened provisionally) or unrelated, and dropped.
    pub(super) fn takes_stop(&self, prompt_id: Option<&str>) -> bool {
        // One running under a known id takes no other's, unless it moved (see [`Self::moved`]).
        let open = !self.running() || self.stats.prompt_id.is_none() || self.stats.moved;
        let Some(id) = prompt_id else {
            return self.active && open; // An uncorrelated Stop does not establish a turn.
        };
        // Its turn ended, yet one runs under the same id: a teammate's message made claude go on.
        if self.active && self.stats.prompt_id.as_deref() == Some(id) {
            return true;
        }
        open && !self.ended_prompts.contains(id)
    }

    /// The id in the `turn_end` of the turn a Stop for `prompt_id` ends (a moved turn's Stop has
    /// another); `None` when it is dropped.
    pub(super) fn stopping(&self, prompt_id: Option<&str>) -> Option<String> {
        if !self.takes_stop(prompt_id) {
            return None;
        }
        let current = match &self.stop_pending {
            // Its Stop came already: one without an id adds nothing to it.
            Some(_) if prompt_id.is_none() => return None,
            Some(p) => p.prompt_id.as_deref() == prompt_id,
            None => self.active,
        };
        let id = self.stats.prompt_id.as_deref().filter(|_| current);
        id.or(prompt_id).map(str::to_string)
    }

    /// Drops an unconfirmed provisional turn (e.g. a launch prompt blocked by `UserPromptSubmit`).
    pub(super) fn drop_provisional(&mut self) {
        if self.active && self.stats.provisional {
            self.active = false;
            self.stats = TurnStats::default();
        }
    }

    /// A turn already running at connect: its Stop (whatever its prompt id) ends it.
    pub(super) fn adopt_running(&mut self) {
        // Its Stop was already read in the first look: it ends as any stopped turn.
        if self.stop_pending.is_some() {
            return;
        }
        self.active = true;
        self.stats = TurnStats::start(None, "prompt");
        self.stats.announced = true;
    }

    /// The conversation moved to a background claude (agents page): a turn running then goes on
    /// there, with no UserPromptSubmit and under that claude's prompt id, so its Stop (whatever its
    /// prompt id) ends it; idle there without one, it ends as aborted.
    pub(super) fn moved(&mut self) {
        if self.active && self.stop_pending.is_none() {
            self.stats.moved = true;
        }
    }

    /// No turn running at connect.
    pub(super) fn idle_at_connect(&mut self) {
        self.active = false;
        self.stop_pending = None;
        self.deferred_stops.clear();
    }

    /// The main line's text read as history (at connect, on switching Session).
    pub(super) fn note_history_text(&mut self, text: Option<String>) {
        self.last_text = text;
    }

    /// The plugin's UserPromptSubmit, Stop, StopFailure and PreToolUse (other events: nothing).
    /// `busy`: the Session is working (busy or waiting) as the hook arrives.
    pub(super) fn on_hook(&mut self, m: &HookMsg, now: Instant, busy: bool) -> Vec<TurnOut> {
        let i = &m.input;
        let s = |k: &str| i[k].as_str().map(str::to_string);
        match m.event.as_str() {
            "UserPromptSubmit" => {
                let text =
                    transcript::assemble::prompt::unwrap_pasted(&s("prompt").unwrap_or_default());
                self.prompt_submitted(s("prompt_id").unwrap_or_default(), text, now, busy)
            }
            "Stop" | "StopFailure" if i["agent_id"].is_null() => self.stop(
                Stop {
                    prompt_id: s("prompt_id").filter(|p| !p.is_empty()),
                    failure: m.event == "StopFailure",
                    error: s("error"),
                    last_message: s("last_assistant_message"),
                    // Null when missing: does not end the tasks known only from Stop.
                    background_tasks: i.get("background_tasks").cloned().unwrap_or(Value::Null),
                },
                now,
            ),
            "PreToolUse" => {
                // A turn opened without UserPromptSubmit (a steer delivered after Stop) learns
                // its prompt id here.
                if self.active && self.stats.prompt_id.is_none() && i["agent_id"].is_null() {
                    self.stats.prompt_id = s("prompt_id");
                    self.stats.provisional = false;
                    return self.started().into_iter().collect();
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn prompt_submitted(
        &mut self,
        pid: String,
        text: String,
        now: Instant,
        busy: bool,
    ) -> Vec<TurnOut> {
        let notice = text.trim_start().starts_with("<task-notification>");
        let mut out = Vec::new();
        while self.stop_pending.is_some() {
            out.extend(self.finish_stopped(now));
        }
        // A steer's own turn has no UserPromptSubmit: one now is a new prompt.
        if self.active && self.stats.provisional {
            self.active = false;
            self.stats = TurnStats::default();
        }
        if self.active {
            match &self.stats.prompt_id {
                // Input while busy is delivered within the same turn (steer), or after its Stop
                // as a turn of its own.
                // Moved to a background claude: its input while it works on the turn carries its
                // own prompt id. Idle there, a prompt is a new one.
                Some(p) if *p == pid || (self.stats.moved && busy) => {
                    if !notice {
                        self.pending_steers.push(text);
                    }
                    return out;
                }
                // A turn running at connect: a prompt during it is a steer of it.
                None => {
                    self.stats.prompt_id = Some(pid);
                    if !notice {
                        self.pending_steers.push(text);
                    }
                    return out;
                }
                // The previous turn never got its Stop. What the input box shows now is not
                // what that turn left there (the new prompt may be the same words sent again).
                Some(_) => {
                    self.stats.aborted = true;
                    self.stats.prompt_text = None;
                    self.end(&mut out, None);
                }
            }
        }
        let trigger = if notice {
            "task_notification"
        } else {
            "prompt"
        };
        self.pending_steers.clear();
        let early = self.early_usage.take().filter(|(p, _)| *p == pid);
        self.stats = TurnStats::start(Some(pid), trigger);
        for (model, usage, cost) in early.map(|(_, u)| u).unwrap_or_default() {
            self.add_usage(model.as_deref(), &usage, cost);
        }
        self.stats.prompt_text = (!notice).then_some(text);
        self.active = true;
        self.last_text = None;
        out.push(TurnOut::Opened);
        out.extend(self.started());
        out
    }

    fn stop(&mut self, stop: Stop, now: Instant) -> Vec<TurnOut> {
        let pid = &stop.prompt_id;
        if !self.takes_stop(pid.as_deref()) {
            return Vec::new();
        }
        if let Some(pending) = &mut self.stop_pending {
            if pid.is_none() || pending.prompt_id == *pid || self.stats.prompt_id == *pid {
                if stop.failure && !pending.failure && pid.is_some() {
                    pending.failure = true;
                    pending.last = None;
                    self.stats.error =
                        Some(json!({"kind": stop.error, "message": stop.last_message}));
                } else if pid.is_some()
                    && !stop.failure
                    && !pending.failure
                    && stop.last_message.is_some()
                {
                    pending.last = stop.last_message;
                }
            } else if let Some(deferred) =
                self.deferred_stops.iter_mut().find(|s| s.prompt_id == *pid)
            {
                if stop.failure && !deferred.failure {
                    *deferred = stop;
                }
            } else {
                crate::clog!("defer Stop prompt={}", pid.as_deref().unwrap_or("-"));
                self.deferred_stops.push_back(stop);
            }
            return Vec::new();
        }
        let mut out = Vec::new();
        if !self.active {
            self.stats = TurnStats::start(pid.clone(), "prompt");
            // A Stop proves the turn ran, not when it began or how much it used.
            self.stats.started = None;
            self.stats.cost = None;
            self.last_text = None;
            self.pending_steers.clear();
            self.active = true;
            out.push(TurnOut::Opened);
        }
        if self.stats.prompt_id.is_none() {
            self.stats.prompt_id = pid.clone();
        }
        out.extend(self.started());
        if stop.failure {
            self.stats.error = Some(json!({"kind": stop.error, "message": stop.last_message}));
        } else if let Some(t) = stop.last_message {
            self.last_text = Some(t);
        }
        out.push(TurnOut::Stopped(stop.background_tasks));
        self.stop_pending = Some(PendingStop {
            at: now,
            prompt_id: stop.prompt_id,
            last: (!stop.failure).then(|| self.last_text.clone()).flatten(),
            failure: stop.failure,
        });
        out
    }

    /// One transcript event: what the turn did, and the marker that it is all written.
    pub(super) fn on_tx(&mut self, ev: &TxEvent, now: Instant) -> Vec<TurnOut> {
        match ev {
            TxEvent::Block(b) if b.agent_id.is_none() => {
                if b.kind == BlockKind::Text {
                    self.last_text = b.text.clone();
                }
                if b.kind == BlockKind::User {
                    if b.text
                        .as_deref()
                        .is_some_and(transcript::assemble::prompt::is_interruption)
                        && !std::mem::take(&mut self.interruption_due)
                    {
                        self.stats.aborted = true;
                    }
                    // A steer delivered within the turn.
                    if b.queued {
                        let t = b.text.as_deref().unwrap_or_default().trim();
                        self.pending_steers.retain(|s| s.trim() != t);
                    }
                }
            }
            // Taken back into the input box (`↑`, here or in the terminal): it does not run after
            // the turn.
            TxEvent::Popped { content, .. } => {
                let t = content.trim();
                self.pending_steers.retain(|s| s.trim() != t);
            }
            // Turns are delimited by the plugin's UserPromptSubmit / Stop; the marker says the
            // transcript has the turn's last message.
            TxEvent::TurnEnd { duration_ms } => {
                // The first marker is the turn's (a steer's own turn may follow in the same read).
                if self.active && !self.stats.marker_seen {
                    self.stats.marker_seen = true;
                    if duration_ms.is_some() {
                        self.stats.duration_ms = *duration_ms;
                    }
                    // Its Stop came: it ends here, before the blocks of a turn read in the same go.
                    if self.stop_pending.is_some() {
                        return self.finish_stopped(now);
                    }
                }
            }
            TxEvent::Usage {
                model,
                usage,
                logged_cost,
                ..
            } if self.active => self.add_usage(model.as_deref(), usage, *logged_cost),
            // A quick reply read before its UserPromptSubmit came: kept for that prompt's turn.
            TxEvent::Usage {
                main: true,
                prompt_id: Some(p),
                model,
                usage,
                logged_cost,
                ..
            } => {
                let u = (model.clone(), *usage, *logged_cost);
                match &mut self.early_usage {
                    Some((q, list)) if q == p => list.push(u),
                    _ => self.early_usage = Some((p.clone(), vec![u])),
                }
            }
            // A `!` command has no UserPromptSubmit, yet runs as a turn (its output goes to the
            // model) ended by a Stop: one typed in the TUI opens here (unless its Stop
            // already opened it); ccrpc's own opened before Enter.
            TxEvent::UserPrompt { text, .. } if text.starts_with("! ") => {
                let ours = self
                    .bang_sent
                    .take()
                    .is_some_and(|t| now.duration_since(t) < BANG_RECORD);
                if ours || self.active {
                    return Vec::new();
                }
                self.open_provisional();
                return vec![TurnOut::Opened];
            }
            TxEvent::ApiError { kind, message } => {
                if self.active && self.stats.error.is_none() {
                    self.stats.error = Some(json!({"kind": kind, "message": message}));
                }
            }
            _ => {}
        }
        Vec::new()
    }

    /// The time-driven ends: a stopped turn once the transcript caught up (or after
    /// [`STOP_CATCH_UP`]); a turn the Session has been idle in without a Stop for [`ABORT_GRACE`]
    /// (`idle_since`: when it went idle, `None` while not idle).
    pub(super) fn poll(&mut self, now: Instant, mut idle_since: Option<Instant>) -> Vec<TurnOut> {
        let mut out = Vec::new();
        if let Some(pending) = &self.stop_pending
            && (self.stats.marker_seen || now.duration_since(pending.at) >= STOP_CATCH_UP)
        {
            out = self.finish_stopped(now);
            // A turn opened just now counts its idle afresh.
            if out.contains(&TurnOut::Opened) && idle_since.is_some() {
                idle_since = Some(now);
            }
        }
        // Stop comes before idle: a turn that went idle without one was interrupted.
        if self.active
            && self.stop_pending.is_none()
            && idle_since.is_some_and(|t| {
                let grace = if self.stats.moved {
                    MOVED_GRACE
                } else {
                    ABORT_GRACE
                };
                now.duration_since(t) >= grace
            })
        {
            if self.stats.provisional {
                // The steer had been delivered within the previous turn after all.
                self.active = false;
                self.stats = TurnStats::default();
            } else {
                self.stats.aborted = true;
                self.end(&mut out, None);
            }
        }
        out
    }

    /// `send_now` (`ctrl+enter`): the running turn ends here as aborted (an interrupted turn gets
    /// no Stop); Claude Code's queue runs as a turn of its own with no UserPromptSubmit, ended by
    /// its Stop (as a steer delivered after Stop).
    pub(super) fn send_now(&mut self) -> Vec<TurnOut> {
        let mut out = Vec::new();
        if self.active {
            self.stats.aborted = true;
            self.end(&mut out, None);
        }
        self.pending_steers.clear();
        self.open_provisional();
        out
    }

    /// `Esc` with input in Claude Code's queue: as [`Self::send_now`], but the interruption is
    /// recorded, and only after the queue's turn has opened here.
    pub(super) fn abort_into_queue(&mut self) -> Vec<TurnOut> {
        let out = self.send_now();
        self.interruption_due = true;
        out
    }

    /// `turn_end` of the turn whose Stop came, if any; then the next turn's Stop if it was deferred.
    fn finish_stopped(&mut self, now: Instant) -> Vec<TurnOut> {
        let mut out = self.end_stopped();
        while self.stop_pending.is_none() {
            let Some(stop) = self.deferred_stops.pop_front() else {
                break;
            };
            out.extend(self.stop(stop, now));
        }
        out
    }

    fn end_stopped(&mut self) -> Vec<TurnOut> {
        let Some(pending) = &mut self.stop_pending else {
            return Vec::new();
        };
        let last = pending.last.take();
        let mut out = Vec::new();
        self.end(&mut out, last);
        // Input queued in it but not delivered within it runs next, with no UserPromptSubmit:
        // open that turn now (its Stop ends it).
        if !self.pending_steers.is_empty() {
            self.pending_steers.clear();
            self.open_provisional();
            out.push(TurnOut::Opened);
        }
        out
    }

    fn add_usage(
        &mut self,
        model: Option<&str>,
        usage: &transcript::pricing::Usage,
        logged_cost: Option<f64>,
    ) {
        let t = &mut self.stats;
        t.input += usage.input;
        t.output += usage.output;
        t.cache_read += usage.cache_read;
        t.cache_creation += usage.cache_write_5m + usage.cache_write_1h;
        let c = self.prices.cost(model, usage, logged_cost);
        t.cost = t.cost.zip(c).map(|(a, b)| a + b);
    }

    /// ccrpc is about to run a `!` command (no UserPromptSubmit comes): its turn opens before
    /// Enter, as its Stop may come before the transcript shows the command.
    pub(super) fn bang_sent(&mut self) -> Vec<TurnOut> {
        self.bang_sent = Some(Instant::now());
        if self.active {
            return Vec::new();
        }
        self.open_provisional();
        vec![TurnOut::Opened]
    }

    /// The Session works on a prompt whose UserPromptSubmit came before anyone listened.
    fn launched(&mut self) -> Vec<TurnOut> {
        self.open_provisional();
        vec![TurnOut::Opened]
    }

    /// The running turn is real: interrupted now, it ends with `turn_end`.
    pub(super) fn confirm(&mut self) {
        self.stats.provisional = false;
    }

    /// A turn expected to run with no UserPromptSubmit: dropped without `turn_end` if nothing
    /// comes of it.
    fn open_provisional(&mut self) {
        self.stats = TurnStats::start(None, "prompt");
        self.stats.provisional = true;
        self.active = true;
        self.last_text = None;
    }

    /// The turn's `turn_start` unless it went out already.
    fn started(&mut self) -> Option<TurnOut> {
        if self.stats.announced {
            return None;
        }
        self.stats.announced = true;
        Some(TurnOut::Started(json!({
            "type": "turn_start",
            "prompt_id": self.stats.prompt_id,
            "trigger": self.stats.trigger,
        })))
    }

    /// Pushes the turn's `turn_end` onto `out` (its `turn_start` first, if still due); the
    /// engine adds the background tasks still running.
    fn end(&mut self, out: &mut Vec<TurnOut>, last_text: Option<String>) {
        out.extend(self.started());
        self.active = false;
        self.interruption_due = false;
        if let Some(id) = &self.stats.prompt_id {
            self.ended_prompts.insert(id.clone());
        }
        if let Some(id) = self
            .stop_pending
            .take()
            .and_then(|pending| pending.prompt_id)
        {
            self.ended_prompts.insert(id);
        }
        let mut v = self.stats.to_json();
        v["type"] = json!("turn_end");
        v["last_text"] = json!(last_text);
        let prompt = self.stats.prompt_text.take();
        self.stats = TurnStats::default();
        out.push(TurnOut::End(v, prompt));
    }
}

impl Engine {
    /// One transcript event: turn bookkeeping, then blocks and the rest out.
    pub(super) fn on_tx(&mut self, ev: TxEvent) {
        let out = self.turns.on_tx(&ev, Instant::now());
        self.apply_turns(out);
        match ev {
            TxEvent::Block(b) => {
                let mut v = serde_json::to_value(&b).unwrap_or(Value::Null);
                if let Value::Object(m) = &mut v {
                    m.insert("type".into(), json!("block"));
                }
                self.emit(v);
            }
            TxEvent::TurnEnd { .. } | TxEvent::ApiError { .. } => {}
            TxEvent::BashOutput {
                parent_uuid,
                stdout,
                stderr,
            } => {
                // The `! command` it ran, as recorded (`input_uuid` is its record's).
                let command = parent_uuid.as_deref().and_then(|p| {
                    self.marks
                        .prompts
                        .iter()
                        .find(|(_, u, t, _)| u == p && t.starts_with("! "))
                        .map(|(_, _, t, _)| t.clone())
                });
                self.emit(
                    json!({"type": "bash_output", "input_uuid": command.as_ref().and(parent_uuid),
                    "command": command, "stdout": stdout, "stderr": stderr}),
                );
            }
            TxEvent::Compacted {
                trigger,
                pre_tokens,
                post_tokens,
            } => {
                self.compactions += 1;
                self.emit(json!({"type": "compaction_end", "trigger": trigger,
                    "pre_tokens": pre_tokens, "post_tokens": post_tokens}));
                self.compacted = Some(json!({"trigger": trigger, "pre_tokens": pre_tokens,
                    "post_tokens": post_tokens}));
            }
            TxEvent::Setting { model, effort } => self.note_setting(model, effort),
            TxEvent::Usage {
                main,
                model,
                effort,
                usage,
                logged_cost,
                ..
            } => {
                self.guardrails
                    .record_usage(main, model.as_deref(), &usage, logged_cost);
                if main {
                    self.note_main_usage(model.as_deref(), effort.as_deref(), &usage);
                }
            }
            TxEvent::UserPrompt { uuid, text, images } => {
                // A person's prompt after a rewind (a resend of the same one forks no Branch):
                // the transcript's conversation is the TUI's again (a `!` command too). Slash commands and task
                // notifications are not.
                if !text.starts_with('/') && tail::task_notification(&text).is_none() {
                    self.rewound = None;
                }
                self.marks.prompt(uuid, text, images)
            }
            TxEvent::Enqueued { id, content } => {
                self.note_queue_images(id, &content);
                self.marks.enqueue(id, content)
            }
            TxEvent::Popped { id, content } => self.marks.pop(id, content),
            TxEvent::Queue(items) => self.set_queue(&items),
            TxEvent::Branch { at_uuid } => {
                self.rewound = None;
                self.emit(json!({"type": "branch", "at_uuid": at_uuid}));
            }
            TxEvent::Workflow(v) => self.emit(v),
        }
    }

    /// Carries out what turn bookkeeping yielded, in order.
    pub(super) fn apply_turns(&mut self, out: Vec<TurnOut>) {
        for o in out {
            match o {
                // Idle until now is not this turn's: count afresh.
                TurnOut::Opened => {
                    self.limit_aborted_active = false;
                    if self.idle_at.is_some() {
                        self.idle_at = Some(Instant::now());
                    }
                }
                TurnOut::Started(v) => self.emit(v),
                TurnOut::Stopped(bg) => self.note_running_tasks(&bg),
                TurnOut::End(mut v, prompt) => {
                    self.launch_turn = false;
                    if std::mem::take(&mut self.limit_aborted_active) {
                        self.limit_aborted_turns
                            .push_back(v["prompt_id"].as_str().map(str::to_string));
                        if self.limit_aborted_turns.len() > 16 {
                            self.limit_aborted_turns.pop_front();
                        }
                    }
                    // The transcript has the whole turn.
                    self.pending_texts.end_turn(v["prompt_id"].as_str());
                    let restored = self.restored(&v, prompt);
                    v["restored_uuid"] =
                        json!(restored.as_deref().and_then(|t| self.marks.prompt_uuid(t)));
                    v["restored_text"] = json!(restored);
                    v["background_tasks"] = json!(self.running_tasks());
                    if let Some(reason) = self.guardrails.record_turn_end() {
                        v["stop_reason"] = json!(reason.as_str());
                    }
                    self.finish_structured_turn(&mut v);
                    self.settle_armed = true;
                    self.emit(v)
                }
            }
        }
    }

    /// `new -- "prompt"`: claude takes the prompt as it starts, often before its hook finds ccrpc's
    /// socket. Found working before it was ever idle, it is on that prompt: its turn opens here, so
    /// that the limits hold for it. Idle first (claude says so for a moment as it starts), anyone may
    /// have typed what comes next: it is that prompt when its hook has one of claude's arguments.
    pub(super) fn see_launch_prompt(&mut self) {
        if !self.launch_prompt_due || self.has_pending_blocking_hook("UserPromptSubmit") {
            return;
        }
        let working = matches!(
            self.state,
            State::Busy
                | State::Waiting {
                    kind: WaitKind::Permission | WaitKind::Question,
                    ..
                }
        );
        if self.turns.active() {
            self.launch_turn = !self.launch_idle
                || self
                    .hook_prompts
                    .back()
                    .is_some_and(|(_, _, t)| self.launch_args.iter().any(|a| a.trim() == t.trim()));
        } else if working && !self.launch_idle {
            self.launch_turn = true;
            let out = self.turns.launched();
            self.apply_turns(out);
        } else {
            self.launch_idle |= self.state == State::Idle;
            return;
        }
        self.launch_prompt_due = false;
    }

    /// An aborted turn's prompt when Claude Code put it back in its input box (Esc before any
    /// reply takes it out of the conversation): the input box shows it, whole or (a long one) at
    /// least its first 20 characters.
    fn restored(&self, v: &Value, prompt: Option<String>) -> Option<String> {
        let prompt = prompt.filter(|_| v["aborted"] == true)?;
        let shown = self.screen().ok().and_then(|s| recognize::input_text(&s))?;
        shows_prompt(&shown, &prompt).then_some(prompt)
    }

    /// Applies built-in `UserPromptSubmit` tracking (task notifications, `hook_prompts`, and
    /// `TurnTracker`). Called immediately when unblocked, or after `answer_hook` allows it.
    pub(super) fn apply_user_prompt_submit(&mut self, i: &Value, busy: bool) {
        let s = |k: &str| i[k].as_str().map(str::to_string);
        let pid = s("prompt_id").unwrap_or_default();
        let text = transcript::assemble::prompt::unwrap_pasted(&s("prompt").unwrap_or_default());
        if let Some((id, status)) = tail::task_notification(&text) {
            self.set_task_status(&id, &status);
        }
        self.hook_seq += 1;
        self.hook_prompts.push_back((self.hook_seq, pid, text));
        if self.hook_prompts.len() > 64 {
            self.hook_prompts.pop_front();
        }
        let msg = HookMsg {
            event: "UserPromptSubmit".into(),
            input: i.clone(),
            reply: None,
        };
        if !self.turns.running() {
            self.structured.prompt_submitted();
        }
        let out = self.turns.on_hook(&msg, Instant::now(), busy);
        self.apply_turns(out);
    }

    /// Applies built-in `Stop` / `StopFailure` turn tracking. Called immediately when unblocked,
    /// or after `answer_hook` allows a blocking `Stop`.
    pub(super) fn apply_stop(&mut self, event: &str, i: &Value, busy: bool) {
        let pid = i["prompt_id"].as_str().filter(|p| !p.is_empty());
        if i["agent_id"].is_null()
            && let Some(turn) = self.turns.stopping(pid)
        {
            self.structured.stopped(turn);
        }
        let msg = HookMsg {
            event: event.to_string(),
            input: i.clone(),
            reply: None,
        };
        let out = self.turns.on_hook(&msg, Instant::now(), busy);
        self.apply_turns(out);
    }

    /// Applies built-in `SubagentStop` tracking (transcript rediscovery and marking the subagent
    /// task completed/idle). Called immediately when unblocked, or after `answer_hook` allows a
    /// blocking `SubagentStop`.
    pub(super) fn apply_subagent_stop(&mut self, i: &Value) {
        if let Some(t) = self.tailer.as_mut() {
            t.rediscover();
        }
        if let Some(id) = i["agent_id"].as_str() {
            self.note_subagent(id, true);
        }
    }

    pub(super) fn on_hook(&mut self, mut m: HookMsg) {
        let busy = matches!(self.state, State::Busy | State::Waiting { .. });
        let i = &m.input;
        // MessageDisplay comes for every few lines of text shown: not logged.
        if m.event != "MessageDisplay" {
            crate::clog!(
                "hook {} prompt={} tool={} tool_use={} agent={}",
                m.event,
                i["prompt_id"].as_str().unwrap_or("-"),
                i["tool_name"].as_str().unwrap_or("-"),
                i["tool_use_id"].as_str().unwrap_or("-"),
                i["agent_id"].as_str().unwrap_or("-")
            );
        }
        if let Some(mode) = i["permission_mode"].as_str()
            && i["agent_id"].is_null()
        {
            self.hook_mode = Some(mode.to_string());
        }
        let s = |k: &str| i[k].as_str().map(str::to_string);
        if m.event != "SessionStart" && i["agent_id"].is_null() {
            self.follow_relocated(s("session_id"), s("transcript_path"));
            // The latest one says the capacity of the model the main line runs on now.
            if i["session_id"].as_str() == self.session_id.as_deref()
                && let Some(size) = super::model::context_window_size(i)
            {
                self.context_window = Some(size);
            }
        }
        // Code Mode: what the main line's code is doing, which the transcript says only later.
        if i["agent_id"].is_null()
            && let Some(ev) = self.code_calls.on_hook(&m.event, i)
        {
            self.emit(ev);
        }
        if m.event == "PermissionRequest" {
            self.on_permission_request(m);
            return;
        }
        // Not held open during the initial quiet settle, nor when it came just before its
        // subscription was dropped.
        let user_blocking = !self.quiet
            && self
                .hook_subs
                .read()
                .is_ok_and(|g| g.is_user_blocking(&m.event, &m.input));
        let internal_stop = !self.quiet
            && m.event == "Stop"
            && m.input["agent_id"].is_null()
            && self.structured.is_enabled();
        let held = user_blocking || internal_stop;
        if !held && let Some(r) = m.reply.take() {
            let _ = hook::send_reply(r, None);
        }
        let blocking = user_blocking && m.reply.is_some();
        let subscribed = blocking
            || self
                .hook_subs
                .read()
                .is_ok_and(|g| g.matches(&m.event, &m.input));

        match m.event.as_str() {
            "SessionStart" => {
                self.note_start_model(i["model"].as_str());
                if let (Some(sid), Some(path)) = (s("session_id"), s("transcript_path")) {
                    let path = PathBuf::from(path);
                    if locate::is_transcript_path(&self.roots, &path) {
                        let history = path.exists();
                        self.switch_to(sid, &path, history, HashSet::new(), s("cwd"));
                    }
                }
            }
            "UserPromptSubmit" => {
                if !blocking {
                    self.apply_user_prompt_submit(&m.input.clone(), busy);
                }
            }
            "Stop" => {
                if !blocking {
                    if i["agent_id"].is_null()
                        && let Some(r) = m.reply.take()
                    {
                        self.resolve_allowed_stop(r, None, &m.input.clone(), busy);
                    } else {
                        self.apply_stop("Stop", &m.input.clone(), busy);
                    }
                }
            }
            "StopFailure" => {
                self.apply_stop("StopFailure", &m.input.clone(), busy);
            }
            "PreToolUse" => {
                let out = self.turns.on_hook(&m, Instant::now(), busy);
                self.apply_turns(out);
                if let Some(id) = s("tool_use_id") {
                    self.pre_tools.push_back(PreTool {
                        id,
                        name: s("tool_name").unwrap_or_default(),
                        input: i["tool_input"].clone(),
                        original_input: None,
                        agent_id: s("agent_id"),
                    });
                    if self.pre_tools.len() > 64 {
                        self.pre_tools.pop_front();
                    }
                }
            }
            "PostToolUse" | "PostToolUseFailure" | "PermissionDenied" => {
                if let Some(id) = s("tool_use_id") {
                    if m.event == "PostToolUse" {
                        self.note_background_launch(&id, i);
                    }
                    self.resolve(&id);
                }
            }
            // Text being shown, which the transcript may have only later (Code Mode).
            "MessageDisplay" if i["agent_id"].is_null() => {
                if let Some(ev) = self.pending_texts.on_hook(i) {
                    self.emit(ev);
                }
            }
            // Compaction (`/compact`, or automatic when the context fills up) begins: its end is the
            // transcript's compact boundary.
            "PreCompact" if i["agent_id"].is_null() => {
                self.emit(json!({"type": "compaction_start", "trigger": s("trigger")}));
            }
            "SubagentStart" => {
                // Its Subagent Run file appears: look for it now.
                if let Some(t) = self.tailer.as_mut() {
                    t.rediscover();
                }
                if let Some(id) = s("agent_id") {
                    self.note_subagent(&id, false);
                }
            }
            "SubagentStop" if !blocking => {
                self.apply_subagent_stop(&m.input.clone());
            }
            _ => {}
        }

        if subscribed {
            self.emit_hook_event(m.event, m.input, m.reply, busy);
        } else if let Some(r) = m.reply {
            let _ = hook::send_reply(r, None);
        }
    }

    /// The model a Session has as it starts (SessionStart's, live or from the check-in): all there
    /// is to say until a reply or `/model` says more. Before the transcript is read, whose replies
    /// are later than a check-in.
    pub(super) fn note_start_model(&mut self, model: Option<&str>) {
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            self.model = Some(Model::replied(self.model.as_ref(), m));
        }
    }

    pub(super) fn note_main_usage(
        &mut self,
        model: Option<&str>,
        effort: Option<&str>,
        u: &transcript::pricing::Usage,
    ) {
        if let Some(m) = model.filter(|m| !m.is_empty() && *m != "<synthetic>") {
            self.model = Some(Model::replied(self.model.as_ref(), m));
        }
        // Older versions record none: keep what the screen said.
        if let Some(e) = effort.filter(|e| !e.is_empty()) {
            self.effort = Some(e.to_string());
        }
        let ctx = u.input + u.cache_read + u.cache_write_5m + u.cache_write_1h;
        if ctx > 0.0 {
            self.context_tokens = Some(ctx as u64);
        }
    }

    /// `/model` or `/effort` set something (here or in the TUI). A new model may not have the
    /// old effort level, or any: the screen's mark says again. That mark can wait behind another
    /// notice for a while (Code Mode's, about 18 s), so a model switched back to has the level last
    /// known for it until then: with `modelSettings` Claude Code keeps one for each model. Without,
    /// `/effort` sets one for all, so it drops the levels known for the others.
    pub(super) fn note_setting(&mut self, model: Option<String>, effort: Option<String>) {
        if let Some(m) = model {
            // The next hook says the new model's capacity.
            self.context_window = None;
            let old = self.model.as_ref().map(|c| c.name.clone());
            if old.as_deref() != Some(m.as_str()) {
                let effort = self.effort.take();
                self.effort = switched_effort(&mut self.model_efforts, old.as_deref(), effort, &m);
            }
            self.model = Some(Model::set(m));
        }
        if let Some(e) = effort {
            self.effort = Some(e);
            self.model_efforts.clear();
        }
    }
}

/// The effort level once the model changes from `old` (at `effort`, kept in `known`) to `new`:
/// the level last known for `new`, none for a model never seen with one.
fn switched_effort(
    known: &mut HashMap<String, String>,
    old: Option<&str>,
    effort: Option<String>,
    new: &str,
) -> Option<String> {
    if let (Some(o), Some(e)) = (old, effort) {
        known.insert(o.to_string(), e);
    }
    known.get(new).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tail::Block;

    #[test]
    fn a_model_switched_back_to_has_its_last_effort_level() {
        let mut known = HashMap::new();
        let x = Some("xhigh".to_string());
        // Opus at xhigh → Fable, not seen yet: unknown until its mark or a reply.
        assert_eq!(
            switched_effort(&mut known, Some("Opus 5.5"), x.clone(), "Fable 5.2"),
            None
        );
        // Fable's level never known (its mark waited behind a notice) → Opus: xhigh again.
        assert_eq!(
            switched_effort(&mut known, Some("Fable 5.2"), None, "Opus 5.5"),
            x
        );
        // Fable seen at high meanwhile; a model without effort levels stays without.
        let h = Some("high".to_string());
        assert_eq!(
            switched_effort(&mut known, Some("Opus 5.5"), x.clone(), "Fable 5.2"),
            None
        );
        assert_eq!(
            switched_effort(&mut known, Some("Fable 5.2"), h.clone(), "Haiku 4.5"),
            None
        );
        assert_eq!(
            switched_effort(&mut known, Some("Haiku 4.5"), None, "Fable 5.2"),
            h
        );
    }

    fn hook(t: &mut TurnTracker, now: Instant, event: &str, input: Value) -> Vec<TurnOut> {
        let m = HookMsg {
            event: event.into(),
            input,
            reply: None,
        };
        t.on_hook(&m, now, true)
    }

    fn submit(t: &mut TurnTracker, now: Instant, pid: &str, text: &str) -> Vec<TurnOut> {
        hook(
            t,
            now,
            "UserPromptSubmit",
            json!({"prompt_id": pid, "prompt": text}),
        )
    }

    fn stop(t: &mut TurnTracker, now: Instant, pid: &str, last: &str) -> Vec<TurnOut> {
        hook(
            t,
            now,
            "Stop",
            json!({"prompt_id": pid, "last_assistant_message": last, "background_tasks": []}),
        )
    }

    fn marker(t: &mut TurnTracker, now: Instant, ms: u64) -> Vec<TurnOut> {
        t.on_tx(
            &TxEvent::TurnEnd {
                duration_ms: Some(ms),
            },
            now,
        )
    }

    fn block(kind: BlockKind, text: &str, queued: bool) -> TxEvent {
        TxEvent::Block(Box::new(Block {
            kind,
            uuid: "u".into(),
            index: 0,
            text: Some(text.into()),
            id: None,
            name: None,
            input: None,
            tool_use_id: None,
            content: None,
            is_error: None,
            persisted: None,
            queued,
            images: Vec::new(),
            agent_id: None,
            parent_tool_use_id: None,
            run_id: None,
        }))
    }

    /// The `turn_start` events among `out`.
    fn starts(out: &[TurnOut]) -> Vec<&Value> {
        out.iter()
            .filter_map(|o| match o {
                TurnOut::Started(v) => Some(v),
                _ => None,
            })
            .collect()
    }

    /// The `turn_end` events among `out`.
    fn ends(out: &[TurnOut]) -> Vec<&Value> {
        out.iter()
            .filter_map(|o| match o {
                TurnOut::End(v, _) => Some(v),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn autonomous_stop_recovers_one_turn_with_the_hook_id() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "old", "run background code");
        stop(&mut t, now, "old", "started");
        marker(&mut t, now, 20);

        let out = stop(&mut t, now, "wake", "result");
        assert_eq!(starts(&out).len(), 1);
        assert_eq!(starts(&out)[0]["prompt_id"], "wake");
        assert!(ends(&out).is_empty());
        assert!(stop(&mut t, now, "wake", "result").is_empty());
        let out = marker(&mut t, now, 42);
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "wake");
        assert_eq!(ends(&out)[0]["last_text"], "result");
        assert_eq!(ends(&out)[0]["duration_ms"], 42);
        assert!(stop(&mut t, now, "wake", "result").is_empty());
    }

    #[test]
    fn autonomous_stop_failure_preserves_the_error() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        let out = hook(
            &mut t,
            now,
            "StopFailure",
            json!({"prompt_id": "wake", "error": "server_error", "last_assistant_message": "API error"}),
        );
        assert_eq!(starts(&out).len(), 1);
        let out = marker(&mut t, now, 20);
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "wake");
        assert_eq!(
            ends(&out)[0]["error"],
            json!({"kind": "server_error", "message": "API error"})
        );
        assert!(ends(&out)[0]["last_text"].is_null());
    }

    #[test]
    fn autonomous_stop_deferred_behind_previous_marker_keeps_its_id_and_failure() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "old", "go");
        stop(&mut t, now, "old", "first");
        assert!(stop(&mut t, now, "wake", "result").is_empty());
        assert!(stop(&mut t, now, "wake", "duplicate").is_empty());
        assert!(hook(
            &mut t, now, "StopFailure",
            json!({"prompt_id": "wake", "error": "server_error", "last_assistant_message": "failed"}),
        ).is_empty());
        let out = marker(&mut t, now, 10);
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "old");
        assert_eq!(starts(&out).len(), 1);
        assert_eq!(starts(&out)[0]["prompt_id"], "wake");
        assert!(stop(&mut t, now, "old", "late").is_empty());
        let out = marker(&mut t, now, 20);
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "wake");
        assert_eq!(ends(&out)[0]["error"]["kind"], "server_error");
        assert_eq!(ends(&out)[0]["duration_ms"], 20);
    }

    #[test]
    fn autonomous_recovery_requires_a_main_line_hook_with_an_id() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        for payload in [
            json!({}),
            json!({"prompt_id": ""}),
            json!({"prompt_id": "sub", "agent_id": "child"}),
        ] {
            assert!(hook(&mut t, now, "Stop", payload).is_empty());
        }
        assert!(!t.active());
    }

    /// A teammate's message makes claude go on under the same prompt id: that Stop counts again.
    #[test]
    fn a_stop_counts_for_a_turn_going_on_under_an_ended_prompt_id() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        assert!(t.takes_stop(Some("p1")));
        assert!(!t.takes_stop(Some("other")) && !t.takes_stop(None));
        stop(&mut t, now, "p1", "first");
        marker(&mut t, now, 5);
        assert!(!t.takes_stop(Some("p1")) && !t.takes_stop(None));
        assert!(t.takes_stop(Some("wake")), "a turn not seen yet");
        submit(&mut t, now, "p1", "from a teammate");
        assert!(t.takes_stop(Some("p1")));
    }

    #[test]
    fn a_stop_tells_which_turn_end_it_leads_to() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        t.moved();
        assert_eq!(t.stopping(Some("bg-1")).as_deref(), Some("p1"));
        stop(&mut t, now, "bg-1", "done");
        assert_eq!(t.stopping(Some("bg-1")).as_deref(), Some("p1"));
        assert_eq!(t.stopping(None), None);
        // The next turn's, before the transcript has the first one.
        assert_eq!(t.stopping(Some("p2")).as_deref(), Some("p2"));
        marker(&mut t, now, 5);
        assert_eq!(t.stopping(Some("p1")), None, "late");
    }

    #[test]
    fn autonomous_stop_ignores_the_moved_turns_late_hook_alias() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "original", "go");
        t.moved();
        stop(&mut t, now, "background-alias", "done");
        assert_eq!(ends(&marker(&mut t, now, 5))[0]["prompt_id"], "original");
        assert!(stop(&mut t, now, "background-alias", "late").is_empty());
        assert!(stop(&mut t, now, "original", "late").is_empty());
        assert!(!t.active());
    }

    #[test]
    fn autonomous_stops_preserve_marker_order_with_two_deferred_ids() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        stop(&mut t, now, "p1", "one");
        assert!(stop(&mut t, now, "p2", "two").is_empty());
        assert!(stop(&mut t, now, "p3", "three").is_empty());
        for (pid, ms) in [("p1", 10), ("p2", 20), ("p3", 30)] {
            let out = marker(&mut t, now, ms);
            assert_eq!(ends(&out).len(), 1);
            assert_eq!(ends(&out)[0]["prompt_id"], pid);
            assert_eq!(ends(&out)[0]["duration_ms"], ms);
        }
    }

    #[test]
    fn autonomous_stop_without_a_marker_ends_after_the_catch_up() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        // Its marker was read before its Stop.
        assert!(marker(&mut t, now, 500).is_empty());
        stop(&mut t, now, "wake", "first");
        // A Stop hook made claude go on: the last text counts, a Stop without an id does not.
        stop(&mut t, now, "wake", "final");
        hook(
            &mut t,
            now,
            "Stop",
            json!({"last_assistant_message": "noise"}),
        );
        let out = t.poll(now + STOP_CATCH_UP, None);
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["last_text"], "final");
        assert!(ends(&out)[0]["duration_ms"].is_null());
    }

    /// A teammate's message waiting at Stop makes claude go on under the same prompt id, with no
    /// marker in between (seen in 2.1.327): each stretch is still a turn.
    #[test]
    fn a_turn_going_on_under_an_ended_prompt_id_is_reported() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        submit(&mut t, now, "p1", "from a teammate");
        stop(&mut t, now, "p1", "first");
        let at = now + STOP_CATCH_UP;
        assert_eq!(ends(&t.poll(at, None)).len(), 1);
        let tool = json!({"prompt_id": "p1", "tool_name": "Bash"});
        assert_eq!(starts(&hook(&mut t, at, "PreToolUse", tool)).len(), 1);
        stop(&mut t, at, "p1", "second");
        assert_eq!(ends(&marker(&mut t, at, 7))[0]["last_text"], "second");
        // Likewise when the next message comes only after that.
        assert_eq!(starts(&submit(&mut t, at, "p1", "more")).len(), 1);
        stop(&mut t, at, "p1", "third");
        assert_eq!(ends(&marker(&mut t, at, 8))[0]["last_text"], "third");
    }

    #[test]
    fn a_new_prompt_ends_every_stopped_turn_before_it() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        stop(&mut t, now, "p1", "first");
        stop(&mut t, now, "wake", "result");
        let out = submit(&mut t, now, "p2", "next");
        let ended: Vec<_> = ends(&out)
            .iter()
            .map(|e| (&e["prompt_id"], &e["aborted"]))
            .collect();
        assert_eq!(
            ended,
            [
                (&json!("p1"), &json!(false)),
                (&json!("wake"), &json!(false))
            ]
        );
    }

    #[test]
    fn a_stop_read_at_connect_ends_the_running_turn() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        let failed =
            json!({"prompt_id": "p1", "error": "server_error", "last_assistant_message": "failed"});
        hook(&mut t, now, "StopFailure", failed);
        t.adopt_running();
        let out = marker(&mut t, now, 7);
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["aborted"], false);
        assert_eq!(ends(&out)[0]["error"]["kind"], "server_error");
    }

    #[test]
    fn a_turn_ends_at_its_marker_after_stop_with_what_it_did() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        assert_eq!(
            submit(&mut t, now, "p1", "hi"),
            vec![
                TurnOut::Opened,
                TurnOut::Started(
                    json!({"type": "turn_start", "prompt_id": "p1", "trigger": "prompt"})
                )
            ]
        );
        let usage = transcript::pricing::Usage {
            input: 10.0,
            output: 3.0,
            ..Default::default()
        };
        let u = TxEvent::Usage {
            main: true,
            prompt_id: Some("p1".into()),
            model: None,
            effort: None,
            usage,
            logged_cost: Some(0.5),
        };
        t.on_tx(&u, now);
        t.on_tx(&u, now);
        t.on_tx(&block(BlockKind::Text, "hello", false), now);
        let out = hook(
            &mut t,
            now,
            "Stop",
            json!({"prompt_id": "p1", "last_assistant_message": "hello there",
                "background_tasks": [{"id": "b1", "type": "shell"}]}),
        );
        assert_eq!(
            out,
            vec![TurnOut::Stopped(json!([{"id": "b1", "type": "shell"}]))]
        );
        // Not before the transcript has the turn (or STOP_CATCH_UP passed).
        assert!(t.poll(now + Duration::from_millis(100), None).is_empty());
        let out = marker(&mut t, now, 1234);
        let e = ends(&out);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0]["prompt_id"], "p1");
        assert_eq!(e[0]["trigger"], "prompt");
        assert_eq!(e[0]["last_text"], "hello there");
        assert_eq!(e[0]["duration_ms"], 1234);
        assert_eq!(e[0]["aborted"], false);
        assert_eq!(e[0]["usage"]["input_tokens"], 20);
        assert_eq!(e[0]["usage"]["output_tokens"], 6);
        assert_eq!(e[0]["api_cost"], 1.0);
        // The engine lists the tasks still running (merged from the Stop above).
        assert!(e[0].get("background_tasks").is_none());
        assert!(!t.active);
    }

    /// The transcript ran ahead of UserPromptSubmit (a quick reply): the usage read before the turn
    /// opened counts for it, by prompt id; another prompt's does not.
    #[test]
    fn usage_read_before_its_turn_opened_counts_for_it() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        let read = |t: &mut TurnTracker, p: &str| {
            let usage = transcript::pricing::Usage {
                input: 10.0,
                output: 3.0,
                ..Default::default()
            };
            t.on_tx(
                &TxEvent::Usage {
                    main: true,
                    prompt_id: Some(p.into()),
                    model: None,
                    effort: None,
                    usage,
                    logged_cost: Some(0.5),
                },
                now,
            );
        };
        read(&mut t, "p0");
        read(&mut t, "p1");
        submit(&mut t, now, "p1", "hi");
        hook(&mut t, now, "Stop", json!({"prompt_id": "p1"}));
        let out = marker(&mut t, now, 10);
        let e = ends(&out);
        assert_eq!(e[0]["usage"]["input_tokens"], 10);
        assert_eq!(e[0]["api_cost"], 0.5);
        // Read for a prompt whose turn opened already: not the next one's.
        read(&mut t, "p1");
        submit(&mut t, now, "p2", "again");
        hook(&mut t, now, "Stop", json!({"prompt_id": "p2"}));
        let out = marker(&mut t, now, 10);
        let e = ends(&out);
        assert_eq!(e[0]["usage"]["input_tokens"], 0);
    }

    /// Moved to the background while busy (agents page): the background claude finishes the reply
    /// with no UserPromptSubmit; its Stop, under another prompt id, ends the turn, which keeps the
    /// prompt id the caller knows.
    #[test]
    fn a_turn_moved_to_the_background_ends_at_the_background_claude_s_stop() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-SLOW please");
        // Another turn's Stop is not this one's until the conversation moved.
        assert!(stop(&mut t, now, "bg-1", "other").is_empty());
        t.moved();
        assert!(matches!(
            stop(&mut t, now, "bg-1", "slow slow")[..],
            [TurnOut::Stopped(_)]
        ));
        let out = marker(&mut t, now, 8000);
        let e = ends(&out);
        assert_eq!(e[0]["prompt_id"], "p1");
        assert_eq!(e[0]["last_text"], "slow slow");
        assert_eq!(e[0]["aborted"], false);
        assert!(!t.active);
    }

    #[test]
    fn a_turn_moved_to_an_idle_background_claude_ends_as_aborted() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "hi");
        t.moved();
        // A claimed spare reads idle for a while before it takes the reply up again.
        assert!(t.poll(now + ABORT_GRACE, Some(now)).is_empty());
        let out = t.poll(now + MOVED_GRACE, Some(now));
        assert_eq!(ends(&out)[0]["aborted"], true);
        assert_eq!(ends(&out)[0]["prompt_id"], "p1");
        // Idle at the move: nothing to carry.
        t.moved();
        assert!(!t.active);
    }

    /// Input typed into the background claude while it finishes the moved turn carries its own
    /// prompt id: a steer of that turn, not a new prompt ending it as aborted.
    #[test]
    fn a_steer_during_a_moved_turn_keeps_it_open() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-SLOW please");
        t.moved();
        assert!(submit(&mut t, now, "bg-1", "and also this").is_empty());
        assert!(t.active);
        assert!(matches!(
            stop(&mut t, now, "bg-1", "done")[..],
            [TurnOut::Stopped(_)]
        ));
        let out = marker(&mut t, now, 100);
        let e = ends(&out);
        assert_eq!(e[0]["prompt_id"], "p1");
        assert_eq!(e[0]["aborted"], false);
    }

    /// A prompt (a person's, a task notification) while the background claude sits idle with
    /// the moved turn still open is a new turn: the moved one ends as aborted.
    #[test]
    fn a_prompt_while_the_background_claude_is_idle_is_a_new_turn() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "hi");
        t.moved();
        let m = HookMsg {
            event: "UserPromptSubmit".into(),
            input: json!({"prompt_id": "bg-2", "prompt": "next"}),
            reply: None,
        };
        let out = t.on_hook(&m, now, false);
        let e = ends(&out);
        assert_eq!(e[0]["prompt_id"], "p1");
        assert_eq!(e[0]["aborted"], true);
        assert!(out.contains(&TurnOut::Opened));
        assert_eq!(starts(&out)[0]["prompt_id"], "bg-2");
        stop(&mut t, now, "bg-2", "done");
        let out = marker(&mut t, now, 100);
        assert_eq!(ends(&out)[0]["prompt_id"], "bg-2");
    }

    #[test]
    fn a_stop_whose_marker_never_comes_ends_after_the_catch_up() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "hi");
        stop(&mut t, now, "p1", "done");
        assert!(t.poll(now + STOP_CATCH_UP / 2, None).is_empty());
        let out = t.poll(now + STOP_CATCH_UP, None);
        assert_eq!(ends(&out)[0]["last_text"], "done");
        assert!(!t.active);
    }

    /// The steer typed after the turn's last tool: claude fires both Stops before writing either
    /// turn; each turn still ends with its own prompt id, the steer's opened without a
    /// UserPromptSubmit of its own.
    #[test]
    fn a_steer_not_delivered_within_the_turn_is_a_turn_of_its_own_after_stop() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-SLOW please");
        // Input while busy carries the running turn's prompt id: no new turn.
        assert!(submit(&mut t, now, "p1", "MOCK-STEERED now").is_empty());
        stop(&mut t, now, "p1", "slow");
        // The steer's Stop, before the transcript wrote the first turn: deferred.
        assert!(stop(&mut t, now, "p2", "STEER-TURN").is_empty());
        let out = marker(&mut t, now, 8000);
        assert_eq!(out.len(), 4, "{out:?}");
        assert_eq!(ends(&out)[0]["prompt_id"], "p1");
        assert_eq!(out[1], TurnOut::Opened);
        // The steer's turn learns its prompt id from its Stop: its turn_start goes out then.
        assert_eq!(starts(&out)[0]["prompt_id"], "p2");
        assert!(matches!(out[2], TurnOut::Started(_)));
        assert!(matches!(out[3], TurnOut::Stopped(_)));
        assert!(t.active);
        let out = marker(&mut t, now, 100);
        let e = ends(&out);
        assert_eq!(e[0]["prompt_id"], "p2");
        assert_eq!(e[0]["last_text"], "STEER-TURN");
        assert_eq!(e[0]["aborted"], false);
        assert!(!t.active);
    }

    #[test]
    fn a_steer_delivered_within_the_turn_opens_no_turn() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        submit(&mut t, now, "p1", "also this");
        t.on_tx(&block(BlockKind::User, "also this ", true), now);
        stop(&mut t, now, "p1", "ok");
        let out = marker(&mut t, now, 10);
        assert_eq!(ends(&out).len(), 1);
        assert!(!out.contains(&TurnOut::Opened));
        assert!(!t.active);
    }

    #[test]
    fn a_bang_command_runs_as_a_turn_ended_by_its_stop() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        let bang = TxEvent::UserPrompt {
            uuid: "u1".into(),
            text: "! echo hi".into(),
            images: 0,
        };
        assert_eq!(t.on_tx(&bang, now), vec![TurnOut::Opened]);
        assert!(t.active);
        // Its turn_start waits for its Stop (it may come to nothing).
        let out = stop(&mut t, now, "b1", "ok");
        assert_eq!(starts(&out)[0]["prompt_id"], "b1");
        let out = t.poll(now + STOP_CATCH_UP, None);
        assert_eq!(ends(&out).len(), 1);
        assert!(starts(&out).is_empty());
        assert!(!t.active);
        // A slash command opens nothing.
        let slash = TxEvent::UserPrompt {
            uuid: "u2".into(),
            text: "/model x".into(),
            images: 0,
        };
        assert!(t.on_tx(&slash, now).is_empty());
        assert!(!t.active);
    }

    #[test]
    fn a_steer_taken_back_does_not_run_after_the_turn() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        submit(&mut t, now, "p1", "steer");
        let popped = TxEvent::Popped {
            id: 1,
            content: "steer".into(),
        };
        t.on_tx(&popped, now);
        stop(&mut t, now, "p1", "ok");
        let out = t.poll(now + STOP_CATCH_UP, Some(now));
        assert_eq!(ends(&out).len(), 1);
        assert!(!out.contains(&TurnOut::Opened));
        assert!(!t.active);
    }

    #[test]
    fn a_provisional_turn_that_never_runs_is_dropped_without_turn_end() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        submit(&mut t, now, "p1", "steer");
        stop(&mut t, now, "p1", "ok");
        // The steer's turn opens at the first turn's end, while the Session is idle: its idle
        // counts from then.
        let idle = now;
        let at = now + STOP_CATCH_UP;
        let out = t.poll(at, Some(idle));
        assert_eq!(ends(&out).len(), 1);
        assert!(out.contains(&TurnOut::Opened));
        assert!(t.active);
        // Its turn_start is not out yet; dropped, it never goes out.
        assert_eq!(starts(&out).len(), 0, "{out:?}");
        assert!(t.poll(at + ABORT_GRACE / 2, Some(at)).is_empty());
        assert!(t.poll(at + ABORT_GRACE, Some(at)).is_empty());
        assert!(!t.active);
    }

    #[test]
    fn a_task_notification_runs_as_its_own_turn_after_the_prompts() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-BG go");
        stop(&mut t, now, "p1", "started");
        // Right after Stop the notification's turn begins (before the marker came): the first
        // turn ends first and the notification's turn is open until its own Stop.
        let out = submit(
            &mut t,
            now,
            "p2",
            "<task-notification>\n<task-id>b1</task-id>\n<status>completed</status>\n</task-notification>",
        );
        assert_eq!(ends(&out)[0]["prompt_id"], "p1");
        assert!(out.contains(&TurnOut::Opened));
        assert_eq!(starts(&out)[0]["trigger"], "task_notification");
        assert!(t.active);
        stop(&mut t, now, "p2", "noted");
        let out = marker(&mut t, now, 5);
        let e = ends(&out);
        assert_eq!(e[0]["trigger"], "task_notification");
        assert_eq!(e[0]["prompt_id"], "p2");
        assert!(!t.active);
    }

    #[test]
    fn an_abort_into_the_queue_leaves_its_late_interruption_record_to_the_first_turn() {
        let interrupted = || block(BlockKind::User, "[Request interrupted by user]", false);
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-SLOW please");
        submit(&mut t, now, "p1", "MOCK-SLOW again");
        let out = t.abort_into_queue();
        assert_eq!(ends(&out)[0]["prompt_id"], "p1");
        assert_eq!(ends(&out)[0]["aborted"], true);
        t.on_tx(&interrupted(), now);
        stop(&mut t, now, "p2", "done");
        let out = marker(&mut t, now, 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "p2");
        assert_eq!(ends(&out)[0]["aborted"], false);

        // The queue's own turn interrupted as well: the second record is its.
        submit(&mut t, now, "p3", "a");
        t.abort_into_queue();
        t.on_tx(&interrupted(), now);
        t.on_tx(&interrupted(), now);
        stop(&mut t, now, "p4", "");
        assert_eq!(ends(&marker(&mut t, now, 1))[0]["aborted"], true);
    }

    #[test]
    fn an_api_error_ends_the_turn_with_it() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-FAIL");
        let out = hook(
            &mut t,
            now,
            "StopFailure",
            json!({"prompt_id": "p1", "error": "invalid_request", "last_assistant_message": "API Error: 400"}),
        );
        assert!(matches!(out[..], [TurnOut::Stopped(_)]));
        let e = t.poll(now + STOP_CATCH_UP, None);
        let e = ends(&e);
        assert_eq!(
            e[0]["error"],
            json!({"kind": "invalid_request", "message": "API Error: 400"})
        );
        assert_eq!(e[0]["last_text"], Value::Null);
        assert_eq!(e[0]["aborted"], false);
        // The transcript's record of an API error counts too, once.
        submit(&mut t, now, "p2", "again");
        let api = |m: &str| TxEvent::ApiError {
            kind: Some("server_error".into()),
            message: m.into(),
        };
        t.on_tx(&api("first"), now);
        t.on_tx(&api("second"), now);
        stop(&mut t, now, "p2", "x");
        let out = marker(&mut t, now, 1);
        assert_eq!(ends(&out)[0]["error"]["message"], "first");
    }

    #[test]
    fn the_input_box_shows_the_prompt_whole_or_a_long_ones_start() {
        assert!(shows_prompt("改成两行 的那个", "改成两行\n的那个"));
        let long = "a".repeat(30);
        assert!(shows_prompt(&long[..20], &long));
        assert!(!shows_prompt(&long[..10], &long));
        assert!(!shows_prompt("", "x"));
        assert!(!shows_prompt("something else", "the prompt"));
    }

    #[test]
    fn a_turn_that_goes_idle_without_stop_ends_aborted() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        t.on_tx(&block(BlockKind::Text, "partial", false), now);
        assert!(t.poll(now + ABORT_GRACE, None).is_empty(), "not idle");
        assert!(t.poll(now + ABORT_GRACE / 2, Some(now)).is_empty());
        let out = t.poll(now + ABORT_GRACE, Some(now));
        let e = ends(&out);
        assert_eq!(e[0]["aborted"], true);
        assert_eq!(e[0]["last_text"], Value::Null);
        assert!(!t.active);
        // A new prompt while the previous turn never got its Stop ends that one first.
        submit(&mut t, now, "p2", "one");
        let out = submit(&mut t, now, "p3", "two");
        assert_eq!(ends(&out)[0]["prompt_id"], "p2");
        assert_eq!(ends(&out)[0]["aborted"], true);
        assert!(out.contains(&TurnOut::Opened));
        assert_eq!(starts(&out)[0]["prompt_id"], "p3");
    }

    #[test]
    fn a_turn_running_at_connect_is_ended_by_its_next_stop() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        // A Stop without a prompt id cannot recover a turn.
        assert!(hook(&mut t, now, "Stop", json!({})).is_empty());
        t.adopt_running();
        // A prompt during it is a steer of it.
        assert!(submit(&mut t, now, "px", "more").is_empty());
        t.on_tx(&block(BlockKind::User, "more", true), now);
        stop(&mut t, now, "px", "fine");
        let out = marker(&mut t, now, 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "px");
        assert!(!out.contains(&TurnOut::Opened));
        // It started before ccrpc connected: no turn_start.
        assert!(starts(&out).is_empty());
    }

    #[test]
    fn send_now_ends_the_turn_aborted_and_runs_the_queue_as_the_next() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "MOCK-SLOW please");
        submit(&mut t, now, "p1", "MOCK-STEERED now");
        let out = t.send_now();
        assert_eq!(ends(&out)[0]["aborted"], true);
        assert_eq!(ends(&out)[0]["prompt_id"], "p1");
        assert!(starts(&out).is_empty());
        // The queue's turn learns its prompt id from its first tool call (or its Stop): its
        // turn_start goes out then, once.
        let out = hook(
            &mut t,
            now,
            "PreToolUse",
            json!({"prompt_id": "p2", "tool_use_id": "t1"}),
        );
        assert_eq!(starts(&out)[0]["prompt_id"], "p2");
        assert!(starts(&stop(&mut t, now, "p2", "STEER-TURN")).is_empty());
        let out = marker(&mut t, now, 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "p2");
        assert_eq!(ends(&out)[0]["aborted"], false);
        assert!(starts(&out).is_empty());
    }

    /// `send_now` while a turn opened without UserPromptSubmit is not confirmed yet: that turn
    /// still gets its turn_start (prompt id unknown) right before its aborted turn_end.
    #[test]
    fn send_now_ending_an_unconfirmed_turn_pairs_its_turn_start() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "p1", "go");
        submit(&mut t, now, "p1", "steer");
        stop(&mut t, now, "p1", "ok");
        let out = marker(&mut t, now, 1);
        assert_eq!(starts(&out).len(), 0, "{out:?}");
        assert!(t.active);
        let out = t.send_now();
        assert!(
            matches!(&out[..2], [TurnOut::Started(_), TurnOut::End(..)]),
            "{out:?}"
        );
        assert_eq!(starts(&out)[0]["prompt_id"], Value::Null);
        assert_eq!(ends(&out)[0]["aborted"], true);
    }

    #[test]
    fn a_slash_command_confirms_whatever_spaces_were_typed() {
        let mut m = Marks::default();
        m.prompt("u1".into(), "/release v1".into(), 0);
        assert_eq!(m.prompt_after(0, "/release  v1 "), Some("u1"));
        assert_eq!(m.prompt_after(1, "/release v1"), None);
        // Plain text ignores whitespace too (a Tab is recorded as 4 spaces), but not other text.
        m.prompt("u2".into(), "hello world".into(), 0);
        assert_eq!(m.prompt_after(0, "hello  world"), Some("u2"));
        assert_eq!(m.prompt_after(0, "hello there"), None);
    }

    #[test]
    fn a_plugin_command_typed_by_its_bare_name_confirms() {
        let mut m = Marks::default();
        // As recorded from `<command-name>/oh-my-claudecode:autopilot</command-name>`.
        m.prompt(
            "u1".into(),
            "/oh-my-claudecode:autopilot 支持按 UP\n继续编辑".into(),
            0,
        );
        assert_eq!(
            m.prompt_after(0, "/autopilot 支持按 UP\n继续编辑"),
            Some("u1")
        );
        // The full name still matches; other names or arguments do not.
        assert_eq!(
            m.prompt_after(0, "/oh-my-claudecode:autopilot 支持按 UP 继续编辑"),
            Some("u1")
        );
        assert_eq!(m.prompt_after(0, "/pilot 支持按 UP 继续编辑"), None);
        assert_eq!(
            m.prompt_after(0, "/other:autopilot 支持按 UP 继续编辑"),
            None
        );
        assert_eq!(m.prompt_after(0, "/autopilot 别的"), None);
        assert_eq!(m.prompt_after(0, "autopilot 支持按 UP 继续编辑"), None);
    }

    #[test]
    fn marks_compare_by_sequence_not_length() {
        let mut m = Marks::default();
        for i in 0..100 {
            m.prompt(format!("u{i}"), format!("p{i}"), 0);
        }
        let before = m.seq;
        assert!(
            m.prompt_after(before, "p99").is_none(),
            "old prompts do not count"
        );
        m.prompt("new".into(), "hello ".into(), 0);
        assert_eq!(m.prompt_after(before, "hello"), Some("new"));
        for i in 0..100 {
            m.enqueue(i + 1, format!("s{i}"));
        }
        let b2 = m.seq;
        m.enqueue(101, "steer".into());
        assert_eq!(m.prompt_enqueued_after(b2, "steer", false), Some(101));
        assert_eq!(m.prompt_enqueued_after(b2, "s5", false), None);
        // Typed just as a turn began, the enqueue is recorded without its text.
        let b3 = m.seq;
        assert_eq!(m.blank_enqueues_after(b3).next(), None);
        m.enqueue(102, String::new());
        assert!(m.blank_enqueues_after(b3).eq([102]));
        assert_eq!(m.prompt_enqueued_after(b3, "late", false), None);
        // With images, the queued text carries the `[Image #n]` placeholders first.
        m.enqueue(103, "[Image #1] look".into());
        assert_eq!(m.prompt_enqueued_after(b3, "look", true), Some(103));
        assert_eq!(m.prompt_enqueued_after(b3, "look", false), None);
    }

    /// Marks fed from a transcript written as Claude Code records it.
    fn marks_from(lines: &[Value]) -> Marks {
        let dir = tempfile::tempdir().unwrap();
        let main = dir.path().join("s.jsonl");
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(&main, text).unwrap();
        let mut m = Marks::default();
        for e in crate::tail::Tailer::new(&main).poll() {
            match e {
                TxEvent::UserPrompt { uuid, text, images } => m.prompt(uuid, text, images),
                TxEvent::Enqueued { id, content } => m.enqueue(id, content),
                _ => {}
            }
        }
        m
    }

    fn image() -> Value {
        json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo="}})
    }

    fn parts(items: &[Option<&str>]) -> Vec<rpc::Part> {
        items
            .iter()
            .map(|p| match p {
                Some(t) => rpc::Part::Text(t.to_string()),
                None => rpc::Part::Image("/tmp/x.png".into()),
            })
            .collect()
    }

    #[test]
    fn interleaved_parts_confirm_by_text_and_image_count() {
        // Pasted in order, Claude Code records one text with the placeholders in place, then the
        // images (2.1.318).
        let m = marks_from(&[
            json!({"type": "user", "uuid": "u1", "imagePasteIds": [3, 5],
            "message": {"role": "user", "content": [
                {"type": "text", "text": "AAA [Image #3] BBB [Image #5] CCC"}, image(), image(),
            ]}}),
        ]);
        let typed = Typed::parts(&parts(&[
            Some("AAA "),
            None,
            Some(" BBB "),
            None,
            Some(" CCC"),
        ]));
        assert_eq!((typed.text.as_str(), typed.images), ("AAA  BBB  CCC", 2));
        assert_eq!(m.typed_after(0, &typed), Some("u1"));
        assert_eq!(m.typed_after(1, &typed), None, "only after the mark");
        // Another image count, or other text, is another prompt.
        let one = Typed::parts(&parts(&[Some("AAA "), None, Some(" BBB  CCC")]));
        assert_eq!(m.typed_after(0, &one), None, "the record has 2 images");
        let other = Typed::parts(&parts(&[Some("AAA "), None, Some(" BBB "), None]));
        assert_eq!(m.typed_after(0, &other), None);
        // The plugin reports the same text.
        assert!(typed.hook_matches("AAA [Image #3] BBB [Image #5] CCC"));
        assert!(!typed.hook_matches("AAA [Image #3] BBB"));
        // As the old form would look for it: not found (its text is not at the end alone).
        assert_eq!(
            m.typed_after(0, &Typed::plain("AAA  BBB  CCC".into(), 2)),
            None
        );
    }

    #[test]
    fn interleaved_parts_confirm_with_long_pastes_set_apart() {
        // An account that wraps long pastes in `<pasted_content>` sets them apart with blank
        // lines (seen after a leading image, 2.1.317): whitespace is not compared.
        let m = marks_from(&[json!({"type": "user", "uuid": "u1",
        "message": {"role": "user", "content": [
            {"type": "text", "text": "look[Image #1]\n\n<pasted_content id=\"1b44\">\nline1\nline2\n</pasted_content id=\"1b44\">\n[Image #2]"},
            image(), image(),
        ]}})]);
        let typed = Typed::parts(&parts(&[Some("look"), None, Some("line1\nline2"), None]));
        assert_eq!(m.typed_after(0, &typed), Some("u1"));
        // Images only.
        let m = marks_from(&[json!({"type": "user", "uuid": "u2",
            "message": {"role": "user", "content": [{"type": "text", "text": "[Image #7]"}, image()]}})]);
        let only = Typed::parts(&parts(&[None]));
        assert_eq!((only.text.as_str(), only.needle.as_str()), ("", "[Image #"));
        assert_eq!(m.typed_after(0, &only), Some("u2"));
    }

    #[test]
    fn a_restored_prompt_is_found_by_its_text() {
        let m = marks_from(&[
            json!({"type": "user", "uuid": "u1", "message": {"role": "user", "content": "first"}}),
            json!({"type": "user", "uuid": "u2", "message": {"role": "user", "content": "second\tone"}}),
        ]);
        assert_eq!(m.prompt_uuid("second one"), Some("u2"));
        assert_eq!(m.prompt_uuid("first"), Some("u1"));
        assert_eq!(m.prompt_uuid("third"), None);
    }

    #[test]
    fn a_tab_recorded_as_spaces_still_matches() {
        let m = marks_from(&[json!({"type": "user", "uuid": "u1",
            "message": {"role": "user", "content": "a    b    c"}})]);
        assert_eq!(
            m.typed_after(0, &Typed::plain("a\tb\tc".into(), 0)),
            Some("u1")
        );
        assert_eq!(m.typed_after(0, &Typed::plain("a b d".into(), 0)), None);
        assert!(Typed::plain("a\tb\tc".into(), 0).hook_matches("a    b    c"));
        let q = marks_from(&[
            json!({"type": "queue-operation", "operation": "enqueue", "content": "a    b"}),
        ]);
        assert_eq!(
            q.typed_enqueued_after(0, &Typed::plain("a\tb".into(), 0)),
            Some(1)
        );
    }

    #[test]
    fn interleaved_steer_confirms_by_its_enqueue() {
        // Busy, the queue holds the interleaved text with the placeholders.
        let m = marks_from(&[
            json!({"type": "queue-operation", "operation": "enqueue", "content": "see [Image #2] and [Image #4] now"}),
        ]);
        let typed = Typed::parts(&parts(&[
            Some("see "),
            None,
            Some(" and "),
            None,
            Some(" now"),
        ]));
        assert_eq!(m.typed_enqueued_after(0, &typed), Some(1));
        assert_eq!(m.typed_enqueued_after(1, &typed), None);
        // One placeholder short.
        let three = Typed::parts(&parts(&[
            Some("see "),
            None,
            Some(" and "),
            None,
            Some(" now"),
            None,
        ]));
        assert_eq!(m.typed_enqueued_after(0, &three), None);
        // A literal `[Image #9]` typed in the text is not one of the images.
        let m = marks_from(&[
            json!({"type": "queue-operation", "operation": "enqueue", "content": "a [Image #9] b[Image #3]"}),
        ]);
        let literal = Typed::parts(&parts(&[Some("a [Image #9] b"), None]));
        assert_eq!(m.typed_enqueued_after(0, &literal), Some(1));
        // The old form keeps its own rule: the text after the leading placeholders.
        let m = marks_from(&[
            json!({"type": "queue-operation", "operation": "enqueue", "content": "[Image #1] look"}),
        ]);
        assert_eq!(
            m.typed_enqueued_after(0, &Typed::plain("look".into(), 1)),
            Some(1)
        );
        assert_eq!(
            m.typed_enqueued_after(0, &Typed::plain("look".into(), 0)),
            None
        );
    }

    #[test]
    fn late_stop_after_abort_into_queue_does_not_close_queued_turn() {
        let (mut t, now) = (TurnTracker::new(), Instant::now());
        submit(&mut t, now, "pA", "first");
        submit(&mut t, now, "pA", "queued steer");
        // Abort ends turn A and opens a provisional turn for the queued steer.
        let out = t.abort_into_queue();
        assert_eq!(ends(&out).len(), 1);
        assert_eq!(ends(&out)[0]["prompt_id"], "pA");
        assert_eq!(ends(&out)[0]["aborted"], true);
        assert!(t.active());
        // A late/killed Stop for pA must be dropped rather than closing the queued turn.
        assert!(stop(&mut t, now, "pA", "late A").is_empty());
        assert!(t.active());
        // Turn B's own Stop closes the queued turn once.
        stop(&mut t, now, "pB", "STEER-TURN");
        let m = marker(&mut t, now, 12);
        let ended = ends(&m);
        assert_eq!(ended.len(), 1);
        assert_eq!(ended[0]["prompt_id"], "pB");
        assert_eq!(ended[0]["aborted"], false);
        assert_eq!(ended[0]["last_text"], "STEER-TURN");
        assert!(!t.active());
    }
}
