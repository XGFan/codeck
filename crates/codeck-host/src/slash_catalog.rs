//! A Session's slash commands for completion: claude's `initialize` (a headless claude started in
//! the Session's directory, see `claude_probe`, ADR-0016), merged with the built-in commands CoDeck
//! knows (`codeck_core::slash`). Kept `TTL` per directory, one probe at a time, callers for the same
//! directory share it. When claude cannot be asked: the last list it gave there, else the known
//! built-in commands alone (never cached).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use codeck_core::ProbePids;
use codeck_core::model::SlashCommand;
use codeck_core::slash::slash_commands;
use parking_lot::{Condvar, Mutex};
use serde_json::{Value, json};

use crate::Host;
use crate::claude_probe::ClaudeProbe;
use crate::commands::{CmdResult, internal};

/// How long a directory's list is reused unless `refresh`.
const TTL: Duration = Duration::from_secs(15);
/// `initialize` answers in about a second.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// At most this many directories' lists are kept (the oldest goes).
const MAX_DIRS: usize = 32;

struct Entry {
    commands: Vec<SlashCommand>,
    at: Instant,
}

struct InFlight {
    done: Mutex<Option<Vec<SlashCommand>>>,
    ready: Condvar,
}

impl InFlight {
    fn wait(&self) -> Vec<SlashCommand> {
        let mut done = self.done.lock();
        while done.is_none() {
            self.ready.wait(&mut done);
        }
        done.clone().unwrap_or_default()
    }
}

/// Ends a directory's probe for those waiting on it, also when it panicked (they get the known commands then).
struct Done<'a> {
    catalog: &'a SlashCatalog,
    dir: &'a Path,
    flight: Arc<InFlight>,
    commands: Option<Vec<SlashCommand>>,
}

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.catalog.state.lock().in_flight.remove(self.dir);
        let commands = self.commands.take().unwrap_or_else(|| slash_commands(None));
        *self.flight.done.lock() = Some(commands);
        self.flight.ready.notify_all();
    }
}

#[derive(Default)]
struct State {
    cache: HashMap<PathBuf, Entry>,
    in_flight: HashMap<PathBuf, Arc<InFlight>>,
}

pub(crate) struct SlashCatalog {
    probe: ClaudeProbe,
    /// Where a Session with no known directory is asked (the Host's private probe directory).
    fallback_cwd: Option<PathBuf>,
    ttl: Duration,
    state: Mutex<State>,
}

impl SlashCatalog {
    pub(crate) fn new(fallback_cwd: Option<PathBuf>, pids: ProbePids) -> Self {
        Self::with(ClaudeProbe::new(PROBE_TIMEOUT, pids), fallback_cwd, TTL)
    }

    fn with(probe: ClaudeProbe, fallback_cwd: Option<PathBuf>, ttl: Duration) -> Self {
        Self {
            probe,
            fallback_cwd,
            ttl,
            state: Mutex::new(State::default()),
        }
    }

    pub(crate) fn shutdown(&self) {
        self.probe.shutdown();
    }

    /// The commands of a Session started in `cwd` (`None`: not known).
    pub(crate) fn get(&self, cwd: Option<&str>, refresh: bool) -> Vec<SlashCommand> {
        let dir = match cwd {
            Some(c) => {
                let p = PathBuf::from(c);
                p.canonicalize().unwrap_or(p)
            }
            None => match &self.fallback_cwd {
                Some(d) => d.clone(),
                None => return slash_commands(None),
            },
        };
        let flight = {
            let mut s = self.state.lock();
            if let Some(f) = s.in_flight.get(&dir).cloned() {
                drop(s);
                return f.wait();
            }
            if !refresh
                && let Some(e) = s.cache.get(&dir)
                && e.at.elapsed() < self.ttl
            {
                return e.commands.clone();
            }
            let f = Arc::new(InFlight {
                done: Mutex::new(None),
                ready: Condvar::new(),
            });
            s.in_flight.insert(dir.clone(), f.clone());
            f
        };
        let mut done = Done {
            catalog: self,
            dir: &dir,
            flight,
            commands: None,
        };
        let listed = self.ask(&dir);
        let commands = {
            let mut s = self.state.lock();
            match listed {
                Some(listed) => {
                    let commands = slash_commands(Some(&listed));
                    if s.cache.len() >= MAX_DIRS
                        && !s.cache.contains_key(&dir)
                        && let Some(oldest) = s
                            .cache
                            .iter()
                            .min_by_key(|(_, e)| e.at)
                            .map(|(k, _)| k.clone())
                    {
                        s.cache.remove(&oldest);
                    }
                    s.cache.insert(
                        dir.clone(),
                        Entry {
                            commands: commands.clone(),
                            at: Instant::now(),
                        },
                    );
                    commands
                }
                None => s
                    .cache
                    .get(&dir)
                    .map(|e| e.commands.clone())
                    .unwrap_or_else(|| slash_commands(None)),
            }
        };
        done.commands = Some(commands.clone());
        commands
    }

    /// The answer to control request `subtype` from a claude in the directory of a Session started in `cwd` (as
    /// [`Self::get`] finds it); `None` when it gave none.
    pub(crate) fn request(&self, cwd: Option<&str>, subtype: &str) -> Option<Value> {
        let dir = match cwd {
            Some(c) => {
                let p = PathBuf::from(c);
                p.canonicalize().unwrap_or(p)
            }
            None => self.fallback_cwd.clone()?,
        };
        let v = self
            .probe
            .request(&dir, json!({ "subtype": subtype }))
            .inspect_err(|e| tracing::warn!("{subtype} in {}: {e:?}", dir.display()))
            .ok()?;
        let resp = &v["response"];
        (resp["subtype"] == "success").then(|| resp["response"].clone())
    }

    /// `initialize`'s `commands` in `dir`; `None` when claude did not give them.
    fn ask(&self, dir: &Path) -> Option<Vec<Value>> {
        let v = match self.probe.request(dir, json!({"subtype": "initialize"})) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("slash commands of {}: {e:?}", dir.display());
                return None;
            }
        };
        let resp = &v["response"];
        if resp["subtype"] != "success" {
            tracing::warn!(
                "slash commands of {}: initialize did not succeed",
                dir.display()
            );
            return None;
        }
        resp["response"]["commands"].as_array().cloned()
    }
}

impl Host {
    /// Slash commands for completion while connected to a Session started in `cwd`; `refresh`
    /// asks claude again even when the list is recent.
    pub async fn list_slash_commands(
        &self,
        cwd: Option<String>,
        refresh: Option<bool>,
    ) -> CmdResult<Vec<SlashCommand>> {
        let host = self.me.upgrade().ok_or_else(|| internal("host 已释放"))?;
        tokio::task::spawn_blocking(move || {
            host.slash.get(cwd.as_deref(), refresh.unwrap_or(false))
        })
        .await
        .map_err(internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::os::unix::fs::PermissionsExt;

    fn sorted(mut v: Vec<&str>) -> Vec<&str> {
        v.sort_unstable();
        v
    }

    /// Built-in commands `initialize` lists that open no panel, sent as typed. One it
    /// lists that is neither here nor in `KNOWN` is new: see whether it opens a panel (ccrpc's
    /// `probe_slash`) and put it in one or the other.
    const SENT_AS_TYPED: &[&str] = &[
        "deep-research",
        "design",
        "design-sync",
        "dataviz",
        "update-config",
        "verify",
        "debug",
        "code-review",
        // Paid beta skill: only advertised when this Session's initialize lists it.
        "eval-builder",
        "simplify",
        "batch",
        "fewer-permission-prompts",
        "doctor",
        "claude-approvals",
        "loop",
        "schedule",
        "claude-api",
        "workflow-authoring",
        "run",
        "run-skill-generator",
        "plugin-authoring",
        "agents",
        "clear",
        "compact",
        "output-style",
        "heapdump",
        "init",
        "__remote-workflow",
        "workflow-launch-exec",
        "reload-plugins",
        "reload-skills",
        "security-review",
        "insights",
        "recap",
        "design-consent",
        "design-revoke",
        "list-agents",
        "team-onboarding",
    ];

    /// Commands of `KNOWN` an API-key login's `/` menu (the one ccrpc's test reads) leaves out:
    /// for subscriptions, other accounts or features. Whether they still exist is not checked.
    const NOT_IN_MENU: &[&str] = &[
        "version",
        "privacy-settings",
        "upgrade",
        "daemon",
        "install",
        "install-github-app",
        "install-slack-app",
        "desktop",
        "session",
        "remote-control",
        "remote-env",
        "web-setup",
        "chrome",
        "cloud-plugins",
        "design-login",
        "access",
        "artifacts",
        "autofix-pr",
        "brief",
        "teleport",
        "ultraplan",
        "limit-reset",
        "big-bets",
    ];

    /// The installed claude's commands against `codeck_core::slash::KNOWN`. Since 2.1.339 claude's
    /// program is compiled ahead of time and no longer tells which commands open a panel: the
    /// commands come from its `/` menu (read by ccrpc's `mock_model_slash_menu` into the file
    /// `CODECK_SLASH_MENU` names; check.sh's ccrpc group runs both) and from `initialize`. Each
    /// command `initialize` leaves out is classified (`KNOWN` or `KNOWN_IGNORED`), each built-in
    /// it lists is in `KNOWN` or `SENT_AS_TYPED`, and each known one still exists (unless in
    /// `NOT_IN_MENU`).
    #[test]
    #[ignore = "runs the installed claude and needs the / menu ccrpc's tests read"]
    fn slash_drift() {
        use codeck_core::slash::{KNOWN_IGNORED, known_commands, known_names};
        let path = std::env::var("CODECK_SLASH_MENU").expect(
            "没设 CODECK_SLASH_MENU：先跑 ccrpc 的 mock_model_slash_menu（CODECK_SLASH_MENU_OUT 设成同一个文件），见 scripts/check.sh",
        );
        let menu: HashSet<String> = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("读不了 {path}：{e}"))
            .lines()
            .map(str::to_owned)
            .collect();
        let tmp = tempfile::tempdir().unwrap();
        let probe = ClaudeProbe::new(Duration::from_secs(30), ProbePids::default());
        let v = probe
            .request(tmp.path(), json!({"subtype": "initialize"}))
            .unwrap_or_else(|e| panic!("initialize 没有回答：{e:?}"));
        probe.shutdown();
        let commands = v["response"]["response"]["commands"]
            .as_array()
            .expect("initialize 的回答里没有 commands");
        // Each command's name and aliases.
        let listed: HashSet<&str> = commands
            .iter()
            .flat_map(|c| {
                std::iter::once(&c["name"]).chain(c["aliases"].as_array().into_iter().flatten())
            })
            .filter_map(Value::as_str)
            .collect();
        let known: HashSet<&str> = known_names().chain(KNOWN_IGNORED.iter().copied()).collect();
        let unclassified = sorted(
            menu.iter()
                .map(String::as_str)
                .filter(|n| !listed.contains(n) && !known.contains(n))
                .collect(),
        );
        let unreviewed = sorted(
            commands
                .iter()
                .filter(|c| c["builtin"] == true)
                .filter_map(|c| c["name"].as_str())
                .filter(|n| !known.contains(n) && !SENT_AS_TYPED.contains(n))
                .collect(),
        );
        let gone = sorted(
            known_commands()
                .filter(|n| !menu.contains(*n) && !listed.contains(n) && !NOT_IN_MENU.contains(n))
                .collect(),
        );
        let mut problems = Vec::new();
        if !unclassified.is_empty() {
            problems.push(format!(
                "这些终端命令 initialize 不列，还没归类（写进 codeck-core 的 slash.rs：KNOWN 或 KNOWN_IGNORED）：{unclassified:?}"
            ));
        }
        if !unreviewed.is_empty() {
            problems.push(format!(
                "initialize 新列出的内置命令，看它会不会开面板，归进 KNOWN 或这里的 SENT_AS_TYPED：{unreviewed:?}"
            ));
        }
        if !gone.is_empty() {
            problems.push(format!(
                "KNOWN 里的这些命令在 / 菜单与 initialize 里都没有了：{gone:?}"
            ));
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    fn script(dir: &Path, body: &str) -> PathBuf {
        let p = dir.join("claude");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    /// A fake claude: counts its runs in `runs`, writes its pid to `pid`, waits `delay`, then answers
    /// the request with `commands` (a JSON array; `-` exits without answering).
    fn fake(dir: &Path, commands: &str, delay: &str) -> (PathBuf, PathBuf) {
        let runs = dir.join("runs");
        let body = format!(
            r#"echo x >> '{runs}'
echo $$ > '{pid}'
IFS= read -r req_line
req_id=${{req_line#*\"request_id\":\"}}
req_id=${{req_id%%\"*}}
sleep {delay}
[ '{commands}' = '-' ] && exit 0
printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"commands":{commands}}}}}}}\n' "$req_id""#,
            runs = runs.display(),
            pid = dir.join("pid").display(),
        );
        (script(dir, &body), runs)
    }

    fn catalog(bin: PathBuf, pids: ProbePids) -> SlashCatalog {
        let env = HashMap::from([("PATH".to_owned(), "/usr/bin:/bin".to_owned())]);
        let probe = ClaudeProbe::for_test(
            bin,
            env,
            Duration::from_secs(5),
            Duration::from_millis(50),
            pids,
        );
        SlashCatalog::with(probe, None, TTL)
    }

    fn runs(path: &Path) -> usize {
        std::fs::read_to_string(path)
            .map(|t| t.lines().count())
            .unwrap_or(0)
    }

    const LISTED: &str = r#"[{"name":"greet","description":"Say hi (project)","descriptionEnding":" (project)","argumentHint":"<name>"},{"name":"compact","description":"Free up context","builtin":true}]"#;

    fn has(list: &[SlashCommand], name: &str) -> bool {
        list.iter().any(|c| c.name == name)
    }

    #[test]
    fn keeps_each_directorys_list_and_asks_again_on_refresh() {
        let tmp = tempfile::tempdir().unwrap();
        let (bin, ran) = fake(tmp.path(), LISTED, "0");
        let cat = catalog(bin, ProbePids::default());
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let a = a.to_str().unwrap();

        let list = cat.get(Some(a), false);
        assert!(has(&list, "greet") && has(&list, "compact") && has(&list, "rewind"));
        cat.get(Some(a), false);
        assert_eq!(runs(&ran), 1);
        cat.get(Some(a), true);
        assert_eq!(runs(&ran), 2);
        cat.get(b.to_str(), false);
        assert_eq!(runs(&ran), 3);
    }

    #[test]
    fn callers_for_one_directory_share_a_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let (bin, ran) = fake(tmp.path(), LISTED, "0.3");
        let cat = Arc::new(catalog(bin, ProbePids::default()));
        let dir = tmp.path().to_str().unwrap().to_owned();
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let (cat, dir) = (cat.clone(), dir.clone());
                std::thread::spawn(move || cat.get(Some(&dir), false))
            })
            .collect();
        for h in handles {
            assert!(has(&h.join().unwrap(), "greet"));
        }
        assert_eq!(runs(&ran), 1);
    }

    #[test]
    fn probes_for_different_directories_never_overlap() {
        let tmp = tempfile::tempdir().unwrap();
        let lock = tmp.path().join("lock");
        let overlaps = tmp.path().join("overlaps");
        // `mkdir` fails while another probe holds the lock.
        let body = format!(
            r#"mkdir '{lock}' 2>/dev/null || echo x >> '{overlaps}'
IFS= read -r req_line
req_id=${{req_line#*\"request_id\":\"}}
req_id=${{req_id%%\"*}}
sleep 0.2
rmdir '{lock}' 2>/dev/null
printf '{{"type":"control_response","response":{{"subtype":"success","request_id":"%s","response":{{"commands":[]}}}}}}\n' "$req_id""#,
            lock = lock.display(),
            overlaps = overlaps.display(),
        );
        let cat = Arc::new(catalog(script(tmp.path(), &body), ProbePids::default()));
        let handles: Vec<_> = (0..4)
            .map(|i| {
                let dir = tmp.path().join(format!("d{i}"));
                std::fs::create_dir_all(&dir).unwrap();
                let cat = cat.clone();
                std::thread::spawn(move || {
                    if i % 2 == 0 {
                        cat.get(dir.to_str(), false);
                    } else {
                        cat.request(dir.to_str(), "get_status");
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        assert!(!overlaps.exists(), "two probes ran at once");
    }

    #[test]
    fn without_an_answer_the_last_list_or_the_known_commands() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().to_str().unwrap().to_owned();
        // Never answered: the known built-in commands, not cached.
        let (bin, ran) = fake(tmp.path(), "-", "0");
        let cat = catalog(bin.clone(), ProbePids::default());
        let list = cat.get(Some(&dir), false);
        assert_eq!(list, slash_commands(None));
        cat.get(Some(&dir), false);
        assert_eq!(runs(&ran), 2);

        // Answered once, then not (`commands` missing): the last list stays.
        let (bin, _) = fake(tmp.path(), LISTED, "0");
        let cat = catalog(bin, ProbePids::default());
        assert!(has(&cat.get(Some(&dir), false), "greet"));
        fake(tmp.path(), "null", "0");
        assert!(has(&cat.get(Some(&dir), true), "greet"));
    }

    #[test]
    fn a_probes_pid_is_registered_while_it_runs() {
        let tmp = tempfile::tempdir().unwrap();
        let (bin, _) = fake(tmp.path(), LISTED, "1");
        let pids = ProbePids::default();
        let cat = Arc::new(catalog(bin, pids.clone()));
        let dir = tmp.path().to_str().unwrap().to_owned();
        let t = {
            let cat = cat.clone();
            std::thread::spawn(move || cat.get(Some(&dir), false))
        };
        let pid_file = tmp.path().join("pid");
        let deadline = Instant::now() + Duration::from_secs(3);
        let pid: u32 = loop {
            if let Some(p) = std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse().ok())
            {
                break p;
            }
            assert!(Instant::now() < deadline, "probe never started");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(pids.lock().contains(&pid));
        t.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while pids.lock().contains(&pid) {
            assert!(
                Instant::now() < deadline,
                "pid stayed registered after the probe"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
