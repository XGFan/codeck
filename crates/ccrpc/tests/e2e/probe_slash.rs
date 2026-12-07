//! Phase 0 probes for slash commands (Claude Code 2.1.337): what each terminal command does on the
//! screen, in the Process File and in ccrpc's events, idle and busy, and around /reload-*. Not a
//! regression test (its findings go to docs/probes.md, the lasting ones into mock_model tests):
//! run by hand,
//! `CCRPC_PROBE_OUT=… cargo test -p ccrpc --test e2e probe_slash -- --ignored --nocapture --test-threads=1`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::harness::*;
use crate::mock_model::mock_model;

const IDLE_COMMANDS: &[&str] = &[
    "help",
    "status",
    "hooks",
    "memory",
    "permissions",
    "plugin",
    "skills",
    "tasks",
    "config",
    "mcp",
    "context",
    "usage",
    "cost",
    "model",
    "effort",
    "agents",
    "resume",
    "export",
    "theme",
    "release-notes",
    "output-style",
    "version",
    "ide",
    "privacy-settings",
    "stats",
    "no-such-command-xyz",
];
const BUSY_COMMANDS: &[&str] = &["status", "hooks", "config", "model"];
const TYPING: &[(&str, &str)] = &[("plugin", "abc"), ("resume", "abc"), ("export", "out.txt")];

struct Probe<'a> {
    env: &'a Env,
    rpc: Rpc,
    n: u32,
    out: std::fs::File,
}

impl Probe<'_> {
    /// `get_screen` now; every other line read meanwhile goes to `other`.
    fn screen(&mut self, t0: Instant, other: &mut Vec<Value>) -> (Vec<String>, (u16, u16)) {
        self.n += 1;
        let id = format!("gs-{}", self.n);
        self.rpc.send(json!({"id": id, "type": "get_screen"}));
        loop {
            let v = self
                .rpc
                .recv(Duration::from_secs(20))
                .expect("get_screen 超时");
            if v["type"] == "response" && v["id"] == id {
                let d = &v["data"];
                let lines = d["lines"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| l.as_str().unwrap_or("").to_string())
                    .collect();
                let c = d["cursor"].as_array().unwrap();
                let cur = (c[0].as_u64().unwrap() as u16, c[1].as_u64().unwrap() as u16);
                return (lines, cur);
            }
            let mut v = v;
            v["_t"] = json!(t0.elapsed().as_millis() as u64);
            other.push(v);
        }
    }

    /// Reads lines until the response to `id` (or `secs` pass); others go to `other`.
    fn response(&mut self, id: &str, secs: u64, t0: Instant, other: &mut Vec<Value>) -> Value {
        if let Some(i) = other
            .iter()
            .position(|v| v["type"] == "response" && v["id"] == id)
        {
            return other.remove(i);
        }
        let deadline = Instant::now() + Duration::from_secs(secs);
        while Instant::now() < deadline {
            let Some(mut v) = self.rpc.recv(Duration::from_millis(500)) else {
                continue;
            };
            if v["type"] == "response" && v["id"] == id {
                v["_t"] = json!(t0.elapsed().as_millis() as u64);
                return v;
            }
            v["_t"] = json!(t0.elapsed().as_millis() as u64);
            other.push(v);
        }
        json!({"missing": true})
    }

    /// Screen and Process File every ~150 ms for `dur`, keeping only changes.
    fn sample(&mut self, dur: Duration, t0: Instant, other: &mut Vec<Value>) -> Vec<Value> {
        let end = Instant::now() + dur;
        let mut out: Vec<Value> = Vec::new();
        while Instant::now() < end {
            let (lines, cur) = self.screen(t0, other);
            let (st, wf) = procfile(self.env);
            let rec = json!({
                "pf": st, "wf": wf,
                "input": input_box(&lines, cur),
                "bottom": bottom(&lines),
            });
            if out.last().map(strip_t) != Some(rec.clone()) {
                let mut r = rec;
                r["t"] = json!(t0.elapsed().as_millis() as u64);
                out.push(r);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        out
    }

    /// Esc until the input box is back (at most 3), sampling after each.
    fn close(&mut self, tag: &str, other: &mut Vec<Value>) -> Vec<Value> {
        let mut tries = Vec::new();
        for k in 1..=3 {
            let t = Instant::now();
            let id = format!("esc-{tag}-{k}");
            self.rpc
                .send(json!({"id": id, "type": "send_keys", "keys": ["esc"]}));
            let r = self.response(&id, 20, t, other);
            let s = self.sample(Duration::from_millis(2500), t, other);
            let back = s.last().is_some_and(|l| l["input"].is_string());
            tries.push(json!({"esc": k, "ok": r["success"], "samples": s}));
            if back {
                break;
            }
        }
        tries
    }

    fn write(&mut self, rec: Value) {
        writeln!(self.out, "{rec}").unwrap();
        let s = |v: &Value| v.as_array().map(|a| a.len()).unwrap_or(0);
        eprintln!(
            "PROBE {} /{}: resp={} samples={} events={}",
            rec["phase"],
            rec["cmd"],
            rec["resp"]["data"],
            s(&rec["samples"]),
            s(&rec["events"])
        );
    }

    fn idle(&mut self, cmd: &str) {
        until_idle(&mut self.rpc);
        self.rpc.forget();
        let (tpath, tlen) = transcript(self.env);
        let t0 = Instant::now();
        let mut other = Vec::new();
        let (before, _) = self.screen(t0, &mut other);
        let id = format!("p-{cmd}");
        self.rpc
            .send(json!({"id": id, "type": "prompt", "text": format!("/{cmd}")}));
        let samples = self.sample(Duration::from_secs(4), t0, &mut other);
        let resp = self.response(&id, 40, t0, &mut other);
        let (screen, _) = self.screen(t0, &mut other);
        let typed = TYPING.iter().find(|(c, _)| *c == cmd).map(|(_, text)| {
            let t = Instant::now();
            let kid = format!("type-{cmd}");
            self.rpc
                .send(json!({"id": kid, "type": "send_keys", "keys": [{"text": text}]}));
            let r = self.response(&kid, 20, t, &mut other);
            let s = self.sample(Duration::from_millis(1500), t, &mut other);
            let (scr, _) = self.screen(t, &mut other);
            json!({"text": text, "ok": r["success"], "samples": s, "screen": scr})
        });
        let close = self.close(cmd, &mut other);
        let entries = new_entries(&tpath, tlen);
        let rec = json!({
            "phase": "idle", "cmd": cmd, "resp": resp, "samples": samples, "before": before,
            "screen": screen, "typed": typed, "close": close, "events": events(&other),
            "transcript": entries,
        });
        self.write(rec);
    }

    fn busy(&mut self, cmd: &str) {
        settle_idle(&mut self.rpc);
        self.rpc.forget();
        self.n += 1;
        self.rpc.call(
            &format!("slow-{cmd}"),
            json!({"type": "prompt", "text": "MOCK-SLOW please"}),
        );
        self.rpc.until("streaming", Duration::from_secs(30), |v| {
            v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
        });
        let (tpath, tlen) = transcript(self.env);
        let t0 = Instant::now();
        let mut other = Vec::new();
        let id = format!("s-{cmd}");
        self.rpc
            .send(json!({"id": id, "type": "steer", "text": format!("/{cmd}")}));
        let samples = self.sample(Duration::from_secs(5), t0, &mut other);
        let resp = self.response(&id, 20, t0, &mut other);
        let (screen, _) = self.screen(t0, &mut other);
        let close = self.close(&format!("busy-{cmd}"), &mut other);
        // The slow turn: did it end, and was it aborted?
        let mut end = Value::Null;
        let deadline = Instant::now() + Duration::from_secs(60);
        if let Some(v) = other.iter().find(|v| v["type"] == "turn_end") {
            end = v.clone();
        }
        while end.is_null() && Instant::now() < deadline {
            if let Some(mut v) = self.rpc.recv(Duration::from_millis(500)) {
                v["_t"] = json!(t0.elapsed().as_millis() as u64);
                if v["type"] == "turn_end" {
                    end = v.clone();
                }
                other.push(v);
            }
        }
        let after = self.sample(Duration::from_secs(3), t0, &mut other);
        let entries = new_entries(&tpath, tlen);
        let rec = json!({
            "phase": "busy", "cmd": cmd, "resp": resp, "samples": samples, "screen": screen,
            "close": close, "turn_end": end, "after": after, "events": events(&other),
            "transcript": entries,
        });
        self.write(rec);
        // Whatever the steer queued or left open is cleared before the next probe.
        let _ = self.close(&format!("busy-{cmd}-tail"), &mut Vec::new());
    }
}

fn strip_t(v: &Value) -> Value {
    let mut v = v.clone();
    if let Some(o) = v.as_object_mut() {
        o.remove("t");
    }
    v
}

/// The input box's text as ccrpc reads it (`None`: no input box).
fn input_box(lines: &[String], cursor: (u16, u16)) -> Option<String> {
    let s = ccrpc::screen::Screen {
        lines: lines.to_vec(),
        undimmed: Vec::new(),
        cursor,
        moved: false,
    };
    ccrpc::recognize::input_text(&s)
}

/// The rows under the last full-width rule (what a dialog or panel draws), trimmed, at most 6.
fn bottom(lines: &[String]) -> Vec<String> {
    let top = lines
        .iter()
        .rposition(|l| {
            let t = l.trim();
            t.chars().count() > 20 && t.chars().all(|c| matches!(c, '─' | '▔' | '━'))
        })
        .map_or(0, |i| i + 1);
    lines[top..]
        .iter()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .take(6)
        .collect()
}

/// The Process File's `status` and `waitingFor` (only one claude runs in the test's config).
fn procfile(env: &Env) -> (String, String) {
    let mut out = (String::new(), String::new());
    let Ok(rd) = std::fs::read_dir(env.cc_dir.join("sessions")) else {
        return out;
    };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_none_or(|x| x != "json") {
            continue;
        }
        if let Some(v) = std::fs::read_to_string(&p)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            out = (
                v["status"].as_str().unwrap_or("").into(),
                v["waitingFor"].as_str().unwrap_or("").into(),
            );
        }
    }
    out
}

/// The newest transcript and its line count.
fn transcript(env: &Env) -> (PathBuf, usize) {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for d in std::fs::read_dir(env.cc_dir.join("projects"))
        .into_iter()
        .flatten()
        .flatten()
    {
        for f in std::fs::read_dir(d.path()).into_iter().flatten().flatten() {
            let p = f.path();
            if p.extension().is_some_and(|x| x == "jsonl") {
                let m = f.metadata().and_then(|m| m.modified()).ok();
                if let Some(m) = m
                    && best.as_ref().is_none_or(|(b, _)| m > *b)
                {
                    best = Some((m, p));
                }
            }
        }
    }
    let path = best.map(|(_, p)| p).unwrap_or_default();
    let n = std::fs::read_to_string(&path)
        .map(|t| t.lines().count())
        .unwrap_or(0);
    (path, n)
}

/// Entries written after line `from`, summed up.
fn new_entries(path: &Path, from: usize) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .skip(from)
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|v| {
            let content = v["message"]["content"].clone();
            let text = match &content {
                Value::String(s) => s.clone(),
                Value::Array(a) => a
                    .iter()
                    .filter_map(|b| b["text"].as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => v["content"].as_str().unwrap_or("").to_string(),
            };
            json!({
                "type": v["type"], "subtype": v["subtype"], "op": v["operation"],
                "att": v["attachment"]["type"],
                "text": text.chars().take(240).collect::<String>(),
            })
        })
        .collect()
}

/// ccrpc's events worth keeping in the report (requests, their ends, state changes).
fn events(other: &[Value]) -> Vec<Value> {
    other
        .iter()
        .filter(|v| {
            matches!(
                v["type"].as_str(),
                Some(
                    "dialog"
                        | "choice"
                        | "unrecognized"
                        | "request_end"
                        | "state"
                        | "btw"
                        | "permission_request"
                        | "question"
                        | "queue"
                        | "turn_end"
                        | "settled"
                )
            )
        })
        .map(|v| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                // Kept short: a dialog's lines are in the samples' screens.
                if let Some(l) = o.get("lines").and_then(|l| l.as_array()).map(|a| a.len()) {
                    o.insert("lines".into(), json!(l));
                }
            }
            v
        })
        .collect()
}

#[test]
#[ignore = "probe: real Claude Code against a local mock model; run by hand"]
fn probe_slash() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    rpc.call("p0", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);
    let out_path =
        std::env::var("CCRPC_PROBE_OUT").unwrap_or_else(|_| "/tmp/ccrpc-probe-slash.jsonl".into());
    let out = std::fs::File::create(&out_path).unwrap();
    let mut p = Probe {
        env: &env,
        rpc,
        n: 0,
        out,
    };
    let only = std::env::var("CCRPC_PROBE_ONLY").ok();
    let wanted = |phase: &str| {
        only.as_deref()
            .is_none_or(|o| o.split(',').any(|x| x == phase))
    };

    if wanted("idle") {
        // `CCRPC_PROBE_CMDS=a,b`: these instead of the usual list.
        let cmds = std::env::var("CCRPC_PROBE_CMDS").ok();
        let list: Vec<&str> = match &cmds {
            Some(c) => c.split(',').collect(),
            None => IDLE_COMMANDS.to_vec(),
        };
        for c in list {
            p.idle(c);
        }
    }
    if wanted("busy") {
        for c in BUSY_COMMANDS {
            p.busy(c);
        }
    }
    if wanted("reload") {
        // Added after the Session started: a skill and a legacy command, both the user's.
        let skill = env.cc_dir.join("skills").join("fresh-skill");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: fresh-skill\ndescription: Added after start.\n---\nReply ok.\n",
        )
        .unwrap();
        let cmds = env.cc_dir.join("commands");
        std::fs::create_dir_all(&cmds).unwrap();
        std::fs::write(
            cmds.join("fresh-cmd.md"),
            "---\ndescription: Added after start.\n---\nReply ok.\n",
        )
        .unwrap();
        for c in [
            "fresh-cmd",
            "fresh-skill",
            "reload-skills",
            "fresh-skill",
            "fresh-cmd",
            "reload-plugins",
            "fresh-cmd",
        ] {
            p.idle(c);
        }
        // The ccrpc Plugin's hooks after /reload-plugins: a permission request still comes.
        settle_idle(&mut p.rpc);
        let seen = run_turn_allowing(&mut p.rpc, "tool", "MOCK-TOOL please");
        let asked = seen.iter().any(|v| v["type"] == "permission_request");
        p.write(json!({"phase": "reload", "cmd": "hooks-after-reload", "resp": {"data": {"permission_request": asked}}}));
    }
}
