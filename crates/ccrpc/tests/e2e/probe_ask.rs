//! Probes for the AskUserQuestion dialog (Claude Code 2.1.339): its pages, typing on an option,
//! Esc with typed text, and questions / permission prompts arriving while the input box holds a
//! draft. Not a regression test (its findings go to docs/probes.md, the lasting ones into
//! mock_model tests): run by hand,
//! `cargo test -p ccrpc --test e2e probe_ask -- --ignored --nocapture --test-threads=1`.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::harness::*;
use crate::mock_model::mock_model;

fn keys(rpc: &mut Rpc, id: &str, keys: Value) {
    rpc.call(id, json!({"type": "send_keys", "keys": keys}));
    std::thread::sleep(Duration::from_millis(700));
}

/// Every line read for `secs`, printed; the `turn_end` if one came.
fn drain(rpc: &mut Rpc, name: &str, secs: u64) -> Option<Value> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut end = None;
    while let Some(v) = rpc.recv(deadline.saturating_duration_since(Instant::now())) {
        if v["type"] != "progress" && v["type"] != "pending_text" {
            let s = v.to_string();
            eprintln!("EVENT[{name}] {}", &s[..s.len().min(600)]);
        }
        if v["type"] == "turn_end" {
            end = Some(v);
            break;
        }
    }
    end
}

fn last_result(rpc: &mut Rpc, id: &str) {
    let m = rpc.call(id, json!({"type": "get_messages"}));
    let r = m["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|b| b["kind"] == "tool_result")
        .cloned()
        .unwrap_or_default();
    eprintln!("RESULT[{id}] {r}");
}

/// Prompts `text`; once its question is up, leaves (the hook is let go, the dialog stays) and
/// attaches a new ccrpc.
fn ask_and_leave(env: &Env, holder: &str, mut rpc: Rpc, id: &str, text: &str) -> Rpc {
    rpc.forget();
    rpc.call(id, json!({"type": "prompt", "text": text}));
    rpc.event("question", Duration::from_secs(30));
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    let mut next = Rpc::attach(env, &[holder]);
    next.shell_pid = shell_pid;
    next.event("ready", Duration::from_secs(20));
    next.event("question", Duration::from_secs(20));
    std::thread::sleep(Duration::from_millis(800));
    next
}

/// One multi-select question alone: its pages, then picked and submitted with keys.
#[test]
#[ignore = "probe, run by hand"]
fn probe_ask_multi() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    let mut rpc = ask_and_leave(&env, &holder, rpc, "pm", "MOCK-ASKM sizes");
    dump(&mut rpc, "M1-multi");
    keys(&mut rpc, "m1", json!([{"text": "2"}]));
    dump(&mut rpc, "M2-checked");
    keys(&mut rpc, "m2", json!(["down", "down", "down"]));
    dump(&mut rpc, "M3-down3");
    keys(&mut rpc, "m3", json!(["down"]));
    dump(&mut rpc, "M4-down4");
    keys(&mut rpc, "m4", json!(["enter"]));
    dump(&mut rpc, "M5-after-enter");
    drain(&mut rpc, "M", 10);
    last_result(&mut rpc, "M");
}

#[test]
#[ignore = "probe, run by hand"]
fn probe_ask() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();

    // A: two questions, the second multi-select.
    let mut rpc = ask_and_leave(&env, &holder, rpc, "pa", "MOCK-ASKS both");
    dump(&mut rpc, "A1-q1");
    keys(&mut rpc, "a1", json!([{"text": "1"}]));
    dump(&mut rpc, "A2-q2");
    keys(&mut rpc, "a2", json!([{"text": "1"}]));
    keys(&mut rpc, "a3", json!([{"text": "3"}]));
    dump(&mut rpc, "A3-q2-checked");
    keys(&mut rpc, "a4", json!(["right"]));
    dump(&mut rpc, "A4-review");
    keys(&mut rpc, "a5", json!(["left"]));
    dump(&mut rpc, "A5-back-q2");
    keys(&mut rpc, "a6", json!(["left"]));
    dump(&mut rpc, "A6-back-q1");
    keys(&mut rpc, "a7", json!(["right", "right"]));
    dump(&mut rpc, "A7-review-again");
    keys(&mut rpc, "a8", json!(["enter"]));
    dump(&mut rpc, "A8-after-enter");
    drain(&mut rpc, "A", 10);
    last_result(&mut rpc, "A");
    settle_idle(&mut rpc);

    // B: letters typed with the cursor on option 1, then Enter.
    let mut rpc = ask_and_leave(&env, &holder, rpc, "pb", "MOCK-ASK which");
    keys(&mut rpc, "b1", json!([{"text": "hello there"}]));
    dump(&mut rpc, "B1-typed-on-option");
    keys(&mut rpc, "b2", json!(["enter"]));
    dump(&mut rpc, "B2-after-enter");
    drain(&mut rpc, "B", 10);
    last_result(&mut rpc, "B");
    settle_idle(&mut rpc);

    // C: the `Type something else` row by its number, then text.
    let mut rpc = ask_and_leave(&env, &holder, rpc, "pc", "MOCK-ASK which");
    keys(&mut rpc, "c1", json!([{"text": "3"}]));
    dump(&mut rpc, "C1-row-3");
    keys(&mut rpc, "c2", json!([{"text": "custom words"}]));
    dump(&mut rpc, "C2-typed");
    keys(&mut rpc, "c3", json!(["enter"]));
    drain(&mut rpc, "C", 10);
    last_result(&mut rpc, "C");
    settle_idle(&mut rpc);

    // D: down, typed, then Esc: what was typed goes to the input box.
    let mut rpc = ask_and_leave(&env, &holder, rpc, "pd", "MOCK-ASK which");
    keys(&mut rpc, "d1", json!(["down", {"text": "abc"}]));
    dump(&mut rpc, "D1-typed-on-2");
    keys(&mut rpc, "d2", json!(["esc"]));
    dump(&mut rpc, "D2-after-esc");
    drain(&mut rpc, "D", 5);
    let st = rpc.call("d3", json!({"type": "get_state"}));
    eprintln!("STATE[D] {st}");
    keys(&mut rpc, "d4", json!(["ctrl+u"]));
    dump(&mut rpc, "D3-cleared");
    settle_idle(&mut rpc);

    // E: typed on a multi-select page.
    let mut rpc = ask_and_leave(&env, &holder, rpc, "pe", "MOCK-ASKS both");
    keys(&mut rpc, "e1", json!([{"text": "1"}]));
    keys(&mut rpc, "e2", json!([{"text": "xyz"}]));
    dump(&mut rpc, "E1-typed-on-multi");
    keys(&mut rpc, "e3", json!(["enter"]));
    dump(&mut rpc, "E2-after-enter");
    keys(&mut rpc, "e4", json!(["esc"]));
    dump(&mut rpc, "E3-after-esc");
    drain(&mut rpc, "E", 5);
    keys(&mut rpc, "e5", json!(["ctrl+u"]));
    settle_idle(&mut rpc);

    // F: a question arriving while a draft is in the input box, its hook held by this ccrpc.
    rpc.forget();
    rpc.call(
        "pf",
        json!({"type": "prompt", "text": "MOCK-DELAY MOCK-ASK which"}),
    );
    std::thread::sleep(Duration::from_millis(800));
    keys(&mut rpc, "f1", json!([{"text": "my draft"}]));
    dump(&mut rpc, "F1-draft-busy");
    let ev = drain(&mut rpc, "F-wait", 4);
    eprintln!("F turn_end early: {ev:?}");
    dump(&mut rpc, "F2-question-with-draft");
    let st = rpc.call("f2", json!({"type": "get_state"}));
    eprintln!("STATE[F] {st}");
    let q = st["requests"]
        .as_array()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or_default();
    rpc.send(json!({"id": "f3", "type": "answer_question", "request_id": q["request_id"], "answers": [{"options": ["Blue"]}]}));
    let r = rpc.until("f3", Duration::from_secs(30), |v| v["id"] == "f3");
    eprintln!("ANSWER[F] {r}");
    drain(&mut rpc, "F", 10);
    dump(&mut rpc, "F3-after");
    last_result(&mut rpc, "F");
    keys(&mut rpc, "f4", json!(["ctrl+u"]));
    settle_idle(&mut rpc);

    // G: the same, the hook let go (screen path).
    rpc.forget();
    rpc.call(
        "pg",
        json!({"type": "prompt", "text": "MOCK-DELAY MOCK-ASK which"}),
    );
    std::thread::sleep(Duration::from_millis(800));
    keys(&mut rpc, "g1", json!([{"text": "second draft"}]));
    let q = rpc.event("question", Duration::from_secs(10));
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    let mut rpc = Rpc::attach(&env, &[&holder]);
    rpc.shell_pid = shell_pid;
    let r = rpc.event("ready", Duration::from_secs(20));
    eprintln!("READY[G] {r}");
    drain(&mut rpc, "G-attach", 3);
    dump(&mut rpc, "G1-unheld-with-draft");
    rpc.send(json!({"id": "g2", "type": "answer_question", "request_id": q["request_id"], "answers": [{"options": ["Blue"]}]}));
    let r = rpc.until("g2", Duration::from_secs(30), |v| v["id"] == "g2");
    eprintln!("ANSWER[G] {r}");
    dump(&mut rpc, "G2-after");
    drain(&mut rpc, "G", 5);
    // Clear the draft: the question shows.
    keys(&mut rpc, "g3", json!(["ctrl+u"]));
    dump(&mut rpc, "G3-cleared");
    drain(&mut rpc, "G-cleared", 3);
    keys(&mut rpc, "g4", json!(["esc"]));
    drain(&mut rpc, "G-esc", 5);
    settle_idle(&mut rpc);

    // H: a permission prompt arriving while a draft is in the input box, its hook held.
    rpc.forget();
    rpc.call(
        "ph",
        json!({"type": "prompt", "text": "MOCK-DELAY MOCK-TOOL"}),
    );
    std::thread::sleep(Duration::from_millis(800));
    keys(&mut rpc, "h1", json!([{"text": "third draft"}]));
    drain(&mut rpc, "H-wait", 4);
    dump(&mut rpc, "H1-permission-with-draft");
    let st = rpc.call("h2", json!({"type": "get_state"}));
    eprintln!("STATE[H] {st}");
    let p = st["requests"]
        .as_array()
        .and_then(|r| r.first())
        .cloned()
        .unwrap_or_default();
    rpc.send(json!({"id": "h3", "type": "answer_permission", "request_id": p["request_id"], "decision": "allow"}));
    let r = rpc.until("h3", Duration::from_secs(30), |v| v["id"] == "h3");
    eprintln!("ANSWER[H] {r}");
    drain(&mut rpc, "H", 10);
    dump(&mut rpc, "H2-after");
    keys(&mut rpc, "h4", json!(["ctrl+u"]));
    settle_idle(&mut rpc);
}
