//! Connect state held by the Host (ADR-0011; with `HostConfig::track_connect`): every connection's ccrpc lines are
//! folded into a [`ConnState`] that all of the Host's remote clients share, and they send ccrpc commands through the
//! Host ([`ConnectHub::command`]), which gives them ids `h<n>` and hands back the response. The desktop app's window
//! keeps doing this in its own store (`web/src/features/connect`) and adopts the Host's connections (ADR-0012).

pub mod state;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use codeck_core::model::{AppError, ErrorCode};
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};
use tokio::sync::oneshot;

pub use self::state::ConnState;
use crate::Host;
use crate::ccrpc::relay::{self, Out, Sink};
use crate::commands::{CmdResult, internal};
use crate::events::{EventSink, HostEvent};

/// Writes one command line to a connection's ccrpc (`App::send`); a fake in tests.
pub type Writer = Arc<dyn Fn(&str, &str) -> relay::R<()> + Send + Sync>;

/// How long a client's command may wait for ccrpc's response (its longest command waits 120 s).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(150);
/// A connection's state goes out at most this often (the last change always does).
const THROTTLE: Duration = Duration::from_millis(100);
/// How long a new attach waits for the ended connections of its Holder to go (ccrpc ends by itself once its
/// Session did; one disconnected detaches once its stdin closes, and gets SIGTERM after five seconds).
const ENDED_CONN_WAIT: Duration = Duration::from_secs(10);
/// What the Host sends after a turn cut off mid-response ([`Entry::resume_cut_turn`]).
const CONTINUE: &str = "continue";

pub struct ConnectHub {
    inner: Arc<Mutex<Inner>>,
    coalescer_cv: Arc<Condvar>,
    gone_cv: Condvar,
    coalescer: Mutex<Option<JoinHandle<()>>>,
    events: EventSink,
    writer: Writer,
    throttle: Duration,
    seq: AtomicU64,
    /// One `connect_shared` at a time: two clients connecting to one Holder get one connection.
    shared: tokio::sync::Mutex<()>,
    /// The latest `ccrpc ls --json --watch` list, or why there is none.
    ls: Mutex<Result<String, Option<String>>>,
    /// Who owns the one `ccrpc ls --json --watch`. Also held while a watch is started or stopped, so a keep loop
    /// that was just ended cannot start one afterwards.
    keep: Mutex<Keep>,
    stopped: AtomicBool,
    /// Who wants a connection's event lines as they come (`observe`), by connection id.
    observers: Mutex<Vec<(String, std::sync::mpsc::Sender<Value>)>>,
    /// 「设置 › 通用 › 断线自动继续」 (the Host sets it from its settings).
    auto_continue: AtomicBool,
}

#[derive(Default)]
struct Keep {
    /// Of the latest keep loop; a loop runs while its own is the latest and `on`.
    generation: u64,
    on: bool,
    /// The front end wants the watch: what comes back when the keep loop ends.
    wanted: bool,
}

#[derive(Default)]
struct Inner {
    conns: HashMap<String, Entry>,
    /// Commands the Host sent (id `h<n>`) whose response has not come yet.
    pending: HashMap<String, Pending>,
    /// Connections whose ccrpc exited: lines or a registration coming late do not bring them back.
    gone: HashSet<String>,
    /// Set by `stop()` to terminate the persistent coalescer thread.
    stopped: bool,
    /// The earliest deadline the coalescer thread is currently parked on, if any.
    next_wake: Option<Instant>,
}

/// Serializes event emission for a single connection outside `hub.inner`, preserving strict
/// commit order (`ConnectState` snapshots never overtake each other, and `ConnectState` precedes
/// `ConnectRemoved` and `CcrpcExit` on exit).
///
/// Lock order: `hub.inner` -> `pending`, and `sending` -> `pending`. Never lock `hub.inner` while
/// holding `sending` or `pending`, and never invoke `EventSink` while holding `hub.inner` or `pending`.
struct ConnEmitter {
    pending: Mutex<VecDeque<HostEvent>>,
    sending: Mutex<()>,
}

impl ConnEmitter {
    fn new() -> Self {
        Self {
            pending: Mutex::default(),
            sending: Mutex::new(()),
        }
    }

    fn push(&self, event: HostEvent) {
        self.pending.lock().push_back(event);
    }

    fn push_two(&self, first: HostEvent, second: HostEvent) {
        let mut q = self.pending.lock();
        q.push_back(first);
        q.push_back(second);
    }

    fn flush(&self, events: &EventSink) {
        let _guard = self.sending.lock();
        loop {
            let next = self.pending.lock().pop_front();
            let Some(ev) = next else {
                break;
            };
            (events)(ev);
        }
    }
}

enum ChangeAction {
    None,
    Flush(Arc<ConnEmitter>),
    NotifyCoalescer,
}

enum ExitEmit {
    Emitter(Arc<ConnEmitter>),
    Direct(HostEvent, HostEvent),
}

#[derive(Debug, Clone, PartialEq)]
enum Continued {
    /// Sent, awaiting ccrpc's response: any turn ending meanwhile may be the one it started.
    Sending { cut: Value },
    /// The `prompt_id` of the turn it started (null when that turn ended without one).
    Turn(Value),
    /// ccrpc answered without a `prompt_id` (queued, or the hook arrived late): the first turn
    /// ending after the cut-off one is taken as the one it started.
    Unbound { cut: Value },
}

struct Entry {
    state: ConnState,
    last_emit: Option<Instant>,
    /// When the next throttled emit is due, if one is scheduled.
    due: Option<Instant>,
    /// The turn the Host's own `continue` started.
    continued: Option<Continued>,
    /// Per-connection off-lock ordered emitter.
    emitter: Arc<ConnEmitter>,
}

impl Entry {
    fn new(conn: &str) -> Self {
        Entry {
            state: ConnState::new(conn, None),
            last_emit: None,
            due: None,
            continued: None,
            emitter: Arc::new(ConnEmitter::new()),
        }
    }

    /// Binds an unbound `continue` to the first turn that ends after the cut-off one.
    fn bind_continued(&mut self, prompt_id: &Value) {
        if let Some(Continued::Unbound { cut }) = &self.continued
            && prompt_id != cut
        {
            self.continued = Some(Continued::Turn(prompt_id.clone()));
        }
    }

    /// The Session settled after a turn cut off mid-response (`API Error: Connection lost mid-response…`; claude retries
    /// no request that had begun to answer, unlike the other API errors): the Host continues it, once. Not when the
    /// turn cut off is the one its own `continue` started, or may be (that prompt not answered yet or unbound).
    fn resume_cut_turn(&mut self) -> bool {
        let Some(t) = &self.state.last_turn else {
            return false;
        };
        let cut = t["aborted"] != true
            && t["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("mid-response"));
        let ours = match &self.continued {
            None => false,
            Some(Continued::Sending { .. } | Continued::Unbound { .. }) => true,
            Some(Continued::Turn(p)) => t["prompt_id"] == *p,
        };
        if !cut || ours || self.state.disconnected {
            return false;
        }
        self.continued = Some(Continued::Sending {
            cut: t["prompt_id"].clone(),
        });
        true
    }
}

struct Pending {
    conn: String,
    command: String,
    waiter: Option<oneshot::Sender<Value>>,
}

fn exited_response(command: &str) -> Value {
    json!({
        "type": "response",
        "command": command,
        "success": false,
        "error": { "code": "exited", "message": "ccrpc 已退出" },
    })
}

impl ConnectHub {
    pub fn new(events: EventSink, writer: Writer) -> Arc<Self> {
        Self::with_throttle(events, writer, THROTTLE)
    }

    fn with_throttle(events: EventSink, writer: Writer, throttle: Duration) -> Arc<Self> {
        let inner = Arc::new(Mutex::new(Inner::default()));
        let coalescer_cv = Arc::new(Condvar::new());
        let handle = {
            let inner = inner.clone();
            let cv = coalescer_cv.clone();
            let events = events.clone();
            std::thread::Builder::new()
                .name("connect-hub-coalescer".into())
                .spawn(move || run_coalescer(inner, cv, events))
                .expect("spawn connect-hub coalescer")
        };
        Arc::new(ConnectHub {
            inner,
            coalescer_cv,
            gone_cv: Condvar::new(),
            coalescer: Mutex::new(Some(handle)),
            events,
            writer,
            throttle,
            seq: AtomicU64::new(0),
            shared: tokio::sync::Mutex::new(()),
            ls: Mutex::new(Err(None)),
            keep: Mutex::default(),
            stopped: AtomicBool::new(false),
            observers: Mutex::default(),
            auto_continue: AtomicBool::new(true),
        })
    }

    fn next_id(&self) -> String {
        format!("h{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// The sink for connections' ccrpc: lines and exits are folded here, then go to `events` as before, except
    /// the responses to the Host's own commands.
    pub fn sink(self: &Arc<Self>) -> Sink {
        let hub = self.clone();
        Arc::new(move |o| match o {
            Out::Line { conn, line } => {
                if hub.on_line(&conn, &line) {
                    (hub.events)(HostEvent::CcrpcLine { conn, line });
                }
            }
            Out::Exit(e) => {
                hub.on_exit(&e.conn, e.code, e.stderr.clone());
                (hub.events)(HostEvent::CcrpcExit {
                    conn: e.conn,
                    code: e.code,
                    stderr: e.stderr,
                });
            }
        })
    }

    /// A connection was just started (`holder_id` for `attach`): its state, before its first line.
    pub fn register(self: &Arc<Self>, conn: &str, holder_id: Option<String>) {
        let action = {
            let mut inner = self.inner.lock();
            if inner.gone.contains(conn) {
                return;
            }
            let e = inner
                .conns
                .entry(conn.to_string())
                .or_insert_with(|| Entry::new(conn));
            if e.state.holder_id.is_none() {
                e.state.holder_id = holder_id;
            }
            self.changed(&mut inner, conn)
        };
        self.finish_change(action);
    }

    /// A client is disconnecting the connection: its coming exit is deliberate.
    pub fn mark_disconnected(self: &Arc<Self>, conn: &str) {
        let action = {
            let mut inner = self.inner.lock();
            let Some(e) = inner.conns.get_mut(conn) else {
                return;
            };
            e.state.disconnected = true;
            self.changed(&mut inner, conn)
        };
        self.finish_change(action);
    }

    /// False when the line is the Host's own (the response to a command it sent and still waits for): not
    /// relayed.
    fn on_line(self: &Arc<Self>, conn: &str, line: &str) -> bool {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return true;
        };
        if v["type"] == "response" {
            return !v["id"]
                .as_str()
                .is_some_and(|id| self.on_response(id, v.clone()));
        }
        let (resume, action) = {
            let mut inner = self.inner.lock();
            if inner.gone.contains(conn) {
                return true;
            }
            let e = inner
                .conns
                .entry(conn.to_string())
                .or_insert_with(|| Entry::new(conn));
            let changed = e.state.apply(&v);
            if v["type"] == "turn_end" {
                e.bind_continued(&v["prompt_id"]);
            }
            let resume = v["type"] == "settled"
                && !self.stopped()
                && self.auto_continue.load(Ordering::Relaxed)
                && e.resume_cut_turn();
            let action = if changed {
                self.changed(&mut inner, conn)
            } else {
                ChangeAction::None
            };
            (resume, action)
        };
        self.finish_change(action);
        self.observers
            .lock()
            .retain(|(c, tx)| c != conn || tx.send(v.clone()).is_ok());
        if resume {
            self.send_continue(conn);
        }
        // A failed Fork, or a `new` that never got a Session: ccrpc closes the Pane and exits, and the window that
        // did not start it has nothing to show.
        if (v["type"] == "fork" && !v["error"].is_null()) || v["type"] == "start_failed" {
            (self.events)(HostEvent::CcrpcClosing {
                conn: conn.to_string(),
            });
        }
        true
    }

    /// 「断线自动继续」 on or off.
    pub(crate) fn set_auto_continue(&self, on: bool) {
        self.auto_continue.store(on, Ordering::Relaxed);
    }

    /// Sends the Host's own `continue` to `conn` and keeps the turn it started. One that did not go (the Session got busy
    /// meanwhile, or the input box held a draft) leaves the next cut-off turn to be continued again.
    fn send_continue(self: &Arc<Self>, conn: &str) {
        let (hub, conn) = (self.clone(), conn.to_string());
        std::thread::spawn(move || {
            enum Outcome {
                Turn(String),
                Unbound,
                Failed,
            }
            let prompt = json!({ "type": "prompt", "text": CONTINUE, "keep_draft": true });
            let r = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .map_err(internal)
                .and_then(|rt| rt.block_on(hub.command(&conn, prompt)));
            let outcome = match &r {
                Ok(r) if r["success"] == true => {
                    match r["data"]["prompt_id"].as_str().filter(|s| !s.is_empty()) {
                        Some(id) => Outcome::Turn(id.to_string()),
                        None => Outcome::Unbound,
                    }
                }
                Ok(r) => {
                    tracing::warn!("{conn}: auto-continue not sent: {}", r["error"]);
                    Outcome::Failed
                }
                Err(e) => {
                    tracing::warn!("{conn}: auto-continue not sent: {}", e.message);
                    Outcome::Failed
                }
            };
            if let Some(e) = hub.inner.lock().conns.get_mut(&conn) {
                match outcome {
                    Outcome::Turn(id) => e.continued = Some(Continued::Turn(id.into())),
                    Outcome::Unbound => {
                        if let Some(Continued::Sending { cut }) = &e.continued {
                            e.continued = Some(Continued::Unbound { cut: cut.clone() });
                        }
                    }
                    Outcome::Failed => e.continued = None,
                }
            }
        });
    }

    /// The response to a command the Host sent (`id` pending): handled here, true. Otherwise false.
    fn on_response(self: &Arc<Self>, id: &str, r: Value) -> bool {
        let Some(p) = self.inner.lock().pending.remove(id) else {
            return false;
        };
        // On the connection's reader thread, so before its exit event: the Session is being quit on purpose.
        if p.waiter.is_some() && p.command == "exit" && r["success"] == true {
            (self.events)(HostEvent::CcrpcClosing { conn: p.conn });
        }
        if let Some(w) = p.waiter {
            let _ = w.send(r);
        }
        true
    }

    fn on_exit(&self, conn: &str, code: Option<i32>, stderr: String) {
        let (waiting, emit) = {
            let mut inner = self.inner.lock();
            inner.gone.insert(conn.to_string());
            let ids: Vec<String> = inner
                .pending
                .iter()
                .filter(|(_, p)| p.conn == conn)
                .map(|(id, _)| id.clone())
                .collect();
            let waiting: Vec<Pending> = ids
                .iter()
                .filter_map(|id| inner.pending.remove(id))
                .collect();
            // Exited before its first line or its registration (e.g. `attach` refused, only stderr): still said,
            // so a client learns why.
            let (emitter, mut state) = match inner.conns.remove(conn) {
                Some(e) => (Some(e.emitter), e.state),
                None => (None, ConnState::new(conn, None)),
            };
            state.proc_exit(code, stderr);
            let final_state = HostEvent::ConnectState(Box::new(state));
            let removed = HostEvent::ConnectRemoved {
                conn: conn.to_string(),
            };
            let emit = match emitter {
                Some(em) => {
                    em.push_two(final_state, removed);
                    ExitEmit::Emitter(em)
                }
                None => ExitEmit::Direct(final_state, removed),
            };
            (waiting, emit)
        };
        self.gone_cv.notify_all();
        match emit {
            ExitEmit::Emitter(em) => em.flush(&self.events),
            ExitEmit::Direct(s, r) => {
                (self.events)(s);
                (self.events)(r);
            }
        }
        for p in waiting {
            if let Some(w) = p.waiter {
                let _ = w.send(exited_response(&p.command));
            }
        }
    }

    /// The connection's state changed: queue an immediate off-lock emit, or schedule a trailing
    /// emit on the persistent coalescer thread.
    fn changed(&self, inner: &mut Inner, conn: &str) -> ChangeAction {
        let Some(e) = inner.conns.get_mut(conn) else {
            return ChangeAction::None;
        };
        if e.due.is_some() {
            return ChangeAction::None;
        }
        let now = Instant::now();
        let since = e.last_emit.map(|t| now.saturating_duration_since(t));
        match since {
            Some(since) if since < self.throttle => {
                let deadline = now + (self.throttle - since);
                e.due = Some(deadline);
                if inner.next_wake.is_none_or(|w| deadline < w) {
                    ChangeAction::NotifyCoalescer
                } else {
                    ChangeAction::None
                }
            }
            _ => {
                e.last_emit = Some(now);
                e.emitter
                    .push(HostEvent::ConnectState(Box::new(e.state.clone())));
                ChangeAction::Flush(e.emitter.clone())
            }
        }
    }

    /// Executes the off-lock follow-up returned by [`Self::changed`] after releasing `hub.inner`.
    fn finish_change(&self, action: ChangeAction) {
        match action {
            ChangeAction::None => {}
            ChangeAction::Flush(emitter) => emitter.flush(&self.events),
            ChangeAction::NotifyCoalescer => {
                self.coalescer_cv.notify_one();
            }
        }
    }

    /// Every connection's state, by connection id.
    pub fn states(&self) -> Vec<ConnState> {
        let mut v: Vec<_> = self
            .inner
            .lock()
            .conns
            .values()
            .map(|e| e.state.clone())
            .collect();
        v.sort_by(|a, b| a.conn.cmp(&b.conn));
        v
    }

    /// Every event line of `conn` from now on (not the responses), until the receiver is dropped.
    pub(crate) fn observe(&self, conn: &str) -> std::sync::mpsc::Receiver<Value> {
        let (tx, rx) = std::sync::mpsc::channel();
        self.observers.lock().push((conn.to_string(), tx));
        rx
    }

    /// The newest connection to `holder_id` whose Session is still running and which no one is disconnecting.
    pub(crate) fn live_conn_for(&self, holder_id: &str) -> Option<String> {
        // `c<n>`, numbered as started.
        let seq = |conn: &str| conn[1..].parse::<u64>().unwrap_or(0);
        self.inner
            .lock()
            .conns
            .values()
            .map(|e| &e.state)
            .filter(|s| s.holder_id.as_deref() == Some(holder_id))
            .filter(|s| s.proc_exit.is_none() && !s.session_exited && !s.disconnected)
            .max_by_key(|s| seq(&s.conn))
            .map(|s| s.conn.clone())
    }

    /// The connections to `holder_id` whose Session ended: their ccrpc ends by itself, so they go within a moment.
    fn ended_conns_for(&self, holder_id: &str) -> Vec<String> {
        self.conns_for(holder_id, |s| s.session_exited && !s.disconnected)
    }

    /// The connections to `holder_id` being disconnected: their ccrpc is still attached for a moment.
    fn disconnecting_conns_for(&self, holder_id: &str) -> Vec<String> {
        self.conns_for(holder_id, |s| s.disconnected)
    }

    fn conns_for(&self, holder_id: &str, which: impl Fn(&ConnState) -> bool) -> Vec<String> {
        self.inner
            .lock()
            .conns
            .values()
            .map(|e| &e.state)
            .filter(|s| s.holder_id.as_deref() == Some(holder_id) && which(s))
            .map(|s| s.conn.clone())
            .collect()
    }

    /// Blocks until the ccrpc of each of `conns` has exited, at most `timeout`.
    fn wait_gone(&self, conns: &[String], timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut inner = self.inner.lock();
        while conns.iter().any(|c| inner.conns.contains_key(c)) {
            if self.gone_cv.wait_until(&mut inner, deadline).timed_out() {
                break;
            }
        }
    }

    /// Sends `command` (an object with `type`) to the connection's ccrpc with an id of the Host's and returns
    /// ccrpc's response as it is; one that exits meanwhile answers `exited`.
    pub async fn command(&self, conn: &str, command: Value) -> CmdResult<Value> {
        let Value::Object(mut obj) = command else {
            return Err(relay::invalid("命令须是 JSON 对象"));
        };
        let Some(kind) = obj.get("type").and_then(Value::as_str).map(str::to_string) else {
            return Err(relay::invalid("命令缺少 type"));
        };
        let id = self.next_id();
        obj.insert("id".into(), id.clone().into());
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = self.inner.lock();
            if !inner.conns.contains_key(conn) {
                return Err(relay::invalid("没有这个连接，或 ccrpc 已退出"));
            }
            inner.pending.insert(
                id.clone(),
                Pending {
                    conn: conn.to_string(),
                    command: kind.clone(),
                    waiter: Some(tx),
                },
            );
        }
        let (writer, c, line) = (
            self.writer.clone(),
            conn.to_string(),
            Value::Object(obj).to_string(),
        );
        let wrote = tokio::task::spawn_blocking(move || writer(&c, &line))
            .await
            .map_err(internal)
            .and_then(|r| r);
        if let Err(e) = wrote {
            self.inner.lock().pending.remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(COMMAND_TIMEOUT, rx).await {
            Ok(Ok(r)) => Ok(r),
            Ok(Err(_)) => Ok(exited_response(&kind)),
            Err(_) => {
                self.inner.lock().pending.remove(&id);
                Err(relay::io(format!(
                    "ccrpc 没有在 {} 秒内回应 {kind}",
                    COMMAND_TIMEOUT.as_secs()
                )))
            }
        }
    }

    /// `ccrpc ls --json --watch` printed a list, or ended (why).
    pub fn set_ls(&self, ls: Result<String, String>) {
        *self.ls.lock() = ls.map_err(Some);
    }

    fn ls_entries(&self) -> CmdResult<Vec<Value>> {
        match &*self.ls.lock() {
            Ok(ls) => serde_json::from_str(ls)
                .map_err(|e| relay::failed(format!("ccrpc ls 的输出读不出：{e}"))),
            Err(Some(why)) => Err(relay::failed(format!("ccrpc 不可用：{why}"))),
            Err(None) => Err(relay::invalid("还没有拿到 ccrpc ls 的列表")),
        }
    }

    /// A new keep loop takes over the watch; returns its generation.
    pub(crate) fn begin_keep(&self) -> u64 {
        let mut keep = self.keep.lock();
        keep.generation += 1;
        keep.on = true;
        keep.generation
    }

    fn is_current(&self, keep: &Keep, generation: u64) -> bool {
        keep.on && keep.generation == generation && !self.stopped()
    }

    /// The keep loop `generation` is still the one that should run.
    pub(crate) fn keep_current(&self, generation: u64) -> bool {
        self.is_current(&self.keep.lock(), generation)
    }

    /// Runs `start` unless the keep loop `generation` was ended meanwhile.
    pub(crate) fn start_if_current(
        &self,
        generation: u64,
        start: impl FnOnce() -> relay::R<()>,
    ) -> relay::R<()> {
        let keep = self.keep.lock();
        if self.is_current(&keep, generation) {
            start()?;
        }
        Ok(())
    }

    /// The front end asks for the watch (`on`) or not. Without a keep loop `run` does that; with one its watch stays
    /// (a second one would stop it), and this returns the list to send the front end at once, if there is one yet.
    pub(crate) fn front_end_watch(
        &self,
        on: bool,
        run: impl FnOnce() -> relay::R<()>,
    ) -> relay::R<Option<String>> {
        let mut keep = self.keep.lock();
        keep.wanted = on;
        if !keep.on || self.stopped() {
            run()?;
            return Ok(None);
        }
        if !on {
            return Ok(None);
        }
        match &*self.ls.lock() {
            Ok(ls) => Ok(Some(ls.clone())),
            Err(Some(why)) => Err(relay::failed(format!("ccrpc 不可用：{why}"))),
            Err(None) => Ok(None),
        }
    }

    /// Ends the keep loop: `stop_watch` stops its watch, then `resume` runs if the front end still wants one. The
    /// cached list goes with it: nothing would keep it up to date.
    pub(crate) fn end_keep(&self, stop_watch: impl FnOnce(), resume: impl FnOnce()) {
        let mut keep = self.keep.lock();
        keep.on = false;
        keep.generation += 1;
        stop_watch();
        *self.ls.lock() = Err(None);
        if keep.wanted {
            resume();
        }
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        {
            let mut inner = self.inner.lock();
            inner.stopped = true;
        }
        self.coalescer_cv.notify_one();
        if let Some(handle) = self.coalescer.lock().take() {
            let _ = handle.join();
        }
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }
}

impl Drop for ConnectHub {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Persistent background thread per `ConnectHub`: sleeps until the earliest scheduled connection
/// deadline, snapshots one due connection under `inner`, releases `inner`, and flushes its
/// per-connection ordered emitter outside the lock.
fn run_coalescer(inner: Arc<Mutex<Inner>>, cv: Arc<Condvar>, events: EventSink) {
    loop {
        let emitter = {
            let mut guard = inner.lock();
            loop {
                if guard.stopped {
                    return;
                }
                let now = Instant::now();
                let earliest = guard
                    .conns
                    .iter()
                    .filter_map(|(conn, e)| e.due.map(|d| (conn, d)))
                    .min_by_key(|&(_, d)| d)
                    .map(|(conn, d)| (conn.clone(), d));
                match earliest {
                    Some((conn, deadline)) if deadline <= now => {
                        guard.next_wake = None;
                        if let Some(e) = guard.conns.get_mut(&conn) {
                            e.due = None;
                            e.last_emit = Some(now);
                            e.emitter
                                .push(HostEvent::ConnectState(Box::new(e.state.clone())));
                            break e.emitter.clone();
                        }
                    }
                    Some((_, deadline)) => {
                        guard.next_wake = Some(deadline);
                        cv.wait_until(&mut guard, deadline);
                        guard.next_wake = None;
                    }
                    None => {
                        guard.next_wake = None;
                        cv.wait(&mut guard);
                    }
                }
            }
        };
        emitter.flush(&events);
    }
}

/// The Connect methods only remote clients call (`remote`, outside the method table, so the desktop app's commands
/// and bindings stay as they are). `None`: not one of them.
pub(crate) async fn dispatch(host: &Host, method: &str, args: Value) -> Option<CmdResult<Value>> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Shared {
        holder_id: String,
    }
    #[derive(serde::Deserialize)]
    struct Command {
        conn: String,
        command: Value,
    }
    if !matches!(
        method,
        "connect_states" | "ccrpc_ls" | "connect_shared" | "connect_command"
    ) {
        return None;
    }
    let Some(hub) = host.connect.clone() else {
        return Some(Err(AppError {
            code: ErrorCode::InvalidQuery,
            message: "这个 Host 不提供 Connect 状态".into(),
        }));
    };
    let parse = |e: serde_json::Error| AppError {
        code: ErrorCode::InvalidQuery,
        message: format!("参数不对：{e}"),
    };
    Some(match method {
        "connect_states" => serde_json::to_value(hub.states()).map_err(internal),
        "ccrpc_ls" => hub.ls_entries().map(Value::from),
        "connect_shared" => match serde_json::from_value::<Shared>(args) {
            Ok(a) => host
                .connect_shared(&hub, a.holder_id)
                .await
                .map(Value::from),
            Err(e) => Err(parse(e)),
        },
        _ => match serde_json::from_value::<Command>(args) {
            Ok(a) => hub.command(&a.conn, a.command).await,
            Err(e) => Err(parse(e)),
        },
    })
}

impl Host {
    /// The Host's connection to `holder_id`: the live one it has, or a new one.
    pub(crate) async fn connect_shared(
        &self,
        hub: &Arc<ConnectHub>,
        holder_id: String,
    ) -> CmdResult<String> {
        let _one = hub.shared.lock().await;
        if let Some(conn) = hub.live_conn_for(&holder_id) {
            return Ok(conn);
        }
        // claude was started again in this Pane, or the last connection is being disconnected: a ccrpc still attached
        // must go first, a second attach is refused. An ended Session's ccrpc ends by itself; one that has not yet is
        // disconnected, so that it gets SIGTERM should it linger.
        let ended = hub.ended_conns_for(&holder_id);
        for conn in &ended {
            // Replaced, which a client's window must not take for a failure.
            (self.events)(HostEvent::CcrpcClosing { conn: conn.clone() });
            // An error here means it already exited.
            let _ = self.ccrpc_disconnect(conn.clone()).await;
        }
        let mut going = ended;
        going.extend(hub.disconnecting_conns_for(&holder_id));
        if !going.is_empty() {
            let hub = hub.clone();
            tokio::task::spawn_blocking(move || hub.wait_gone(&going, ENDED_CONN_WAIT))
                .await
                .map_err(internal)?;
        }
        self.attach(holder_id).await
    }

    /// The Host's connections as it folds them, as JSON: what a window that lost its own state starts from.
    pub async fn connect_snapshot(&self) -> CmdResult<String> {
        let states = self
            .connect
            .as_ref()
            .map(|hub| hub.states())
            .unwrap_or_default();
        serde_json::to_string(&states).map_err(internal)
    }

    /// One call from a client on the LAN (`remote` methods only). The desktop's front end learns from these about
    /// connections it did not start itself; its own calls never come through here.
    pub async fn remote_call(&self, method: &str, args: Value) -> CmdResult<Value> {
        // Only for LAN clients: the desktop's window has a watch of its own (`haa_watch`).
        if method == "haa_workers" {
            return Ok(self.haa_lan.list().into());
        }
        if method == "ccrpc_disconnect"
            && let Some(conn) = args["conn"].as_str()
        {
            (self.events)(HostEvent::CcrpcClosing {
                conn: conn.to_string(),
            });
        }
        let holder_id = (method == "connect_shared")
            .then(|| args["holderId"].as_str().map(str::to_string))
            .flatten();
        let out = crate::dispatch(self, method, args, true).await;
        if matches!(
            method,
            "ccrpc_new" | "ccrpc_resume" | "ccrpc_fork" | "connect_shared"
        ) && let Ok(Value::String(conn)) = &out
        {
            (self.events)(HostEvent::CcrpcRemoteConn {
                conn: conn.clone(),
                holder_id,
            });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use super::*;

    struct Fixture {
        hub: Arc<ConnectHub>,
        sink: Sink,
        events: mpsc::Receiver<HostEvent>,
        written: mpsc::Receiver<(String, Value)>,
    }

    fn fixture() -> Fixture {
        let (etx, events) = mpsc::channel();
        let etx = Mutex::new(etx);
        let (wtx, written) = mpsc::channel();
        let wtx = Mutex::new(wtx);
        let hub = ConnectHub::with_throttle(
            Arc::new(move |e| {
                let _ = etx.lock().send(e);
            }),
            Arc::new(move |conn, line| {
                let _ = wtx
                    .lock()
                    .send((conn.to_string(), serde_json::from_str(line).unwrap()));
                Ok(())
            }),
            Duration::ZERO,
        );
        let sink = hub.sink();
        Fixture {
            hub,
            sink,
            events,
            written,
        }
    }

    impl Fixture {
        fn line(&self, v: Value) {
            (self.sink)(Out::Line {
                conn: "c1".into(),
                line: v.to_string(),
            });
        }

        fn drain(&self) -> Vec<HostEvent> {
            self.events.try_iter().collect()
        }

        fn wrote(&self) -> (String, Value) {
            self.written.recv_timeout(Duration::from_secs(5)).unwrap()
        }

        fn last_state(&self) -> ConnState {
            self.drain()
                .into_iter()
                .filter_map(|e| match e {
                    HostEvent::ConnectState(s) => Some(*s),
                    _ => None,
                })
                .next_back()
                .expect("a ConnectState event")
        }
    }

    #[test]
    fn folds_a_turn_from_ccrpcs_events() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        assert_eq!(f.last_state().holder_id.as_deref(), Some("H1"));

        f.line(json!({
            "type": "ready", "protocol": 6, "holder_id": "H1", "session_id": "s1", "cwd": "/w", "claude_version": "2.1",
            "state": "idle", "waiting": null, "requests": [], "size": [80, 24], "queue": [],
            "tasks": [{ "id": "b1", "kind": "shell", "tool_use_id": null, "description": "sleep", "command": "sleep 9", "status": "running", "idle": false }],
            "warnings": [],
        }));
        let s = f.last_state();
        assert!(s.ready);
        assert_eq!(s.session_id.as_deref(), Some("s1"));
        assert_eq!(s.tasks[0]["id"], "b1");
        assert!(s.notices.is_empty());

        f.line(json!({ "type": "state", "state": "busy", "waiting": null }));
        assert_eq!(f.last_state().state, "busy");
        f.line(json!({ "type": "permission_request", "request_id": "t1", "tool_use_id": "t1", "tool_name": "Bash", "input": {}, "agent_id": null, "options": null, "layout_source": null }));
        f.line(json!({ "type": "state", "state": "waiting", "waiting": { "kind": "permission", "waiting_for": "permission prompt" } }));
        let s = f.last_state();
        assert_eq!(s.state, "waiting");
        assert_eq!(s.requests.len(), 1);
        // The request lives until ccrpc ends it, whatever the state does.
        f.line(json!({ "type": "state", "state": "busy", "waiting": null }));
        assert_eq!(f.last_state().requests.len(), 1);
        f.line(json!({ "type": "request_end", "request_id": "t1" }));
        assert!(f.last_state().requests.is_empty());
        f.line(json!({ "type": "tasks", "tasks": [] }));
        assert!(f.last_state().tasks.is_empty());
        // Other lines are relayed as before.
        f.line(json!({ "type": "workflow", "note": "hi" }));
        assert!(
            f.drain()
                .iter()
                .any(|e| matches!(e, HostEvent::CcrpcLine { line, .. } if line.contains("\"hi\"")))
        );
        f.line(json!({ "type": "turn_end", "prompt_id": "p", "aborted": false }));
        let s = f.last_state();
        assert_eq!(s.last_turn.unwrap()["prompt_id"], "p");
        // The Host sends nothing of its own.
        assert!(f.written.try_recv().is_err());
        // A response to someone else's id (the desktop app's `g<n>`) is relayed.
        f.line(json!({ "type": "response", "id": "g1", "command": "abort", "success": true }));
        assert!(
            f.drain()
                .iter()
                .any(|e| matches!(e, HostEvent::CcrpcLine { .. }))
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_command_gets_its_response_and_an_exit_answers_the_rest() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        f.line(json!({ "type": "permission_request", "request_id": "t1", "tool_name": "Bash", "input": {}, "agent_id": "a1", "options": null, "layout_source": null }));
        assert_eq!(f.last_state().requests.len(), 1);

        let hub = f.hub.clone();
        let call = tokio::spawn(async move {
            hub.command(
                "c1",
                json!({ "type": "answer_permission", "request_id": "t1", "decision": "allow" }),
            )
            .await
        });
        // Blocks one worker of the multi-threaded runtime; the command runs on another.
        let (_, cmd) = f.wrote();
        assert_eq!(cmd["type"], "answer_permission");
        assert_eq!(cmd["decision"], "allow");
        let id = cmd["id"].as_str().unwrap();
        assert!(id.starts_with('h'));
        let resp = json!({ "type": "response", "id": id, "command": "answer_permission", "success": true });
        (f.sink)(Out::Line {
            conn: "c1".into(),
            line: resp.to_string(),
        });
        assert_eq!(call.await.unwrap().unwrap(), resp);
        // The card stays until ccrpc ends the request.
        assert_eq!(f.hub.states()[0].requests.len(), 1);

        // Unknown connection.
        assert!(
            f.hub
                .command("c9", json!({ "type": "abort" }))
                .await
                .is_err()
        );

        // A command still waiting when ccrpc exits.
        let hub = f.hub.clone();
        let call = tokio::spawn(async move { hub.command("c1", json!({ "type": "abort" })).await });
        let deadline = Instant::now() + Duration::from_secs(5);
        while f.hub.inner.lock().pending.is_empty() {
            assert!(Instant::now() < deadline);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        (f.sink)(Out::Exit(relay::ExitEvent {
            conn: "c1".into(),
            code: Some(1),
            stderr: "boom".into(),
        }));
        let r = call.await.unwrap().unwrap();
        assert_eq!(r["success"], false);
        assert_eq!(r["error"]["code"], "exited");
        let events = f.drain();
        let names: Vec<_> = events.iter().map(HostEvent::name).collect();
        let n = names.len();
        assert_eq!(
            names[n - 3..],
            [
                "connect-state-event",
                "connect-removed-event",
                "ccrpc-exit-event"
            ]
        );
        assert_eq!(events[n - 3].payload()["procExit"]["stderr"], "boom");
        assert_eq!(events[n - 2].payload(), json!({ "conn": "c1" }));
        assert!(f.hub.states().is_empty());
        // Late lines do not bring it back.
        f.line(json!({ "type": "state", "state": "idle" }));
        f.hub.register("c1", None);
        assert!(f.hub.states().is_empty());
    }

    #[test]
    fn throttles_a_connections_state_and_sends_the_last() {
        let (etx, events) = mpsc::channel();
        let etx = Mutex::new(etx);
        let hub = ConnectHub::with_throttle(
            Arc::new(move |e| {
                let _ = etx.lock().send(e);
            }),
            Arc::new(|_, _| Ok(())),
            Duration::from_millis(100),
        );
        let sink = hub.sink();
        for s in ["busy", "idle", "busy", "idle"] {
            sink(Out::Line {
                conn: "c1".into(),
                line: json!({ "type": "state", "state": s }).to_string(),
            });
        }
        let mut states = Vec::new();
        while let Ok(e) = events.recv_timeout(Duration::from_millis(400)) {
            if let HostEvent::ConnectState(s) = e {
                states.push(s.state);
            }
        }
        // The first at once, the rest as one once the throttle allows: the last.
        assert_eq!(states, ["busy", "idle"]);
    }

    #[test]
    fn an_exit_before_any_line_or_registration_is_still_said() {
        let f = fixture();
        (f.sink)(Out::Exit(relay::ExitEvent {
            conn: "c3".into(),
            code: Some(2),
            stderr: "ccrpc: 找不到 Holder".into(),
        }));
        let events = f.drain();
        let names: Vec<_> = events.iter().map(HostEvent::name).collect();
        assert_eq!(
            names,
            [
                "connect-state-event",
                "connect-removed-event",
                "ccrpc-exit-event"
            ]
        );
        let p = events[0].payload();
        assert_eq!(p["conn"], "c3");
        assert_eq!(
            p["procExit"],
            json!({ "code": 2, "stderr": "ccrpc: 找不到 Holder" })
        );
        // The registration after the spawn returned comes too late: nothing comes back.
        f.hub.register("c3", Some("H1".into()));
        assert!(f.hub.states().is_empty());
        assert!(f.drain().is_empty());
    }

    #[test]
    fn a_disconnect_is_in_the_final_state() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        f.hub.mark_disconnected("c1");
        assert!(f.last_state().disconnected);
        // Unknown connections are left alone.
        f.hub.mark_disconnected("c9");
        assert_eq!(f.hub.states().len(), 1);
        (f.sink)(Out::Exit(relay::ExitEvent {
            conn: "c1".into(),
            code: Some(0),
            stderr: String::new(),
        }));
        let s = f.last_state();
        assert!(s.disconnected && s.proc_exit.is_some());
    }

    #[test]
    fn responses_to_ids_the_host_did_not_send_are_relayed() {
        let f = fixture();
        f.hub.register("c1", None);
        f.drain();
        f.line(json!({ "type": "response", "id": "h77", "command": "abort", "success": true }));
        assert!(matches!(&f.drain()[..], [HostEvent::CcrpcLine { .. }]));
    }

    #[test]
    fn a_holder_gets_its_newest_live_connection_and_never_an_ended_one() {
        let f = fixture();
        for c in ["c9", "c10"] {
            f.hub.register(c, Some("H1".into()));
        }
        f.hub.register("c11", Some("H2".into()));
        assert_eq!(f.hub.live_conn_for("H1").as_deref(), Some("c10"));
        let end = |conn: &str| {
            (f.sink)(Out::Line {
                conn: conn.into(),
                line: json!({ "type": "session_exit" }).to_string(),
            })
        };
        // c10's Session ended: c9 is still live.
        end("c10");
        assert_eq!(f.hub.live_conn_for("H1").as_deref(), Some("c9"));
        assert_eq!(f.hub.ended_conns_for("H1"), ["c10"]);
        // Nothing live is left to hand back, only connections to end first.
        end("c9");
        assert_eq!(f.hub.live_conn_for("H1"), None);
        let mut ended = f.hub.ended_conns_for("H1");
        ended.sort();
        assert_eq!(ended, ["c10", "c9"]);
        assert_eq!(f.hub.live_conn_for("H3"), None);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_clients_exit_is_announced_as_deliberate() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        let hub = f.hub.clone();
        let call = tokio::spawn(async move { hub.command("c1", json!({ "type": "exit" })).await });
        let id = f.wrote().1["id"].clone();
        f.line(json!({ "type": "response", "id": id, "command": "exit", "success": true }));
        call.await.unwrap().unwrap();
        assert!(
            f.drain()
                .iter()
                .any(|e| matches!(e, HostEvent::CcrpcClosing { conn } if conn == "c1"))
        );
    }

    #[test]
    fn a_failed_fork_or_a_failed_start_is_closing() {
        let f = fixture();
        f.hub.register("c1", None);
        let closing = |f: &Fixture| {
            f.drain()
                .iter()
                .any(|e| matches!(e, HostEvent::CcrpcClosing { .. }))
        };
        f.line(json!({ "type": "fork", "session_id": "s2" }));
        assert!(!closing(&f));
        f.line(json!({ "type": "fork", "error": { "code": "x", "message": "m" } }));
        assert!(closing(&f));
        // `new`: ccrpc closed that Pane itself and ends with 1.
        f.line(json!({ "type": "start_failed", "code": "exited", "message": "claude 没有启动" }));
        let events = f.drain();
        assert!(
            events
                .iter()
                .any(|e| matches!(e, HostEvent::CcrpcClosing { .. }))
        );
        assert!(events.iter().any(|e| matches!(
            e,
            HostEvent::ConnectState(s) if s.start_failed == Some(json!({ "code": "exited", "message": "claude 没有启动" }))
        )));
    }

    impl Fixture {
        /// The turn the Host's own `continue` on c1 started, once it is known (`want`), at most five seconds on.
        fn continued(&self, want: Option<&Continued>) -> Option<Continued> {
            let read = || self.hub.inner.lock().conns["c1"].continued.clone();
            let deadline = Instant::now() + Duration::from_secs(5);
            while read().as_ref() != want && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            read()
        }

        /// The Host's `continue` went out: ccrpc answers it as `r` (`{success, data | error}`).
        fn continue_sent(&self, r: Value) {
            let (conn, cmd) = self.wrote();
            assert_eq!(conn, "c1");
            assert_eq!(cmd["type"], "prompt");
            assert_eq!(cmd["text"], "continue");
            assert_eq!(cmd["keep_draft"], true);
            let mut resp = json!({ "type": "response", "id": cmd["id"], "command": "prompt" });
            resp.as_object_mut()
                .unwrap()
                .extend(r.as_object().unwrap().clone());
            self.line(resp);
        }
    }

    fn turn_end(prompt_id: &str, message: &str) -> Value {
        json!({
            "type": "turn_end", "prompt_id": prompt_id, "trigger": "prompt", "aborted": false, "last_text": null,
            "error": { "kind": "server_error", "message": message },
        })
    }

    const CUT: &str =
        "API Error: Connection lost mid-response. The response above may be incomplete.";

    #[test]
    fn a_turn_cut_off_mid_response_is_continued_once() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        let settled = || f.line(json!({ "type": "settled", "background_tasks": [] }));
        // Only once the Session settled: what claude had queued runs first.
        f.line(turn_end("p1", CUT));
        assert!(f.written.try_recv().is_err());
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "prompt", "prompt_id": "p2", "uuid": "u2" } }));
        let p2 = Continued::Turn("p2".into());
        assert_eq!(f.continued(Some(&p2)), Some(p2.clone()));
        // The turn it started was cut off too: left to the user.
        f.line(turn_end("p2", CUT));
        settled();
        assert_eq!(f.continued(Some(&p2)), Some(p2));
        assert!(f.written.try_recv().is_err());
        // A later turn of the user's cut off is continued again.
        f.line(turn_end("p3", "API Error: Your computer went to sleep mid-response. The response above may be incomplete."));
        settled();
        f.continue_sent(json!({ "success": false, "error": { "code": "not_idle", "message": "当前状态为 busy" } }));
        // That one did not go (the Session got busy): the next cut-off turn is continued.
        assert_eq!(f.continued(None), None);
        f.line(turn_end("p4", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "prompt_id": "p5" } }));
        let p5 = Continued::Turn("p5".into());
        assert_eq!(f.continued(Some(&p5)), Some(p5));
    }

    #[test]
    fn continue_without_prompt_id_binds_to_the_next_turn_and_does_not_block_later_ones() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        let settled = || f.line(json!({ "type": "settled", "background_tasks": [] }));

        // Queued / late hook: ccrpc returns prompt_id: null.
        f.line(turn_end("p1", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "queued", "prompt_id": null, "uuid": null } }));
        let unbound = Continued::Unbound { cut: json!("p1") };
        assert_eq!(f.continued(Some(&unbound)), Some(unbound));

        // The continued turn itself is cut off: binds to p2 and is not continued again.
        f.line(turn_end("p2", CUT));
        let p2 = Continued::Turn("p2".into());
        assert_eq!(f.continued(Some(&p2)), Some(p2.clone()));
        settled();
        assert_eq!(f.continued(Some(&p2)), Some(p2));
        assert!(f.written.try_recv().is_err());

        // A later independent turn cut off is continued once.
        f.line(turn_end("p3", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "prompt", "prompt_id": null, "uuid": "u4" } }));
        let unbound_p3 = Continued::Unbound { cut: json!("p3") };
        assert_eq!(f.continued(Some(&unbound_p3)), Some(unbound_p3));

        // The continued turn ends normally: binds to p4 so a later independent turn can be continued.
        f.line(json!({ "type": "turn_end", "prompt_id": "p4", "aborted": false, "error": null }));
        let p4 = Continued::Turn("p4".into());
        assert_eq!(f.continued(Some(&p4)), Some(p4));
        settled();
        assert!(f.written.try_recv().is_err());

        f.line(turn_end("p5", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "prompt", "prompt_id": "p6", "uuid": "u6" } }));
        let p6 = Continued::Turn("p6".into());
        assert_eq!(f.continued(Some(&p6)), Some(p6));

        // Its turn_end has no prompt_id either: still taken as the continued turn, not continued again.
        f.line(turn_end("p7", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "prompt", "prompt_id": null, "uuid": "u8" } }));
        let unbound_p7 = Continued::Unbound { cut: json!("p7") };
        assert_eq!(f.continued(Some(&unbound_p7)), Some(unbound_p7.clone()));
        f.line(json!({
            "type": "turn_end", "prompt_id": null, "trigger": "prompt", "aborted": false, "last_text": null,
            "error": { "kind": "server_error", "message": CUT },
        }));
        settled();
        let no_id = Continued::Turn(Value::Null);
        assert_eq!(f.continued(Some(&no_id)), Some(no_id));
        assert!(f.written.try_recv().is_err());

        // So a later independent turn cut off is continued.
        f.line(turn_end("p9", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "prompt", "prompt_id": "p10", "uuid": "u10" } }));
        let p10 = Continued::Turn("p10".into());
        assert_eq!(f.continued(Some(&p10)), Some(p10));
    }

    #[test]
    fn continue_refused_for_draft_resets_so_a_later_cut_turn_can_continue() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        let settled = || f.line(json!({ "type": "settled", "background_tasks": [] }));

        f.line(turn_end("p1", CUT));
        settled();
        f.continue_sent(json!({
            "success": false,
            "error": { "code": "has_draft", "message": "输入框里有未发送的内容" }
        }));
        assert_eq!(f.continued(None), None);

        f.line(turn_end("p2", CUT));
        settled();
        f.continue_sent(json!({ "success": true, "data": { "delivered_as": "prompt", "prompt_id": "p3", "uuid": "u3" } }));
        let p3 = Continued::Turn("p3".into());
        assert_eq!(f.continued(Some(&p3)), Some(p3));
    }

    #[test]
    fn other_errors_and_interrupted_turns_are_not_continued() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        let ends = [
            // claude retried these itself, then gave up.
            turn_end(
                "p1",
                "API Error: 529 Overloaded. This is a server-side issue, usually temporary — try again in a moment.",
            ),
            turn_end("p2", "API Error: Connection dropped (ECONNRESET)"),
            json!({ "type": "turn_end", "prompt_id": "p3", "aborted": false, "error": null }),
            json!({ "type": "turn_end", "prompt_id": "p4", "aborted": true, "error": { "kind": "server_error", "message": CUT } }),
        ];
        for end in ends {
            f.line(end);
            f.line(json!({ "type": "settled", "background_tasks": [] }));
        }
        // Turned off in the settings.
        f.hub.set_auto_continue(false);
        f.line(turn_end("p5", CUT));
        f.line(json!({ "type": "settled", "background_tasks": [] }));
        f.hub.set_auto_continue(true);
        // A cut-off turn of a connection being disconnected.
        f.line(turn_end("p6", CUT));
        f.hub.mark_disconnected("c1");
        f.line(json!({ "type": "settled", "background_tasks": [] }));
        assert_eq!(f.hub.inner.lock().conns["c1"].continued, None);
        assert!(f.written.try_recv().is_err());
    }

    #[test]
    fn ls_says_why_there_is_no_list() {
        let f = fixture();
        assert!(f.hub.ls_entries().unwrap_err().message.contains("还没有"));
        f.hub.set_ls(Err("找不到 toh".into()));
        assert_eq!(
            f.hub.ls_entries().unwrap_err().message,
            "ccrpc 不可用：找不到 toh"
        );
        f.hub
            .set_ls(Ok(r#"[{"holder_id":"H1","plugin":true}]"#.into()));
        assert_eq!(f.hub.ls_entries().unwrap()[0]["holder_id"], "H1");
    }

    #[test]
    fn streaming_many_deltas_uses_one_coalescer_thread_and_delivers_final_states() {
        let caller = std::thread::current().id();
        let (etx, events) = mpsc::channel();
        let etx = Mutex::new(etx);
        let hub = ConnectHub::with_throttle(
            Arc::new(move |e| {
                let _ = etx.lock().send((std::thread::current().id(), e));
            }),
            Arc::new(|_, _| Ok(())),
            Duration::from_millis(30),
        );
        let sink = hub.sink();
        let conns = ["c1", "c2", "c3", "c4", "c5"];
        // Stream 100 pending_text deltas (20 per connection) across multiple throttle windows.
        for round in 0..20 {
            for conn in conns {
                sink(Out::Line {
                    conn: conn.into(),
                    line: json!({
                        "type": "pending_text",
                        "message_id": "m1",
                        "prompt_id": "p1",
                        "delta": format!("{round},"),
                    })
                    .to_string(),
                });
            }
            if round % 5 == 4 {
                std::thread::sleep(Duration::from_millis(35));
            }
        }
        let expected: String = (0..20).map(|r| format!("{r},")).collect();
        let mut last_text: HashMap<String, String> = HashMap::new();
        let mut bg_threads: HashSet<std::thread::ThreadId> = HashSet::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            match events.recv_timeout(Duration::from_millis(120)) {
                Ok((tid, HostEvent::ConnectState(s))) => {
                    if tid != caller {
                        bg_threads.insert(tid);
                    }
                    if let Some(t) = s.pending_texts.first().and_then(|p| p["text"].as_str()) {
                        last_text.insert(s.conn, t.to_string());
                    }
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if conns
                        .iter()
                        .all(|c| last_text.get(*c).is_some_and(|t| t == &expected))
                    {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // Every deferred emission across all connections and windows came from the single
        // persistent coalescer thread (zero per-window OS thread spawns).
        assert_eq!(bg_threads.len(), 1);
        for conn in conns {
            assert_eq!(
                last_text.get(conn).map(String::as_str),
                Some(expected.as_str())
            );
        }
        hub.stop();
        assert!(hub.stopped());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn slow_event_sink_does_not_block_states_or_command() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let (wtx, written) = mpsc::channel::<(String, Value)>();
        let wtx = Mutex::new(wtx);

        let hub = ConnectHub::with_throttle(
            Arc::new(move |e| {
                if matches!(e, HostEvent::ConnectState(_))
                    && let Some(tx) = entered_tx.lock().take()
                {
                    let _ = tx.send(());
                    let _ = release_rx.lock().recv_timeout(Duration::from_secs(5));
                }
            }),
            Arc::new(move |conn, line| {
                let _ = wtx
                    .lock()
                    .send((conn.to_string(), serde_json::from_str(line).unwrap()));
                Ok(())
            }),
            Duration::ZERO,
        );
        let sink = hub.sink();

        let hub_reg = hub.clone();
        let reg = std::thread::spawn(move || {
            hub_reg.register("c1", Some("H1".into()));
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("EventSink should have been entered");

        // While EventSink is blocked, states() and command() must not block on hub.inner.
        let states = hub.states();
        assert_eq!(states.len(), 1);
        assert_eq!(states[0].conn, "c1");

        let hub_cmd = hub.clone();
        let call =
            tokio::spawn(async move { hub_cmd.command("c1", json!({ "type": "abort" })).await });
        let (conn, cmd) = written
            .recv_timeout(Duration::from_secs(5))
            .expect("command should reach writer while EventSink is blocked");
        assert_eq!(conn, "c1");
        let resp = json!({
            "type": "response",
            "id": cmd["id"],
            "command": "abort",
            "success": true,
        });
        sink(Out::Line {
            conn: "c1".into(),
            line: resp.to_string(),
        });
        assert_eq!(call.await.unwrap().unwrap(), resp);

        let _ = release_tx.send(());
        reg.join().unwrap();
    }

    #[test]
    fn wait_gone_wakes_promptly_on_exit() {
        let f = fixture();
        f.hub.register("c1", Some("H1".into()));
        let sink = f.sink.clone();
        let (exit_tx, exit_rx) = mpsc::channel();
        let exiter = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(10));
            let _ = exit_tx.send(Instant::now());
            sink(Out::Exit(relay::ExitEvent {
                conn: "c1".into(),
                code: Some(0),
                stderr: String::new(),
            }));
        });
        f.hub.wait_gone(&["c1".into()], Duration::from_secs(5));
        let woke_at = Instant::now();
        let exit_at = exit_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        exiter.join().unwrap();
        // Condvar wakeup returns promptly instead of sleeping for a 20ms poll tick.
        assert!(
            woke_at.saturating_duration_since(exit_at) < Duration::from_millis(15),
            "wait_gone took {:?} after on_exit",
            woke_at.saturating_duration_since(exit_at)
        );
    }

    #[test]
    fn exit_preserves_order_behind_in_flight_slow_emit() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let entered_tx = Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Mutex::new(release_rx);
        let (etx, events) = mpsc::channel();
        let etx = Mutex::new(etx);

        let hub = ConnectHub::with_throttle(
            Arc::new(move |e| {
                if matches!(e, HostEvent::ConnectState(_))
                    && let Some(tx) = entered_tx.lock().take()
                {
                    let _ = tx.send(());
                    let _ = release_rx.lock().recv_timeout(Duration::from_secs(5));
                }
                let _ = etx.lock().send(e);
            }),
            Arc::new(|_, _| Ok(())),
            Duration::ZERO,
        );
        let sink = hub.sink();

        let hub_reg = hub.clone();
        let reg = std::thread::spawn(move || {
            hub_reg.register("c1", Some("H1".into()));
        });
        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("first ConnectState should enter EventSink");

        // Trigger exit while the first ConnectState is still inside EventSink.
        let sink_exit = sink.clone();
        let exiter = std::thread::spawn(move || {
            sink_exit(Out::Exit(relay::ExitEvent {
                conn: "c1".into(),
                code: Some(0),
                stderr: "done".into(),
            }));
        });

        // Give on_exit time to remove c1 from inner.conns while the first emit is blocked.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !hub.states().is_empty() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(1));
        }

        let _ = release_tx.send(());
        reg.join().unwrap();
        exiter.join().unwrap();

        let received: Vec<HostEvent> = events.try_iter().collect();
        let names: Vec<_> = received.iter().map(HostEvent::name).collect();
        assert_eq!(
            names,
            [
                "connect-state-event",
                "connect-state-event",
                "connect-removed-event",
                "ccrpc-exit-event",
            ]
        );
        // First ConnectState has no proc_exit; second has proc_exit.
        assert!(received[0].payload()["procExit"].is_null());
        assert_eq!(received[1].payload()["procExit"]["stderr"], "done");
    }
}
