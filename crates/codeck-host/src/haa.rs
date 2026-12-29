//! Relaying `haa ls --all --json --watch`: to the desktop front end (one child process at a time, started lazily on
//! the first `haa_watch(true, id)` call without initializing ccrpc), and apart from it to LAN clients ([`LanHaa`]).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use codeck_core::model::{AppError, ErrorCode};
use parking_lot::Mutex;

use crate::Host;
use crate::commands::{CmdResult, internal};
use crate::events::{EventSink, HostEvent};
use crate::watcher::WorkerFilesControl;

const DEFAULT_KILL_AFTER: Duration = Duration::from_secs(2);

fn app_err(code: ErrorCode, message: impl Into<String>) -> AppError {
    AppError {
        code,
        message: message.into(),
    }
}

#[derive(Clone, Copy)]
enum WorkerSource {
    Desktop,
    Lan,
}

impl WorkerSource {
    fn set(self, control: &WorkerFilesControl, active: bool) {
        match self {
            WorkerSource::Desktop => control.set_desktop_workers(active),
            WorkerSource::Lan => control.set_lan_workers(active),
        }
    }
}

/// Parses one JSONL line from `haa ls --all --json --watch` to decide whether any non-dead worker
/// exists. Returns `None` if the line is not valid JSON or not a JSON array so the caller keeps
/// its previous polling state (matching `parseHaaWorkers` in `web/src/ipc/protocol/haa.ts`).
fn has_active_workers(raw: &str) -> Option<bool> {
    let parsed: serde_json::Value = serde_json::from_str(raw).ok()?;
    let items = parsed.as_array()?;
    let active = items.iter().any(|item| {
        item.as_object()
            .is_some_and(|obj| obj.get("state").and_then(serde_json::Value::as_str) != Some("dead"))
    });
    Some(active)
}

struct Watch {
    stdin: Option<ChildStdin>,
    child: Arc<Mutex<Child>>,
}

/// Manages at most one `haa ls --all --json --watch` child process, started lazily on demand.
pub(crate) struct HaaState {
    env: OnceLock<HashMap<String, String>>,
    slot: Mutex<Option<Watch>>,
    generation: Arc<Mutex<u64>>,
    kill_after: Duration,
    worker_files: Arc<WorkerFilesControl>,
    source: WorkerSource,
}

impl HaaState {
    pub(crate) fn new(worker_files: Arc<WorkerFilesControl>) -> Self {
        Self::with_source(worker_files, WorkerSource::Desktop)
    }

    fn with_source(worker_files: Arc<WorkerFilesControl>, source: WorkerSource) -> Self {
        Self {
            env: OnceLock::new(),
            slot: Mutex::new(None),
            generation: Arc::new(Mutex::new(0)),
            kill_after: DEFAULT_KILL_AFTER,
            worker_files,
            source,
        }
    }

    #[cfg(test)]
    fn with_env(
        env: HashMap<String, String>,
        kill_after: Duration,
        worker_files: Arc<WorkerFilesControl>,
    ) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(env);
        Self {
            env: cell,
            kill_after,
            ..Self::new(worker_files)
        }
    }

    fn bump_generation(&self, reset_workers: bool) -> u64 {
        let mut generation = self.generation.lock();
        *generation += 1;
        if reset_workers {
            self.source.set(&self.worker_files, false);
        }
        *generation
    }

    fn watch(&self, on: bool, id: u32, sink: EventSink) -> CmdResult<()> {
        // Before the lock: the login shell can take seconds, and `stop()` (the app quitting) waits for the lock.
        let env = on.then(|| self.env.get_or_init(crate::ccrpc::env::login_env));
        let mut slot = self.slot.lock();
        let this = self.bump_generation(!on);
        if let Some(old) = slot.take() {
            stop_watch(old, self.kill_after);
        }
        let Some(env) = env else {
            return Ok(());
        };
        let bin = crate::ccrpc::env::tool_path(env, "haa");
        let mut cmd = Command::new(&bin);
        cmd.env_clear()
            .envs(env)
            .args(["ls", "--all", "--json", "--watch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = match crate::ccrpc::relay::spawn(&mut cmd) {
            Ok(child) => child,
            Err(e) => {
                self.source.set(&self.worker_files, false);
                return Err(match e.kind() {
                    std::io::ErrorKind::NotFound => app_err(ErrorCode::NotFound, "没有找到 haa"),
                    _ => app_err(ErrorCode::Io, format!("运行不了 {}：{e}", bin.display())),
                });
            }
        };
        let stdout = match child.stdout.take() {
            Some(stdout) => stdout,
            None => {
                self.source.set(&self.worker_files, false);
                return Err(app_err(ErrorCode::Io, "没有 stdout"));
            }
        };
        let mut stderr = match child.stderr.take() {
            Some(stderr) => stderr,
            None => {
                self.source.set(&self.worker_files, false);
                return Err(app_err(ErrorCode::Io, "没有 stderr"));
            }
        };
        let stdin = child.stdin.take();
        let child = Arc::new(Mutex::new(child));
        let (generation, waiter) = (self.generation.clone(), child.clone());
        let (worker_files, source) = (self.worker_files.clone(), self.source);
        std::thread::spawn(move || {
            let errs = std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = stderr.read_to_end(&mut buf);
                String::from_utf8_lossy(&buf).into_owned()
            });
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let active = has_active_workers(&line);
                {
                    let generation = generation.lock();
                    if *generation != this {
                        break;
                    }
                    if let Some(active) = active {
                        source.set(&worker_files, active);
                    }
                }
                sink(HostEvent::HaaWorkers { id, workers: line });
            }
            let err = errs.join().unwrap_or_default();
            let code = waiter.lock().wait().ok().and_then(|s| s.code());
            {
                let generation = generation.lock();
                if *generation != this {
                    return;
                }
                source.set(&worker_files, false);
            }
            tracing::warn!(
                "haa ls --watch exited (id={id}, code={code:?}): {}",
                err.trim().replace('\n', " | ")
            );
            let first = err.lines().map(str::trim).find(|l| !l.is_empty());
            let message = first.map_or_else(
                || "haa ls 意外退出".to_string(),
                |l| l.trim_start_matches("haa: ").to_string(),
            );
            sink(HostEvent::HaaWatchEnded { id, message });
        });
        *slot = Some(Watch { stdin, child });
        Ok(())
    }

    /// Stops any active watch during `Host::shutdown()` by closing stdin without waiting.
    pub(crate) fn stop(&self) {
        self.bump_generation(true);
        if let Some(mut old) = self.slot.lock().take() {
            drop(old.stdin.take());
        }
    }
}

/// The watch behind the iPhone's Worker list, beside the desktop window's own, which starts and stops with that window:
/// this one runs while a LAN client looks at a Live Session. The latest list is kept for a page opened meanwhile.
pub(crate) struct LanHaa {
    state: HaaState,
    wanted: AtomicBool,
    /// Whether the watch was started; held while it is started or stopped.
    running: Mutex<bool>,
    last: Arc<Mutex<Option<String>>>,
}

impl LanHaa {
    pub(crate) fn new(worker_files: Arc<WorkerFilesControl>) -> Self {
        Self::with(HaaState::with_source(worker_files, WorkerSource::Lan))
    }

    fn with(mut state: HaaState) -> Self {
        state.source = WorkerSource::Lan;
        Self {
            state,
            wanted: AtomicBool::new(false),
            running: Mutex::new(false),
            last: Arc::default(),
        }
    }

    /// The Workers as last listed: a JSON array.
    pub(crate) fn list(&self) -> String {
        self.last.lock().clone().unwrap_or_else(|| "[]".into())
    }

    /// Whether `on` is news: `apply` then.
    fn want(&self, on: bool) -> bool {
        self.wanted.swap(on, Ordering::SeqCst) != on
    }

    /// Starts or stops the watch as last wanted. One that ended by itself (no haa here, an old one) lists no Workers
    /// and is started again the next time it is wanted.
    fn apply(&self, sink: &EventSink) {
        let mut running = self.running.lock();
        let on = self.wanted.load(Ordering::SeqCst);
        if on == *running {
            return;
        }
        *running = on;
        let (last, out) = (self.last.clone(), sink.clone());
        let relay: EventSink = Arc::new(move |e| {
            let workers = match e {
                HostEvent::HaaWorkers { workers, .. } => workers,
                HostEvent::HaaWatchEnded { .. } => "[]".into(),
                _ => return,
            };
            *last.lock() = Some(workers.clone());
            out(HostEvent::HaaWorkersLan { workers });
        });
        if let Err(e) = self.state.watch(on, 0, relay) {
            tracing::warn!("haa ls --watch for LAN clients: {}", e.message);
        }
        if !on {
            *self.last.lock() = None;
        }
    }

    pub(crate) fn stop(&self) {
        self.state.stop();
    }
}

fn stop_watch(mut w: Watch, kill_after: Duration) {
    drop(w.stdin.take());
    let child = w.child;
    std::thread::spawn(move || {
        std::thread::sleep(kill_after);
        let mut c = child.lock();
        if matches!(c.try_wait(), Ok(None)) {
            let _ = c.kill();
        }
    });
}

impl Host {
    /// Whether a LAN client looks at a Live Session now: its Worker list is watched meanwhile. On a thread of its own:
    /// the login shell can take seconds.
    pub(crate) fn follow_haa_for_lan(&self, on: bool) {
        if !self.haa_lan.want(on) {
            return;
        }
        let Some(host) = self.me.upgrade() else {
            return;
        };
        std::thread::spawn(move || host.haa_lan.apply(&host.events));
    }

    /// Starts (`on = true`) a `haa ls --all --json --watch` tagged with `id` (replacing any
    /// existing watch), or stops the existing watch (`on = false`; `id` is unused).
    pub async fn haa_watch(&self, on: bool, id: u32) -> CmdResult<()> {
        let host = self.me.upgrade().ok_or_else(|| internal("host 已释放"))?;
        tokio::task::spawn_blocking(move || host.haa.watch(on, id, host.events.clone()))
            .await
            .map_err(internal)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::Instant;

    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    fn state_for_script_with_control(
        dir: &Path,
        body: &str,
        kill_after: Duration,
        worker_files: Arc<WorkerFilesControl>,
    ) -> HaaState {
        let script = write_script(dir, "haa", body);
        HaaState::with_env(
            HashMap::from([
                ("CODECK_HAA".into(), script.display().to_string()),
                ("PATH".into(), "/usr/bin:/bin".into()),
            ]),
            kill_after,
            worker_files,
        )
    }

    fn state_for_script(dir: &Path, body: &str, kill_after: Duration) -> HaaState {
        state_for_script_with_control(dir, body, kill_after, Arc::new(WorkerFilesControl::new()))
    }

    fn event_sink() -> (EventSink, mpsc::Receiver<HostEvent>) {
        let (tx, rx) = mpsc::channel();
        (Arc::new(move |e| _ = tx.send(e)), rx)
    }

    fn expect_workers(rx: &mpsc::Receiver<HostEvent>, want_id: u32, want: &str) {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            HostEvent::HaaWorkers { id, workers } => {
                assert_eq!((id, workers.as_str()), (want_id, want));
            }
            other => panic!("expected HaaWorkers, got {other:?}"),
        }
    }

    fn expect_ended(rx: &mpsc::Receiver<HostEvent>, want_id: u32, want: &str) {
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            HostEvent::HaaWatchEnded { id, message } => {
                assert_eq!((id, message.as_str()), (want_id, want));
            }
            other => panic!("expected HaaWatchEnded, got {other:?}"),
        }
    }

    fn pid_alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks process existence.
        unsafe { libc::kill(pid, 0) == 0 }
    }

    fn wait_pid_dead(pid: i32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline && pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(20));
        }
        !pid_alive(pid)
    }

    fn read_pid(path: &Path) -> i32 {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if let Ok(s) = std::fs::read_to_string(path)
                && let Ok(pid) = s.trim().parse()
            {
                return pid;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("timed out reading pid from {}", path.display());
    }

    #[test]
    fn relays_lines_and_stops_cleanly_without_ended() {
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("child.pid");
        let state = state_for_script(
            d.path(),
            &format!(
                r#"[ "$*" = "ls --all --json --watch" ] || exit 2
echo $$ > {}
echo '[]'
echo '[{{"id":"u1","name":"w1"}}]'
read _ || {{ echo 'haa: stopped' >&2; exit 1; }}"#,
                pidfile.display()
            ),
            DEFAULT_KILL_AFTER,
        );
        let (sink, rx) = event_sink();
        state.watch(true, 7, sink.clone()).unwrap();
        expect_workers(&rx, 7, "[]");
        expect_workers(&rx, 7, r#"[{"id":"u1","name":"w1"}]"#);

        let pid = read_pid(&pidfile);
        state.watch(false, 0, sink.clone()).unwrap();
        assert!(wait_pid_dead(pid, Duration::from_secs(2)));
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(300)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
    }

    #[test]
    fn emits_ended_with_stderr_or_default_message() {
        let d = tempfile::tempdir().unwrap();
        let state = state_for_script(
            d.path(),
            "echo '[]'\nprintf '\\n  haa: 旧版不支持 --watch\\nsecond\\n' >&2\nexit 1",
            Duration::from_millis(200),
        );
        let (sink, rx) = event_sink();
        state.watch(true, 9, sink).unwrap();
        expect_workers(&rx, 9, "[]");
        expect_ended(&rx, 9, "旧版不支持 --watch");

        let d2 = tempfile::tempdir().unwrap();
        let state2 = state_for_script(d2.path(), "exit 1", Duration::from_millis(200));
        let (sink2, rx2) = event_sink();
        state2.watch(true, 10, sink2).unwrap();
        expect_ended(&rx2, 10, "haa ls 意外退出");
    }

    #[test]
    fn replacing_watch_switches_id_and_suppresses_old_ended() {
        let d = tempfile::tempdir().unwrap();
        let state = state_for_script(
            d.path(),
            "echo '[]'\nread _ || { echo 'haa: old exited' >&2; exit 1; }",
            Duration::from_millis(200),
        );
        let (sink, rx) = event_sink();
        state.watch(true, 1, sink.clone()).unwrap();
        expect_workers(&rx, 1, "[]");

        state.watch(true, 2, sink.clone()).unwrap();
        expect_workers(&rx, 2, "[]");
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(300)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
        state.stop();
    }

    #[test]
    fn kills_and_reaps_child_ignoring_stdin_eof() {
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("stuck.pid");
        let state = state_for_script(
            d.path(),
            &format!("echo $$ > {}\necho '[]'\nexec sleep 30", pidfile.display()),
            Duration::from_millis(150),
        );
        let (sink, rx) = event_sink();
        state.watch(true, 3, sink.clone()).unwrap();
        expect_workers(&rx, 3, "[]");

        let pid = read_pid(&pidfile);
        assert!(pid_alive(pid));
        state.watch(false, 0, sink.clone()).unwrap();
        assert!(wait_pid_dead(pid, Duration::from_secs(2)));
        assert!(matches!(
            rx.recv_timeout(Duration::from_millis(200)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));
    }

    #[test]
    fn the_lan_watch_keeps_the_latest_list_while_wanted() {
        let d = tempfile::tempdir().unwrap();
        let pidfile = d.path().join("lan.pid");
        let lan = LanHaa::with(state_for_script(
            d.path(),
            &format!(
                "echo $$ > {}\necho '[{{\"id\":\"u1\"}}]'\nread _",
                pidfile.display()
            ),
            Duration::from_millis(200),
        ));
        let (sink, rx) = event_sink();
        assert_eq!(lan.list(), "[]");
        assert!(lan.want(true) && !lan.want(true));
        lan.apply(&sink);
        lan.apply(&sink);
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            HostEvent::HaaWorkersLan { workers } => assert_eq!(workers, r#"[{"id":"u1"}]"#),
            other => panic!("expected HaaWorkersLan, got {other:?}"),
        }
        assert_eq!(lan.list(), r#"[{"id":"u1"}]"#);
        let pid = read_pid(&pidfile);
        assert!(lan.want(false));
        lan.apply(&sink);
        assert_eq!(lan.list(), "[]");
        assert!(wait_pid_dead(pid, Duration::from_secs(2)));
        // Started once, and its stop is no end to report.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_missing_haa_is_not_found() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().display().to_string();
        let env = HashMap::from([("HOME".into(), dir.clone()), ("PATH".into(), dir)]);
        let (sink, _rx) = event_sink();
        let control = Arc::new(WorkerFilesControl::new());
        let err = HaaState::with_env(env, DEFAULT_KILL_AFTER, control.clone())
            .watch(true, 1, sink)
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::NotFound);
        assert_eq!(err.message, "没有找到 haa");
        assert!(!control.desktop_workers());
    }

    #[test]
    fn has_active_workers_parses_snapshots_tolerantly() {
        assert_eq!(has_active_workers("[]"), Some(false));
        assert_eq!(
            has_active_workers(r#"[{"id":"u1","state":"dead"}]"#),
            Some(false)
        );
        assert_eq!(
            has_active_workers(r#"[{"id":"u1","state":"dead"},{"id":"u2","state":"running"}]"#),
            Some(true)
        );
        assert_eq!(
            has_active_workers(r#"[{"id":"u1","state":"idle"}]"#),
            Some(true)
        );
        assert_eq!(
            has_active_workers(r#"[{"id":"u1","name":"w1"}]"#),
            Some(true)
        );
        assert_eq!(has_active_workers("not json"), None);
        assert_eq!(has_active_workers("{}"), None);
        assert_eq!(has_active_workers(""), None);
    }

    #[test]
    fn haa_watch_toggles_worker_files_control_and_stop_resets() {
        let d = tempfile::tempdir().unwrap();
        let control = Arc::new(WorkerFilesControl::new());
        let state = state_for_script_with_control(
            d.path(),
            r#"echo '[]'
echo '[{"id":"u1","state":"running"}]'
echo 'not-valid-json'
echo '[{"id":"u1","state":"dead"}]'
echo '[{"id":"u2","state":"asking"}]'
read _"#,
            Duration::from_millis(200),
            control.clone(),
        );
        let (tx, rx) = mpsc::channel();
        let sink_control = control.clone();
        let sink: EventSink = Arc::new(move |e| {
            if let HostEvent::HaaWorkers { id, workers } = e {
                let _ = tx.send((id, workers, sink_control.desktop_workers()));
            }
        });
        state.watch(true, 1, sink).unwrap();

        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (1, "[]".to_string(), false)
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (1, r#"[{"id":"u1","state":"running"}]"#.to_string(), true)
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (1, "not-valid-json".to_string(), true),
            "malformed JSON must keep previous polling flag"
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (1, r#"[{"id":"u1","state":"dead"}]"#.to_string(), false)
        );
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            (1, r#"[{"id":"u2","state":"asking"}]"#.to_string(), true)
        );

        state.stop();
        assert!(!control.desktop_workers());
    }

    #[test]
    fn haa_watch_resets_control_on_child_exit_and_watch_false() {
        let d1 = tempfile::tempdir().unwrap();
        let control1 = Arc::new(WorkerFilesControl::new());
        let state1 = state_for_script_with_control(
            d1.path(),
            r#"echo '[{"id":"u1","state":"running"}]'
exit 1"#,
            Duration::from_millis(200),
            control1.clone(),
        );
        let (sink1, rx1) = event_sink();
        state1.watch(true, 1, sink1).unwrap();
        expect_workers(&rx1, 1, r#"[{"id":"u1","state":"running"}]"#);
        expect_ended(&rx1, 1, "haa ls 意外退出");
        assert!(
            !control1.desktop_workers(),
            "child exit must reset desktop_workers"
        );

        let d2 = tempfile::tempdir().unwrap();
        let control2 = Arc::new(WorkerFilesControl::new());
        let state2 = state_for_script_with_control(
            d2.path(),
            r#"echo '[{"id":"u1","state":"running"}]'
read _"#,
            Duration::from_millis(200),
            control2.clone(),
        );
        let (sink2, rx2) = event_sink();
        state2.watch(true, 2, sink2.clone()).unwrap();
        expect_workers(&rx2, 2, r#"[{"id":"u1","state":"running"}]"#);
        assert!(control2.desktop_workers());
        state2.watch(false, 0, sink2).unwrap();
        assert!(
            !control2.desktop_workers(),
            "watch(false) must reset desktop_workers"
        );
    }

    #[test]
    fn lan_haa_toggles_lan_worker_files_control_independently() {
        let d = tempfile::tempdir().unwrap();
        let control = Arc::new(WorkerFilesControl::new());
        let lan = LanHaa::with(state_for_script_with_control(
            d.path(),
            r#"echo '[{"id":"u1","state":"running"}]'
read _"#,
            Duration::from_millis(200),
            control.clone(),
        ));
        let (sink, rx) = event_sink();
        assert!(lan.want(true));
        lan.apply(&sink);
        match rx.recv_timeout(Duration::from_secs(5)).unwrap() {
            HostEvent::HaaWorkersLan { workers } => {
                assert_eq!(workers, r#"[{"id":"u1","state":"running"}]"#);
            }
            other => panic!("expected HaaWorkersLan, got {other:?}"),
        }
        assert!(control.lan_workers());
        assert!(!control.desktop_workers());

        assert!(lan.want(false));
        lan.apply(&sink);
        assert!(!control.lan_workers());
        lan.stop();
        assert!(!control.lan_workers());
    }
}
