//! Runs a headless `claude` (stream-json control channel) for one control request, without sending
//! any prompt: the subscription usage (`plan_usage`), a Session's slash commands (`slash_catalog`).
//!
//! One probe at a time per [`ClaudeProbe`]: a probe waits for the previous one's cleanup before it
//! spawns. Each child runs in its own process group, killed and reaped once its response is read
//! (after a grace period), on timeout, or on shutdown. Its pid is in [`ProbePids`] from spawn to reap,
//! so the Engine does not take its process file for a Live Session (it may run in a user's Project).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::time::{Duration, Instant};

use codeck_core::ProbePids;
use codeck_core::model::{AppError, ErrorCode};
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};

/// Grace period after the response before killing the probe's process group.
pub(crate) const EXIT_GRACE: Duration = Duration::from_secs(2);
/// Per-line cap when reading probe stdout so an oversized noise line cannot blow up memory.
const MAX_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Brief drain window after the leader exits so buffered stdout bytes can still be read.
const LEADER_EXIT_DRAIN: Duration = Duration::from_millis(100);

/// No hooks, no MCP servers, nothing kept: the probe only answers control requests.
pub(crate) const CLAUDE_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--no-session-persistence",
    "--strict-mcp-config",
    "--mcp-config",
    r#"{"mcpServers":{}}"#,
    "--settings",
    r#"{"disableAllHooks":true}"#,
];

/// Why a probe gave no response.
#[derive(Debug, Clone)]
pub(crate) enum ProbeFailure {
    /// `claude` could not be started.
    Spawn(AppError),
    /// It ended (or closed stdout) without answering.
    Eof,
    Timeout,
    /// The Host is quitting.
    Shutdown,
}

enum EnvSource {
    Login(OnceLock<HashMap<String, String>>),
    #[cfg(test)]
    Fixed(HashMap<String, String>),
}

impl EnvSource {
    fn get(&self) -> &HashMap<String, String> {
        match self {
            EnvSource::Login(cell) => cell.get_or_init(crate::ccrpc::env::login_env),
            #[cfg(test)]
            EnvSource::Fixed(map) => map,
        }
    }
}

/// One probe process group. The leader `Child` stays inside `Option` until [`finish_child`]
/// sends `SIGKILL` to the whole process group and reaps the leader, ensuring the PGID is never
/// recycled before `killpg` runs and descendants holding stdout are always cleaned up.
struct ProbeChild {
    pgid: libc::pid_t,
    /// Where its pid is registered until it is reaped.
    pids: ProbePids,
    child: Mutex<Option<Child>>,
    finished: Mutex<bool>,
    done_cv: Condvar,
}

impl ProbeChild {
    fn new(child: Child, pids: ProbePids) -> Arc<Self> {
        let pgid = child.id() as libc::pid_t;
        Arc::new(Self {
            pgid,
            pids,
            child: Mutex::new(Some(child)),
            finished: Mutex::new(false),
            done_cv: Condvar::new(),
        })
    }

    fn wait_finished(&self) {
        let mut done = self.finished.lock();
        while !*done {
            self.done_cv.wait(&mut done);
        }
    }
}

struct State {
    /// The most recently spawned probe; a subsequent probe waits for its cleanup to complete
    /// before spawning a new child so two probes never overlap.
    last_probe: Option<Arc<ProbeChild>>,
    shutting_down: bool,
    children: Vec<Arc<ProbeChild>>,
}

/// Serial headless `claude` probes with clean shutdown.
pub(crate) struct ClaudeProbe {
    env: EnvSource,
    bin_override: Option<PathBuf>,
    timeout: Duration,
    exit_grace: Duration,
    seq: AtomicU64,
    pids: ProbePids,
    /// Held by a request from waiting for the previous probe to its own response: callers queue here, so only one
    /// probe is ever spawned at a time (`last_probe` alone would let callers waiting on the same probe spawn together).
    turn: Mutex<()>,
    state: Arc<Mutex<State>>,
}

impl ClaudeProbe {
    pub(crate) fn new(timeout: Duration, pids: ProbePids) -> Self {
        Self::with(
            EnvSource::Login(OnceLock::new()),
            None,
            timeout,
            EXIT_GRACE,
            pids,
        )
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        bin: PathBuf,
        env: HashMap<String, String>,
        timeout: Duration,
        exit_grace: Duration,
        pids: ProbePids,
    ) -> Self {
        Self::with(EnvSource::Fixed(env), Some(bin), timeout, exit_grace, pids)
    }

    fn with(
        env: EnvSource,
        bin_override: Option<PathBuf>,
        timeout: Duration,
        exit_grace: Duration,
        pids: ProbePids,
    ) -> Self {
        Self {
            env,
            bin_override,
            timeout,
            exit_grace,
            seq: AtomicU64::new(0),
            pids,
            turn: Mutex::new(()),
            state: Arc::new(Mutex::new(State {
                last_probe: None,
                shutting_down: false,
                children: Vec::new(),
            })),
        }
    }

    /// Prevents future probes from starting, then kills and reaps every tracked probe process
    /// group before returning.
    pub(crate) fn shutdown(&self) {
        let children: Vec<Arc<ProbeChild>> = {
            let mut s = self.state.lock();
            s.shutting_down = true;
            s.children.clone()
        };
        for probe in children {
            finish_child(&probe, &self.state, Duration::ZERO);
        }
    }

    pub(crate) fn is_shutting_down(&self) -> bool {
        self.state.lock().shutting_down
    }

    /// Runs `claude` in `cwd`, sends `request` (a control request's `request` object) and returns the
    /// `control_response` line answering it, as read.
    pub(crate) fn request(&self, cwd: &Path, request: Value) -> Result<Value, ProbeFailure> {
        let _turn = self.turn.lock();
        // Wait for the previous probe's process group cleanup to finish before spawning a new one.
        let prev = self.state.lock().last_probe.clone();
        if let Some(prev) = prev {
            prev.wait_finished();
        }
        if self.is_shutting_down() {
            return Err(ProbeFailure::Shutdown);
        }
        // Resolve login environment lazily on the first call; its time does not count against the
        // probe timeout.
        let env = self.env.get();
        if self.is_shutting_down() {
            return Err(ProbeFailure::Shutdown);
        }
        let bin = self
            .bin_override
            .clone()
            .unwrap_or_else(|| crate::ccrpc::env::tool_path(env, "claude"));

        let mut cmd = Command::new(&bin);
        cmd.env_clear()
            .envs(env)
            .current_dir(cwd)
            .args(CLAUDE_ARGS)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0);

        let probe = self.spawn_child(cmd)?;
        let deadline = Instant::now() + self.timeout;

        let (mut stdin, stdout) = {
            let mut guard = probe.child.lock();
            match guard.as_mut() {
                Some(c) => (c.stdin.take(), c.stdout.take()),
                None => (None, None),
            }
        };
        let Some(stdout) = stdout else {
            drop(stdin.take());
            self.spawn_finish(probe, Duration::ZERO);
            return Err(if self.is_shutting_down() {
                ProbeFailure::Shutdown
            } else {
                ProbeFailure::Spawn(AppError {
                    code: ErrorCode::Io,
                    message: "没有 stdout".into(),
                })
            });
        };

        let req_id = format!("r{}", self.seq.fetch_add(1, Ordering::Relaxed) + 1);
        let req_line = json!({"type": "control_request", "request_id": req_id, "request": request});
        if let Some(w) = stdin.as_mut() {
            let _ = w.write_all(req_line.to_string().as_bytes());
            let _ = w.write_all(b"\n");
            let _ = w.flush();
        }

        let (tx, rx) = mpsc::sync_channel::<Result<Value, ()>>(1);
        let expected_id = req_id.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_bounded_line(&mut reader, MAX_LINE_BYTES) {
                    Ok(LineRead::Line(bytes)) => {
                        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
                            continue;
                        };
                        if v.get("type").and_then(Value::as_str) != Some("control_response") {
                            continue;
                        }
                        if v.pointer("/response/request_id").and_then(Value::as_str)
                            != Some(expected_id.as_str())
                        {
                            continue;
                        }
                        let _ = tx.send(Ok(v));
                        return;
                    }
                    Ok(LineRead::TooLong) => continue,
                    Ok(LineRead::Eof) | Err(_) => {
                        let _ = tx.send(Err(()));
                        return;
                    }
                }
            }
        });

        let mut leader_dead_since: Option<Instant> = None;
        let outcome = loop {
            let now = Instant::now();
            if now >= deadline {
                break RecvOutcome::Timeout;
            }
            let step = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(50));
            match rx.recv_timeout(step) {
                Ok(Ok(v)) => break RecvOutcome::Response(v),
                Ok(Err(())) | Err(mpsc::RecvTimeoutError::Disconnected) => break RecvOutcome::Eof,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if self.is_shutting_down() {
                        break RecvOutcome::Eof;
                    }
                    if leader_exited_unreaped_locked(&probe) {
                        let since = *leader_dead_since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= LEADER_EXIT_DRAIN {
                            break RecvOutcome::Eof;
                        }
                    }
                }
            }
        };

        // Close stdin and run the unified cleanup off the calling thread so the call returns
        // immediately without waiting for the grace period / killpg / reap.
        drop(stdin.take());
        let failed = |f: ProbeFailure| {
            if self.is_shutting_down() {
                ProbeFailure::Shutdown
            } else {
                f
            }
        };
        match outcome {
            RecvOutcome::Response(v) => {
                self.spawn_finish(probe, self.exit_grace);
                Ok(v)
            }
            RecvOutcome::Eof => {
                self.spawn_finish(probe, Duration::ZERO);
                Err(failed(ProbeFailure::Eof))
            }
            RecvOutcome::Timeout => {
                self.spawn_finish(probe, Duration::ZERO);
                Err(failed(ProbeFailure::Timeout))
            }
        }
    }

    /// Serializes shutdown-check, `spawn`, pid registration and child registration under
    /// `self.state` so [`Self::shutdown`] can never race with spawning a new child.
    fn spawn_child(&self, mut cmd: Command) -> Result<Arc<ProbeChild>, ProbeFailure> {
        let mut s = self.state.lock();
        if s.shutting_down {
            return Err(ProbeFailure::Shutdown);
        }
        let child = crate::ccrpc::relay::spawn(&mut cmd).map_err(|e| {
            ProbeFailure::Spawn(match e.kind() {
                std::io::ErrorKind::NotFound => AppError {
                    code: ErrorCode::NotFound,
                    message: "未找到 claude".into(),
                },
                _ => AppError {
                    code: ErrorCode::Io,
                    message: format!("运行不了 claude：{e}"),
                },
            })
        })?;
        self.pids.lock().insert(child.id());
        let probe = ProbeChild::new(child, self.pids.clone());
        s.children.push(probe.clone());
        s.last_probe = Some(probe.clone());
        Ok(probe)
    }

    fn spawn_finish(&self, probe: Arc<ProbeChild>, grace: Duration) {
        let state = self.state.clone();
        std::thread::spawn(move || finish_child(&probe, &state, grace));
    }
}

enum RecvOutcome {
    Response(Value),
    Eof,
    Timeout,
}

/// Checks whether `probe`'s group leader has exited (without reaping it) while holding `probe.child`.
fn leader_exited_unreaped_locked(probe: &ProbeChild) -> bool {
    let guard = probe.child.lock();
    match guard.as_ref() {
        Some(_) => leader_exited_unreaped(probe.pgid),
        None => true,
    }
}

/// Non-reaping check (`waitid` with `WEXITED | WNOHANG | WNOWAIT`) so the leader's PID/PGID stays
/// reserved until [`finish_child`] signals the process group and calls `wait()`.
fn leader_exited_unreaped(pid: libc::pid_t) -> bool {
    // SAFETY: `siginfo_t` is plain old data; `waitid` with `WNOHANG | WNOWAIT` only inspects our
    // unreaped child without reaping it.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let rc = libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        rc == 0 && info.si_pid() == pid
    }
}

/// Unified probe process-group cleanup shared by grace-period exit, timeout, and shutdown.
///
/// Waits up to `grace` for the leader to exit without reaping it (waking early on shutdown), then
/// always sends `SIGKILL` to the entire process group BEFORE reaping the leader (killing any
/// descendants holding stdout even when the leader already exited), reaps the leader, removes the
/// entry from `state.children`, and notifies waiters on `probe.done_cv`.
fn finish_child(probe: &Arc<ProbeChild>, state: &Arc<Mutex<State>>, grace: Duration) {
    if !grace.is_zero() {
        let deadline = Instant::now() + grace;
        loop {
            if state.lock().shutting_down
                || leader_exited_unreaped_locked(probe)
                || Instant::now() >= deadline
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    {
        let mut guard = probe.child.lock();
        if let Some(mut c) = guard.take() {
            // SAFETY: `probe.pgid` is our unreaped child's PID/PGID (alive or zombie) until
            // `c.wait()` below reaps it, so its PGID cannot have been recycled.
            unsafe { libc::killpg(probe.pgid, libc::SIGKILL) };
            let _ = c.wait();
            probe.pids.lock().remove(&(probe.pgid as u32));
        }
    }
    state.lock().children.retain(|c| !Arc::ptr_eq(c, probe));
    {
        let mut done = probe.finished.lock();
        *done = true;
        probe.done_cv.notify_all();
    }
}

enum LineRead {
    Line(Vec<u8>),
    TooLong,
    Eof,
}

fn read_bounded_line(reader: &mut impl BufRead, max_bytes: usize) -> std::io::Result<LineRead> {
    let mut out = Vec::new();
    let mut too_long = false;
    loop {
        let buf = reader.fill_buf()?;
        if buf.is_empty() {
            return Ok(if too_long {
                LineRead::TooLong
            } else if out.is_empty() {
                LineRead::Eof
            } else {
                LineRead::Line(out)
            });
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            if !too_long && out.len() + pos <= max_bytes {
                out.extend_from_slice(&buf[..pos]);
            } else {
                too_long = true;
            }
            reader.consume(pos + 1);
            return Ok(if too_long {
                LineRead::TooLong
            } else {
                LineRead::Line(out)
            });
        }
        if !too_long && out.len() + buf.len() <= max_bytes {
            out.extend_from_slice(buf);
        } else {
            too_long = true;
        }
        let n = buf.len();
        reader.consume(n);
    }
}
