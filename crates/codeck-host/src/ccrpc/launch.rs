//! How CoDeck starts claude (new Session, Resume, Fork, `codeck new`): launch rules (「设置 › ccrpc › 启动参数」),
//! extra claude arguments for Sessions in a directory or below it, like a shell wrapper that adds `--add-dir` by
//! working directory; while 缓存保活 is on, claude's idle compaction off; and while the OTel receiver listens, the
//! `env` that sends claude's OTel events there (ADR-0024), unless the user configured telemetry themselves.

use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::Path;

use crate::settings::{LaunchRule, Settings};

/// claude's settings CoDeck adds while 缓存保活 is on: claude's idle compaction (on by default since 2.1.332)
/// compacts a Session of 200k tokens or more about 54 minutes after its last request, and the keep-alive's
/// `/btw` does not put that off.
pub const KEEP_ALIVE_SETTINGS: &str = r#"{"idleCompaction":false}"#;

/// What starting claude takes from the settings.
pub struct Launch<'a> {
    pub rules: &'a [LaunchRule],
    /// 「新开的 Pane：隐藏」.
    pub hidden: bool,
    /// 缓存保活 is on.
    pub keep_alive: bool,
    /// The OTLP/HTTP logs endpoint of CoDeck's receiver, once it listens.
    pub otel_endpoint: Option<String>,
}

/// The variable with the endpoint claude sends its logs to.
const LOGS_ENDPOINT: &str = "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT";

/// Where macOS keeps the managed settings of claude.
const MANAGED_SETTINGS: &str = "/Library/Application Support/ClaudeCode/managed-settings.json";

impl<'a> Launch<'a> {
    pub fn new(s: &'a Settings) -> Self {
        Self {
            rules: &s.launch_rules,
            hidden: s.hide_new_panes,
            keep_alive: s.keep_alive_minutes() > 0,
            otel_endpoint: crate::otel::endpoint(),
        }
    }

    /// claude's arguments for a Session in `cwd`: the launch rule's, and among claude's settings (see
    /// [`merge_settings`]) `"idleCompaction": false` while 缓存保活 is on, and the OTel `env` while the receiver
    /// is up and no telemetry is configured elsewhere ([`telemetry_configured`]).
    pub fn claude_args(
        &self,
        cwd: &Path,
        env: &HashMap<String, String>,
    ) -> Result<Vec<String>, String> {
        self.claude_args_with(cwd, env, Path::new(MANAGED_SETTINGS))
    }

    fn claude_args_with(
        &self,
        cwd: &Path,
        env: &HashMap<String, String>,
        managed: &Path,
    ) -> Result<Vec<String>, String> {
        let mut args = args_for(self.rules, cwd, env)?;
        let mut add = Map::new();
        if self.keep_alive {
            add.insert("idleCompaction".into(), false.into());
        }
        // A settings file would be passed inline: its contents, maybe credentials, on claude's command line.
        let in_a_file = settings_flag(&args)
            .is_some_and(|(i, prefix)| !args[i][prefix.len()..].trim_start().starts_with('{'));
        if let Some(endpoint) = &self.otel_endpoint
            && !in_a_file
            && !telemetry_configured(&args, cwd, env, managed, endpoint)
        {
            add.insert(
                "env".into(),
                json!({
                    "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
                    "OTEL_LOGS_EXPORTER": "otlp",
                    "OTEL_METRICS_EXPORTER": "none",
                    "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL": "http/json",
                    LOGS_ENDPOINT: endpoint,
                }),
            );
        }
        if !add.is_empty() {
            merge_settings(&mut args, cwd, add);
        }
        Ok(args)
    }
}

/// Puts `add` into claude's settings in `args`, merged with what is there rather than in its place: into the
/// `--settings` claude keeps ([`settings_flag`]), a file read now and its JSON passed instead. Keys it has
/// already stay as they are (`env` is merged key by key); one that is not a JSON object is left as it is. With no
/// `--settings`, one holding `add` goes in front.
fn merge_settings(args: &mut Vec<String>, cwd: &Path, add: Map<String, Value>) {
    let Some((i, prefix)) = settings_flag(args) else {
        args.splice(
            0..0,
            ["--settings".to_string(), Value::Object(add).to_string()],
        );
        return;
    };
    let Some(mut settings) = settings_object(&args[i][prefix.len()..], cwd) else {
        return;
    };
    let before = settings.clone();
    for (key, value) in add {
        match (settings.get_mut(&key), value) {
            (None, value) => {
                settings.insert(key, value);
            }
            (Some(Value::Object(have)), Value::Object(new)) if key == "env" => {
                for (k, v) in new {
                    have.entry(k).or_insert(v);
                }
            }
            _ => {}
        }
    }
    if settings != before {
        args[i] = format!("{prefix}{}", Value::Object(settings));
    }
}

/// Whether the user has telemetry set up: `CLAUDE_CODE_ENABLE_TELEMETRY` or an `OTEL_*` key in the `env` of the
/// login shell, the `--settings` in `args`, claude's settings in its config directory (`CLAUDE_CONFIG_DIR`, else
/// `$HOME/.claude`), `cwd`'s `.claude/settings.json` and `settings.local.json`, or the `managed` settings. A
/// settings file that exists but cannot be read as a JSON object counts too. An environment that sends logs to
/// `endpoint`, CoDeck's own, does not: CoDeck was opened from a Session it started, whose environment `open` hands on.
fn telemetry_configured(
    args: &[String],
    cwd: &Path,
    env: &HashMap<String, String>,
    managed: &Path,
    endpoint: &str,
) -> bool {
    let ours = env.get(LOGS_ENDPOINT).is_some_and(|e| e == endpoint);
    if !ours && env.keys().any(|k| is_telemetry_key(k)) {
        return true;
    }
    if let Some((i, prefix)) = settings_flag(args)
        && let Some(settings) = settings_object(&args[i][prefix.len()..], cwd)
        && env_claims_telemetry(&settings)
    {
        return true;
    }
    // As ccrpc finds it: an empty variable is no variable.
    let var = |k: &str| env.get(k).filter(|v| !v.is_empty());
    let config_dir = var("CLAUDE_CONFIG_DIR")
        .map(|d| Path::new(d).to_path_buf())
        .or_else(|| var("HOME").map(|h| Path::new(h).join(".claude")));
    config_dir
        .into_iter()
        .map(|d| d.join("settings.json"))
        .chain([
            cwd.join(".claude/settings.json"),
            cwd.join(".claude/settings.local.json"),
            managed.to_path_buf(),
        ])
        .any(|p| file_claims_telemetry(&p))
}

fn is_telemetry_key(key: &str) -> bool {
    key == "CLAUDE_CODE_ENABLE_TELEMETRY" || key.starts_with("OTEL_")
}

/// Whether the `env` in a settings object has a telemetry key (or is not an object, which claude may read in a
/// way we do not know).
fn env_claims_telemetry(settings: &Map<String, Value>) -> bool {
    settings.get("env").is_some_and(|e| {
        e.as_object()
            .is_none_or(|o| o.keys().any(|k| is_telemetry_key(k)))
    })
}

/// [`env_claims_telemetry`] for a settings file; one that is there but not a regular file of at most 1 MiB, or
/// unreadable, or not an object, does (a directory's own settings may come from a repository cloned).
fn file_claims_telemetry(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Err(e) => return e.kind() != std::io::ErrorKind::NotFound,
        Ok(m) if !m.is_file() || m.len() > 1 << 20 => return true,
        Ok(_) => {}
    }
    match std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    {
        Some(Value::Object(o)) => env_claims_telemetry(&o),
        _ => true,
    }
}

/// The `--settings` claude keeps among its arguments `args`, the last one (`--settings X` or `--settings=X`): the
/// index of the argument holding its value, and what comes before the value there.
pub(crate) fn settings_flag(args: &[String]) -> Option<(usize, &'static str)> {
    (0..args.len()).rev().find_map(|i| {
        if args[i] == "--settings" {
            (i + 1 < args.len()).then_some((i + 1, ""))
        } else {
            args[i]
                .starts_with("--settings=")
                .then_some((i, "--settings="))
        }
    })
}

/// A `--settings` value as claude reads it: JSON when it starts with `{`, else a file relative to `cwd`; None when it
/// is not a JSON object.
pub(crate) fn settings_object(
    value: &str,
    cwd: &Path,
) -> Option<serde_json::Map<String, serde_json::Value>> {
    let text = if value.trim_start().starts_with('{') {
        value.to_string()
    } else {
        std::fs::read_to_string(cwd.join(value)).ok()?
    };
    serde_json::from_str(&text).ok()
}

/// The arguments of the most specific rule whose directory is `cwd` or one of its ancestors (whole path
/// components: `/a/b` does not cover `/a/bc`), expanded with `env`; none when no rule covers it.
pub fn args_for(
    rules: &[LaunchRule],
    cwd: &Path,
    env: &HashMap<String, String>,
) -> Result<Vec<String>, String> {
    let Some(rule) = rules
        .iter()
        .filter(|r| cwd.starts_with(&r.dir))
        .max_by_key(|r| Path::new(&r.dir).components().count())
    else {
        return Ok(Vec::new());
    };
    split(&rule.args, env).map_err(|e| format!("{} 的启动参数{e}", rule.dir))
}

/// What 「保存」 stores: trimmed, rules without arguments dropped. Fails on a relative or repeated directory
/// or arguments that do not split or expand with `env`.
pub fn normalize(
    rules: Vec<LaunchRule>,
    env: &HashMap<String, String>,
) -> Result<Vec<LaunchRule>, String> {
    let mut out: Vec<LaunchRule> = Vec::new();
    for r in rules {
        let dir = r.dir.trim().trim_end_matches('/').to_string();
        let args = r.args.trim().to_string();
        if args.is_empty() {
            continue;
        }
        if !Path::new(&dir).is_absolute() {
            return Err(format!("{dir} 不是绝对路径"));
        }
        if out.iter().any(|o| o.dir == dir) {
            return Err(format!("{dir} 重复了"));
        }
        split(&args, env).map_err(|e| format!("{dir} 的启动参数{e}"))?;
        out.push(LaunchRule { dir, args });
    }
    Ok(out)
}

/// Shell-style words: whitespace separates, `'…'` is literal, `"…"` and bare text expand `$VAR` / `${VAR}`
/// from `env`, `\` escapes the next character (in `"…"` only `"`, `\`, `$`), and an unquoted `~` at the start
/// of a word or right after its first `=` (`--add-dir=~/x`) becomes `$HOME` when followed by `/` or the end.
/// Errors (as the rest of a sentence) on an unpaired quote or a variable `env` does not have.
fn split(s: &str, env: &HashMap<String, String>) -> Result<Vec<String>, String> {
    let var = |name: &str| {
        env.get(name)
            .cloned()
            .ok_or_else(|| format!("里的环境变量 {name} 在登录 shell 里没有"))
    };
    let mut words = Vec::new();
    let mut cur: Option<String> = None;
    // Whether the current word has had an unquoted `=` yet (for `~` after the first one).
    let mut seen_eq = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            c if c.is_whitespace() => {
                if let Some(w) = cur.take() {
                    words.push(w);
                }
                seen_eq = false;
            }
            '\'' => {
                let w = cur.get_or_insert_with(String::new);
                loop {
                    match it.next() {
                        Some('\'') => break,
                        Some(c) => w.push(c),
                        None => return Err("有没配对的引号".into()),
                    }
                }
            }
            '"' => {
                cur.get_or_insert_with(String::new);
                loop {
                    match it.next() {
                        Some('"') => break,
                        Some('\\') if matches!(it.peek(), Some('"' | '\\' | '$')) => {
                            let n = it.next().unwrap();
                            cur.as_mut().unwrap().push(n);
                        }
                        Some('$') => {
                            let v = dollar(&mut it, &var)?;
                            cur.as_mut().unwrap().push_str(&v);
                        }
                        Some(c) => cur.as_mut().unwrap().push(c),
                        None => return Err("有没配对的引号".into()),
                    }
                }
            }
            '\\' => {
                let w = cur.get_or_insert_with(String::new);
                if let Some(n) = it.next() {
                    w.push(n);
                }
            }
            '$' => {
                let v = dollar(&mut it, &var)?;
                cur.get_or_insert_with(String::new).push_str(&v);
            }
            '~' if (cur.is_none()
                || (seen_eq && cur.as_deref().is_some_and(|w| w.ends_with('='))))
                && it.peek().is_none_or(|n| *n == '/' || n.is_whitespace()) =>
            {
                let home = var("HOME")?;
                cur.get_or_insert_with(String::new).push_str(&home);
            }
            '=' => {
                seen_eq = true;
                cur.get_or_insert_with(String::new).push('=');
            }
            c => cur.get_or_insert_with(String::new).push(c),
        }
    }
    if let Some(w) = cur {
        words.push(w);
    }
    Ok(words)
}

/// After a `$`: `NAME` or `{NAME}` expanded with `var`; a `$` not followed by a name stays a `$`.
fn dollar(
    it: &mut std::iter::Peekable<std::str::Chars>,
    var: &impl Fn(&str) -> Result<String, String>,
) -> Result<String, String> {
    let is_name = |c: char| c == '_' || c.is_ascii_alphanumeric();
    if it.peek() == Some(&'{') {
        it.next();
        let mut name = String::new();
        loop {
            match it.next() {
                Some('}') => break,
                Some(c) if is_name(c) => name.push(c),
                _ => return Err("里的 ${…} 没写完整".into()),
            }
        }
        return var(&name);
    }
    if !it
        .peek()
        .is_some_and(|c| *c == '_' || c.is_ascii_alphabetic())
    {
        return Ok("$".into());
    }
    let mut name = String::new();
    while let Some(&c) = it.peek() {
        if !is_name(c) {
            break;
        }
        name.push(c);
        it.next();
    }
    var(&name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(dir: &str, args: &str) -> LaunchRule {
        LaunchRule {
            dir: dir.into(),
            args: args.into(),
        }
    }

    fn env() -> HashMap<String, String> {
        HashMap::from([
            ("HOME".to_string(), "/Users/me".to_string()),
            ("EXTRA".to_string(), "/opt/extra".to_string()),
        ])
    }

    #[test]
    fn deepest_covering_directory_wins() {
        let rules = [
            rule("/Users/me/Developer", "--add-dir=$HOME/Developer/extra"),
            rule(
                "/Users/me/Developer/work",
                "--add-dir '/Users/me/work extra' --model sonnet",
            ),
        ];
        let at = |p: &str| args_for(&rules, Path::new(p), &env()).unwrap();
        assert_eq!(
            at("/Users/me/Developer"),
            ["--add-dir=/Users/me/Developer/extra"]
        );
        assert_eq!(
            at("/Users/me/Developer/app/src"),
            ["--add-dir=/Users/me/Developer/extra"]
        );
        assert_eq!(
            at("/Users/me/Developer/work/api"),
            ["--add-dir", "/Users/me/work extra", "--model", "sonnet"]
        );
        // Whole components only, and nothing outside every rule.
        assert!(at("/Users/me/Developer2").is_empty());
        assert!(at("/Users/me").is_empty());
    }

    #[test]
    fn keep_alive_turns_idle_compaction_off_before_the_rules_arguments() {
        let rules = [rule("/w", "--add-dir /x")];
        let launch = |keep_alive| Launch {
            rules: &rules,
            hidden: false,
            keep_alive,
            otel_endpoint: None,
        };
        let at = |l: Launch, p: &str| l.claude_args(Path::new(p), &env()).unwrap();
        assert_eq!(
            at(launch(true), "/w/a"),
            [
                "--settings",
                r#"{"idleCompaction":false}"#,
                "--add-dir",
                "/x"
            ]
        );
        assert_eq!(at(launch(false), "/w/a"), ["--add-dir", "/x"]);
        assert_eq!(
            at(launch(true), "/elsewhere"),
            ["--settings", r#"{"idleCompaction":false}"#]
        );
        // On unless 缓存保活 is off.
        let off = Settings {
            keep_alive_minutes: Some(0),
            ..Settings::default()
        };
        assert!(!Launch::new(&off).keep_alive);
        assert!(Launch::new(&Settings::default()).keep_alive);
    }

    #[test]
    fn keep_alive_merges_into_the_settings_claude_keeps() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("s.json"), r#"{"model":"opus"}"#).unwrap();
        let off = |args: &[&str]| {
            let mut a: Vec<String> = args.iter().map(|s| s.to_string()).collect();
            merge_settings(
                &mut a,
                d.path(),
                json!({"idleCompaction": false})
                    .as_object()
                    .unwrap()
                    .clone(),
            );
            a
        };
        let json = |s: &str| serde_json::from_str::<serde_json::Value>(s).unwrap();
        let merged = serde_json::json!({ "model": "opus", "idleCompaction": false });
        // JSON, in either form, or a file relative to the Session's directory (passed as JSON): merged.
        let a = off(&["--add-dir", "/x", "--settings", r#"{"model":"opus"}"#]);
        assert_eq!(a[..3], ["--add-dir", "/x", "--settings"]);
        assert_eq!(json(&a[3]), merged);
        let a = off(&[r#"--settings={"model":"opus"}"#]);
        assert_eq!(json(a[0].strip_prefix("--settings=").unwrap()), merged);
        assert_eq!(json(&off(&["--settings", "s.json"])[1]), merged);
        // claude keeps the last one: it goes there, the earlier one untouched.
        let a = off(&["--settings", r#"{"a":1}"#, "--settings", r#"{"b":2}"#]);
        assert_eq!(a[1], r#"{"a":1}"#);
        assert_eq!(
            json(&a[3]),
            serde_json::json!({ "b": 2, "idleCompaction": false })
        );
        // Its own idleCompaction, a file not there, or not a JSON object: as it is.
        for kept in [
            &["--settings", r#"{"idleCompaction":true}"#][..],
            &["--settings", "missing.json"],
            &["--settings", "{oops"],
        ] {
            assert_eq!(off(kept), kept);
        }
    }

    const ENDPOINT: &str = "http://127.0.0.1:38472/v1/logs";

    fn otel_launch(keep_alive: bool, endpoint: Option<&str>) -> Launch<'static> {
        Launch {
            rules: &[],
            hidden: false,
            keep_alive,
            otel_endpoint: endpoint.map(String::from),
        }
    }

    /// Everything the launch reads is under `d`: HOME, cwd and the managed settings.
    struct Dirs {
        d: tempfile::TempDir,
    }

    impl Dirs {
        fn new() -> Self {
            Self {
                d: tempfile::tempdir().unwrap(),
            }
        }
        fn home(&self) -> std::path::PathBuf {
            self.d.path().join("home")
        }
        fn cwd(&self) -> std::path::PathBuf {
            self.d.path().join("cwd")
        }
        fn managed(&self) -> std::path::PathBuf {
            self.d.path().join("managed.json")
        }
        fn put(&self, path: std::path::PathBuf, text: &str) {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        fn env(&self) -> HashMap<String, String> {
            HashMap::from([("HOME".to_string(), self.home().display().to_string())])
        }
        fn args(&self, l: &Launch, rule_args: &str, env: &HashMap<String, String>) -> Vec<String> {
            let rules = [rule("/", rule_args)];
            let l = Launch {
                rules: &rules,
                hidden: l.hidden,
                keep_alive: l.keep_alive,
                otel_endpoint: l.otel_endpoint.clone(),
            };
            l.claude_args_with(&self.cwd(), env, &self.managed())
                .unwrap()
        }
    }

    fn otel_env() -> serde_json::Value {
        json!({
            "CLAUDE_CODE_ENABLE_TELEMETRY": "1",
            "OTEL_LOGS_EXPORTER": "otlp",
            "OTEL_METRICS_EXPORTER": "none",
            "OTEL_EXPORTER_OTLP_LOGS_PROTOCOL": "http/json",
            "OTEL_EXPORTER_OTLP_LOGS_ENDPOINT": ENDPOINT,
        })
    }

    fn parse(s: &str) -> serde_json::Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn otel_env_goes_into_the_settings_next_to_idle_compaction() {
        let t = Dirs::new();
        let on = otel_launch(true, Some(ENDPOINT));
        // No --settings: one in front, with both.
        let a = t.args(&on, "--add-dir /x", &t.env());
        assert_eq!(a[0], "--settings");
        assert_eq!(
            parse(&a[1]),
            json!({ "idleCompaction": false, "env": otel_env() })
        );
        assert_eq!(a[2..], ["--add-dir", "/x"]);
        // 缓存保活 off: the env alone; no receiver: no env.
        let a = t.args(&otel_launch(false, Some(ENDPOINT)), "", &t.env());
        assert_eq!(parse(&a[1]), json!({ "env": otel_env() }));
        let a = t.args(&otel_launch(true, None), "", &t.env());
        assert_eq!(a[1], KEEP_ALIVE_SETTINGS);
        assert!(t.args(&otel_launch(false, None), "", &t.env()).is_empty());
    }

    #[test]
    fn otel_env_merges_into_the_settings_claude_keeps() {
        let t = Dirs::new();
        t.put(
            t.cwd().join("s.json"),
            r#"{"model":"opus","env":{"A":"1"}}"#,
        );
        let on = otel_launch(true, Some(ENDPOINT));
        let mut with_a = otel_env();
        with_a["A"] = "1".into();
        // Without an env: one is added; with one: merged, its keys kept.
        let a = t.args(&on, r#"--settings '{"model":"opus"}'"#, &t.env());
        assert_eq!(
            parse(&a[1]),
            json!({ "model": "opus", "idleCompaction": false, "env": otel_env() })
        );
        let a = t.args(&on, r#"--settings '{"env":{"A":"1"}}'"#, &t.env());
        assert_eq!(parse(&a[1])["env"], with_a);
        // A file gets idleCompaction, read and passed as JSON, but no env: CoDeck would put the file's contents on
        // claude's command line for it alone.
        let a = t.args(&on, "--settings s.json", &t.env());
        assert_eq!(
            parse(&a[1]),
            json!({ "model": "opus", "idleCompaction": false, "env": { "A": "1" } })
        );
        let off = otel_launch(false, Some(ENDPOINT));
        assert_eq!(
            t.args(&off, "--settings s.json", &t.env()),
            ["--settings", "s.json"]
        );
        // Not an object, or a file not there: as it is, nothing injected.
        for kept in ["{oops", "missing.json"] {
            let a = t.args(&on, &format!("--settings {kept}"), &t.env());
            assert_eq!(a, ["--settings", kept]);
        }
    }

    #[test]
    fn user_telemetry_anywhere_keeps_the_otel_env_out() {
        let t = Dirs::new();
        let on = otel_launch(true, Some(ENDPOINT));
        let injected = |a: &[String]| a.iter().any(|x| x.contains("OTEL_LOGS_EXPORTER"));
        assert!(injected(&t.args(&on, "", &t.env())));
        let check = |a: Vec<String>| {
            assert!(!injected(&a), "{a:?}");
            // idleCompaction stays.
            assert!(a.iter().any(|x| x.contains("idleCompaction")), "{a:?}");
        };
        // The login shell's environment.
        for key in ["CLAUDE_CODE_ENABLE_TELEMETRY", "OTEL_SERVICE_NAME"] {
            let mut env = t.env();
            env.insert(key.into(), "x".into());
            check(t.args(&on, "", &env));
        }
        // CoDeck's own, from the Session it was opened in; another endpoint is the user's.
        let mut env = t.env();
        for (k, v) in otel_env().as_object().unwrap() {
            env.insert(k.clone(), v.as_str().unwrap().into());
        }
        assert!(injected(&t.args(&on, "", &env)));
        env.insert(LOGS_ENDPOINT.into(), "http://127.0.0.1:4318/v1/logs".into());
        check(t.args(&on, "", &env));
        // claude's config directory: CLAUDE_CONFIG_DIR, else HOME/.claude (and then HOME's is not read).
        let user = r#"{"env":{"OTEL_TRACES_EXPORTER":"otlp"}}"#;
        t.put(t.home().join(".claude/settings.json"), user);
        check(t.args(&on, "", &t.env()));
        std::fs::remove_file(t.home().join(".claude/settings.json")).unwrap();
        let mut env = t.env();
        env.insert(
            "CLAUDE_CONFIG_DIR".into(),
            t.d.path().join("cfg").display().to_string(),
        );
        t.put(t.d.path().join("cfg/settings.json"), user);
        check(t.args(&on, "", &env));
        t.put(t.home().join(".claude/settings.json"), user);
        std::fs::remove_file(t.d.path().join("cfg/settings.json")).unwrap();
        assert!(injected(&t.args(&on, "", &env)));
        std::fs::remove_file(t.home().join(".claude/settings.json")).unwrap();
        // The directory's own settings, shared and local.
        for name in ["settings.json", "settings.local.json"] {
            let p = t.cwd().join(".claude").join(name);
            t.put(p.clone(), user);
            check(t.args(&on, "", &t.env()));
            std::fs::remove_file(p).unwrap();
        }
        // Managed settings.
        t.put(t.managed(), user);
        check(t.args(&on, "", &t.env()));
        std::fs::remove_file(t.managed()).unwrap();
        // The launch rule's --settings, before the merge.
        check(t.args(
            &on,
            r#"--settings '{"env":{"CLAUDE_CODE_ENABLE_TELEMETRY":"0"}}'"#,
            &t.env(),
        ));
        assert!(injected(&t.args(&on, "", &t.env())));
    }

    #[test]
    fn unreadable_settings_files_keep_the_otel_env_out() {
        let t = Dirs::new();
        let on = otel_launch(false, Some(ENDPOINT));
        for bad in ["{oops", "[]", r#"{"env":"x"}"#] {
            t.put(t.cwd().join(".claude/settings.json"), bad);
            assert!(t.args(&on, "", &t.env()).is_empty(), "{bad}");
        }
        // Not a regular file (a cloned repository may hold anything there).
        std::fs::remove_file(t.cwd().join(".claude/settings.json")).unwrap();
        std::fs::create_dir(t.cwd().join(".claude/settings.json")).unwrap();
        assert!(t.args(&on, "", &t.env()).is_empty());
        std::fs::remove_dir(t.cwd().join(".claude/settings.json")).unwrap();
        // One without an env is fine.
        t.put(t.cwd().join(".claude/settings.json"), r#"{"model":"opus"}"#);
        assert!(!t.args(&on, "", &t.env()).is_empty());
    }

    #[test]
    fn an_empty_config_dir_variable_is_none() {
        let t = Dirs::new();
        let on = otel_launch(false, Some(ENDPOINT));
        t.put(
            t.home().join(".claude/settings.json"),
            r#"{"env":{"OTEL_LOGS_EXPORTER":"otlp"}}"#,
        );
        let mut env = t.env();
        env.insert("CLAUDE_CONFIG_DIR".into(), String::new());
        assert!(t.args(&on, "", &env).is_empty());
    }

    #[test]
    fn expands_home_and_variables_like_a_shell() {
        let sp = |s: &str| split(s, &env()).unwrap();
        assert_eq!(
            sp("--add-dir=~/x ~ ~/y"),
            ["--add-dir=/Users/me/x", "/Users/me", "/Users/me/y"]
        );
        assert_eq!(
            sp("--add-dir ${HOME}/a \"$EXTRA/b c\""),
            ["--add-dir", "/Users/me/a", "/opt/extra/b c"]
        );
        // Literal: single quotes, escapes, `~` not at a word's start or after its `=`, `$` without a name.
        assert_eq!(
            sp("'$HOME/~' \\$HOME a~/b ~user cost$ \"\\$x\""),
            ["$HOME/~", "$HOME", "a~/b", "~user", "cost$", "$x"]
        );
        let err = |s: &str| split(s, &env()).unwrap_err();
        assert!(err("--add-dir=$NOPE/x").contains("NOPE"));
        assert!(err("--add-dir '/x").contains("引号"));
        assert!(err("${HOME").contains("没写完整"));
    }

    #[test]
    fn normalize_trims_drops_empty_and_rejects_bad_rules() {
        let e = env();
        let ok = normalize(
            vec![rule(" /a/b/ ", " --add-dir=/x "), rule("/c", "  ")],
            &e,
        )
        .unwrap();
        assert_eq!(ok, [rule("/a/b", "--add-dir=/x")]);
        assert!(
            normalize(vec![rule("a/b", "--x")], &e)
                .unwrap_err()
                .contains("不是绝对路径")
        );
        assert!(
            normalize(vec![rule("/a", "--x"), rule("/a/", "--y")], &e)
                .unwrap_err()
                .contains("重复")
        );
        assert!(
            normalize(vec![rule("/a", "--add-dir '/x")], &e)
                .unwrap_err()
                .contains("引号")
        );
        // Saved as typed, checked against the environment.
        assert_eq!(
            normalize(vec![rule("/a", "--add-dir=$HOME/x")], &e).unwrap(),
            [rule("/a", "--add-dir=$HOME/x")]
        );
        assert_eq!(
            normalize(vec![rule("/a", "--add-dir=$NOPE")], &e).unwrap_err(),
            "/a 的启动参数里的环境变量 NOPE 在登录 shell 里没有"
        );
    }
}
