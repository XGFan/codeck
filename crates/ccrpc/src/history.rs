//! `get_messages`: the Main Line's blocks (and the Subagent Runs') kept up to date by a worker
//! thread that reads only what was appended since the last request, so a long transcript is
//! parsed once and the engine keeps sending events meanwhile.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use serde_json::{Value, json};

use crate::tail::{Block, Tailer, TxEvent};
use crate::wake::Wake;

/// The blocks of one transcript, as following it from the start gives them (`branch` applied).
pub struct History {
    path: PathBuf,
    tailer: Tailer,
    main: Vec<Block>,
    subs: Vec<Block>,
    /// Main file length at the last read (a shorter file was replaced: start over).
    len: u64,
}

/// Drops main-line blocks after `at_uuid` (`None`: drops all) when the Main Line moves to another
/// Branch.
pub(crate) fn apply_branch(main: &mut Vec<Block>, at_uuid: Option<&str>) {
    let keep = at_uuid
        .and_then(|a| main.iter().rposition(|b| b.uuid == a))
        .map_or(0, |i| i + 1);
    main.truncate(keep);
}

impl History {
    pub fn new(path: &Path) -> History {
        let mut tailer = Tailer::new(path);
        tailer.keep_offsets();
        History {
            path: path.to_path_buf(),
            tailer,
            main: Vec::new(),
            subs: Vec::new(),
            len: 0,
        }
    }

    /// Builds a `History` already caught up to `tailer`'s current offsets (from an initial drain),
    /// so `HistoryWorker` does not re-parse the transcript from byte 0.
    pub fn from_seeded(tailer: Tailer, main: Vec<Block>, subs: Vec<Block>, len: u64) -> History {
        let path = tailer.main_path().to_path_buf();
        History {
            path,
            tailer,
            main,
            subs,
            len,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The transcript and its session directory moved to `path` (EnterWorktree / ExitWorktree):
    /// rebase in place without resetting offsets or collected blocks.
    pub fn moved_to(&mut self, path: &Path) {
        self.path = path.to_path_buf();
        self.tailer.moved_to(path);
    }

    /// Reads what was appended since the last call.
    pub fn update(&mut self) {
        let len = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if len < self.len {
            *self = History::new(&self.path.clone());
        }
        self.len = len;
        loop {
            for ev in self.tailer.poll() {
                match ev {
                    TxEvent::Block(b) if b.agent_id.is_some() => self.subs.push(*b),
                    TxEvent::Block(b) => self.main.push(*b),
                    TxEvent::Branch { at_uuid } => apply_branch(&mut self.main, at_uuid.as_deref()),
                    _ => {}
                }
            }
            if !self.tailer.behind() {
                break;
            }
        }
    }

    /// One page: Main Line blocks written at or after `since` and before `before` (cursors are
    /// main-file offsets), the newest `limit` of them; with `subagents`, the Subagent Run blocks
    /// under the Agent / Workflow calls on the page.
    pub fn page(
        &self,
        since: u64,
        before: Option<u64>,
        limit: Option<usize>,
        subagents: bool,
    ) -> Value {
        let off = |b: &Block| self.tailer.offset_of(&b.uuid);
        let range: Vec<(&Block, u64)> = self
            .main
            .iter()
            .filter_map(|b| off(b).map(|o| (b, o)))
            .filter(|&(_, o)| o >= since && before.is_none_or(|x| o < x))
            .collect();
        let mut skip = limit.map_or(0, |n| range.len().saturating_sub(n));
        // The blocks of one entry share its cursor: a page holds all of them.
        while skip > 0 && range[skip - 1].1 == range[skip].1 {
            skip -= 1;
        }
        let page: Vec<&Block> = range[skip..].iter().map(|(b, _)| *b).collect();
        let first = range.get(skip).map(|(_, o)| *o);
        let mut v = json!({
            "blocks": page,
            "cursor": self.tailer.read_to(),
            // Where the page starts: `before` for the page before it.
            "first": first,
            "more": skip > 0,
        });
        if subagents {
            let calls: std::collections::HashSet<&str> =
                page.iter().filter_map(|b| b.id.as_deref()).collect();
            let subs: Vec<&Block> = self
                .subs
                .iter()
                .filter(|b| {
                    b.parent_tool_use_id
                        .as_deref()
                        .is_some_and(|p| calls.contains(p))
                })
                .collect();
            v["subagent_blocks"] = json!(subs);
        }
        v["path"] = json!(self.path);
        v
    }
}

#[derive(Clone, Copy)]
pub struct Query {
    pub since: u64,
    pub before: Option<u64>,
    pub limit: Option<usize>,
    pub subagents: bool,
}

enum Req {
    /// Start reading this transcript now (nothing to answer).
    Warm(PathBuf),
    /// Install a `History` already built from `Engine::switch_to`'s drain.
    Seed(Box<History>),
    /// Rebase the active `History` after the transcript moved to another project folder.
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    Page(PathBuf, Query, Sender<Value>),
}

/// The worker thread holding the History of the current transcript.
pub struct HistoryWorker {
    tx: Sender<Req>,
}

impl HistoryWorker {
    pub fn start(wake: Arc<Wake>) -> HistoryWorker {
        let (tx, rx) = mpsc::channel::<Req>();
        std::thread::spawn(move || {
            let mut h: Option<History> = None;
            for req in rx {
                match req {
                    Req::Seed(seeded) => {
                        h = Some(*seeded);
                    }
                    Req::Moved { from, to } => {
                        match h.as_mut() {
                            Some(hist) if hist.path() == from => hist.moved_to(&to),
                            Some(hist) if hist.path() == to => {}
                            _ => h = Some(History::new(&to)),
                        }
                        if let Some(hist) = h.as_mut() {
                            hist.update();
                        }
                    }
                    Req::Warm(path) => {
                        if h.as_ref().is_none_or(|hist| hist.path() != path) {
                            h = Some(History::new(&path));
                        }
                        h.as_mut().expect("set above").update();
                    }
                    Req::Page(path, q, reply) => {
                        if h.as_ref().is_none_or(|hist| hist.path() != path) {
                            h = Some(History::new(&path));
                        }
                        let hist = h.as_mut().expect("set above");
                        hist.update();
                        let _ = reply.send(hist.page(q.since, q.before, q.limit, q.subagents));
                        wake.bump();
                    }
                }
            }
        });
        HistoryWorker { tx }
    }

    pub fn warm(&self, path: &Path) {
        let _ = self.tx.send(Req::Warm(path.to_path_buf()));
    }

    /// Installs a pre-seeded `History` so `HistoryWorker` continues from its post-drain offsets.
    pub fn seed(&self, history: History) {
        let _ = self.tx.send(Req::Seed(Box::new(history)));
    }

    /// Rebases the active `History` from `from` to `to` without re-parsing prior bytes.
    pub fn moved(&self, from: &Path, to: &Path) {
        let _ = self.tx.send(Req::Moved {
            from: from.to_path_buf(),
            to: to.to_path_buf(),
        });
    }

    /// Asks for a page; the answer arrives on the returned channel (the wake is bumped).
    pub fn page(&self, path: &Path, q: Query) -> Receiver<Value> {
        let (tx, rx) = mpsc::channel();
        let _ = self.tx.send(Req::Page(path.to_path_buf(), q, tx));
        rx
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn entry(uuid: &str, parent: Option<&str>, text: &str) -> String {
        json!({"type": "user", "uuid": uuid, "parentUuid": parent, "sessionId": "s",
            "message": {"role": "user", "content": text}})
        .to_string()
            + "\n"
    }

    /// Pages from the newest back, and reads only what was appended.
    #[test]
    fn pages_and_appends() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.jsonl");
        let mut f = std::fs::File::create(&p).unwrap();
        let mut parent = None;
        for i in 0..5 {
            let u = format!("u{i}");
            f.write_all(entry(&u, parent.as_deref(), &format!("prompt {i}")).as_bytes())
                .unwrap();
            parent = Some(u);
        }
        let mut h = History::new(&p);
        h.update();
        let last2 = h.page(0, None, Some(2), false);
        let texts = |v: &Value| -> Vec<String> {
            v["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b["text"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(texts(&last2), ["prompt 3", "prompt 4"]);
        assert_eq!(last2["more"], true);
        let before = last2["first"].as_u64();
        let older = h.page(0, before, Some(10), false);
        assert_eq!(texts(&older), ["prompt 0", "prompt 1", "prompt 2"]);
        assert_eq!(older["more"], false);
        let cursor = last2["cursor"].as_u64().unwrap();
        f.write_all(entry("u5", Some("u4"), "prompt 5").as_bytes())
            .unwrap();
        h.update();
        assert_eq!(texts(&h.page(cursor, None, None, false)), ["prompt 5"]);
        // An entry with two blocks is never split across pages.
        let two = json!({"type": "user", "uuid": "u6", "parentUuid": "u5", "sessionId": "s",
            "message": {"role": "user", "content": [{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]}});
        f.write_all((two.to_string() + "\n").as_bytes()).unwrap();
        h.update();
        let p1 = h.page(0, None, Some(1), false);
        assert_eq!(texts(&p1), ["a", "b"]);
        assert_eq!(
            texts(&h.page(0, p1["first"].as_u64(), Some(1), false)),
            ["prompt 5"]
        );
        // Same view as reading the whole file afresh.
        let (fresh, _) = crate::tail::main_blocks(&p, 0);
        assert_eq!(h.page(0, None, None, false)["blocks"], json!(fresh));
    }

    /// Helper that overwrites the first line of `path` with same-length spaces so `metadata.len()`
    /// does not shrink, proving that a subsequent `update()` / `page()` did not re-read from byte 0.
    fn clobber_first_line_same_len(path: &Path) {
        let mut bytes = std::fs::read(path).unwrap();
        let nl = bytes.iter().position(|&b| b == b'\n').unwrap();
        for b in &mut bytes[..nl] {
            *b = b' ';
        }
        std::fs::write(path, bytes).unwrap();
    }

    fn drain_and_seed(path: &Path) -> (Tailer, History) {
        let mut t = Tailer::new(path);
        t.keep_offsets();
        let mut main = Vec::new();
        let mut subs = Vec::new();
        loop {
            for ev in t.poll() {
                match ev {
                    TxEvent::Block(b) if b.agent_id.is_some() => subs.push(*b),
                    TxEvent::Block(b) => main.push(*b),
                    TxEvent::Branch { at_uuid } => apply_branch(&mut main, at_uuid.as_deref()),
                    _ => {}
                }
            }
            if !t.behind() {
                break;
            }
        }
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let hist_tailer = t.clone_for_history();
        (t, History::from_seeded(hist_tailer, main, subs, len))
    }

    /// Seeding History from a switch_to drain produces identical page output to History::new +
    /// update (including Branch truncation and subagent blocks), drops offsets on the live Tailer,
    /// and reads zero duplicate bytes from byte 0 afterwards.
    #[test]
    fn seeded_history_matches_fresh_including_branches_and_subagents() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("s.jsonl");
        let sub_dir = d.path().join("s").join("subagents");
        std::fs::create_dir_all(&sub_dir).unwrap();

        let a0 = json!({
            "type": "assistant", "uuid": "a0", "parentUuid": "u0", "sessionId": "s",
            "message": {"role": "assistant", "content": [
                {"type": "text", "text": "calling agent"},
                {"type": "tool_use", "id": "toolu_sub1", "name": "Agent", "input": {"prompt": "hi"}}
            ]}
        })
        .to_string()
            + "\n";
        let a1 = json!({
            "type": "assistant", "uuid": "a1", "parentUuid": "u1", "sessionId": "s",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "abandoned reply"}]}
        })
        .to_string()
            + "\n";
        let a2 = json!({
            "type": "assistant", "uuid": "a2", "parentUuid": "u2", "sessionId": "s",
            "message": {"role": "assistant", "content": [{"type": "text", "text": "kept reply"}]}
        })
        .to_string()
            + "\n";

        {
            let mut f = std::fs::File::create(&p).unwrap();
            f.write_all(entry("u0", None, "prompt 0").as_bytes())
                .unwrap();
            f.write_all(a0.as_bytes()).unwrap();
            // Branch 1 (will be abandoned by u2)
            f.write_all(entry("u1", Some("a0"), "abandoned prompt").as_bytes())
                .unwrap();
            f.write_all(a1.as_bytes()).unwrap();
            // Branch 2 (rewinds back to a0, emitting TxEvent::Branch)
            f.write_all(entry("u2", Some("a0"), "kept prompt").as_bytes())
                .unwrap();
            f.write_all(a2.as_bytes()).unwrap();
        }
        std::fs::write(
            sub_dir.join("agent-a1.meta.json"),
            json!({"toolUseId": "toolu_sub1"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            sub_dir.join("agent-a1.jsonl"),
            json!({
                "type": "assistant", "uuid": "sa0", "parentUuid": null, "sessionId": "s",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "subagent work"}]}
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let (mut live_tailer, seeded) = drain_and_seed(&p);

        // Live Tailer dropped its offsets and disabled keep_offsets.
        assert_eq!(live_tailer.offset_of("u0"), None);
        assert_eq!(live_tailer.offset_of("u2"), None);

        // Compare seeded HistoryWorker page against fresh History::new + update and main_blocks.
        let mut fresh_hist = History::new(&p);
        fresh_hist.update();
        let q = Query {
            since: 0,
            before: None,
            limit: None,
            subagents: true,
        };
        let want = fresh_hist.page(q.since, q.before, q.limit, q.subagents);

        let worker = HistoryWorker::start(Wake::new());
        worker.seed(seeded);
        let got = worker.page(&p, q).recv().unwrap();
        assert_eq!(got, want);
        assert_eq!(got["subagent_blocks"].as_array().unwrap().len(), 1);
        let (main_blocks, _) = crate::tail::main_blocks(&p, 0);
        assert_eq!(got["blocks"], json!(main_blocks));

        // Clobber line 1 in place (same byte length) and append u3: if HistoryWorker re-parsed
        // from byte 0, "prompt 0" would vanish.
        clobber_first_line_same_len(&p);
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&p).unwrap();
            f.write_all(entry("u3", Some("a2"), "appended prompt").as_bytes())
                .unwrap();
        }
        // Live Tailer continues tailing without re-populating offsets.
        let _ = live_tailer.poll();
        assert_eq!(live_tailer.offset_of("u3"), None);

        let after = worker.page(&p, q).recv().unwrap();
        let texts: Vec<&str> = after["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(
            texts,
            [
                "prompt 0",
                "calling agent",
                "kept prompt",
                "kept reply",
                "appended prompt"
            ]
        );
    }

    /// Relocating a transcript via HistoryWorker::moved rebases both main and subagent offsets in
    /// place without re-reading prior bytes, and falls back to History::new when no matching
    /// History is active.
    #[test]
    fn relocated_history_rebases_without_reparsing() {
        let d = tempfile::tempdir().unwrap();
        let dir_a = d.path().join("proj-a");
        let dir_b = d.path().join("proj-b");
        std::fs::create_dir_all(dir_a.join("s").join("subagents")).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();

        let from = dir_a.join("s.jsonl");
        let to = dir_b.join("s.jsonl");
        {
            let mut f = std::fs::File::create(&from).unwrap();
            f.write_all(entry("u0", None, "before move").as_bytes())
                .unwrap();
            f.write_all(
                (json!({
                    "type": "assistant", "uuid": "a0", "parentUuid": "u0", "sessionId": "s",
                    "message": {"role": "assistant", "content": [
                        {"type": "tool_use", "id": "toolu_sub1", "name": "Agent", "input": {}}
                    ]}
                })
                .to_string()
                    + "\n")
                    .as_bytes(),
            )
            .unwrap();
        }
        std::fs::write(
            dir_a.join("s").join("subagents").join("agent-a1.meta.json"),
            json!({"toolUseId": "toolu_sub1"}).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir_a.join("s").join("subagents").join("agent-a1.jsonl"),
            json!({
                "type": "assistant", "uuid": "sa0", "parentUuid": null, "sessionId": "s",
                "message": {"role": "assistant", "content": [{"type": "text", "text": "sub before"}]}
            })
            .to_string()
                + "\n",
        )
        .unwrap();

        let (_, seeded) = drain_and_seed(&from);
        let worker = HistoryWorker::start(Wake::new());
        worker.seed(seeded);

        // Move both the main transcript and its session directory to dir_b.
        std::fs::rename(&from, &to).unwrap();
        std::fs::rename(dir_a.join("s"), dir_b.join("s")).unwrap();

        // Clobber the first line of both moved files (same byte length) and append new entries.
        clobber_first_line_same_len(&to);
        let sub_to = dir_b.join("s").join("subagents").join("agent-a1.jsonl");
        clobber_first_line_same_len(&sub_to);
        {
            let mut f = std::fs::OpenOptions::new().append(true).open(&to).unwrap();
            f.write_all(entry("u1", Some("a0"), "after move").as_bytes())
                .unwrap();
        }
        {
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&sub_to)
                .unwrap();
            f.write_all(
                (json!({
                    "type": "assistant", "uuid": "sa1", "parentUuid": "sa0", "sessionId": "s",
                    "message": {"role": "assistant", "content": [{"type": "text", "text": "sub after"}]}
                })
                .to_string()
                    + "\n")
                    .as_bytes(),
            )
            .unwrap();
        }

        worker.moved(&from, &to);
        let page = worker
            .page(
                &to,
                Query {
                    since: 0,
                    before: None,
                    limit: None,
                    subagents: true,
                },
            )
            .recv()
            .unwrap();
        assert_eq!(page["path"], json!(to));
        let main_texts: Vec<&str> = page["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(main_texts, ["before move", "after move"]);
        let sub_texts: Vec<&str> = page["subagent_blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(sub_texts, ["sub before", "sub after"]);

        // Fallback: when `from` does not match the active History, History::new(&other) is used.
        let other = dir_b.join("other.jsonl");
        std::fs::write(&other, entry("ox", None, "fresh other")).unwrap();
        worker.moved(&dir_a.join("unmatched.jsonl"), &other);
        let other_page = worker
            .page(
                &other,
                Query {
                    since: 0,
                    before: None,
                    limit: None,
                    subagents: false,
                },
            )
            .recv()
            .unwrap();
        assert_eq!(other_page["blocks"][0]["text"], "fresh other");
    }
}
