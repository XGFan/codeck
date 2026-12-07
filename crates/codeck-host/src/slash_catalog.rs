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

    /// A JS identifier or string literal at the start of `s`.
    enum Value<'a> {
        Str(&'a str),
        Ident(&'a str),
    }

    fn value_at(s: &str) -> Option<Value<'_>> {
        if let Some(rest) = s.strip_prefix('"') {
            return rest.find('"').map(|e| Value::Str(&rest[..e]));
        }
        let end = s
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '$'))
            .unwrap_or(s.len());
        (end > 0).then(|| Value::Ident(&s[..end]))
    }

    /// `var X="…"`'s string; one-letter names are a function's parameters, not resolved.
    fn var_string<'a>(program: &'a str, ident: &str) -> Option<&'a str> {
        if ident.len() < 2 {
            return None;
        }
        let at = program.find(&format!("var {ident}=\""))? + ident.len() + 6;
        program[at..].find('"').map(|e| &program[at..at + e])
    }

    fn name_of<'a>(program: &'a str, v: Value<'a>) -> Option<&'a str> {
        match v {
            Value::Str(s) => Some(s),
            Value::Ident(i) => var_string(program, i),
        }
    }

    fn looks_like_command(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 40
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    }

    /// Where the object around byte `i` begins (after its `{`), looking back past nested `{…}` (up to 2000 bytes).
    fn object_start(program: &str, i: usize) -> Option<usize> {
        let bytes = program.as_bytes();
        let mut depth = 0usize;
        for j in (i.saturating_sub(2000)..i).rev() {
            match bytes[j] {
                b'}' => depth += 1,
                b'{' if depth == 0 => return Some(j + 1),
                b'{' => depth -= 1,
                _ => {}
            }
        }
        None
    }

    /// The largest char boundary of `s` at or before `i`.
    fn floor(s: &str, mut i: usize) -> usize {
        i = i.min(s.len());
        while !s.is_char_boundary(i) {
            i -= 1;
        }
        i
    }

    /// Where the object whose body starts at `start` ends (its `}`), up to 4000 bytes on, skipping string literals.
    fn object_end(program: &str, start: usize) -> usize {
        let bytes = program.as_bytes();
        let limit = floor(program, start + 4000);
        let (mut depth, mut quote, mut j) = (0usize, None::<u8>, start);
        while j < limit {
            let b = bytes[j];
            match quote {
                Some(_) if b == b'\\' => j += 1,
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None => match b {
                    b'"' | b'\'' | b'`' => quote = Some(b),
                    b'{' => depth += 1,
                    b'}' if depth == 0 => return j,
                    b'}' => depth -= 1,
                    _ => {}
                },
            }
            j += 1;
        }
        limit
    }

    /// The object at `start` is what a function returns and `ident` is one of its parameters
    /// (`function JVn(e,o,s){return{…,name:e}}`).
    fn returned_from_function_of(program: &str, start: usize, ident: &str) -> bool {
        let Some(before) = program[..start.saturating_sub(1)].strip_suffix("){return") else {
            return false;
        };
        before
            .rfind('(')
            .is_some_and(|p| before[p + 1..].split(',').any(|a| a.trim() == ident))
    }

    /// The value after the object's own `name:` (not a nested object's), skipping string literals.
    fn own_name(body: &str) -> Option<&str> {
        let bytes = body.as_bytes();
        let (mut depth, mut quote, mut j) = (0usize, None::<u8>, 0);
        while j < bytes.len() {
            let b = bytes[j];
            match quote {
                Some(_) if b == b'\\' => j += 1,
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None => match b {
                    b'"' | b'\'' | b'`' => quote = Some(b),
                    b'{' | b'[' | b'(' => depth += 1,
                    b'}' | b']' | b')' => depth = depth.saturating_sub(1),
                    b'n' if depth == 0
                        && body[j..].starts_with("name:")
                        && (j == 0 || matches!(bytes[j - 1], b',' | b'{')) =>
                    {
                        return Some(&body[j + 5..]);
                    }
                    _ => {}
                },
            }
            j += 1;
        }
        None
    }

    /// What a `type:"local-jsx"` object says about its name.
    enum Panel {
        Named(String),
        /// Made by a factory from its parameter (`{type:"local-jsx",name:e,…}`): its callers name it.
        Factory,
        Unread(String),
    }

    fn panel_at(program: &str, i: usize) -> Panel {
        let snippet = || {
            let mut s = i.saturating_sub(80);
            while !program.is_char_boundary(s) {
                s += 1;
            }
            Panel::Unread(program[s..floor(program, i + 40)].to_owned())
        };
        let Some(start) = object_start(program, i) else {
            return snippet();
        };
        let body = &program[start..object_end(program, start)];
        let value = match own_name(body) {
            Some(rest) => value_at(rest),
            // `{...base,type:"local-jsx"}`: the base object's name.
            None => body
                .strip_prefix("...")
                .and_then(value_at)
                .and_then(|v| match v {
                    Value::Ident(b) => {
                        let at = program.find(&format!("{b}={{name:"))? + b.len() + 7;
                        value_at(&program[at..])
                    }
                    Value::Str(_) => None,
                }),
        };
        match value {
            Some(Value::Ident(p)) if returned_from_function_of(program, start, p) => Panel::Factory,
            Some(v) => match name_of(program, v).filter(|n| looks_like_command(n)) {
                Some(n) => Panel::Named(n.to_owned()),
                None => snippet(),
            },
            None => snippet(),
        }
    }

    /// The commands claude defines with `type:"local-jsx"` (they open a panel in the terminal): the object's own
    /// `name`, before or after the type, a string or a variable (`var X="…"`), or for `{...base,type:"local-jsx"}` the
    /// base object's. With what could not be read; a factory's objects are left to its callers.
    fn panel_commands(program: &str) -> (HashSet<String>, Vec<String>) {
        let (mut names, mut unread) = (HashSet::new(), Vec::new());
        for (i, _) in program.match_indices(r#"type:"local-jsx""#) {
            match panel_at(program, i) {
                Panel::Named(n) => {
                    names.insert(n);
                }
                Panel::Factory => {}
                Panel::Unread(s) => unread.push(s),
            }
        }
        (names, unread)
    }

    #[test]
    fn reads_the_panel_commands_however_they_are_written() {
        let program = concat!(
            r#"a={type:"local-jsx",name:"plain",description:"x"};"#,
            r#"b={name:"before",policyGate:{policy:"p",name:"nested"},immediate:(e)=>{return e},type:"local-jsx"};"#,
            r#"var Ate="by-var";c={type:"local-jsx",name:Ate};"#,
            r#"var Pvt="spread";var dYn={name:Pvt,description:"y"},uYn={...dYn,type:"local-jsx"};"#,
            r#"function JVn(e,o){return{type:"local-jsx",name:e,description:`${o} moved`}}"#,
            r#"d={description:"name:\"fake\"",type:"local-jsx",name:"after"};"#,
            r#"z={type:"local-jsx",name:Unknown9};"#,
            r#"y={type:"local-jsx",name:a};"#,
            r#"w={type:"local-jsx",description:"a } in text",name:"braced"};"#,
        );
        let (names, unread) = panel_commands(program);
        let mut names: Vec<_> = names.into_iter().collect();
        names.sort();
        assert_eq!(
            names,
            ["after", "before", "braced", "by-var", "plain", "spread"]
        );
        // Not a factory's parameter: a one-letter variable is not read (it could be any `var a`), so it is reported.
        assert_eq!(unread.len(), 2, "{unread:?}");
        assert!(unread[0].contains("Unknown9") && unread[1].contains("name:a"));
        // Cut where a character starts.
        let wide = format!("{}{{type:\"local-jsx\",name:Q}}", "名".repeat(40));
        assert_eq!(panel_commands(&wide).1.len(), 1);
    }

    /// The strings right after `marker` up to the next `"` that look like command names.
    fn names_after(program: &str, marker: &str) -> HashSet<String> {
        program
            .match_indices(marker)
            .filter_map(|(i, _)| {
                let rest = &program[i + marker.len()..];
                rest.find('"').map(|e| &rest[..e])
            })
            .filter(|n| looks_like_command(n))
            .map(str::to_owned)
            .collect()
    }

    /// The installed claude's terminal commands against `codeck_core::slash::KNOWN`: each command
    /// that opens a panel (`type:"local-jsx"`) is classified there or in `KNOWN_IGNORED`, and each
    /// known one still exists. Run when claude changes (check.sh's ccrpc group):
    /// `cargo test -p codeck-host --lib slash_drift -- --ignored --nocapture`.
    #[test]
    #[ignore = "runs the installed claude and reads its program"]
    fn slash_drift() {
        use codeck_core::slash::{KNOWN_IGNORED, known_commands, known_names};
        let env = crate::ccrpc::env::login_env();
        let bin = crate::ccrpc::env::tool_path(&env, "claude");
        let real = std::fs::canonicalize(&bin)
            .unwrap_or_else(|e| panic!("找不到 claude（{}）：{e}", bin.display()));
        let bytes = std::fs::read(&real).unwrap();
        let program = String::from_utf8_lossy(&bytes);
        let (panels, unread) = panel_commands(&program);
        assert!(
            panels.len() > 20,
            "没从 {} 里读出终端命令（{} 个）：claude 的程序格式可能变了，改 panel_commands",
            real.display(),
            panels.len()
        );
        assert!(
            unread.is_empty(),
            "{} 处开面板的命令读不出名字，看看是什么写法、改 panel_commands：\n{}",
            unread.len(),
            unread.join("\n")
        );
        let tmp = tempfile::tempdir().unwrap();
        let probe = ClaudeProbe::new(Duration::from_secs(30), ProbePids::default());
        let v = probe
            .request(tmp.path(), json!({"subtype": "initialize"}))
            .unwrap_or_else(|e| panic!("initialize 没有回答：{e:?}"));
        probe.shutdown();
        let listed: HashSet<String> = v["response"]["response"]["commands"]
            .as_array()
            .expect("initialize 的回答里没有 commands")
            .iter()
            .filter_map(|c| c["name"].as_str().map(str::to_owned))
            .collect();
        let known: HashSet<&str> = known_names().chain(KNOWN_IGNORED.iter().copied()).collect();
        let mut unclassified: Vec<&String> = panels
            .iter()
            .filter(|n| !known.contains(n.as_str()))
            .collect();
        unclassified.sort();
        let names = names_after(&program, r#"name:""#);
        let gone: Vec<&str> = known_commands()
            .filter(|n| !names.contains(*n) && !panels.contains(*n) && !listed.contains(*n))
            .collect();
        let mut problems = Vec::new();
        if !unclassified.is_empty() {
            problems.push(format!(
                "这些终端命令会开面板，还没归类（写进 codeck-core 的 slash.rs：KNOWN 或 KNOWN_IGNORED）：{unclassified:?}"
            ));
        }
        if !gone.is_empty() {
            problems.push(format!(
                "KNOWN 里的这些命令在 {} 里已经没有了：{gone:?}",
                real.display()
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
