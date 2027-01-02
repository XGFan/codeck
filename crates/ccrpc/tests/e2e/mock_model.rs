//! Against a scripted local model (`mock_` tests: no key, no credits, deterministic timing).

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::harness::*;

/// `/btw` answer taller than the panel's scroll area.
const MOCK_BTW_LONG: [&str; 3] = [
    "L01\n\nL02\n\nL03\n\nL04\n\nL05\n\nL06\n\nL07\n\nL08\n\nL09\n\nL10\n\n",
    "L11\n\nL12\n\nL13\n\nL14\n\nL15\n\nL16\n\nL17\n\nL18\n\nL19\n\nL20\n\n",
    "L21\n\nL22\n\nL23\n\nL24\n\nL25 end",
];

/// A thinking block's signature that says it is narration, shaped like Claude Code's.
const NARRATION_SIG: &str = "CAQSLwoRCBMYAjgBQgluYXJyYXRpb24SDAABAgMEBQYHCAkKCxoMDA0ODxAREhMUFRYX";

/// The `id` of the option of a `choice` whose label is `label`.
fn option_id(choice: &Value, label: &str) -> Value {
    choice["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["label"] == label)
        .unwrap_or_else(|| panic!("没有选项 {label}：{choice}"))["id"]
        .clone()
}

/// A scripted Anthropic Messages endpoint on loopback. A prompt containing `MOCK-SLOW` is answered
/// over ~8 s, `MOCK-FAIL` with HTTP 400, `MOCK-TOOL` with a Bash call (`touch mock-tool.txt`),
/// `MOCK-WRITE <path>` with a Write call, `MOCK-WORKTREE` / `MOCK-EXITWT` with EnterWorktree / ExitWorktree,
/// `MOCK-PLAN` (in plan mode) with a Write of the plan file, then ExitPlanMode,
/// `MOCK-ASK` with an AskUserQuestion call (`MOCK-ASKS`: two questions, the second multi-select;
/// `MOCK-ASKM`: the multi-select one alone),
/// `MOCK-SUBAGENT` with a background Agent call whose Subagent runs `MOCK-TOOL`'s Bash call,
/// `MOCK-BG <gate>` with a background shell waiting for `<gate>` (created once the second Bash
/// finishes and the final ~8 s reply begins streaming, so the background task deterministically
/// ends during that reply rather than racing a foreground sleep; its notification is answered as
/// slowly);
/// `MOCK-LINES` with three lines of text, 300 ms apart (shown a few lines at a time); `MOCK-SPLIT` with
/// text, a Glob call and more text in one message; `MOCK-NARRATION` with narration and text;
/// `MOCK-DELAY` 3 s later than it would;
/// anything else (tool results too) with text `ok`.
pub(crate) fn mock_model() -> String {
    use std::net::TcpListener;
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    std::thread::spawn(move || {
        for conn in l.incoming() {
            let Ok(mut s) = conn else { continue };
            std::thread::spawn(move || {
                let mut r = BufReader::new(s.try_clone().unwrap());
                let (mut line, mut len) = (String::new(), 0usize);
                r.read_line(&mut line).unwrap_or(0);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                loop {
                    let mut h = String::new();
                    if r.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body = vec![0u8; len];
                use std::io::Read;
                let _ = r.read_exact(&mut body);
                let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let reply = |s: &mut std::net::TcpStream, code: &str, v: Value| {
                    let b = v.to_string();
                    let _ = write!(
                        s,
                        "HTTP/1.1 {code}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{b}",
                        b.len()
                    );
                };
                if path.contains("count_tokens") {
                    return reply(&mut s, "200 OK", json!({"input_tokens": 10}));
                }
                if !path.starts_with("/v1/messages") {
                    return reply(
                        &mut s,
                        "404 Not Found",
                        json!({"type": "error", "error": {"type": "not_found_error", "message": "no"}}),
                    );
                }
                // The newest user text (after any tool results).
                let last = req["messages"]
                    .as_array()
                    .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
                    .cloned();
                let text = match last.as_ref().map(|m| &m["content"]) {
                    Some(Value::String(t)) => t.clone(),
                    Some(Value::Array(a)) => a
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                    _ => String::new(),
                };
                // `MOCK-DELAY`: time to type into the input box before the reply (a tool call) comes.
                if text.contains("MOCK-DELAY") {
                    std::thread::sleep(Duration::from_secs(3));
                }
                if text.contains("MOCK-FAIL") {
                    return reply(
                        &mut s,
                        "400 Bad Request",
                        json!({"type": "error", "error": {"type": "invalid_request_error", "message": "mock failure"}}),
                    );
                }
                let has_tool = |n: &str| {
                    req["tools"]
                        .as_array()
                        .is_some_and(|t| t.iter().any(|t| t["name"] == n))
                };
                static TOOL_SEQ: std::sync::atomic::AtomicU32 =
                    std::sync::atomic::AtomicU32::new(0);
                // Claude Code merges and reorders consecutive messages, so which prompt a request
                // answers is not read off the last message: a tool is called while there are more
                // prompts asking for it than calls to it so far (a tool result gets text).
                let msgs = req["messages"].as_array().cloned().unwrap_or_default();
                let blocks = |role: &str| -> Vec<Value> {
                    msgs.iter()
                        .filter(|m| m["role"] == role)
                        .flat_map(|m| match &m["content"] {
                            Value::Array(a) => a.clone(),
                            Value::String(t) => vec![json!({"type": "text", "text": t})],
                            _ => vec![],
                        })
                        .collect()
                };
                let (user, assistant) = (blocks("user"), blocks("assistant"));
                let asked = |w: &str| {
                    user.iter()
                        .filter(|b| b["text"].as_str().is_some_and(|t| t.contains(w)))
                        .count()
                };
                let called = |n: &str| {
                    assistant
                        .iter()
                        .filter(|b| b["type"] == "tool_use" && b["name"] == n)
                        .count()
                };
                let mut tool: Option<(String, Value)> = if asked("MOCK-WRITE") > called("Write")
                    && has_tool("Write")
                {
                    // `MOCK-WRITE <path>`: writes `v<n>` to that file (n = Write calls so far).
                    let path = text
                        .split("MOCK-WRITE ")
                        .nth(1)
                        .and_then(|r| r.split_whitespace().next())
                        .unwrap_or_default()
                        .to_string();
                    let content = format!("v{}\n", called("Write"));
                    Some((
                        "Write".into(),
                        json!({"file_path": path, "content": content}),
                    ))
                } else if asked("MOCK-SUBAGENT") > called("Agent") && has_tool("Agent") {
                    Some((
                        "Agent".into(),
                        json!({"description": "Touch a file", "prompt": "MOCK-TOOL from a subagent",
                            "subagent_type": "general-purpose", "run_in_background": true}),
                    ))
                } else if asked("MOCK-TEAMMATE") > called("Agent") && has_tool("Agent") {
                    Some((
                        "Agent".into(),
                        json!({"description": "Say ok", "prompt": "Say ok", "name": "mate",
                            "subagent_type": "general-purpose"}),
                    ))
                } else if asked("MOCK-PLAN") > called("ExitPlanMode") && has_tool("Write") {
                    // The plan goes into the file that plan mode's instructions name.
                    let all = req.to_string();
                    let file = all
                        .split([' ', '"', '\\', '`'])
                        .map(|w| w.trim_end_matches('.'))
                        .find(|w| w.contains("/plans/") && w.ends_with(".md"));
                    match file {
                        Some(f) if called("Write") == 0 => Some((
                            "Write".into(),
                            json!({"file_path": f, "content": "1. Create plan.txt\n"}),
                        )),
                        _ => Some(("ExitPlanMode".into(), json!({}))),
                    }
                } else if asked("MOCK-WORKTREE") > called("EnterWorktree") {
                    Some(("EnterWorktree".into(), json!({"name": "wt"})))
                } else if asked("MOCK-EXITWT") > called("ExitWorktree") {
                    Some(("ExitWorktree".into(), json!({"action": "keep"})))
                } else if asked("MOCK-TOOL") > called("Bash") && has_tool("Bash") {
                    Some((
                        "Bash".into(),
                        json!({"command": "touch mock-tool.txt", "description": "Create mock-tool.txt"}),
                    ))
                } else if asked("MOCK-LONGTASK") > called("Bash") && has_tool("Bash") {
                    Some((
                        "Bash".into(),
                        json!({"command": "sleep 300", "description": "Wait long in background", "run_in_background": true}),
                    ))
                } else if asked("MOCK-STOPTASK") > called("TaskStop") {
                    // Stops the background shell a tool result above announced. TaskStop is a
                    // deferred tool (not in the request's tool list), still callable by name.
                    let id = user.iter().rev().find_map(|b| {
                        let t = match &b["content"] {
                            Value::String(t) => t.clone(),
                            Value::Array(a) => a
                                .iter()
                                .filter_map(|x| x["text"].as_str())
                                .collect::<Vec<_>>()
                                .join("\n"),
                            _ => return None,
                        };
                        let rest = &t[t.find("with ID: ")? + 9..];
                        let id: String = rest
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric())
                            .collect();
                        (!id.is_empty()).then_some(id)
                    });
                    id.map(|id| ("TaskStop".into(), json!({"task_id": id})))
                } else if asked("MOCK-BG") > 0 && called("Bash") < 2 && has_tool("Bash") {
                    let gate = blocks("user")
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .find_map(|t| {
                            t.split("MOCK-BG ")
                                .nth(1)
                                .and_then(|r| r.split_whitespace().next())
                        })
                        .map(str::to_string);
                    Some((
                        "Bash".into(),
                        match called("Bash") {
                            0 => {
                                let cmd = match gate {
                                    Some(p) => format!(
                                        "i=0; while [ ! -f '{p}' ] && [ $i -lt 300 ]; do sleep 0.1; i=$((i+1)); done"
                                    ),
                                    None => "sleep 6".into(),
                                };
                                json!({"command": cmd, "description": "Wait in background", "run_in_background": true})
                            }
                            _ => json!({"command": "sleep 0.2", "description": "Wait"}),
                        },
                    ))
                } else if asked("MOCK-ASK") > called("AskUserQuestion")
                    && has_tool("AskUserQuestion")
                {
                    let color = json!({"question": "Which color?", "header": "Color",
                        "options": [{"label": "Red", "description": "warm"}, {"label": "Blue", "description": "cool"}],
                        "multiSelect": false});
                    let sizes = json!({"question": "Which sizes?", "header": "Sizes",
                        "options": [{"label": "S", "description": "small"}, {"label": "M", "description": "medium"},
                            {"label": "L", "description": "large"}],
                        "multiSelect": true});
                    let questions = if text.contains("MOCK-ASKS") {
                        json!([color, sizes])
                    } else if text.contains("MOCK-ASKM") {
                        json!([sizes])
                    } else {
                        json!([color])
                    };
                    Some(("AskUserQuestion".into(), json!({"questions": questions})))
                } else {
                    None
                };
                if tool.is_none()
                    && let Some(target) = text
                        .split("MOCK-MCP-CALL ")
                        .nth(1)
                        .and_then(|r| r.split_whitespace().next())
                {
                    let mcp_name = format!("mcp__ccrpc__{target}");
                    let prompt_tag = format!("MOCK-MCP-CALL {target}");
                    if asked(&prompt_tag) > called(&mcp_name) && has_tool(&mcp_name) {
                        tool = Some((mcp_name, json!({"query": "hello"})));
                    }
                }
                if tool.is_none()
                    && let Some(rest) = text.split("MOCK-MCP-CJK ").nth(1)
                {
                    let mut parts = rest.split_whitespace();
                    if let (Some(target), Some(pad_s)) = (parts.next(), parts.next())
                        && let Ok(pad) = pad_s.parse::<usize>()
                    {
                        let mcp_name = format!("mcp__ccrpc__{target}");
                        if asked("MOCK-MCP-CJK") > called(&mcp_name) && has_tool(&mcp_name) {
                            let payload = format!("{}{}", "a".repeat(pad), "汉".repeat(5000));
                            tool = Some((mcp_name, json!({"query": payload})));
                        }
                    }
                }
                const STRUCTURED_MCP: &str = "mcp__ccrpc__structured_output";
                if tool.is_none() && has_tool(STRUCTURED_MCP) {
                    if asked("MOCK-STRUCTURED-SUBAGENT") > 0 {
                        // Main line spawns a subagent that calls structured_output, while the main
                        // line itself never calls structured_output (even after Stop blocks).
                        if called("Agent") == 0 && has_tool("Agent") {
                            tool = Some((
                                "Agent".into(),
                                json!({
                                    "description": "Subagent structured output",
                                    "prompt": "MOCK-STRUCTURED-OK from subagent",
                                    "subagent_type": "general-purpose"
                                }),
                            ));
                        }
                    } else if asked("MOCK-STRUCTURED-STOP-RETRY") > 0 {
                        // First replies with plain text; only calls structured_output after the
                        // Stop hook blocks with feedback naming mcp__ccrpc__structured_output.
                        if called(STRUCTURED_MCP) == 0 && asked(STRUCTURED_MCP) > 0 {
                            tool = Some((
                                STRUCTURED_MCP.into(),
                                json!({"answer": "after-stop", "confidence": 0.9}),
                            ));
                        }
                    } else if asked("MOCK-STRUCTURED-COEXIST") > 0 {
                        let lookup_mcp = "mcp__ccrpc__lookup";
                        if called(lookup_mcp) == 0 && has_tool(lookup_mcp) {
                            tool = Some((lookup_mcp.into(), json!({"query": "item"})));
                        } else if called(STRUCTURED_MCP) == 0 {
                            tool = Some((
                                STRUCTURED_MCP.into(),
                                json!({"answer": "from-lookup", "confidence": 0.8}),
                            ));
                        }
                    } else if asked("MOCK-STRUCTURED-RETRY") > 0 {
                        match called(STRUCTURED_MCP) {
                            0 => {
                                tool = Some((STRUCTURED_MCP.into(), json!({"answer": 123})));
                            }
                            1 => {
                                tool = Some((
                                    STRUCTURED_MCP.into(),
                                    json!({"answer": "fixed", "confidence": 0.9}),
                                ));
                            }
                            _ => {}
                        }
                    } else if asked("MOCK-STRUCTURED-OK") > called(STRUCTURED_MCP) {
                        tool = Some((
                            STRUCTURED_MCP.into(),
                            json!({"answer": "forty-two", "confidence": 0.95}),
                        ));
                    }
                }
                let mcp_result_reply = if tool.is_none()
                    && (asked("MOCK-MCP-CALL") > 0 || asked("MOCK-MCP-CJK") > 0)
                    && let Some(last_tr) = user.iter().rev().find(|b| b["type"] == "tool_result")
                {
                    let body = match &last_tr["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(a) => a
                            .iter()
                            .filter_map(|x| x["text"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => String::new(),
                    };
                    Some(format!("MCP-RESULT: {body}"))
                } else if tool.is_none()
                    && (text.contains("MOCK-MCP-CALL ") || text.contains("MOCK-MCP-CJK "))
                {
                    Some("MCP-TOOL-MISSING".to_string())
                } else {
                    None
                };
                // MOCK-BG's last answer (to the second tool's result, not to the task notification):
                // release the background shell now so it finishes during this ~8 s reply.
                let bg_last = asked("MOCK-BG") > 0 && called("Bash") == 2 && text.is_empty();
                if bg_last
                    && let Some(gate) = blocks("user")
                        .iter()
                        .filter_map(|b| b["text"].as_str())
                        .find_map(|t| {
                            t.split("MOCK-BG ")
                                .nth(1)
                                .and_then(|r| r.split_whitespace().next())
                        })
                {
                    let _ = std::fs::write(gate, b"go");
                }
                // After MOCK-TEAMMATE's spawn: the lead's turn outlasts the teammate's round.
                let lead_busy = asked("MOCK-TEAMMATE") > 0 && tool.is_none() && text.is_empty();
                let (words, gap): (Vec<&str>, u64) = if let Some(ref reply) = mcp_result_reply {
                    (vec![reply.as_str()], 0)
                } else if text.contains("MOCK-SLOW")
                    || lead_busy
                    || bg_last
                    || text.contains("<task-notification>")
                {
                    (vec!["slow "; 16], 500)
                } else if text.contains("MOCK-LINES") {
                    (vec!["line one\n", "line two\n", "line three"], 300)
                } else if text.contains("MOCK-STEERED") {
                    (vec!["STEER-TURN"], 0)
                } else if text.contains("MOCK-BTWLONG") {
                    (MOCK_BTW_LONG.to_vec(), 0)
                } else if text.contains("MOCK-BTW") {
                    (vec!["BTW-ANSWER first line.\n\nsecond paragraph."], 0)
                } else {
                    (vec!["ok"], 0)
                };
                let model = req["model"].as_str().unwrap_or("mock").to_string();
                let usage = json!({"input_tokens": 10, "output_tokens": 3});
                // Each reply its own id, as from the API (usage is counted once per id).
                static MSG_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
                let id = format!(
                    "msg_mock{:04}",
                    MSG_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                );
                let msg = json!({"id": id, "type": "message", "role": "assistant", "model": model,
                    "content": [], "stop_reason": null, "stop_sequence": null, "usage": usage});
                let tool = tool.map(|(name, input)| {
                    let n = TOOL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    (format!("toolu_mock{n:04}"), name, input)
                });
                let stop = if tool.is_some() {
                    "tool_use"
                } else {
                    "end_turn"
                };
                if text.contains("MOCK-SPLIT") && req["stream"] == true {
                    let _ = write!(
                        s,
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n"
                    );
                    let mut ev = |name: &str, v: Value| {
                        let _ = write!(s, "event: {name}\ndata: {v}\n\n");
                        let _ = s.flush();
                    };
                    ev(
                        "message_start",
                        json!({"type": "message_start", "message": msg}),
                    );
                    let blocks = [
                        json!({"type": "text", "text": ""}),
                        json!({"type": "tool_use", "id": "toolu_split0001", "name": "Glob", "input": {}}),
                        json!({"type": "text", "text": ""}),
                    ];
                    for (i, b) in blocks.into_iter().enumerate() {
                        std::thread::sleep(Duration::from_millis(300));
                        let delta = match i {
                            0 => json!({"type": "text_delta", "text": "before the call\n"}),
                            1 => {
                                json!({"type": "input_json_delta", "partial_json": "{\"pattern\":\"*.none\"}"})
                            }
                            _ => json!({"type": "text_delta", "text": "after the call\n"}),
                        };
                        ev(
                            "content_block_start",
                            json!({"type": "content_block_start", "index": i, "content_block": b}),
                        );
                        ev(
                            "content_block_delta",
                            json!({"type": "content_block_delta", "index": i, "delta": delta}),
                        );
                        ev(
                            "content_block_stop",
                            json!({"type": "content_block_stop", "index": i}),
                        );
                    }
                    ev(
                        "message_delta",
                        json!({"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": null}, "usage": {"output_tokens": 3}}),
                    );
                    ev("message_stop", json!({"type": "message_stop"}));
                    return;
                }
                if req["stream"] != true {
                    let mut m = msg.clone();
                    m["content"] = match &tool {
                        Some((id, name, input)) => {
                            json!([{"type": "tool_use", "id": id, "name": name, "input": input}])
                        }
                        None => json!([{"type": "text", "text": words.concat()}]),
                    };
                    m["stop_reason"] = json!(stop);
                    return reply(&mut s, "200 OK", m);
                }
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncache-control: no-cache\r\nconnection: close\r\n\r\n"
                );
                let mut ev = |name: &str, v: Value| {
                    let _ = write!(s, "event: {name}\ndata: {v}\n\n");
                    let _ = s.flush();
                };
                ev(
                    "message_start",
                    json!({"type": "message_start", "message": msg}),
                );
                let mut at = 0;
                if text.contains("MOCK-NARRATION") {
                    ev(
                        "content_block_start",
                        json!({"type": "content_block_start", "index": at, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
                    );
                    for delta in [
                        json!({"type": "thinking_delta", "thinking": "Looking around.\n\n"}),
                        json!({"type": "signature_delta", "signature": NARRATION_SIG}),
                    ] {
                        ev(
                            "content_block_delta",
                            json!({"type": "content_block_delta", "index": at, "delta": delta}),
                        );
                    }
                    ev(
                        "content_block_stop",
                        json!({"type": "content_block_stop", "index": at}),
                    );
                    at += 1;
                }
                if let Some((id, name, input)) = &tool {
                    ev(
                        "content_block_start",
                        json!({"type": "content_block_start", "index": at, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}),
                    );
                    ev(
                        "content_block_delta",
                        json!({"type": "content_block_delta", "index": at, "delta": {"type": "input_json_delta", "partial_json": input.to_string()}}),
                    );
                } else {
                    ev(
                        "content_block_start",
                        json!({"type": "content_block_start", "index": at, "content_block": {"type": "text", "text": ""}}),
                    );
                    for w in words {
                        std::thread::sleep(Duration::from_millis(gap));
                        ev(
                            "content_block_delta",
                            json!({"type": "content_block_delta", "index": at, "delta": {"type": "text_delta", "text": w}}),
                        );
                    }
                }
                ev(
                    "content_block_stop",
                    json!({"type": "content_block_stop", "index": at}),
                );
                ev(
                    "message_delta",
                    json!({"type": "message_delta", "delta": {"stop_reason": stop, "stop_sequence": null}, "usage": {"output_tokens": 3}}),
                );
                ev("message_stop", json!({"type": "message_stop"}));
            });
        }
    });
    format!("http://{addr}")
}

/// Turns the plugin delimits, on a scripted model (no credits): a steer that arrives after the
/// last tool runs as a turn of its own (no UserPromptSubmit of its own), and an API error ends a
/// turn through StopFailure.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_turns() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    assert_eq!(ready["requests"], json!([]), "{ready}");

    rpc.forget();
    let d = rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    let first = d["prompt_id"].clone();
    // The reply is streaming (the spinner counts tokens): a steer now waits in the queue.
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let st = rpc.call("s2", json!({"type": "steer", "text": "MOCK-STEERED now"}));
    assert_eq!(st["delivered_as"], "queued", "{st}");
    let t1 = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t1["prompt_id"], first, "{t1}");
    // Each turn_end has had its turn_start, once (lines before it stay in `seen`).
    let started = |rpc: &Rpc, pid: &Value| {
        rpc.seen
            .iter()
            .filter(|v| v["type"] == "turn_start" && v["prompt_id"] == *pid)
            .count()
    };
    assert_eq!(started(&rpc, &first), 1, "第一轮的 turn_start 不是恰好一个");
    // Each turn's blocks come before its turn_end (the steer's Stop arrives right after this one's).
    let text_before = |rpc: &Rpc, w: &str| {
        rpc.seen.iter().any(|v| {
            v["type"] == "block"
                && v["kind"] == "text"
                && v["text"].as_str().is_some_and(|t| t.contains(w))
        })
    };
    assert!(
        text_before(&rpc, "slow"),
        "第一轮的文字在它的 turn_end 之后才到"
    );
    assert!(
        !text_before(&rpc, "STEER-TURN"),
        "插话那一轮的文字跑到了第一轮的 turn_end 之前"
    );
    assert!(
        t1["last_text"].as_str().unwrap_or("").contains("slow"),
        "{t1}"
    );
    let t2 = rpc.event("turn_end", Duration::from_secs(60));
    assert!(
        t2["prompt_id"].is_string() && t2["prompt_id"] != first,
        "{t2}"
    );
    assert!(
        text_before(&rpc, "STEER-TURN"),
        "插话那一轮的文字在它的 turn_end 之后才到"
    );
    assert_eq!(t2["last_text"], "STEER-TURN", "{t2}");
    assert_eq!(t2["aborted"], false, "{t2}");
    assert_eq!(
        started(&rpc, &t2["prompt_id"]),
        1,
        "插话那一轮的 turn_start 不是恰好一个"
    );

    until_idle(&mut rpc);
    rpc.forget();
    let f = rpc.call("f1", json!({"type": "prompt", "text": "MOCK-FAIL"}));
    let t3 = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t3["prompt_id"], f["prompt_id"], "{t3}");
    assert_eq!(
        started(&rpc, &f["prompt_id"]),
        1,
        "报错那一轮没有 turn_start"
    );
    assert!(t3["error"].is_object(), "{t3}");
    assert!(
        t3["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("400"),
        "{t3}"
    );
    assert_eq!(t3["aborted"], false);
}

/// `prompt` with `if_busy` while a turn runs: `steer` goes into Claude Code's queue as a steer;
/// without it, `not_idle` as before.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_prompt_if_busy() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.send(json!({"id": "p2", "type": "prompt", "text": "plain"}));
    let r = rpc.until("响应 p2", Duration::from_secs(20), |v| {
        v["type"] == "response" && v["id"] == "p2"
    });
    assert_eq!(r["error"]["code"], "not_idle", "{r}");
    let st = rpc.call(
        "p3",
        json!({"type": "prompt", "text": "MOCK-STEERED now", "if_busy": "steer"}),
    );
    assert_eq!(st["delivered_as"], "queued", "{st}");
    // The prompt's turn, then the steer's; nothing more runs after it.
    let mut ends = vec![];
    while ends.len() < 2 {
        ends.push(rpc.event("turn_end", Duration::from_secs(90)));
    }
    assert_eq!(ends[1]["last_text"], "STEER-TURN", "{:?}", ends);
    // ccrpc's follow-up queue is gone.
    rpc.send(json!({"id": "p5", "type": "follow_up", "text": "x"}));
    let e = rpc.until("响应 p5", Duration::from_secs(20), |v| {
        v["type"] == "response" && v["id"] == "p5"
    });
    assert_eq!(e["error"]["code"], "unknown_command", "{e}");
    rpc.event("settled", Duration::from_secs(20));
}

/// A command Claude Code runs at once although a turn is running (`/goal`, a plugin's own): its
/// queue record has no text and nothing else names it, so the steer is answered as a `command`,
/// not as a timeout that has people send it again.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_command_while_busy() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let c = rpc.call(
        "c1",
        json!({"type": "prompt", "text": "/goal say ok", "if_busy": "steer"}),
    );
    assert_eq!(c["delivered_as"], "command", "{c}");
}

/// `abort` with something in Claude Code's queue: the turn stops and the queue runs as the next
/// one at once, so the Session never looks idle; answered when the turn it was sent for is over.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_abort_with_a_queue() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    let p = rpc.call("p1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.call("s1", json!({"type": "steer", "text": "MOCK-SLOW again"}));
    let t = Instant::now();
    rpc.call("a1", json!({"type": "abort"}));
    assert!(t.elapsed() < Duration::from_secs(5), "{:?}", t.elapsed());
    let t1 = rpc.event("turn_end", Duration::from_secs(15));
    assert_eq!(t1["prompt_id"], p["prompt_id"], "{t1}");
    assert_eq!(t1["aborted"], true, "{t1}");
    let t2 = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t2["aborted"], false, "{t2}");
}

/// `abort` while a panel lies over the running turn, with something queued: the Esc only closes the
/// panel, so the turn must not be reported as aborted; it ends by itself.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_abort_under_a_panel() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    let p = rpc.call("p1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.call("s1", json!({"type": "steer", "text": "MOCK-SLOW again"}));
    let c = rpc.call("c1", json!({"type": "steer", "text": "/status"}));
    assert_eq!(c["delivered_as"], "command", "{c}");
    rpc.send(json!({"id": "a1", "type": "abort"}));
    let t = rpc.event("turn_end", Duration::from_secs(90));
    assert_eq!(t["prompt_id"], p["prompt_id"], "{t}");
    assert_eq!(t["aborted"], false, "{t}");
}

/// `rename`: `/rename`, answered once the transcript has the title; `session_info` and
/// `get_state` carry it. Before the first prompt too (the transcript is written by it).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_rename() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    let r = rpc.call("r1", json!({"type": "rename", "title": "第一个 标题"}));
    assert_eq!(r["title"], "第一个 标题", "{r}");
    rpc.until("session_info", Duration::from_secs(15), |v| {
        v["type"] == "session_info" && v["title"] == "第一个 标题"
    });
    until_idle(&mut rpc);
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    until_idle(&mut rpc);
    let r = rpc.call("r2", json!({"type": "rename", "title": " renamed again "}));
    assert_eq!(r["title"], "renamed again", "{r}");
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["title"], "renamed again", "{st}");
    rpc.send(json!({"id": "r3", "type": "rename", "title": "a\nb"}));
    let e = rpc.until("响应 r3", Duration::from_secs(15), |v| v["id"] == "r3");
    assert_eq!(e["error"]["code"], "bad_request", "{e}");
}

/// Images given as base64 (`{"data", "media_type"}`, in `images` and in `parts`): stored in
/// ccrpc's state directory and pasted as files; the prompt carries them.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_image_data() {
    use base64::Engine as _;
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let img = json!({"data": base64::engine::general_purpose::STANDARD.encode(red_dot_png()),
        "media_type": "image/png"});

    rpc.forget();
    let d = rpc.call(
        "p1",
        json!({"type": "prompt", "parts": [{"text": "look "}, {"image": img}, {"text": " here"}]}),
    );
    let uuid = d["uuid"].as_str().expect("没有 uuid").to_string();
    let u = rpc.until("user block", Duration::from_secs(20), |v| {
        v["type"] == "block" && v["kind"] == "user" && v["uuid"] == uuid.as_str()
    });
    assert_eq!(u["images"], json!(["image/png"]), "{u}");
    rpc.event("turn_end", Duration::from_secs(30));
    let g = rpc.call("g1", json!({"type": "get_image", "uuid": uuid}));
    assert_eq!(g["media_type"], "image/png", "{g}");

    let d = rpc.call(
        "p2",
        json!({"type": "prompt", "text": "again", "images": [img]}),
    );
    let uuid = d["uuid"].as_str().expect("没有 uuid").to_string();
    let u = rpc.until("user block", Duration::from_secs(20), |v| {
        v["type"] == "block" && v["kind"] == "user" && v["uuid"] == uuid.as_str()
    });
    assert_eq!(u["images"], json!(["image/png"]), "{u}");
    rpc.event("turn_end", Duration::from_secs(30));

    // A page asked right before stdin closes is still answered.
    rpc.send(json!({"id": "m1", "type": "get_messages"}));
    rpc.stdin.take();
    let m = rpc.until("响应 m1", Duration::from_secs(20), |v| v["id"] == "m1");
    assert_eq!(m["success"], true, "{m}");
    assert!(
        m["data"]["blocks"]
            .as_array()
            .is_some_and(|b| !b.is_empty()),
        "{m}"
    );
}

/// Claude Code's own queue, as in the TUI: a steer that cannot be absorbed waits in it (a `queue`
/// event lists it); `send_now` (`ctrl+enter`) interrupts the turn and runs it at once.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_send_now() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    let d = rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    let first = d["prompt_id"].clone();
    // The reply is streaming (the spinner counts tokens): a steer now waits in the queue.
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let steered = rpc.call("s2", json!({"type": "steer", "text": "MOCK-STEERED now"}));
    let q = rpc.until("queue", Duration::from_secs(20), |v| {
        v["type"] == "queue" && v["items"].as_array().is_some_and(|a| !a.is_empty())
    });
    // What was typed, taken back by `↑`; the steer's response names the item.
    let typed = json!([{"id": steered["queue_id"], "kind": "typed", "from": null,
        "text": "MOCK-STEERED now", "editable": true, "images": []}]);
    assert!(steered["queue_id"].is_string(), "{steered}");
    assert_eq!(q["items"], typed, "{q}");
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["queue"], typed, "{st}");

    rpc.call("n1", json!({"type": "send_now"}));
    rpc.until("queue", Duration::from_secs(15), |v| {
        v["type"] == "queue" && v["items"] == json!([])
    });
    let t1 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t1["prompt_id"], first, "{t1}");
    assert_eq!(t1["aborted"], true, "{t1}");
    let t2 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t2["last_text"], "STEER-TURN", "{t2}");
    assert_eq!(t2["aborted"], false, "{t2}");
}

/// `edit_queue` (`↑` on the empty input box): what waits in Claude Code's queue comes back in the
/// response, oldest first, with an image's `[Image #n]`; the queue and the input box are empty
/// after it, and nothing of it runs after the turn.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_edit_queue() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let img = env.work.join("dot.png");
    std::fs::write(&img, red_dot_png()).unwrap();

    rpc.forget();
    rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let first = rpc.call("s2", json!({"type": "steer", "text": "MOCK-STEERED first"}));
    let second = rpc.call(
        "s3",
        json!({"type": "steer", "text": "MOCK-STEERED second", "images": [img]}),
    );
    rpc.until("queue", Duration::from_secs(20), |v| {
        v["type"] == "queue" && v["items"].as_array().is_some_and(|a| a.len() == 2)
    });

    let d = rpc.call("e1", json!({"type": "edit_queue"}));
    let items: Vec<String> = d["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            assert_eq!(
                (&v["kind"], &v["editable"]),
                (&json!("typed"), &json!(true)),
                "{d}"
            );
            image_tags_as_hash(v["text"].as_str().unwrap())
        })
        .collect();
    assert_eq!(items.len(), 2, "{d}");
    // Taken back with their ids and the image of the one sent with it.
    assert_eq!(d["items"][0]["id"], first["queue_id"], "{d}");
    assert_eq!(d["items"][1]["id"], second["queue_id"], "{d}");
    assert_eq!(d["items"][0]["images"], json!([]), "{d}");
    assert_eq!(
        d["items"][1]["images"],
        json!([img.display().to_string()]),
        "{d}"
    );
    assert_eq!(items[0], "MOCK-STEERED first", "{d}");
    assert!(
        items[1].contains('#') && items[1].ends_with("MOCK-STEERED second"),
        "{d}"
    );
    rpc.until("queue", Duration::from_secs(15), |v| {
        v["type"] == "queue" && v["items"] == json!([])
    });
    let screen = rpc.call("g1", json!({"type": "get_screen"})).to_string();
    assert!(!screen.contains("MOCK-STEERED"), "{screen}");

    let t1 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t1["aborted"], false, "{t1}");
    // No turn of the steers' own after it: the Session settles without one.
    loop {
        let v = rpc
            .recv(Duration::from_secs(20))
            .expect("这一轮之后没有 settled");
        assert_ne!(v["type"], "turn_end", "{v}");
        assert!(!(v["type"] == "block" && v["text"] == "STEER-TURN"), "{v}");
        if v["type"] == "settled" {
            break;
        }
    }
    let st = rpc.call("g2", json!({"type": "get_state"}));
    assert_eq!(st["state"], "idle", "{st}");
    // Nothing left to take back: refused without a key.
    rpc.send(json!({"type": "edit_queue", "id": "e2"}));
    let r = rpc.until("响应 e2", Duration::from_secs(15), |v| {
        v["type"] == "response" && v["id"] == "e2"
    });
    assert_eq!(r["error"]["code"], "not_busy", "{r}");
}

/// Steers while busy wait in Claude Code's queue; one with an image is pasted by path like a prompt's and
/// waits with its `[Image #1]` placeholder. `cancel_queue`: one of two queued steers is taken out, the
/// other stays in the queue (with a new id) and is the only one delivered, which empties the queue; a
/// steer that is not in the queue is `not_found`.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_cancel_queue() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let img = env.work.join("dot.png");
    std::fs::write(&img, red_dot_png()).unwrap();

    rpc.forget();
    rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let first = rpc.call("s2", json!({"type": "steer", "text": "MOCK-STEERED first"}));
    let second = rpc.call(
        "s3",
        json!({"type": "steer", "text": "MOCK-STEERED second", "images": [img]}),
    );
    assert_eq!(second["delivered_as"], "queued", "{second}");
    let q = rpc.until("queue", Duration::from_secs(20), |v| {
        v["type"] == "queue" && v["items"].as_array().is_some_and(|a| a.len() == 2)
    });
    // The one with the image, as it waits: its id, the image's path, the placeholder before its words.
    let item = &q["items"][1];
    assert_eq!(item["id"], second["queue_id"], "{q}");
    assert_eq!(item["images"], json!([img.display().to_string()]), "{q}");
    let text = item["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("[Image #1]") && text.ends_with("MOCK-STEERED second"),
        "{q}"
    );

    rpc.send(json!({"id": "c0", "type": "cancel_queue", "queue_id": "q99999"}));
    let e = rpc.until("响应 c0", Duration::from_secs(20), |v| v["id"] == "c0");
    assert_eq!(e["error"]["code"], "not_found", "{e}");

    let c = rpc.call(
        "c1",
        json!({"type": "cancel_queue", "queue_id": first["queue_id"]}),
    );
    assert_eq!(c["removed"]["id"], first["queue_id"], "{c}");
    assert_eq!(c["removed"]["text"], "MOCK-STEERED first", "{c}");
    let requeued = c["requeued"].as_array().unwrap();
    assert_eq!(requeued.len(), 1, "{c}");
    assert_ne!(
        requeued[0], second["queue_id"],
        "新入队的项应有新的 id：{c}"
    );
    // Only the second is left, with its image, under the new id.
    let q = rpc.until("queue", Duration::from_secs(20), |v| {
        v["type"] == "queue"
            && v["items"]
                .as_array()
                .is_some_and(|a| a.len() == 1 && a[0]["id"] == requeued[0])
    });
    let item = &q["items"][0];
    assert!(
        image_tags_as_hash(item["text"].as_str().unwrap()).ends_with("MOCK-STEERED second"),
        "{q}"
    );
    assert_eq!(item["images"], json!([img.display().to_string()]), "{q}");
    // The queue as it was on the way here is forgotten: an empty one from now on is the delivery.
    rpc.seen.retain(|v| v["type"] != "queue");

    // The turn ends; the second runs as the turn after it (the queue is empty then), the first never does.
    rpc.event("turn_end", Duration::from_secs(30));
    rpc.until("queue", Duration::from_secs(30), |v| {
        v["type"] == "queue" && v["items"] == json!([])
    });
    let t2 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t2["last_text"], "STEER-TURN", "{t2}");
    settle_idle(&mut rpc);
    let users: Vec<String> = rpc.call("m1", json!({"type": "get_messages"}))["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "user")
        .map(|b| b["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        !users.iter().any(|t| t.contains("MOCK-STEERED first")),
        "{users:?}"
    );
    assert!(
        users.iter().any(|t| t.contains("MOCK-STEERED second")),
        "{users:?}"
    );
}

/// `[Image #n]` tags in `s` replaced by `#`, so the text around them can be compared (Claude Code
/// picks the numbers).
fn image_tags_as_hash(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(at) = rest.find("[Image #") {
        out.push_str(&rest[..at]);
        let tail = &rest[at + 8..];
        let digits = tail.chars().take_while(char::is_ascii_digit).count();
        assert!(digits > 0 && tail[digits..].starts_with(']'), "{s}");
        out.push('#');
        rest = &tail[digits + 1..];
    }
    out.push_str(rest);
    out
}

/// Whether `lines` hold the `request_end` of `request_id`, exactly once.
fn ended(lines: &[Value], request_id: &Value) -> bool {
    lines
        .iter()
        .filter(|v| v["type"] == "request_end" && v["request_id"] == *request_id)
        .count()
        == 1
}

/// `parts`: text and images pasted one by one land in that order, as a prompt and as a steer
/// while busy, on the scripted model (no credits).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_interleaved_parts() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let (a, b) = (env.work.join("a.png"), env.work.join("b.png"));
    std::fs::write(&a, red_dot_png()).unwrap();
    std::fs::write(&b, red_dot_png()).unwrap();

    rpc.forget();
    let d = rpc.call(
        "p1",
        json!({"type": "prompt", "parts": [
            {"text": "AAA "}, {"image": a}, {"text": " BBB "}, {"image": b}, {"text": " CCC"},
        ]}),
    );
    assert_eq!(d["delivered_as"], "prompt", "{d}");
    let uuid = d["uuid"].as_str().expect("没有 uuid").to_string();
    assert!(d["prompt_id"].is_string(), "{d}");
    let u = rpc.until("user block", Duration::from_secs(20), |v| {
        v["type"] == "block" && v["kind"] == "user" && v["uuid"] == uuid.as_str()
    });
    assert_eq!(
        image_tags_as_hash(u["text"].as_str().unwrap()),
        "AAA # BBB # CCC",
        "{u}"
    );
    assert_eq!(u["images"], json!(["image/png", "image/png"]), "{u}");
    rpc.event("turn_end", Duration::from_secs(30));

    // While busy: Claude Code's queue shows the text with the images in place.
    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let st = rpc.call(
        "s2",
        json!({"type": "steer", "parts": [
            {"text": "MOCK-STEERED see "}, {"image": a}, {"text": " and "}, {"image": b}, {"text": " now"},
        ]}),
    );
    assert_eq!(st["delivered_as"], "queued", "{st}");
    let q = rpc.until("queue", Duration::from_secs(20), |v| {
        v["type"] == "queue" && v["items"].as_array().is_some_and(|a| !a.is_empty())
    });
    assert_eq!(
        image_tags_as_hash(q["items"][0]["text"].as_str().unwrap_or_default()),
        "MOCK-STEERED see # and # now",
        "{q}"
    );
    rpc.event("turn_end", Duration::from_secs(30));
    let t2 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t2["last_text"], "STEER-TURN", "{t2}");
    settle_idle(&mut rpc);

    // After an image the box is a prompt, whatever the text starts with.
    let d = rpc.call(
        "p2",
        json!({"type": "prompt", "parts": [{"image": a}, {"text": "!!! 为什么"}]}),
    );
    assert!(d["uuid"].is_string(), "{d}");
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);

    // An image alone, no text.
    let d = rpc.call("p3", json!({"type": "prompt", "parts": [{"image": a}]}));
    assert!(d["uuid"].is_string(), "{d}");
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);

    // `!` or `/` first cannot go with an image (a `!` command; a slash command, or a prompt
    // Claude Code would send without the image): refused before anything is typed.
    for (id, first) in [("b1", "!ls "), ("b2", "/review 看这个截图 ")] {
        rpc.send(json!({"id": id, "type": "prompt", "parts": [{"text": first}, {"image": a}]}));
        let r = rpc.until(&format!("响应 {id}"), Duration::from_secs(20), |v| {
            v["type"] == "response" && v["id"] == id
        });
        assert_eq!(r["error"]["code"], "bad_request", "{r}");
    }
    let box_text = rpc.call("g2", json!({"type": "get_state"}));
    assert_eq!(box_text["state"], "idle", "{box_text}");
}

/// Model and effort from here: `set_effort` / `set_model` mid-conversation ask first (built-in
/// choice layouts), and `session_info` says what was set at once — from the command's output and
/// the TUI's effort mark — on the scripted model (no credits).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_model_and_effort() {
    let env = setup_with("mock-key", &mock_model(), "claude-opus-4-7");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    let st = rpc.call("g0", json!({"type": "get_state"}));
    assert_eq!(st["effort"], "xhigh", "{st}");
    // The main line's hooks say the context window's capacity (2.1.345+); `/model` clears it.
    assert!(
        st["context_window_size"].as_u64().is_some_and(|n| n > 0),
        "{st}"
    );
    // Mid-conversation the TUI asks first (the history is re-read); answered as a choice.
    let confirm = |rpc: &mut Rpc, id: &str, title: &str, yes: &str| {
        let c = rpc.until(title, Duration::from_secs(25), |v| v["type"] == "choice");
        assert_eq!(c["title"], title, "{c}");
        assert_eq!(c["layout_source"], "builtin", "{c}");
        assert_eq!(c["options"][0]["label"], yes, "{c}");
        rpc.call(
            id,
            json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": c["options"][0]["id"]}),
        );
    };

    // Model: then its name at once; Sonnet 4.5 has no effort levels.
    rpc.forget();
    rpc.call(
        "m1",
        json!({"type": "set_model", "model": "claude-sonnet-4-5"}),
    );
    confirm(&mut rpc, "c1", "Switch model?", "Yes, switch to Sonnet 4.5");
    let i = rpc.until("sonnet", Duration::from_secs(20), |v| {
        v["type"] == "session_info" && v["model"] == json!({"id": null, "name": "Sonnet 4.5"})
    });
    assert!(i["effort"].is_null(), "{i}");
    assert!(i["context_window_size"].is_null(), "{i}");

    // Nothing said to Sonnet yet: set at once, the effort from the TUI's mark.
    rpc.forget();
    rpc.call("m2", json!({"type": "set_model", "model": "fable"}));
    // The alias follows Claude Code's latest Fable (5.1, then 5.2 from 2.1.322): any version.
    let i = rpc.until("fable", Duration::from_secs(20), |v| {
        v["type"] == "session_info"
            && v["model"]["name"]
                .as_str()
                .is_some_and(|m| m.starts_with("Fable "))
            && v["effort"].is_string()
    });
    assert_ne!(i["effort"], "low", "{i}");

    // Effort, after a reply on Fable. Claude Code asks only the first time in a Session (the
    // effort question's layout was seen live in an earlier run and is checked on its screen).
    rpc.call("p2", json!({"type": "prompt", "text": "again"}));
    rpc.event("turn_end", Duration::from_secs(30));
    until_idle(&mut rpc);
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert!(
        st["context_window_size"].as_u64().is_some_and(|n| n > 0),
        "{st}"
    );
    rpc.forget();
    rpc.call("e1", json!({"type": "set_effort", "level": "low"}));
    let v = rpc.until("effort low", Duration::from_secs(20), |v| {
        v["type"] == "choice" || (v["type"] == "session_info" && v["effort"] == "low")
    });
    if v["type"] == "choice" {
        assert_eq!(v["title"], "Change effort level?", "{v}");
        assert_eq!(v["layout_source"], "builtin", "{v}");
        rpc.call(
            "c2",
            json!({"type": "answer_choice", "request_id": v["request_id"], "option_id": v["options"][0]["id"]}),
        );
        rpc.until("effort low", Duration::from_secs(20), |v| {
            v["type"] == "session_info" && v["effort"] == "low"
        });
    }
    let st = until_idle(&mut rpc);
    // The reply on Fable named its model by id.
    assert!(
        st["model"]["id"]
            .as_str()
            .is_some_and(|m| m.starts_with("claude-fable-")),
        "{st}"
    );
}

/// `/add-dir` asks before adding a directory: a choice from the built-in layout (no tool call is
/// pending, so it is not a tool approval), answered with `answer_choice`. Since 2.1.326 a folder
/// the Session has not worked in is first asked to be trusted (a menu without numbers), then
/// added: two choices, one after the other in the same `dialog open` wait. The plan approval is a
/// choice too, tied to its ExitPlanMode call.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_choices() {
    let env = setup_with("mock-key", &mock_model(), "claude-opus-4-7");
    let extra = tempfile::tempdir().unwrap();
    let extra = extra.path().canonicalize().unwrap();
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    rpc.forget();
    rpc.call(
        "s1",
        json!({"type": "slash", "command": format!("add-dir {}", extra.display())}),
    );
    let c = rpc.until("add-dir choice", Duration::from_secs(20), |v| {
        v["type"] == "choice" || v["type"] == "dialog"
    });
    assert_eq!(c["type"], "choice", "{c}");
    assert_eq!(c["title"], "Adding a new directory:", "{c}");
    assert_eq!(c["layout_source"], "builtin", "{c}");
    assert!(c["tool_use_id"].is_null(), "{c}");
    let labels: Vec<&str> = c["options"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|o| o["label"].as_str())
        .collect();
    assert_eq!(labels, ["No, leave it out", "Yes, add it"], "{c}");
    assert_eq!(c["options"][0]["id"], "1", "{c}");
    assert_eq!(c["options"][1]["id"], "2", "{c}");
    // Answered: the choice ends before the response says so.
    let (_, before) = rpc.call_seeing(
        "c1",
        json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": option_id(&c, "Yes, add it")}),
    );
    assert!(
        ended(&before, &c["request_id"]),
        "回答前的选择没有在响应前结束：{before:?}"
    );
    // Then the dialog it asked before 2.1.326 (the folder is trusted now).
    let c = rpc.until("add-dir choice", Duration::from_secs(20), |v| {
        v["type"] == "choice" || v["type"] == "dialog"
    });
    assert_eq!(c["title"], "Add directory to workspace", "{c}");
    rpc.call(
        "c2",
        json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": option_id(&c, "Yes, for this session")}),
    );
    rpc.until("idle", Duration::from_secs(20), |v| {
        v["type"] == "state" && v["state"] == "idle"
    });
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["state"], "idle", "{st}");
    assert_eq!(st["requests"], json!([]), "{st}");
    // The TUI draws the command's output once the dialog is gone (later on a busy host).
    wait_screen(&mut rpc, "g2", |l| l.iter().any(|l| l.contains("Added ")));

    until_idle(&mut rpc);
    rpc.call("m1", json!({"type": "set_mode", "mode": "plan"}));
    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "MOCK-PLAN please"}));
    let c = rpc.until("plan choice", Duration::from_secs(30), |v| {
        v["type"] == "choice" || v["type"] == "dialog"
    });
    // Before 2.1.337: "Claude has written up a plan and is ready to execute. Would you like to proceed?"
    assert!(
        c["title"]
            .as_str()
            .is_some_and(|t| t.ends_with("Would you like to proceed?")),
        "{c}"
    );
    assert_eq!(c["layout_source"], "builtin", "{c}");
    assert!(c["tool_use_id"].is_string(), "{c}");
    // Just drawn, the dialog takes no keys for a moment (a person is slower).
    std::thread::sleep(Duration::from_millis(600));
    rpc.call(
        "p2",
        json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": option_id(&c, "Yes, manually approve edits")}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    let st = until_idle(&mut rpc);
    assert_eq!(st["mode"], "manual", "{st}");
}

/// Rewind through the TUI's picker: `rewind` stops at the confirm page with what it offers,
/// `answer_rewind` restores (the file Write created goes away, the prompt returns to the input box)
/// or cancels; among prompts that look the same the one asked for is picked; no `dialog` goes out
/// for the picker meanwhile. On the scripted model (no credits).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_rewind() {
    let env = setup_with("mock-key", &mock_model(), "claude-opus-4-7");
    // A project command that expands into a prompt (as a skill does).
    std::fs::create_dir_all(env.work.join(".claude/commands")).unwrap();
    std::fs::write(
        env.work.join(".claude/commands/greet.md"),
        "Say hello to $ARGUMENTS\n",
    )
    .unwrap();
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let w = env.work.join("w.txt");
    let write = format!("MOCK-WRITE {} now", w.display());
    run_turn_allowing(&mut rpc, "p1", "first plain");
    run_turn_allowing(&mut rpc, "p2", &write);
    run_turn_allowing(&mut rpc, "p3", "continue");
    run_turn_allowing(&mut rpc, "p4", "continue");
    settle_idle(&mut rpc);
    assert_eq!(std::fs::read_to_string(&w).unwrap(), "v0\n");
    let msgs = rpc.call("m1", json!({"type": "get_messages"}));
    let prompts: Vec<(String, String)> = msgs["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "user")
        .map(|b| {
            (
                b["uuid"].as_str().unwrap().to_string(),
                b["text"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    let uuid_of = |i: usize| prompts[i].0.clone();
    assert_eq!(prompts.len(), 4, "{prompts:?}");

    // Not a prompt of the Main Line.
    rpc.forget();
    rpc.send(json!({"type": "rewind", "uuid": "no-such-uuid", "id": "r0"}));
    let r = rpc.until("r0", Duration::from_secs(30), |v| v["id"] == "r0");
    assert_eq!(r["error"]["code"], "not_found", "{r}");

    // The older of two `continue`: nothing written after it, so only the conversation.
    rpc.forget();
    let (c, before) = rpc.call_seeing("r1", json!({"type": "rewind", "uuid": uuid_of(2)}));
    assert_eq!(c["text"], "continue", "{c}");
    assert_eq!(
        c["code"],
        json!({"restores": false, "delta": null, "target": null}),
        "{c}"
    );
    assert_eq!(c["code_text"], "The code will be unchanged.", "{c}");
    assert_eq!(
        c["options"],
        json!([{"option": "conversation", "label": "Restore conversation"}])
    );
    // The same request went out as an event before the response.
    assert!(before.contains(&c), "rewind 事件没有先于响应：{before:?}");
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["requests"], json!([c]), "{st}");
    // Cancelled: back to idle, nothing changed; the request ended before the response.
    let (a, before) = rpc.call_seeing(
        "a1",
        json!({"type": "answer_rewind", "request_id": c["request_id"], "cancel": true}),
    );
    assert_eq!(a["state"], "idle", "{a}");
    assert!(ended(&before, &c["request_id"]), "{before:?}");
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "dialog" || v["type"] == "unrecognized"),
        "rewind 期间不该上报对话框：{:?}",
        rpc.seen
    );

    // The prompt that wrote the file: code and conversation can go back.
    rpc.forget();
    let c = rpc.call("r2", json!({"type": "rewind", "uuid": uuid_of(1)}));
    assert_eq!(c["text"], write.as_str(), "{c}");
    let options: Vec<&str> = c["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["option"].as_str().unwrap())
        .collect();
    assert_eq!(options, ["both", "conversation", "code"], "{c}");
    assert_eq!(c["code"]["restores"], true, "{c}");
    assert!(c["code"]["delta"].is_string(), "{c}");
    assert!(
        c["code"]["target"].as_str().unwrap().contains("w.txt"),
        "{c}"
    );
    assert!(c["code_text"].as_str().unwrap().contains("w.txt"), "{c}");
    assert!(c["warning"].is_string(), "{c}");
    let a = rpc.call(
        "a2",
        json!({"type": "answer_rewind", "request_id": c["request_id"], "option": "both"}),
    );
    assert_eq!(a["state"], "idle", "{a}");
    assert_eq!(a["text"], write.as_str(), "{a}");
    assert!(!w.exists(), "Write 建的文件应当被恢复掉");
    // The input box (its last `❯` row) holds the prompt again.
    wait_screen(&mut rpc, "s1", |ls| {
        ls.iter()
            .rfind(|l| l.starts_with('❯'))
            .is_some_and(|l| l.contains("MOCK-WRITE") && l.contains("w.txt now"))
    });
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "dialog" || v["type"] == "unrecognized"),
        "{:?}",
        rpc.seen
    );
    // The answer was answered: no request left.
    let st = rpc.call("g2", json!({"type": "get_state"}));
    assert_eq!(st["requests"], json!([]), "{st}");

    // A prompt from here starts another Branch.
    rpc.forget();
    rpc.call("p5", json!({"type": "prompt", "text": "after rewind"}));
    let b = rpc.event("branch", Duration::from_secs(30));
    assert!(b["at_uuid"].is_string(), "{b}");
    rpc.event("turn_end", Duration::from_secs(30));

    // Code only: the file goes back, the conversation and the input box stay.
    let w2 = env.work.join("w2.txt");
    let write2 = format!("MOCK-WRITE {} code-only", w2.display());
    run_turn_allowing(&mut rpc, "p6", &write2);
    settle_idle(&mut rpc);
    let msgs = rpc.call("m2", json!({"type": "get_messages"}));
    let last_prompt = msgs["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|b| b["kind"] == "user")
        .unwrap()["uuid"]
        .clone();
    let c = rpc.call("r3", json!({"type": "rewind", "uuid": last_prompt}));
    let a = rpc.call(
        "a3",
        json!({"type": "answer_rewind", "request_id": c["request_id"], "option": "code"}),
    );
    assert!(a["text"].is_null(), "{a}");
    assert!(!w2.exists(), "只恢复代码也应当去掉 w2.txt");

    // A newer prompt whose row looks like the target's (its first line, cut with `…`): its page
    // quotes something else, so the walk goes back and on to the target.
    run_turn_allowing(&mut rpc, "p7", "Please review the PR");
    run_turn_allowing(&mut rpc, "p8", "Please review\nthe diff");
    settle_idle(&mut rpc);
    let msgs = rpc.call("m3", json!({"type": "get_messages"}));
    let review = msgs["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["kind"] == "user" && b["text"] == "Please review the PR")
        .unwrap()["uuid"]
        .clone();
    let c = rpc.call("r5", json!({"type": "rewind", "uuid": review}));
    assert_eq!(c["text"], "Please review the PR", "{c}");
    let page = wait_screen(&mut rpc, "s2", |ls| {
        ls.iter().any(|l| l.contains("│ Please"))
    });
    assert!(
        page.iter()
            .any(|l| l.trim_end().ends_with("│ Please review the PR")),
        "{page:#?}"
    );
    let a = rpc.call(
        "a5",
        json!({"type": "answer_rewind", "request_id": c["request_id"], "cancel": true}),
    );
    assert_eq!(a["state"], "idle", "{a}");

    // Esc in the TUI on the confirm page: the rewind is over, the picker is a dialog as usual.
    rpc.forget();
    let c = rpc.call("r4", json!({"type": "rewind", "uuid": last_prompt}));
    rpc.call("k1", json!({"type": "send_keys", "keys": ["esc"]}));
    let rid = c["request_id"].clone();
    rpc.until("rewind end", Duration::from_secs(15), |v| {
        v["type"] == "request_end" && v["request_id"] == rid
    });
    let d = rpc.until("picker dialog", Duration::from_secs(15), |v| {
        v["type"] == "dialog"
    });
    let st = rpc.call("g3", json!({"type": "get_state"}));
    assert_eq!(st["requests"], json!([d]), "{st}");
    // Answering the rewind that is over: refused, and the picker's card stays.
    let before = rpc.seen.len();
    rpc.send(
        json!({"type": "answer_rewind", "request_id": c["request_id"], "cancel": true, "id": "a4"}),
    );
    let r = rpc.until("a4", Duration::from_secs(20), |v| v["id"] == "a4");
    assert_eq!(r["error"]["code"], "unknown_request", "{r}");
    assert!(
        !rpc.seen[before..]
            .iter()
            .any(|v| v["type"] == "request_end"),
        "{:?}",
        &rpc.seen[before..]
    );
    rpc.call("k2", json!({"type": "send_keys", "keys": ["esc"]}));
    let did = d["request_id"].clone();
    rpc.until("picker end", Duration::from_secs(20), |v| {
        v["type"] == "request_end" && v["request_id"] == did
    });
    wait_state(&mut rpc, "idle", 20);
    // The rewind ended once, when its page left after the first Esc.
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "request_end" && v["request_id"] == rid),
        "回退的 request_end 不止一次：{:?}",
        rpc.seen
    );
    settle_idle(&mut rpc);

    // Commands rewind too, and return to the input box as typed. A `!` command sent with
    // `prompt` runs in the TUI's shell mode, as a turn of its own.
    rpc.forget();
    rpc.call("c1", json!({"type": "slash", "command": "greet world"}));
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);
    rpc.forget();
    let r = rpc.call("c2", json!({"type": "prompt", "text": "! echo bang"}));
    assert!(r["uuid"].is_string(), "{r}");
    assert!(r["prompt_id"].is_null(), "{r}");
    // Its output, under its record.
    let o = rpc.event("bash_output", Duration::from_secs(30));
    assert_eq!(o["input_uuid"], r["uuid"], "{o}");
    assert_eq!(o["command"], "! echo bang", "{o}");
    assert_eq!(o["stdout"], "bang", "{o}");
    assert_eq!(o["stderr"], "", "{o}");
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);
    let entry_uuid = |marker: &str| -> String {
        let dir = std::fs::read_dir(env.cc_dir.join("projects")).unwrap();
        for d in dir.flatten() {
            for f in std::fs::read_dir(d.path()).unwrap().flatten() {
                if f.path().extension().is_none_or(|x| x != "jsonl") {
                    continue;
                }
                for line in std::fs::read_to_string(f.path()).unwrap().lines() {
                    if !line.contains(marker) {
                        continue;
                    }
                    let v: Value = serde_json::from_str(line).unwrap();
                    if let (Some(u), Some("user" | "system")) =
                        (v["uuid"].as_str(), v["type"].as_str())
                    {
                        return u.to_string();
                    }
                }
            }
        }
        panic!("transcript 里没有 {marker}");
    };
    let bang = entry_uuid("<bash-input>echo bang</bash-input>");
    let greet = entry_uuid("<command-name>/greet</command-name>");
    let c = rpc.call("r6", json!({"type": "rewind", "uuid": bang}));
    assert_eq!(c["text"], "! echo bang", "{c}");
    let a = rpc.call(
        "a6",
        json!({"type": "answer_rewind", "request_id": c["request_id"], "option": "conversation"}),
    );
    assert_eq!(a["text"], "! echo bang", "{a}");
    // Back in the TUI's input box in shell mode; a prompt leaves it first.
    wait_screen(&mut rpc, "s3", |ls| {
        ls.iter()
            .rfind(|l| l.starts_with('!'))
            .is_some_and(|l| l.contains("echo bang"))
    });
    run_turn_allowing(&mut rpc, "p10", "after bang");
    settle_idle(&mut rpc);
    let c = rpc.call("r7", json!({"type": "rewind", "uuid": greet}));
    assert_eq!(c["text"], "/greet world", "{c}");
    let a = rpc.call(
        "a7",
        json!({"type": "answer_rewind", "request_id": c["request_id"], "option": "conversation"}),
    );
    assert_eq!(a["text"], "/greet world", "{a}");
}

/// Starting in a folder not trusted yet, the status line, progress, paging, the log and exit, on
/// the scripted model (no credits).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_session() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    // Outside the trusted work folder (a trusted folder's subfolders are trusted too).
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh = fresh_dir.path().canonicalize().unwrap();
    let log = env.state_dir.join("ccrpc.log");
    let mut rpc = Rpc::start_in(&env, &fresh, &["--log", log.to_str().unwrap()]);
    let ready = rpc.event("ready", Duration::from_secs(20));
    rpc.shell_pid = shell_pid(&env, ready["holder_id"].as_str().unwrap());

    // The folder trust dialog is a choice, reported as it shows (not after `STARTUP_DIALOG_AFTER`).
    let shown = Instant::now();
    let c = rpc.until("trust", Duration::from_secs(30), |v| v["type"] == "choice");
    assert_eq!(c["layout"], "trust_folder", "{c}");
    assert!(
        shown.elapsed() < Duration::from_millis(2500),
        "{:?}",
        shown.elapsed()
    );
    let d = rpc.call(
        "t1",
        json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": "1"}),
    );
    assert!(d["state"].is_string(), "{d}");
    wait_state(&mut rpc, "idle", 30);
    // `ready` came before the plugin checked in: the sessionId is announced once known, as `started`
    // (a `session_changed` always has a `previous`).
    assert!(ready["session_id"].is_null(), "{ready}");
    let ch = rpc.event("started", Duration::from_secs(15));
    assert!(
        ch["session_id"].as_str().is_some_and(|s| s.len() == 36),
        "{ch}"
    );
    // `ready` had no cwd either (no Process File yet).
    assert_eq!(ch["cwd"], fresh.to_str().unwrap(), "{ch}");
    // Nothing was answered yet: the model is the one SessionStart said the Session starts with.
    let st = rpc.call("g0", json!({"type": "get_state"}));
    assert_eq!(
        st["model"],
        json!({"id": "claude-sonnet-4-5", "name": "Sonnet 4.5"}),
        "{st}"
    );

    // A few turns: the status line, then progress while one runs slowly.
    for i in 0..3 {
        // `turn_end` can come a moment before the state is idle again.
        until_idle(&mut rpc);
        rpc.call(
            &format!("p{i}"),
            json!({"type": "prompt", "text": format!("hello {i}")}),
        );
        rpc.event("turn_end", Duration::from_secs(30));
    }
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["mode"], "manual", "{st}");
    assert_eq!(
        st["model"],
        json!({"id": "claude-sonnet-4-5", "name": "Sonnet 4.5"}),
        "{st}"
    );
    assert!(st["context_tokens"].as_u64().unwrap_or(0) > 0, "{st}");
    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    let p = rpc.event("progress", Duration::from_secs(15));
    assert!(
        p["verb"].is_string() && p["text"].as_str().unwrap().contains('…'),
        "{p}"
    );
    // A prompt with an image once idle.
    let img = env.work.join("dot.png");
    std::fs::write(&img, red_dot_png()).unwrap();
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);
    rpc.call(
        "f1",
        json!({"type": "prompt", "text": "after-image", "images": [img]}),
    );
    let u = rpc.until("prompt block", Duration::from_secs(30), |v| {
        v["type"] == "block"
            && v["kind"] == "user"
            && v["text"]
                .as_str()
                .is_some_and(|t| t.contains("after-image"))
    });
    rpc.event("turn_end", Duration::from_secs(30));
    // Its block names the image, which comes back as sent; Claude Code's note of where it came
    // from is not a block.
    assert_eq!(u["images"], json!(["image/png"]), "{u}");
    let im = rpc.call(
        "i1",
        json!({"type": "get_image", "uuid": u["uuid"], "index": 0}),
    );
    assert_eq!(im["media_type"], "image/png");
    use base64::Engine as _;
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(im["data"].as_str().unwrap())
            .unwrap(),
        red_dot_png()
    );

    // Paging back from the newest.
    let all = rpc.call("m0", json!({"type": "get_messages"}));
    let n = all["blocks"].as_array().unwrap().len();
    assert!(n >= 8, "{all}");
    let notes = all["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| {
            b["text"]
                .as_str()
                .is_some_and(|t| t.starts_with("[Image: source:"))
        })
        .count();
    assert_eq!(notes, 0, "{all}");
    let last = rpc.call("m1", json!({"type": "get_messages", "limit": 3}));
    assert_eq!(last["blocks"].as_array().unwrap().len(), 3);
    assert_eq!(last["more"], true);
    assert_eq!(
        last["blocks"],
        json!(all["blocks"].as_array().unwrap()[n - 3..])
    );
    let older = rpc.call(
        "m2",
        json!({"type": "get_messages", "before": last["first"], "limit": 100}),
    );
    assert_eq!(older["blocks"].as_array().unwrap().len(), n - 3);
    assert_eq!(older["more"], false);

    // Exit, with the Pane.
    until_idle(&mut rpc);
    let shell_pid = rpc.shell_pid.unwrap();
    rpc.call("x1", json!({"type": "exit", "close_pane": true}));
    // The Session is over: ccrpc ends by itself, after `session_exit`.
    rpc.event("session_exit", Duration::from_secs(15));
    assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(0));
    let deadline = Instant::now() + Duration::from_secs(20);
    while transcript::live::pid_exists(shell_pid) {
        assert!(Instant::now() < deadline, "Pane 没有随 exit 结束");
        std::thread::sleep(Duration::from_millis(200));
    }
    rpc.shell_pid = None;
    let text = std::fs::read_to_string(&log).unwrap();
    assert!(
        text.contains("hook UserPromptSubmit") && text.contains("keys "),
        "日志里没有 hook 与按键"
    );
    assert!(
        text.contains(" holder=") && text.contains(" claude="),
        "日志开头没有版本行"
    );
    assert!(
        text.contains("recognize choice") && text.contains("  | "),
        "日志里没有识别决策与整屏"
    );
}

/// Tool calls on the scripted model (no credits): a Bash approval carries the dialog's options
/// (read off the screen) and where its layout comes from; AskUserQuestion is answered through the
/// plugin; a denial with a message keeps the turn going.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_tools() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    rpc.call("t1", json!({"type": "prompt", "text": "MOCK-TOOL please"}));
    let pr = rpc.event("permission_request", Duration::from_secs(30));
    assert_eq!(pr["tool_name"], "Bash", "{pr}");
    assert_eq!(pr["layout_source"], "builtin", "{pr}");
    assert!(
        pr["tool_use_id"]
            .as_str()
            .is_some_and(|t| t.starts_with("toolu_")),
        "{pr}"
    );
    let opts = pr["options"]
        .as_array()
        .unwrap_or_else(|| panic!("permission_request 没带 options：{pr}"));
    let meanings: Vec<&str> = opts.iter().filter_map(|o| o["meaning"].as_str()).collect();
    assert_eq!(meanings.first(), Some(&"allow"), "{pr}");
    assert_eq!(meanings.last(), Some(&"deny"), "{pr}");
    assert!(meanings.contains(&"allow_always"), "{pr}");
    assert!(
        opts.iter()
            .all(|o| o["label"].as_str().is_some_and(|l| !l.is_empty())),
        "{pr}"
    );
    // Answered through its hook: the request ends before the response.
    let (_, before) = rpc.call_seeing(
        "t2",
        json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "allow"}),
    );
    assert!(ended(&before, &pr["request_id"]), "{before:?}");
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        env.work.join("mock-tool.txt").exists(),
        "允许之后 touch 没有执行"
    );

    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("t3", json!({"type": "prompt", "text": "MOCK-TOOL again"}));
    let pr = rpc.event("permission_request", Duration::from_secs(30));
    rpc.call("t4", json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "deny", "message": "not now"}));
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "带 message 的拒绝不应中断本轮：{t}");

    // "Always allow" is the dialog's own option: its key is pressed and the hook let go after it.
    // The request ends before the response, though it stays open until the tool has run.
    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("t5", json!({"type": "prompt", "text": "MOCK-TOOL always"}));
    let pr = rpc.event("permission_request", Duration::from_secs(30));
    assert!(pr["agent_id"].is_null(), "{pr}");
    let (_, before) = rpc.call_seeing(
        "t6",
        json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "allow_always"}),
    );
    assert!(ended(&before, &pr["request_id"]), "{before:?}");
    rpc.event("turn_end", Duration::from_secs(30));
    // Not reported again while its tool ran, and ended once.
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "permission_request"),
        "作答后又报了这次审批：{:?}",
        rpc.seen
    );
    assert!(ended(&rpc.seen, &pr["request_id"]), "{:?}", rpc.seen);

    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("q1", json!({"type": "prompt", "text": "MOCK-ASK which"}));
    let q = rpc.event("question", Duration::from_secs(30));
    assert_eq!(q["questions"][0]["question"], "Which color?", "{q}");
    assert_eq!(q["tool_use_id"], q["request_id"], "{q}");
    let (_, before) = rpc.call_seeing("q2", json!({"type": "answer_question", "request_id": q["request_id"], "answers": [{"options": ["Blue"]}]}));
    assert!(ended(&before, &q["request_id"]), "{before:?}");
    rpc.event("turn_end", Duration::from_secs(30));
    let m = rpc.call("m1", json!({"type": "get_messages"}));
    let answered = m["blocks"].as_array().unwrap().iter().any(|b| {
        b["kind"] == "tool_result" && b["content"].as_str().is_some_and(|c| c.contains("Blue"))
    });
    assert!(answered, "AskUserQuestion 的结果里没有答案：{m}");
}

/// A background Subagent's approval: no hook waits for it, so it is answered with keys on its
/// dialog. It ends before the response, though the request stays open until its tool has run.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_subagent_permission() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    rpc.call("s1", json!({"type": "prompt", "text": "MOCK-SUBAGENT go"}));
    let pr = rpc.until("Subagent 的审批", Duration::from_secs(60), |v| {
        v["type"] == "permission_request" && v["agent_id"].is_string()
    });
    assert_eq!(pr["tool_name"], "Bash", "{pr}");
    let (_, before) = rpc.call_seeing(
        "a1",
        json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "allow"}),
    );
    assert!(ended(&before, &pr["request_id"]), "{before:?}");
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert!(
        !st["requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["request_id"] == pr["request_id"]),
        "{st}"
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while !env.work.join("mock-tool.txt").exists() {
        assert!(
            Instant::now() < deadline,
            "允许之后 Subagent 的 touch 没有执行"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    // Not reported again once its tool ran.
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "permission_request" && v["request_id"] == pr["request_id"]),
        "{:?}",
        rpc.seen
    );
}

/// A teammate is in `tasks` from its spawn and idle once its round is over, both while the turn that
/// spawned it still runs; Stop, which lists it under another id, does not add it again.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_teammate_task() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut settings = settings_json();
    settings["env"]["CLAUDE_CODE_EXPERIMENTAL_AGENT_TEAMS"] = json!("1");
    std::fs::write(env.cc_dir.join("settings.json"), settings.to_string()).unwrap();
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    let mate = |v: &Value| -> Vec<Value> {
        v["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["kind"] == "agent" && t["description"] == "Say ok")
            .cloned()
            .collect()
    };
    rpc.forget();
    rpc.call("s1", json!({"type": "prompt", "text": "MOCK-TEAMMATE go"}));
    let spawned = rpc.until("tasks：teammate 在运行", Duration::from_secs(60), |v| {
        v["type"] == "tasks" && !mate(v).is_empty()
    });
    let m = &mate(&spawned)[0];
    assert_eq!(
        (&m["status"], &m["idle"]),
        (&json!("running"), &json!(false)),
        "{spawned}"
    );
    rpc.until("tasks：teammate 空闲", Duration::from_secs(60), |v| {
        v["type"] == "tasks" && mate(v).iter().any(|t| t["idle"] == true)
    });
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "turn_end"),
        "一轮结束之后 teammate 才转为空闲：{:?}",
        rpc.seen
    );
    rpc.event("turn_end", Duration::from_secs(60));
    let tasks = rpc.call("g1", json!({"type": "get_tasks"}));
    let mates = mate(&tasks);
    assert_eq!(mates.len(), 1, "{tasks}");
    assert_eq!(
        (&mates[0]["status"], &mates[0]["idle"]),
        (&json!("running"), &json!(true)),
        "{tasks}"
    );
}

/// EnterWorktree moves the Session's files to the project folder of the worktree, ExitWorktree
/// back: ccrpc goes on reading them there and does not report again what it has read, and a ccrpc
/// that attaches while the Session is in the worktree finds them.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_worktree_moves_the_transcript() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&env.work)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    };
    git(&["init", "-q"]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.com",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "init",
    ]);
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    let prompts = |seen: &[Value], text: &str| {
        seen.iter()
            .filter(|v| {
                v["type"] == "block"
                    && v["kind"] == "user"
                    && v["text"].as_str().is_some_and(|t| t.contains(text))
            })
            .count()
    };

    run_turn_allowing(&mut rpc, "a", "said before the move");
    run_turn_allowing(&mut rpc, "w", "MOCK-WORKTREE enter");
    let inside = run_turn_allowing(&mut rpc, "t", "MOCK-TOOL in the worktree");
    assert_eq!(prompts(&inside, "in the worktree"), 1, "{inside:?}");
    assert_eq!(prompts(&inside, "before the move"), 0, "{inside:?}");
    let m = rpc.call("m1", json!({"type": "get_messages"}));
    assert!(m.to_string().contains("in the worktree"), "{m}");

    // Attached in the worktree: the check-in still names the old place.
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    let mut rpc = Rpc::attach(&env, &[&holder]);
    rpc.shell_pid = shell_pid;
    rpc.event("ready", Duration::from_secs(20));
    let attached = run_turn_allowing(&mut rpc, "t2", "typed after attaching");
    assert_eq!(prompts(&attached, "after attaching"), 1, "{attached:?}");

    run_turn_allowing(&mut rpc, "x", "MOCK-EXITWT leave");
    let back = run_turn_allowing(&mut rpc, "b", "said after coming back");
    assert_eq!(prompts(&back, "after coming back"), 1, "{back:?}");
    assert_eq!(prompts(&back, "in the worktree"), 0, "{back:?}");
}

/// A plugin's monitor has no tool call, and Stop's `background_tasks` lists it as a shell: once its
/// event's notification is in, `get_tasks` reports it as a Monitor, and `stop_task` stops it (on the
/// scripted model).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_plugin_monitor() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let dir = env.plugin_dir.join("monitors");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("monitors.json"),
        json!([{"name": "probe", "command": "sleep 3; echo ping; sleep 300", "description": "probe events"}])
            .to_string(),
    )
    .unwrap();
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    // The event runs as a turn of its own; its Stop lists the monitor.
    let end = rpc.until("监视器事件的一轮", Duration::from_secs(60), |v| {
        v["type"] == "turn_end"
            && v["background_tasks"]
                .as_array()
                .is_some_and(|b| b.iter().any(|t| t["description"] == "probe events"))
    });
    let tasks = rpc.call("t1", json!({"type": "get_tasks"}));
    let t = tasks["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["description"] == "probe events")
        .unwrap_or_else(|| panic!("get_tasks 里没有这个监视器：{tasks}；{end}"));
    assert_eq!(
        (&t["kind"], &t["status"]),
        (&json!("monitor"), &json!("running")),
        "{t}"
    );
    // `/tasks` lists it by its description, as a Monitor: it can be stopped there.
    let id = t["id"].as_str().unwrap().to_string();
    rpc.call("t2", json!({"type": "stop_task", "task_id": id}));
}

/// A hidden Pane (`new --hidden`, ToH ADR-0050), as CoDeck starts it: nobody shows it, so its PTY keeps the size
/// it starts with, ccrpc's 120×40, and an approval dialog is recognized there; `ls --json` reports `hidden`, which
/// `hide` / `show` toggle (on the scripted model, no credits).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_hidden() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start_in(&env, &env.work, &["--hidden"]);
    let ready = start_session(&mut rpc, &env);
    assert_eq!(ready["size"], json!([120, 40]), "{ready}");
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    let hidden = || {
        let out = ccrpc_cmd(&env).args(["ls", "--json"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["holder_id"] == holder.as_str())
            .map(|r| r["hidden"].clone())
    };
    assert_eq!(hidden(), Some(json!(true)));

    rpc.forget();
    rpc.call("t1", json!({"type": "prompt", "text": "MOCK-TOOL please"}));
    let pr = rpc.event("permission_request", Duration::from_secs(30));
    assert_eq!(pr["tool_name"], "Bash", "{pr}");
    rpc.call(
        "t2",
        json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "allow"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        env.work.join("mock-tool.txt").exists(),
        "允许之后 touch 没有执行"
    );

    let place = |verb: &str| {
        let out = ccrpc_cmd(&env)
            .args([verb, holder.as_str()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{verb}: {out:?}");
    };
    place("show");
    assert_eq!(hidden(), Some(json!(false)));
    place("hide");
    assert_eq!(hidden(), Some(json!(true)));
}

/// An AskUserQuestion asked while no ccrpc holds its hook (the ccrpc that sent the prompt left):
/// the next ccrpc reads it from the transcript and answers it with keys on the dialog, for one
/// question and for two (tabbed, the second multi-select, submitted on the Review tab), also with
/// the first not answered (passed with `right`), but not when the terminal has an answer for it;
/// a multi-select question alone (its Submit row), and an answer of its own starting with a digit
/// (typed once the free-text row is active, not taken for an option).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_ask_before_attach() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();

    // Asks, then leaves before answering: the hook is let go and the dialog stays for a person.
    let ask_and_leave = |mut rpc: Rpc, id: &str, text: &str| -> (Value, Rpc) {
        rpc.forget();
        rpc.call(id, json!({"type": "prompt", "text": text}));
        let held = rpc.event("question", Duration::from_secs(30));
        let shell_pid = rpc.shell_pid.take();
        drop(rpc);
        let mut next = Rpc::attach(&env, &[&holder]);
        next.shell_pid = shell_pid;
        next.event("ready", Duration::from_secs(20));
        let q = next.event("question", Duration::from_secs(20));
        assert_eq!(q["request_id"], held["request_id"], "{q}");
        assert_eq!(q["questions"], held["questions"], "{q}");
        (q, next)
    };

    let (q, mut rpc) = ask_and_leave(rpc, "q1", "MOCK-ASK which");
    assert_eq!(q["tool_use_id"], q["request_id"], "{q}");
    // Answered on the screen (no hook holds it): it ends before the response.
    let (_, before) = rpc.call_seeing("a1", json!({"type": "answer_question", "request_id": q["request_id"], "answers": [{"options": ["Blue"]}]}));
    assert!(ended(&before, &q["request_id"]), "{before:?}");
    rpc.event("turn_end", Duration::from_secs(30));

    let (q, mut rpc) = ask_and_leave(rpc, "q2", "MOCK-ASKS both");
    assert_eq!(q["questions"].as_array().map(Vec::len), Some(2), "{q}");
    rpc.call(
        "a2",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [{"options": ["Red"]}, {"options": ["S", "L"]}]}),
    );
    rpc.event("turn_end", Duration::from_secs(30));

    // A question not answered is passed with `right`: the Review tab submits the other alone.
    let (q, mut rpc) = ask_and_leave(rpc, "q3", "MOCK-ASKS both");
    rpc.call(
        "a3",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [null, {"options": ["M"]}]}),
    );
    rpc.event("turn_end", Duration::from_secs(30));

    // Answered in the terminal, a question is not passed over as not answered (the dialog would
    // submit it): refused before any key, the dialog as it was for the person to finish.
    let (q, mut rpc) = ask_and_leave(rpc, "q4", "MOCK-ASKS both");
    rpc.call("t4", json!({"type": "send_keys", "keys": [{"text": "1"}]}));
    // The tab row: `☒ Color`; 2.1.339: `Ask  Color ✔   Sizes   Submit`.
    wait_screen(&mut rpc, "第一题已答", |l| {
        l.iter()
            .any(|r| r.contains('☒') || r.trim_start().starts_with("Ask  Color ✔"))
    });
    rpc.send(
        json!({"id": "a4", "type": "answer_question", "request_id": q["request_id"],
        "answers": [null, {"options": ["M"]}]}),
    );
    let r = rpc.until("a4", Duration::from_secs(20), |v| v["id"] == "a4");
    assert_eq!(r["error"]["code"], "unsupported", "{r}");
    rpc.call(
        "t5",
        json!({"type": "send_keys", "keys": [{"text": "2"}, "right"]}),
    );
    wait_screen(&mut rpc, "Review", |l| {
        l.iter()
            .any(|r| r.trim() == "Review your answers" || r.trim() == "❯ 1. Submit answers")
    });
    rpc.call("t6", json!({"type": "send_keys", "keys": [{"text": "1"}]}));
    rpc.event("turn_end", Duration::from_secs(30));

    let (q, mut rpc) = ask_and_leave(rpc, "q5", "MOCK-ASKM sizes");
    rpc.call(
        "a5",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [{"options": ["M", "L"]}]}),
    );
    rpc.event("turn_end", Duration::from_secs(30));

    let (q, mut rpc) = ask_and_leave(rpc, "q6", "MOCK-ASK which");
    rpc.call(
        "a6",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [{"other": "2 shades of teal"}]}),
    );
    rpc.event("turn_end", Duration::from_secs(30));

    let m = rpc.call("m1", json!({"type": "get_messages"}));
    let results: Vec<&str> = m["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "tool_result")
        .filter_map(|b| b["content"].as_str())
        .collect();
    assert!(
        results.iter().any(|c| c.contains("Blue")),
        "单题的结果里没有答案：{results:?}"
    );
    assert!(
        results.iter().any(|c| c.contains("Red")
            && c.contains('S')
            && c.contains('L')
            && !c.contains("\"M\"")),
        "两题的结果里没有答案：{results:?}"
    );
    assert!(
        results
            .iter()
            .any(|c| c.contains(r#""Which sizes?"="M""#) && !c.contains("Which color?")),
        "跳过一题的结果不对：{results:?}"
    );
    assert!(
        results
            .iter()
            .any(|c| c.contains(r#""Which color?"="Red", "Which sizes?"="M""#)),
        "拒绝之后对话框不是原样：{results:?}"
    );
    assert!(
        results
            .iter()
            .any(|c| c.contains(r#""Which sizes?"="M, L""#) && !c.contains("Which color?")),
        "单独一道多选题的结果不对：{results:?}"
    );
    assert!(
        results
            .iter()
            .any(|c| c.contains(r#""Which color?"="2 shades of teal""#)),
        "自己写的答案不对：{results:?}"
    );
}

/// `Chat about this` (`answer_question` with `chat`): the hook is let go and the dialog answered
/// with keys, the answers given so far kept; Claude Code records the call as rejected, listing
/// them, and the turn goes on to the model's reply. Two questions with only the second answered
/// (the first passed with `right`), with only the first answered, and a single question; from
/// 2.1.339 (no `Chat about this`, the question says `chat: false`) refused before anything. Then
/// submitted (no chat) with one not answered, through the hook.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_ask_chat() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let chat = |rpc: &mut Rpc, n: usize, text: &str, answers: Value| -> String {
        rpc.forget();
        rpc.call(&format!("p{n}"), json!({"type": "prompt", "text": text}));
        let q = rpc.event("question", Duration::from_secs(30));
        rpc.call(
            &format!("c{n}"),
            json!({"type": "answer_question", "request_id": q["request_id"], "chat": true, "answers": answers}),
        );
        let t = rpc.event("turn_end", Duration::from_secs(30));
        assert_eq!(t["aborted"], false, "{t}");
        let m = rpc.call(&format!("m{n}"), json!({"type": "get_messages"}));
        m["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|b| b["kind"] == "tool_result")
            .and_then(|b| b["content"].as_str())
            .unwrap_or_default()
            .to_string()
    };

    rpc.forget();
    rpc.call("p0", json!({"type": "prompt", "text": "MOCK-ASK which"}));
    let q = rpc.event("question", Duration::from_secs(30));
    if q["chat"] == false {
        // 2.1.339 took `Chat about this` away: refused before the hook is let go or a key is
        // pressed, the question still there to answer through its hook.
        rpc.send(json!({"id": "c0", "type": "answer_question", "request_id": q["request_id"], "chat": true}));
        let r = rpc.until("c0", Duration::from_secs(20), |v| v["id"] == "c0");
        assert_eq!(r["error"]["code"], "unsupported", "{r}");
        let (_, before) = rpc.call_seeing(
            "a0",
            json!({"type": "answer_question", "request_id": q["request_id"],
            "answers": [{"options": ["Blue"]}]}),
        );
        assert!(ended(&before, &q["request_id"]), "{before:?}");
        let t = rpc.event("turn_end", Duration::from_secs(30));
        assert_eq!(t["aborted"], false, "{t}");
    } else {
        // Every question answered: refused before any key, the dialog still up.
        rpc.send(
            json!({"id": "c0", "type": "answer_question", "request_id": q["request_id"],
            "chat": true, "answers": [{"options": ["Red"]}]}),
        );
        let r = rpc.until("c0", Duration::from_secs(20), |v| v["id"] == "c0");
        assert_eq!(r["error"]["code"], "bad_request", "{r}");
        // None answered: the call may leave `answers` out.
        rpc.call(
            "a0",
            json!({"type": "answer_question", "request_id": q["request_id"], "chat": true}),
        );
        rpc.event("turn_end", Duration::from_secs(30));

        let r = chat(
            &mut rpc,
            1,
            "MOCK-ASKS both",
            json!([null, {"options": ["S", "L"]}]),
        );
        assert!(
            r.contains("The user wants to clarify these questions."),
            "{r}"
        );
        assert!(
            r.contains("- \"Which color?\"\n  (No answer provided)"),
            "{r}"
        );
        assert!(r.contains("- \"Which sizes?\"\n  Answer: S, L"), "{r}");

        let r = chat(
            &mut rpc,
            2,
            "MOCK-ASKS both",
            json!([{"options": ["Blue"]}, null]),
        );
        assert!(r.contains("- \"Which color?\"\n  Answer: Blue"), "{r}");
        assert!(
            r.contains("- \"Which sizes?\"\n  (No answer provided)"),
            "{r}"
        );

        let r = chat(&mut rpc, 3, "MOCK-ASK which", json!([null]));
        assert!(
            r.contains("The user wants to clarify these questions."),
            "{r}"
        );
        assert!(
            r.contains("- \"Which color?\"\n  (No answer provided)"),
            "{r}"
        );
    }

    // Submitted (no chat) with a question not answered, through the hook: left out of the
    // answers, as the Review tab submits it. None answered: refused before anything is sent.
    rpc.forget();
    rpc.call("p4", json!({"type": "prompt", "text": "MOCK-ASKS both"}));
    let q = rpc.event("question", Duration::from_secs(30));
    rpc.send(
        json!({"id": "a4", "type": "answer_question", "request_id": q["request_id"],
        "answers": [null, null]}),
    );
    let r = rpc.until("a4", Duration::from_secs(20), |v| v["id"] == "a4");
    assert_eq!(r["error"]["code"], "bad_request", "{r}");
    let (_, before) = rpc.call_seeing(
        "a5",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [null, {"options": ["M"]}]}),
    );
    assert!(ended(&before, &q["request_id"]), "{before:?}");
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    let m = rpc.call("m4", json!({"type": "get_messages"}));
    let r = m["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .rfind(|b| b["kind"] == "tool_result")
        .and_then(|b| b["content"].as_str())
        .unwrap_or_default();
    assert!(
        r.contains(r#""Which sizes?"="M""#) && !r.contains("Which color?"),
        "{r}"
    );
}

/// The command a `/` menu row has the cursor on (`  ❯ /add-dir    Add a working directory`; the
/// input box's own `❯ /` is not indented).
fn menu_cursor(lines: &[String]) -> Option<String> {
    lines.iter().find_map(|l| {
        let t = l.strip_prefix("  ")?.trim_start().strip_prefix('❯')?;
        let name = t
            .trim_start()
            .strip_prefix('/')?
            .split_whitespace()
            .next()?;
        Some(name.to_string())
    })
}

/// Every command the input box's `/` menu offers (a few rows at a time; `down` moves the cursor
/// and scrolls, from the last row back to the first), each seen under the cursor. For codeck-host's
/// `slash_drift`: written one per line to `CODECK_SLASH_MENU_OUT` when it is set.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_slash_menu() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    rpc.call("k0", json!({"type": "send_keys", "keys": [{"text": "/"}]}));
    let first = menu_cursor(&wait_screen(&mut rpc, "w0", |l| menu_cursor(l).is_some())).unwrap();
    let mut names = vec![first];
    for n in 1.. {
        assert!(n < 500, "菜单翻不到头：{names:?}");
        rpc.call(
            &format!("k{n}"),
            json!({"type": "send_keys", "keys": ["down"]}),
        );
        let last = names.last().unwrap().clone();
        let deadline = Instant::now() + Duration::from_millis(1500);
        let next = loop {
            let scr = rpc.call(&format!("s{n}"), json!({"type": "get_screen"}));
            let lines: Vec<String> = scr["lines"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l.as_str().unwrap_or("").to_string())
                .collect();
            match menu_cursor(&lines) {
                Some(c) if c != last => break Some(c),
                _ if Instant::now() >= deadline => break None,
                _ => std::thread::sleep(Duration::from_millis(15)),
            }
        };
        match next {
            Some(c) if c == names[0] => break,
            Some(c) => {
                assert!(!names.contains(&c), "/{c} 出现了两次：{names:?}");
                names.push(c);
            }
            // The last row: the cursor stays.
            None => break,
        }
    }
    for n in ["add-dir", "rewind", "model", "help"] {
        assert!(names.iter().any(|c| c == n), "菜单里没有 /{n}：{names:?}");
    }
    eprintln!("/ 菜单 {} 个命令：{}", names.len(), names.join(" "));
    if let Ok(out) = std::env::var("CODECK_SLASH_MENU_OUT") {
        std::fs::write(out, names.join("\n") + "\n").unwrap();
    }
}

/// The input box shows `text` (a message not sent; `❯` is followed by a no-break space).
fn input_shows(lines: &[String], text: &str) -> bool {
    lines
        .iter()
        .any(|l| l.replace('\u{a0}', " ").trim() == format!("❯ {text}"))
}

/// 2.1.339 holds a question or permission dialog while the input box has a message not sent
/// (drawn without `❯`, keys go to the draft). Answered through its hook it goes as before and the
/// draft stays; answered with keys (no hook holds the question; "always allow") it is refused
/// before any key with `input_not_empty`, and once the draft is cleared the dialog takes it.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_answers_wait_for_a_draft() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    let held_by_draft = |l: &[String]| {
        l.iter()
            .any(|r| r.contains("Send or clear your message to answer"))
    };

    // A question its hook holds.
    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-DELAY MOCK-ASK which"}),
    );
    rpc.call(
        "k1",
        json!({"type": "send_keys", "keys": [{"text": "kept draft"}]}),
    );
    let q = rpc.event("question", Duration::from_secs(30));
    wait_screen(&mut rpc, "w1", held_by_draft);
    let (_, before) = rpc.call_seeing(
        "a1",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [{"options": ["Blue"]}]}),
    );
    assert!(ended(&before, &q["request_id"]), "{before:?}");
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    wait_screen(&mut rpc, "w2", |l| input_shows(l, "kept draft"));

    // A question no hook holds: refused with the draft there, answered once it is cleared.
    rpc.forget();
    rpc.call(
        "p2",
        json!({"type": "prompt", "text": "MOCK-DELAY MOCK-ASK which"}),
    );
    rpc.call(
        "k2",
        json!({"type": "send_keys", "keys": [{"text": "second draft"}]}),
    );
    let held = rpc.event("question", Duration::from_secs(30));
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    let mut rpc = Rpc::attach(&env, &[&holder]);
    rpc.shell_pid = shell_pid;
    rpc.event("ready", Duration::from_secs(20));
    let q = rpc.event("question", Duration::from_secs(20));
    assert_eq!(q["request_id"], held["request_id"], "{q}");
    wait_screen(&mut rpc, "w3", held_by_draft);
    rpc.send(
        json!({"id": "a2", "type": "answer_question", "request_id": q["request_id"],
        "answers": [{"options": ["Red"]}]}),
    );
    let r = rpc.until("a2", Duration::from_secs(20), |v| v["id"] == "a2");
    assert_eq!(r["error"]["code"], "input_not_empty", "{r}");
    let l = wait_screen(&mut rpc, "w4", held_by_draft);
    assert!(input_shows(&l, "second draft"), "{l:#?}");
    rpc.call("k3", json!({"type": "send_keys", "keys": ["ctrl+u"]}));
    rpc.call(
        "a3",
        json!({"type": "answer_question", "request_id": q["request_id"],
        "answers": [{"options": ["Red"]}]}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");

    // "Always allow" takes the dialog's key: refused, the hook still holds the request, allowed
    // through it.
    rpc.forget();
    rpc.call(
        "p3",
        json!({"type": "prompt", "text": "MOCK-DELAY MOCK-TOOL"}),
    );
    rpc.call(
        "k4",
        json!({"type": "send_keys", "keys": [{"text": "third draft"}]}),
    );
    let p = rpc.event("permission_request", Duration::from_secs(30));
    wait_screen(&mut rpc, "w5", held_by_draft);
    rpc.send(
        json!({"id": "a4", "type": "answer_permission", "request_id": p["request_id"],
        "decision": "allow_always"}),
    );
    let r = rpc.until("a4", Duration::from_secs(20), |v| v["id"] == "a4");
    assert_eq!(r["error"]["code"], "input_not_empty", "{r}");
    let (_, before) = rpc.call_seeing(
        "a5",
        json!({"type": "answer_permission", "request_id": p["request_id"], "decision": "allow"}),
    );
    assert!(ended(&before, &p["request_id"]), "{before:?}");
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    wait_screen(&mut rpc, "w6", |l| input_shows(l, "third draft"));
    assert!(env.work.join("mock-tool.txt").exists());

    let m = rpc.call("m1", json!({"type": "get_messages"}));
    let results: Vec<&str> = m["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "tool_result")
        .filter_map(|b| b["content"].as_str())
        .collect();
    assert!(
        results
            .iter()
            .any(|c| c.contains(r#""Which color?"="Blue""#))
            && results
                .iter()
                .any(|c| c.contains(r#""Which color?"="Red""#)),
        "{results:?}"
    );
}

/// Esc before any reply: Claude Code takes the prompt out of the conversation and puts it back in
/// its input box; the aborted `turn_end` says so (`restored_text`). Once the reply has started the
/// prompt stays (`Interrupted`), the box is empty: null.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_abort_restores_the_prompt() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    let p = rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-SLOW taken back"}),
    );
    rpc.call("a1", json!({"type": "abort"}));
    let t = rpc.event("turn_end", Duration::from_secs(15));
    assert_eq!(t["aborted"], true, "{t}");
    assert_eq!(t["restored_text"], "MOCK-SLOW taken back", "{t}");
    // The prompt's record, by uuid: the caller hides it without matching text.
    assert!(p["uuid"].is_string(), "{p}");
    assert_eq!(t["restored_uuid"], p["uuid"], "{t}");

    // The next prompt clears the box first.
    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("p2", json!({"type": "prompt", "text": "MOCK-SLOW kept"}));
    // MOCK-SLOW streams for ~8 s (its block comes once written): the reply has begun (the spinner
    // counts tokens).
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.call("a2", json!({"type": "abort"}));
    let t = rpc.event("turn_end", Duration::from_secs(15));
    assert_eq!(t["aborted"], true, "{t}");
    assert_eq!(t["restored_text"], Value::Null, "{t}");
    assert_eq!(t["restored_uuid"], Value::Null, "{t}");
}

/// A background task ends during the turn's last answer: right after Stop, Claude Code runs the
/// task's notification as a turn of its own. `settled` comes only after that turn, not between the
/// two.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_task_notification() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    let gate = env.work.join("bg.done");
    rpc.forget();
    rpc.call(
        "b1",
        json!({"type": "prompt", "text": format!("MOCK-BG {}", gate.display())}),
    );
    // The prompt's turn (allowing any Bash approval for the gated wait), then the notification's.
    let mut ends = vec![];
    let mut saw_tool = false;
    let mut permits = 0;
    while ends.len() < 2 {
        let v = rpc.until("bg turn", Duration::from_secs(90), |v| {
            v["type"] == "turn_end"
                || v["type"] == "permission_request"
                || (!saw_tool && v["kind"] == "tool_use")
        });
        if v["type"] == "permission_request" {
            permits += 1;
            rpc.call(
                &format!("b1-ok{permits}"),
                json!({"type": "answer_permission", "request_id": v["request_id"], "decision": "allow"}),
            );
        } else if v["type"] == "turn_end" {
            ends.push(v);
        } else {
            saw_tool = true;
        }
    }
    assert!(saw_tool, "没有看到后台任务的 tool_use");
    assert_eq!(ends[1]["trigger"], "task_notification", "{ends:?}");
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "settled"),
        "最后一轮之前就发了 settled"
    );
    let st = rpc.event("settled", Duration::from_secs(20));
    assert_eq!(st["background_tasks"], json!([]), "{st}");
    // Reads and nothing new running: no second `settled`.
    let quiet_until = Instant::now() + Duration::from_secs(3);
    while let Some(v) = rpc.recv(quiet_until.saturating_duration_since(Instant::now())) {
        assert_ne!(v["type"], "settled", "又发了一次 settled");
    }
}

/// While a command waits (here `compact` with a slow answer, ~8 s), commands that neither write nor
/// wait are answered at once, in between, and `abort` runs at once; anything after a command that
/// has to wait waits too (on the scripted model).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_reads_while_waiting() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    // Something to summarize (compact of an empty conversation fails at once).
    rpc.call("p0", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);

    rpc.forget();
    rpc.send(json!({"id": "w1", "type": "compact", "instructions": "MOCK-SLOW"}));
    // The summary is being made: compact now waits for the compact boundary.
    wait_state(&mut rpc, "busy", 20);
    let answered = |rpc: &Rpc, id: &str| {
        rpc.seen
            .iter()
            .any(|v| v["type"] == "response" && v["id"] == id)
    };
    let t = Instant::now();
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert!(st["state"].is_string(), "{st}");
    // get_messages too: its page is answered once read, the prompt still waiting.
    let m = rpc.call("m1", json!({"type": "get_messages", "limit": 5}));
    assert!(m["blocks"].is_array(), "{m}");
    assert!(!answered(&rpc, "w1"), "compact 没在等待：{:?}", rpc.seen);
    assert!(
        t.elapsed() < Duration::from_secs(6),
        "等待中的命令期间只读命令没有立即作答：{:?}",
        t.elapsed()
    );
    // compact pressed its last key and only waits: `abort` runs now, and compact still ends on
    // its own afterwards (it failed).
    let t = Instant::now();
    let a = rpc.call("a1", json!({"type": "abort"}));
    assert_eq!(a["state"], "idle", "{a}");
    assert!(!answered(&rpc, "w1"), "compact 在 abort 之前就结束了");
    assert!(
        t.elapsed() < Duration::from_secs(6),
        "等待中的命令期间 abort 没有立即执行：{:?}",
        t.elapsed()
    );
    // A command that writes waits for compact (already in manual mode: set_mode presses no key),
    // and so does a read sent after it (never ahead of a command received earlier).
    rpc.send(json!({"id": "k2", "type": "set_mode", "mode": "manual"}));
    rpc.send(json!({"id": "g2", "type": "get_state"}));
    let r = rpc.until("w1", Duration::from_secs(40), |v| v["id"] == "w1");
    assert_eq!(r["error"]["code"], "compact_failed", "{r}");
    assert!(
        !answered(&rpc, "k2") && !answered(&rpc, "g2"),
        "排在后面的命令先于 compact 作答：{:?}",
        rpc.seen
    );
    let k = rpc.until("k2", Duration::from_secs(15), |v| v["id"] == "k2");
    assert_eq!(k["success"], true, "{k}");
    assert!(
        !answered(&rpc, "g2"),
        "get_state 先于更早收到的 set_mode 作答"
    );
    let g = rpc.until("g2", Duration::from_secs(15), |v| v["id"] == "g2");
    assert_eq!(g["data"]["state"], "idle", "{g}");
    settle_idle(&mut rpc);
}

/// `exit` while a background task runs: Claude Code asks first; without `stop_tasks` the question is
/// dismissed and `exit` fails, with it the tasks are stopped and claude exits (on the scripted model).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_exit_with_tasks() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    run_turn_allowing(&mut rpc, "bg", "MOCK-LONGTASK please");
    settle_idle(&mut rpc);
    // ccrpc answers the question itself: the Session is not reported as waiting meanwhile.
    let no_waiting = |rpc: &Rpc| {
        assert!(
            !rpc.seen
                .iter()
                .any(|v| v["type"] == "state" && v["state"] == "waiting"),
            "exit 期间报了 waiting：{:?}",
            rpc.seen
        );
    };
    rpc.forget();
    rpc.send(json!({"id": "x1", "type": "exit"}));
    let r = rpc.until("x1", Duration::from_secs(30), |v| v["id"] == "x1");
    assert_eq!(r["error"]["code"], "tasks_running", "{r}");
    // The question is dismissed: back at the input box, claude still running.
    wait_screen(&mut rpc, "x1s", |lines| {
        !lines
            .iter()
            .any(|l| l.contains("Background work is running"))
    });
    assert_eq!(
        rpc.call("x1g", json!({"type": "get_state"}))["state"],
        "idle"
    );
    no_waiting(&rpc);
    rpc.forget();
    rpc.call("x2", json!({"type": "exit", "stop_tasks": true}));
    rpc.event("session_exit", Duration::from_secs(20));
    no_waiting(&rpc);
}

/// A background shell stopped with TaskStop ends in get_tasks: Claude Code sends no notification for
/// it, so ccrpc takes the tool's result as its end.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_task_stop_ends_the_task() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    run_turn_allowing(&mut rpc, "bg", "MOCK-LONGTASK please");
    // `tasks` says so as it starts, and as it ends.
    let tasks_say = |rpc: &mut Rpc, what: &str, running: bool| {
        rpc.until(what, Duration::from_secs(20), |v| {
            v["type"] == "tasks"
                && v["tasks"].as_array().is_some_and(|a| {
                    a.iter().any(|t| {
                        t["command"] == "sleep 300" && (t["status"] == "running") == running
                    })
                })
        })
    };
    let started = tasks_say(&mut rpc, "tasks：后台 shell 在运行", true);
    let t = started["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["command"] == "sleep 300")
        .unwrap();
    assert!(
        t["tool_use_id"].is_string() && t["idle"] == false,
        "{started}"
    );
    settle_idle(&mut rpc);
    let shell = |rpc: &mut Rpc, id: &str| {
        let tasks = rpc.call(id, json!({"type": "get_tasks"}));
        tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["kind"] == "shell" && t["command"] == "sleep 300")
            .unwrap_or_else(|| panic!("没有那个后台 shell：{tasks}"))
            .clone()
    };
    assert_eq!(shell(&mut rpc, "t1")["status"], "running");
    run_turn_allowing(&mut rpc, "stop", "MOCK-STOPTASK please");
    tasks_say(&mut rpc, "tasks：后台 shell 停了", false);
    settle_idle(&mut rpc);
    assert_eq!(shell(&mut rpc, "t2")["status"], "stopped");
}

/// SIGTERM (CoDeck's Disconnect fallback) while idle ends ccrpc as a closed stdin does: it exits 0,
/// detached, and the Session can be attached again at once (on the scripted model).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_sigterm_detaches() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    let pid = rpc.child.id();
    // A page asked just before: answered before ccrpc goes, and held up for at most 5 s.
    // `get_messages` dispatches to the history worker and returns from `handle_line` at once, so a
    // synchronous `get_state` round-trip right after it guarantees ccrpc has read `m1` before SIGTERM.
    rpc.send(json!({"id": "m1", "type": "get_messages"}));
    rpc.call("g1", json!({"type": "get_state"}));
    // SAFETY: plain kill(2) on this test's own ccrpc child, not reaped yet.
    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        if let Some(s) = rpc.child.try_wait().unwrap() {
            break s;
        }
        assert!(Instant::now() < deadline, "SIGTERM 后 ccrpc 没有退出");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status:?}");
    let m = rpc.until("响应 m1", Duration::from_secs(15), |v| {
        v["type"] == "response" && v["id"] == "m1"
    });
    assert!(
        m["success"] == true
            || m["error"]["message"]
                .as_str()
                .is_some_and(|s| s.contains("SIGTERM")),
        "{m}"
    );
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    let mut next = Rpc::attach(&env, &[&holder]);
    next.shell_pid = shell_pid;
    let r = next.event("ready", Duration::from_secs(20));
    assert_eq!(r["state"], "idle", "{r}");
}

/// The Pane is shared with a person (ADR-0001): their Client sets the PTY size and ccrpc follows it;
/// writing goes on meanwhile. Too small a Pane to read the approval dialog on makes ccrpc switch
/// it to 120×40 and read the dialog there. Only one ccrpc per Session; the old options are gone
/// (on the scripted model).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_shared_pane() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    assert_eq!(
        ready["size"],
        json!([120, 40]),
        "new starts at the work size: {ready}"
    );
    let holder = ready["holder_id"].as_str().unwrap().to_string();

    // A person shows the Pane at a size far too small for the dialog: the VT follows.
    let _person = person_resizes(&env, &holder, 40, 12);
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let st = rpc.call("s0", json!({"type": "get_state"}));
        if st["size"] == json!([40, 12]) {
            let scr = rpc.call("s1", json!({"type": "get_screen"}));
            assert_eq!(scr["lines"].as_array().unwrap().len(), 12);
            break;
        }
        assert!(Instant::now() < deadline, "没有跟随人设的尺寸：{st}");
        std::thread::sleep(Duration::from_millis(200));
    }

    // Still writes; the approval's options are read at 120×40.
    rpc.forget();
    rpc.call("t1", json!({"type": "prompt", "text": "MOCK-TOOL please"}));
    let pr = rpc.event("permission_request", Duration::from_secs(30));
    assert_eq!(pr["tool_name"], "Bash", "{pr}");
    let meanings: Vec<&str> = pr["options"]
        .as_array()
        .unwrap_or_else(|| panic!("permission_request 没带 options：{pr}"))
        .iter()
        .filter_map(|o| o["meaning"].as_str())
        .collect();
    assert!(meanings.contains(&"allow_always"), "{pr}");
    let st = rpc.call("t2", json!({"type": "get_state"}));
    assert_eq!(st["size"], json!([120, 40]), "{st}");
    rpc.call(
        "t3",
        json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "allow"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");

    // One ccrpc per Session; the removed options are refused.
    for args in [vec![holder.as_str()], vec!["--co-display", holder.as_str()]] {
        let out = ccrpc_cmd(&env)
            .arg("attach")
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args:?}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            err.contains("已有 ccrpc 连着") || err.contains("用法：ccrpc attach"),
            "{args:?}: {err}"
        );
    }
}

/// The background claude processes the Pane's claude `pane_claude` started (the transient daemon,
/// keyed to this test's own config dir, with its PTY hosts and claude processes): stopped when the
/// test is done, once the Pane's claude is gone (it starts the daemon again while it runs).
struct Daemons {
    pane_claude: Option<u32>,
}

impl Drop for Daemons {
    fn drop(&mut self) {
        let Some(pane_claude) = self.pane_claude else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        while transcript::live::pid_exists(pane_claude) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
        }
        let out = std::process::Command::new("/bin/ps")
            .args(["-A", "-o", "pid=,ppid=,command="])
            .output()
            .unwrap();
        let table: Vec<(u32, u32, String)> = String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| {
                let mut it = l.split_whitespace();
                let pid = it.next()?.parse().ok()?;
                let ppid = it.next()?.parse().ok()?;
                Some((pid, ppid, it.collect::<Vec<_>>().join(" ")))
            })
            .collect();
        let spawned = format!("\"pid\":{pane_claude}}}");
        let mut ours: Vec<u32> = table
            .iter()
            .filter(|(_, _, c)| c.contains("daemon run") && c.contains(&spawned))
            .map(|(p, _, _)| *p)
            .collect();
        loop {
            let more: Vec<u32> = table
                .iter()
                .filter(|(p, pp, _)| ours.contains(pp) && !ours.contains(p))
                .map(|(p, _, _)| *p)
                .collect();
            if more.is_empty() {
                break;
            }
            ours.extend(more);
        }
        let signal = |sig| {
            for p in &ours {
                // SAFETY: only processes descended from this test's own Pane's claude.
                unsafe { libc::kill(*p as i32, sig) };
            }
        };
        signal(libc::SIGTERM);
        let deadline = Instant::now() + Duration::from_secs(20);
        while ours.iter().any(|p| transcript::live::pid_exists(*p)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(200));
        }
        signal(libc::SIGKILL);
        // The daemon's sockets: `/tmp/cc-daemon-<uid>/<hash of this test's config dir>`, named
        // on its processes' command lines.
        // SAFETY: getuid has no preconditions.
        let base = format!("/tmp/cc-daemon-{}/", unsafe { libc::getuid() });
        let dir = table
            .iter()
            .filter(|(p, _, _)| ours.contains(p))
            .find_map(|(_, _, c)| {
                let hash: String = c[c.find(&base)? + base.len()..]
                    .chars()
                    .take_while(char::is_ascii_hexdigit)
                    .collect();
                (hash.len() == 8).then(|| format!("{base}{hash}"))
            });
        if let Some(d) = dir {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// `←` on an empty input box moves the conversation to the background (agents page): the Pane's
/// claude stays as the front end of a background claude that runs it as another Session. ccrpc
/// follows it (`session_changed`); the agents page has no input box; opened again, a prompt runs
/// there to its end. `ls` reports the background Session for the Holder; a second ccrpc is still
/// refused.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_follows_the_background_session() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    // Dropped after `rpc`, which ends the Pane.
    let mut daemons = Daemons { pane_claude: None };
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    rpc.call("p1", json!({"type": "prompt", "text": "hello one"}));
    let t1 = rpc.event("turn_end", Duration::from_secs(30));
    let old = rpc.call("g1", json!({"type": "get_state"}))["session_id"].clone();
    assert!(old.is_string(), "{old}");
    let ls = || -> Value {
        let out = ccrpc_cmd(&env)
            .args(["ls", "--json"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .find(|r| r["holder_id"] == holder)
            .cloned()
            .unwrap()
    };
    daemons.pane_claude = ls()["claude_pid"].as_u64().map(|p| p as u32);

    rpc.forget();
    rpc.call("k1", json!({"type": "send_keys", "keys": ["left"]}));
    let ch = rpc.event("session_changed", Duration::from_secs(20));
    assert_eq!(ch["previous"], old, "{ch}");
    let new = ch["session_id"].clone();
    assert!(new.is_string() && new != old, "{ch}");
    wait_screen(&mut rpc, "w1", |l| {
        l.iter().any(|l| l.contains("moved to the background"))
    });
    // The agents page's box starts another background Session: nothing is typed into it.
    rpc.send(json!({"id": "p2", "type": "prompt", "text": "not typed"}));
    let r = rpc.until("p2", Duration::from_secs(30), |v| {
        v["type"] == "response" && v["id"] == "p2"
    });
    assert_eq!(r["error"]["code"], "unrecognized_screen", "{r}");

    rpc.call("k2", json!({"type": "send_keys", "keys": ["esc"]}));
    wait_screen(&mut rpc, "w2", |l| {
        l.iter().any(|l| l.contains("← for agents"))
    });
    rpc.forget();
    let d = rpc.call("p3", json!({"type": "prompt", "text": "hello two"}));
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["prompt_id"], d["prompt_id"], "{t}");
    assert_eq!(t["aborted"], false, "{t}");
    assert_eq!(t["last_text"], "ok", "{t}");
    // The new transcript only appeared with this prompt, starting with a copy of the old one:
    // none of the copy comes again, nor counts in this turn.
    let blocks: Vec<&Value> = rpc.seen.iter().filter(|v| v["type"] == "block").collect();
    let users: Vec<&Value> = blocks
        .iter()
        .filter(|b| b["kind"] == "user")
        .map(|b| &b["text"])
        .collect();
    assert_eq!(users, [&json!("hello two")], "{blocks:#?}");
    let texts = blocks.iter().filter(|b| b["kind"] == "text").count();
    assert_eq!(texts, 1, "{blocks:#?}");
    assert_eq!(t["usage"], t1["usage"], "{t} / {t1}");
    assert_eq!(t["api_cost"], t1["api_cost"], "{t} / {t1}");
    let st = until_idle(&mut rpc);
    assert_eq!(st["session_id"], new, "{st}");

    // Slash commands in the background Session (while one is typed its suggestions show above
    // the box; the mode line stays under it), then a prompt: none of them is left in the box.
    let extra = tempfile::tempdir().unwrap();
    rpc.forget();
    rpc.call(
        "s1",
        json!({"type": "slash", "command": format!("add-dir {}", extra.path().display())}),
    );
    let c = rpc.until("add-dir choice", Duration::from_secs(20), |v| {
        v["type"] == "choice" || v["type"] == "dialog"
    });
    assert_eq!(c["title"], "Adding a new directory:", "{c}");
    rpc.call(
        "c1",
        json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": option_id(&c, "Yes, add it")}),
    );
    let c = rpc.until("add-dir choice", Duration::from_secs(20), |v| {
        v["type"] == "choice" || v["type"] == "dialog"
    });
    assert_eq!(c["title"], "Add directory to workspace", "{c}");
    rpc.call(
        "c2",
        json!({"type": "answer_choice", "request_id": c["request_id"], "option_id": option_id(&c, "Yes, for this session")}),
    );
    wait_state(&mut rpc, "idle", 20);
    rpc.forget();
    rpc.call(
        "m1",
        json!({"type": "set_model", "model": "claude-opus-4-7"}),
    );
    // Mid-conversation Claude Code may ask first; wait for either the confirm choice or the model
    // change itself instead of polling blindly for 5 s.
    let v = rpc.until(
        "opus choice or session_info",
        Duration::from_secs(20),
        |v| {
            v["type"] == "choice"
                || (v["type"] == "session_info" && v["model"]["name"] == "Opus 4.7")
        },
    );
    if v["type"] == "choice" {
        rpc.call(
            "c2",
            json!({"type": "answer_choice", "request_id": v["request_id"], "option_id": v["options"][0]["id"]}),
        );
        rpc.until("opus session_info", Duration::from_secs(20), |v| {
            v["type"] == "session_info" && v["model"]["name"] == "Opus 4.7"
        });
    }
    settle_idle(&mut rpc);
    rpc.forget();
    let d = rpc.call("p4", json!({"type": "prompt", "text": "hello three"}));
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["prompt_id"], d["prompt_id"], "{t}");
    let st = rpc.call("g3", json!({"type": "get_state"}));
    assert_eq!(
        st["model"],
        json!({"id": "claude-opus-4-7", "name": "Opus 4.7"}),
        "{st}"
    );

    let row = ls();
    assert_eq!(row["session_id"], new, "{row}");
    assert_eq!(row["plugin"], true, "{row}");
    // By Holder or by the background Session's id (found through the Pane whose claude moved
    // it): either way already connected.
    for target in [holder.as_str(), new.as_str().unwrap()] {
        let out = ccrpc_cmd(&env)
            .args(["attach", target])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("已有 ccrpc 连着"),
            "{target}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Moved to the background while a reply streams: the background claude finishes the reply
/// (without a UserPromptSubmit of its own); the turn ends there, under the caller's prompt id.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_follows_a_running_turn_into_the_background() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut daemons = Daemons { pane_claude: None };
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let pane_claude = ccrpc_cmd(&env)
        .args(["ls", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let rows: Value = serde_json::from_slice(&pane_claude.stdout).unwrap();
    daemons.pane_claude = rows[0]["claude_pid"].as_u64().map(|p| p as u32);

    rpc.forget();
    let d = rpc.call("p1", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.call("k1", json!({"type": "send_keys", "keys": ["left"]}));
    let ch = rpc.event("session_changed", Duration::from_secs(20));
    assert!(ch["previous"].is_string(), "{ch}");
    let from = rpc.seen.len();
    let t = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t["prompt_id"], d["prompt_id"], "{t}");
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        t["last_text"].as_str().unwrap_or("").contains("slow"),
        "{t}"
    );
    // The reply the background claude finished comes as a block; the copied prompt does not
    // come again.
    let blocks: Vec<&Value> = rpc.seen[from..]
        .iter()
        .filter(|v| v["type"] == "block")
        .collect();
    let replies = blocks
        .iter()
        .filter(|b| b["kind"] == "text" && b["text"].as_str().is_some_and(|t| t.contains("slow")))
        .count();
    assert_eq!(replies, 1, "{blocks:#?}");
    assert!(
        !blocks.iter().any(|b| b["text"] == "MOCK-SLOW please"),
        "{blocks:#?}"
    );
}

/// The claude in Pane `holder`, as `ccrpc ls --json` lists it.
fn pane_claude(env: &Env, holder: &str) -> Option<u32> {
    let out = ccrpc_cmd(env)
        .args(["ls", "--json"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let rows: Value = serde_json::from_slice(&out.stdout).unwrap();
    rows.as_array()?.iter().find(|r| r["holder_id"] == holder)?["claude_pid"]
        .as_u64()
        .map(|p| p as u32)
}

/// One daemon per config dir, started by the first Pane that moved a conversation to the
/// background: its background claude processes carry that Pane's Holder. A second Pane's
/// conversation moved there is still followed.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_follows_the_background_session_of_a_second_pane() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut daemons = Daemons { pane_claude: None };
    let mut first = Rpc::start(&env);
    let r1 = start_session(&mut first, &env);
    daemons.pane_claude = pane_claude(&env, r1["holder_id"].as_str().unwrap());
    first.call("p1", json!({"type": "prompt", "text": "hello one"}));
    first.event("turn_end", Duration::from_secs(30));
    first.call("k1", json!({"type": "send_keys", "keys": ["left"]}));
    first.event("session_changed", Duration::from_secs(20));

    let mut second = Rpc::start(&env);
    start_session(&mut second, &env);
    second.call("p2", json!({"type": "prompt", "text": "hello two"}));
    second.event("turn_end", Duration::from_secs(30));
    let old = second.call("g1", json!({"type": "get_state"}))["session_id"].clone();
    second.forget();
    second.call("k2", json!({"type": "send_keys", "keys": ["left"]}));
    let ch = second.until("session_changed", Duration::from_secs(20), |v| {
        v["type"] == "session_changed"
    });
    assert_eq!(ch["previous"], old, "{ch}");
    second.call("k3", json!({"type": "send_keys", "keys": ["esc"]}));
    wait_screen(&mut second, "w1", |l| {
        l.iter().any(|l| l.contains("← for agents"))
    });
    second.forget();
    let d = second.call("p3", json!({"type": "prompt", "text": "hello three"}));
    let t = second.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["prompt_id"], d["prompt_id"], "{t}");
    let st = second.call("g2", json!({"type": "get_state"}));
    assert_eq!(st["session_id"], ch["session_id"], "{st}");
}

/// `new --fork`: a Fork of a running Session from before one of its prompts (conversation only),
/// from before the prompt that wrote a file (code too: the warning waits for the caller, cancel
/// keeps the code), of the whole Session, and a Fork that fails (nothing left, exit code 1).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_fork() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let w = env.work.join("w.txt");
    let write = format!("MOCK-WRITE {} now", w.display());
    run_turn_allowing(&mut rpc, "p1", "first plain");
    run_turn_allowing(&mut rpc, "p2", &write);
    run_turn_allowing(&mut rpc, "p3", "third one");
    settle_idle(&mut rpc);
    let origin = rpc.call("g0", json!({"type": "get_state"}))["session_id"]
        .as_str()
        .unwrap()
        .to_string();
    let msgs = rpc.call("m1", json!({"type": "get_messages"}));
    let prompts: Vec<String> = msgs["blocks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|b| b["kind"] == "user")
        .map(|b| b["uuid"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(prompts.len(), 3, "{prompts:?}");
    let transcript_of = |sid: &str| -> std::path::PathBuf {
        for d in std::fs::read_dir(env.cc_dir.join("projects"))
            .unwrap()
            .flatten()
        {
            let p = d.path().join(format!("{sid}.jsonl"));
            if p.exists() {
                return p;
            }
        }
        panic!("没有 {sid} 的 transcript");
    };
    let origin_len = std::fs::metadata(transcript_of(&origin)).unwrap().len();
    // Waits for the Fork, answering startup dialogs as `start_session` does.
    let fork_of = |opts: &[&str]| -> (Rpc, Value) {
        let log = std::env::var("CCRPC_E2E_FORK_LOG").unwrap_or_default();
        let mut all = vec!["--fork", origin.as_str()];
        if !log.is_empty() {
            all.extend(["--log", log.as_str()]);
        }
        all.extend(opts);
        let mut f = Rpc::start_in(&env, &env.work, &all);
        let ready = f.event("ready", Duration::from_secs(20));
        f.shell_pid = shell_pid(&env, ready["holder_id"].as_str().unwrap());
        let done = f.until("fork", Duration::from_secs(90), |v| {
            if v["type"] == "dialog" && v["waiting_for"] != "startup" {
                panic!("Fork 启动时出现了认不出的界面：{v}");
            }
            v["type"] == "fork" || v["type"] == "rewind"
        });
        (f, done)
    };

    // 1. Before the third prompt, the conversation only.
    let (mut f1, done) = fork_of(&["--fork-at", &prompts[2], "--fork-title", "origin (Fork)"]);
    assert!(done["error"].is_null(), "{done}");
    let sid = done["session_id"].as_str().unwrap().to_string();
    assert_ne!(sid, origin);
    assert_eq!(done["origin"], origin.as_str(), "{done}");
    assert_eq!(done["text"], "third one", "{done}");
    assert_eq!(done["title"], "origin (Fork)", "{done}");
    let ch = f1.seen.iter().find(|v| v["type"] == "started").cloned();
    assert_eq!(ch.unwrap()["session_id"], sid.as_str());
    // The copied history comes as no blocks.
    assert!(
        !f1.seen
            .iter()
            .any(|v| v["type"] == "block" && v["kind"] == "user"),
        "{:?}",
        f1.seen
    );
    let fork_tx = std::fs::read_to_string(transcript_of(&sid)).unwrap();
    let uuids = |tx: &str| -> Vec<String> {
        tx.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter_map(|v| v["uuid"].as_str().map(str::to_string))
            .collect()
    };
    let entries = uuids(&fork_tx);
    assert!(entries.contains(&prompts[0]) && entries.contains(&prompts[1]));
    assert!(
        !entries.contains(&prompts[2]),
        "回退掉的提示词不该在 Fork 里"
    );
    assert!(fork_tx.contains("\"customTitle\":\"origin (Fork)\""));
    // The Origin Session is untouched; the Fork goes on as any Session.
    assert_eq!(
        std::fs::metadata(transcript_of(&origin)).unwrap().len(),
        origin_len
    );
    until_idle(&mut f1);
    f1.forget();
    f1.call("f1p", json!({"type": "prompt", "text": "after fork"}));
    let t = f1.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["last_text"], "ok", "{t}");
    drop(f1);

    // 2. Before the prompt that wrote w.txt, code too: the warning waits; cancel keeps the code.
    assert!(w.exists());
    let (mut f2, rw) = fork_of(&[
        "--fork-at",
        &prompts[1],
        "--fork-restore",
        "both",
        "--fork-title",
        "origin (Fork 2)",
    ]);
    assert_eq!(rw["type"], "rewind", "{rw}");
    assert!(rw["warning"].is_string(), "{rw}");
    let options: Vec<&str> = rw["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["option"].as_str().unwrap())
        .collect();
    assert_eq!(options, ["both", "conversation"], "{rw}");
    let st = f2.call("f2g", json!({"type": "get_state"}));
    assert_eq!(st["requests"], json!([rw]), "{st}");
    let (a, before) = f2.call_seeing(
        "f2a",
        json!({"type": "answer_rewind", "request_id": rw["request_id"], "cancel": true}),
    );
    assert_eq!(a["text"], write.as_str(), "{a}");
    assert!(ended(&before, &rw["request_id"]), "{before:?}");
    let done = f2.event("fork", Duration::from_secs(30));
    assert!(done["error"].is_null(), "{done}");
    assert_eq!(done["text"], write.as_str(), "{done}");
    assert!(w.exists(), "取消时只恢复对话，代码不变");
    drop(f2);

    // 3. The whole Session.
    let (f3, done) = fork_of(&["--fork-title", "origin (Fork 3)"]);
    assert!(done["error"].is_null(), "{done}");
    assert!(done["text"].is_null(), "{done}");
    let tx = std::fs::read_to_string(transcript_of(done["session_id"].as_str().unwrap())).unwrap();
    let entries = uuids(&tx);
    assert!(
        prompts.iter().all(|p| entries.contains(p)),
        "整段 Fork 应含全部提示词"
    );
    drop(f3);

    // 3b. A prompt sent right after `ready` waits for the Fork, then goes into the new Session.
    let log = std::env::var("CCRPC_E2E_FORK_LOG").unwrap_or_default();
    let mut opts = vec!["--fork", origin.as_str(), "--fork-at", &prompts[2]];
    if !log.is_empty() {
        opts.extend(["--log", log.as_str()]);
    }
    let mut f5 = Rpc::start_in(&env, &env.work, &opts);
    let ready = f5.event("ready", Duration::from_secs(20));
    f5.shell_pid = shell_pid(&env, ready["holder_id"].as_str().unwrap());
    f5.send(json!({"id": "early", "type": "prompt", "text": "early prompt"}));
    let done = f5.event("fork", Duration::from_secs(90));
    assert!(done["error"].is_null(), "{done}");
    let r = f5.until("early", Duration::from_secs(60), |v| v["id"] == "early");
    assert_eq!(r["success"], true, "{r}");
    let tx = std::fs::read_to_string(transcript_of(done["session_id"].as_str().unwrap())).unwrap();
    assert!(tx.contains("early prompt"));
    drop(f5);

    // 3c. The warning's confirm page left with Esc in the TUI: no rewind, the Fork is cancelled.
    let (mut f6, rw) = fork_of(&["--fork-at", &prompts[1], "--fork-restore", "both"]);
    assert_eq!(rw["type"], "rewind", "{rw}");
    f6.call("esc", json!({"type": "send_keys", "keys": ["esc", "esc"]}));
    let done = f6.event("fork", Duration::from_secs(30));
    assert_eq!(done["error"]["code"], "cancelled", "{done}");
    f6.stdin.take();
    assert_eq!(f6.child.wait().unwrap().code(), Some(1));

    // 4. A prompt that is not on the Main Line: the Fork fails and ccrpc ends with 1.
    let (mut f4, done) = fork_of(&["--fork-at", "00000000-0000-0000-0000-000000000000"]);
    assert_eq!(done["error"]["code"], "not_found", "{done}");
    f4.stdin.take();
    let status = f4.child.wait().unwrap();
    assert_eq!(status.code(), Some(1));

    // 5. No such Session: refused before any Pane is opened.
    let out = ccrpc_cmd(&env)
        .args(["new", "--cwd"])
        .arg(&env.work)
        .args([
            "--fork",
            "11111111-2222-3333-4444-555555555555",
            "--",
            "--plugin-dir",
        ])
        .arg(&env.plugin_dir)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("找不到 Session"));
}

/// `/btw`: answered in a panel with nothing in the transcript. Sent while busy it is confirmed by
/// the panel; the answer comes out whole, however tall; the panel is not an unrecognized dialog,
/// and closing it leaves the turn running and the Session usable.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_btw() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    rpc.call("p0", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    settle_idle(&mut rpc);

    // Idle, and taller than the panel.
    rpc.forget();
    rpc.call(
        "i1",
        json!({"type": "slash", "command": "btw long MOCK-BTWLONG"}),
    );
    let a = rpc.until("回答", Duration::from_secs(15), |v| {
        v["type"] == "btw" && v["answering"] == false
    });
    assert_eq!(a["question"], "long MOCK-BTWLONG", "{a}");
    let want: Vec<String> = (1..=25)
        .map(|n| format!("L{n:02}"))
        .chain(["end".to_string()])
        .collect();
    let got = a["text"].as_str().unwrap().replace("L25 end", "L25\nend");
    let got: Vec<&str> = got.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(got, want, "{a}");
    wait_screen(&mut rpc, "top", |l| {
        l.iter().any(|r| r.trim() == "L01")
            && l.iter()
                .any(|r| r.trim_end().to_lowercase().ends_with("esc to close"))
    });
    // While it is open nothing can be typed, and the card stays what it is.
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["state"], "waiting", "{st}");
    std::thread::sleep(Duration::from_secs(1));
    rpc.call("c1", json!({"type": "close_btw"}));
    btw_ended(&mut rpc);
    wait_state(&mut rpc, "idle", 15);
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "dialog" || v["type"] == "unrecognized"),
        "面板被当成了认不出的界面"
    );

    // Busy: the steer is confirmed by the panel, and the turn is not stopped by closing it.
    rpc.forget();
    rpc.call("b0", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    let d = rpc.call("b1", json!({"type": "steer", "text": "/btw busy MOCK-BTW"}));
    assert_eq!(d["delivered_as"], "btw", "{d}");
    let a = rpc.until("回答", Duration::from_secs(15), |v| {
        v["type"] == "btw" && v["answering"] == false
    });
    assert_eq!(
        a["text"], "BTW-ANSWER first line.\n\nsecond paragraph.",
        "{a}"
    );
    rpc.send(json!({"type": "steer", "text": "during the panel", "id": "b2"}));
    let r = rpc.until("响应", Duration::from_secs(20), |v| {
        v["type"] == "response" && v["id"] == "b2"
    });
    assert!(
        matches!(r["error"]["code"].as_str(), Some("btw_open" | "not_busy")),
        "{r}"
    );
    rpc.call("b3", json!({"type": "abort"}));
    btw_ended(&mut rpc);
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        t["last_text"].as_str().unwrap_or("").contains("slow"),
        "{t}"
    );
    settle_idle(&mut rpc);
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "dialog" || v["type"] == "unrecognized"),
        "面板被当成了认不出的界面"
    );
    rpc.call("p1", json!({"type": "prompt", "text": "after the panel"}));
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["last_text"], "ok", "{t}");
}

/// The `/btw` panel's request ended.
fn btw_ended(rpc: &mut Rpc) {
    rpc.until("btw 的 request_end", Duration::from_secs(15), |v| {
        v["type"] == "request_end" && v["request_id"] == "btw"
    });
}

/// The main line's text as it is shown (the plugin's MessageDisplay): `pending_text` batches, in
/// order and under the turn's prompt id, of the text the transcript then has; none kept after the
/// turn. One message shown can be several text blocks of the transcript (text, a tool call, text).
/// Narration, for which MessageDisplay does not come, is told too (the plugin's module).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_pending_text() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    let shown = |rpc: &Rpc| -> String {
        let batches: Vec<&Value> = rpc
            .seen
            .iter()
            .filter(|v| v["type"] == "pending_text")
            .collect();
        batches.iter().filter_map(|v| v["delta"].as_str()).collect()
    };

    let p = rpc.call("p1", json!({"type": "prompt", "text": "MOCK-LINES please"}));
    let end = rpc.event("turn_end", Duration::from_secs(30));
    let want = "line one\nline two\nline three";
    assert_eq!(end["last_text"], want, "{end}");
    let batches: Vec<&Value> = rpc
        .seen
        .iter()
        .filter(|v| v["type"] == "pending_text")
        .collect();
    // Shown a line at a time; the last batch may come after the transcript has it.
    assert!(batches.len() >= 2, "没有分批显示：{batches:?}");
    assert!(
        batches.iter().all(
            |v| v["message_id"] == batches[0]["message_id"] && v["prompt_id"] == p["prompt_id"]
        ),
        "{batches:?}"
    );
    let text = shown(&rpc);
    assert!(
        text.starts_with("line one\nline two\n") && want.starts_with(&text),
        "{text:?}"
    );
    let st = rpc.call("g1", json!({"type": "get_state"}));
    assert_eq!(st["pending_texts"], json!([]), "{st}");

    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("p2", json!({"type": "prompt", "text": "MOCK-SPLIT please"}));
    rpc.event("turn_end", Duration::from_secs(30));
    let text = shown(&rpc);
    assert!(
        text.starts_with("before the call\n")
            && "before the call\nafter the call\nok".starts_with(&text),
        "{text:?}"
    );
    for t in ["before the call\n", "after the call\n"] {
        assert!(
            rpc.seen
                .iter()
                .any(|v| v["type"] == "block" && v["kind"] == "text" && v["text"] == t),
            "transcript 里没有 {t:?}"
        );
    }

    until_idle(&mut rpc);
    rpc.forget();
    rpc.call(
        "p3",
        json!({"type": "prompt", "text": "MOCK-NARRATION MOCK-LINES please"}),
    );
    // The text after it takes about a second more.
    rpc.until("narration 的 pending_text", Duration::from_secs(20), |v| {
        v["type"] == "pending_text" && v["delta"] == "Looking around.\n\n"
    });
    rpc.event("turn_end", Duration::from_secs(30));
}

/// `compact` waits for the compaction: answered with the compact boundary's trigger and context
/// sizes; `compaction_start` (the plugin's PreCompact) and `compaction_end` (the boundary) frame
/// it. The Session takes prompts afterwards.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_compact() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));

    until_idle(&mut rpc);
    rpc.forget();
    let c = rpc.call(
        "c1",
        json!({"type": "compact", "instructions": "keep it short"}),
    );
    assert_eq!(c["trigger"], "manual", "{c}");
    assert!(c["pre_tokens"].is_u64() && c["post_tokens"].is_u64(), "{c}");
    let start = rpc
        .seen
        .iter()
        .position(|v| v["type"] == "compaction_start")
        .expect("没有 compaction_start");
    assert_eq!(rpc.seen[start]["trigger"], "manual");
    let end = rpc
        .seen
        .iter()
        .position(|v| v["type"] == "compaction_end")
        .expect("compact 返回前没有 compaction_end");
    assert!(start < end, "compaction_start 在 compaction_end 之后");
    assert_eq!(rpc.seen[end]["pre_tokens"], c["pre_tokens"]);

    rpc.call("p2", json!({"type": "prompt", "text": "again"}));
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["last_text"], "ok", "{t}");

    // A slow summary (the Session stays busy throughout): `abort` runs during the wait, and
    // `compact` reports that no compaction was made. `Compacting conversation…` has a space in its
    // verb so `recognize::spinner` emits no `progress` event; wait for it on screen instead.
    until_idle(&mut rpc);
    rpc.forget();
    rpc.send(json!({"id": "c2", "type": "compact", "instructions": "MOCK-SLOW"}));
    rpc.event("compaction_start", Duration::from_secs(20));
    wait_state(&mut rpc, "busy", 20);
    wait_screen(&mut rpc, "compacting", |ls| {
        ls.iter().any(|l| l.contains("Compacting"))
    });
    let a = rpc.call("a1", json!({"type": "abort"}));
    assert_eq!(a["state"], "idle", "{a}");
    let r = rpc.until("响应 c2", Duration::from_secs(20), |v| v["id"] == "c2");
    assert_eq!(r["error"]["code"], "compact_failed", "{r}");
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "compaction_end"),
        "中止的压缩发了 compaction_end"
    );
}

/// `new` whose claude cannot start (`--resume` of a Session that does not exist): `start_failed`
/// says why, the Pane is closed, ccrpc ends with 1 and without `session_exit` or `fatal`.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_start_failed() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut cmd = ccrpc_cmd(&env);
    cmd.args(["new", "--cwd"])
        .arg(&env.work)
        .args(["--", "--plugin-dir"])
        .arg(&env.plugin_dir)
        .args(["--resume", "00000000-0000-4000-8000-000000000000"]);
    let mut rpc = Rpc::spawn(cmd);
    let ready = rpc.event("ready", Duration::from_secs(20));
    let shell = shell_pid(&env, ready["holder_id"].as_str().unwrap()).unwrap();
    rpc.shell_pid = Some(shell);
    // Well before the 30 s a Pane without claude is given: claude's error is on the screen.
    let f = rpc.event("start_failed", Duration::from_secs(20));
    assert_eq!(f["code"], "exited", "{f}");
    assert!(
        f["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("No conversation found")),
        "{f}"
    );
    assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(1));
    // The Pane is gone with ccrpc's `exit` in its shell.
    let deadline = Instant::now() + Duration::from_secs(20);
    while transcript::live::pid_exists(shell) {
        assert!(Instant::now() < deadline, "Pane 没有随 start_failed 结束");
        std::thread::sleep(Duration::from_millis(200));
    }
    rpc.shell_pid = None;
    while let Some(v) = rpc.recv(Duration::from_millis(200)) {
        rpc.seen.push(v);
    }
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "session_exit" || v["type"] == "fatal"),
        "{:?}",
        rpc.seen
    );
}

/// `attach` to a target that is not there: `fatal` is the last line of stdout, and ccrpc ends
/// with 1.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_fatal() {
    // No claude runs here: nothing listens at the model's address.
    let env = setup_with("mock-key", "http://127.0.0.1:9", "claude-sonnet-4-5");
    let mut rpc = Rpc::attach(&env, &["no-such-target"]);
    let f = rpc.event("fatal", Duration::from_secs(20));
    assert!(f["message"].as_str().is_some_and(|m| !m.is_empty()), "{f}");
    assert!(
        !f["message"].as_str().unwrap().starts_with("ccrpc: "),
        "{f}"
    );
    assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(1));
    assert!(rpc.recv(Duration::from_millis(500)).is_none());
}

/// A folder not trusted yet, the trust dialog answered No: claude ends before the Session has an
/// id, `start_failed` says `untrusted`, the Pane is closed and ccrpc ends with 1.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_start_failed_untrusted() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let fresh_dir = tempfile::tempdir().unwrap();
    let fresh = fresh_dir.path().canonicalize().unwrap();
    let mut rpc = Rpc::start_in(&env, &fresh, &[]);
    let ready = rpc.event("ready", Duration::from_secs(20));
    let shell = shell_pid(&env, ready["holder_id"].as_str().unwrap()).unwrap();
    rpc.shell_pid = Some(shell);
    let c = rpc.until("trust", Duration::from_secs(30), |v| v["type"] == "choice");
    assert_eq!(c["layout"], "trust_folder", "{c}");
    rpc.send(
        json!({"id": "t1", "type": "answer_choice", "request_id": c["request_id"],
        "option_id": option_id(&c, "No, exit")}),
    );
    let f = rpc.event("start_failed", Duration::from_secs(60));
    assert_eq!(f["code"], "untrusted", "{f}");
    assert_eq!(f["message"], "没有信任这个目录", "{f}");
    assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(1));
    let deadline = Instant::now() + Duration::from_secs(20);
    while transcript::live::pid_exists(shell) {
        assert!(Instant::now() < deadline, "Pane 没有随 start_failed 结束");
        std::thread::sleep(Duration::from_millis(200));
    }
    rpc.shell_pid = None;
}

/// Starting with `--add-dir` folders not trusted yet: a choice for each, one after the other, and
/// (since 2.1.336) No starts the Session without that folder.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_add_dir_at_startup() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let dirs = dirs.each_ref().map(|d| d.path().canonicalize().unwrap());
    let mut cmd = ccrpc_cmd(&env);
    cmd.args(["new", "--cwd"])
        .arg(&env.work)
        .args(["--", "--plugin-dir"])
        .arg(&env.plugin_dir);
    for d in &dirs {
        cmd.arg(format!("--add-dir={}", d.display()));
    }
    let mut rpc = Rpc::spawn(cmd);
    let ready = rpc.event("ready", Duration::from_secs(20));
    rpc.shell_pid = shell_pid(&env, ready["holder_id"].as_str().unwrap());
    // Yes to the first, No to the second: claude starts over without it, and asks about the first again.
    let mut asked = Vec::new();
    loop {
        let v = rpc.until("trust or started", Duration::from_secs(30), |v| {
            v["type"] == "choice" || v["type"] == "started"
        });
        if v["type"] == "started" {
            break;
        }
        assert_eq!(v["layout"], "trust_add_dir", "{v}");
        let dir = v["options"][0]["description"].as_str().unwrap();
        let i = dirs.iter().position(|d| d.as_os_str() == dir).unwrap();
        let option = if i == 0 { "1" } else { "2" };
        asked.push(i);
        rpc.call(
            &format!("t{}", asked.len()),
            json!({"type": "answer_choice", "request_id": v["request_id"],
                "option_id": option}),
        );
    }
    assert_eq!(asked[..2], [0, 1]);
    let left_out = dirs[1].file_name().unwrap().to_str().unwrap().to_owned();
    wait_screen(&mut rpc, "g", |l| {
        let text = l.concat();
        text.contains("Started without --add-dir") && text.contains(&left_out)
    });
}

/// `prompt` with a slash command, whatever it does: a panel that leaves no record (`/cost`) is
/// delivered `as "command"` within a few seconds, not after 30 s; a local command with a record
/// (`/rename`) has its uuid; a Tab in a prompt is recorded as spaces and still confirmed; a plugin's
/// skill typed by its bare name (`/probe x`) is recorded with the plugin's name (`/<plugin>:probe x`)
/// and still found.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_prompt_slash_and_tab() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let skill = env.plugin_dir.join("skills").join("probe");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: probe\ndescription: A probe skill for tests.\n---\nReply ok.\n",
    )
    .unwrap();
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);

    rpc.forget();
    let t = Instant::now();
    let c = rpc.call("c1", json!({"type": "prompt", "text": "/cost"}));
    assert_eq!(c["delivered_as"], "command", "{c}");
    assert_eq!(
        (&c["uuid"], &c["prompt_id"]),
        (&Value::Null, &Value::Null),
        "{c}"
    );
    assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
    // Whatever it left on the screen is closed again.
    rpc.call("k1", json!({"type": "send_keys", "keys": ["esc"]}));
    settle_idle(&mut rpc);

    let r = rpc.call("r1", json!({"type": "prompt", "text": "/rename e2e-title"}));
    assert_eq!(r["delivered_as"], "prompt", "{r}");
    assert!(r["uuid"].is_string(), "{r}");
    settle_idle(&mut rpc);

    let t = Instant::now();
    let p = rpc.call("p1", json!({"type": "prompt", "text": "a\tb\tc"}));
    assert!(p["uuid"].is_string(), "{p}");
    assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
    rpc.event("turn_end", Duration::from_secs(30));

    until_idle(&mut rpc);
    rpc.forget();
    let s = rpc.call(
        "s1",
        json!({"type": "prompt", "text": "/probe 第一行\n第二行"}),
    );
    assert!(s["uuid"].as_str().is_some(), "{s}");
    assert!(s["prompt_id"].as_str().is_some(), "{s}");
    rpc.event("turn_end", Duration::from_secs(30));
}

/// A successful `new -- --resume` keeps the original Session. Its old blocks are available as
/// history without being replayed, and the next turn emits live blocks.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_resume_keeps_the_session() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    let ready = start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    let old_text = "Remember the resume marker: amber compass.";
    let old = rpc.call("p1", json!({"type": "prompt", "text": old_text}));
    let end = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(end["prompt_id"], old["prompt_id"], "{end}");
    let state = until_idle(&mut rpc);
    let session = state["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("缺少 session_id：{state}"));
    let history = rpc.call("m1", json!({"type": "get_messages"}));
    let old_blocks = history["blocks"]
        .as_array()
        .unwrap_or_else(|| panic!("缺少 blocks：{history}"));
    assert!(
        old_blocks
            .iter()
            .any(|b| b["kind"] == "user" && b["text"] == old_text)
            && old_blocks
                .iter()
                .any(|b| b["kind"] == "text" && b["text"] == "ok"),
        "{history}"
    );

    let exit = rpc.call("x1", json!({"type": "exit", "close_pane": true}));
    rpc.event("session_exit", Duration::from_secs(20));
    assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(0), "{exit}");
    let holder = ready["holder_id"].as_str().unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Some(pid) = shell_pid(&env, holder) {
        assert!(
            Instant::now() < deadline,
            "Pane 仍在运行（PID {pid}）：{ready}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    rpc.shell_pid = None;

    let mut cmd = ccrpc_cmd(&env);
    cmd.args(["new", "--cwd"])
        .arg(&env.work)
        .args(["--", "--plugin-dir"])
        .arg(&env.plugin_dir)
        .args(["--resume", session]);
    let mut resumed = Rpc::spawn(cmd);
    let ready = resumed.event("ready", Duration::from_secs(20));
    resumed.shell_pid = shell_pid(&env, ready["holder_id"].as_str().unwrap());
    let connected = if ready["session_id"].is_null() {
        resumed.until("resume startup", Duration::from_secs(20), |v| {
            v["type"] == "started" || v["type"] == "start_failed"
        })
    } else {
        ready
    };
    assert_ne!(connected["type"], "start_failed", "{connected}");
    assert_eq!(connected["session_id"], session, "{connected}");
    until_idle(&mut resumed);

    let history = resumed.call("m2", json!({"type": "get_messages"}));
    let blocks = history["blocks"]
        .as_array()
        .unwrap_or_else(|| panic!("缺少 blocks：{history}"));
    for old in old_blocks {
        assert!(blocks.contains(old), "缺少历史块 {old}：{history}");
    }
    for v in &resumed.seen {
        assert_ne!(v["type"], "block", "恢复时重播了历史块：{v}");
    }

    let text = "Continue after resume with a silver compass.";
    let prompt = resumed.call("p2", json!({"type": "prompt", "text": text}));
    let end = resumed.event("turn_end", Duration::from_secs(30));
    assert_eq!(end["prompt_id"], prompt["prompt_id"], "{end}");
    assert_eq!(end["aborted"], false, "{end}");
    assert_eq!(end["last_text"], "ok", "{end}");
    until_idle(&mut resumed);
    for v in &resumed.seen {
        assert_ne!(v["type"], "start_failed", "{v}");
        if v["type"] == "block" {
            assert!(
                !old_blocks.iter().any(|b| b["uuid"] == v["uuid"]),
                "恢复时重播了历史块：{v}"
            );
        }
    }
    assert!(
        resumed.seen.iter().any(|v| v["type"] == "block"
            && v["kind"] == "user"
            && v["uuid"] == prompt["uuid"]
            && v["text"] == text)
            && resumed
                .seen
                .iter()
                .any(|v| v["type"] == "block" && v["kind"] == "text" && v["text"] == "ok"),
        "缺少新一轮的实时块：{end}，已收到 {:?}",
        resumed.seen
    );
}

/// `clear` switches the Session in place. The same Claude process emits live blocks from the new
/// transcript, and history contains only the new Session's messages.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_clear_changes_the_session() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    let old_text = "Remember the clear marker: copper lantern.";
    let old = rpc.call("p1", json!({"type": "prompt", "text": old_text}));
    let end = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(end["prompt_id"], old["prompt_id"], "{end}");
    let before = until_idle(&mut rpc);
    assert!(before["session_id"].is_string(), "{before}");
    let holder = before["holder_id"].as_str().unwrap();
    let pid = pane_claude(&env, holder);
    assert!(pid.is_some(), "{before}");
    let history = rpc.call("m1", json!({"type": "get_messages"}));
    let old_blocks = history["blocks"]
        .as_array()
        .unwrap_or_else(|| panic!("缺少 blocks：{history}"));
    assert!(
        old_blocks
            .iter()
            .any(|b| b["kind"] == "user" && b["text"] == old_text)
            && old_blocks
                .iter()
                .any(|b| b["kind"] == "text" && b["text"] == "ok"),
        "{history}"
    );

    let clear = rpc.call("c1", json!({"type": "clear"}));
    assert_eq!(clear, json!({}), "{clear}");
    let changed = rpc.event("session_changed", Duration::from_secs(20));
    assert_eq!(changed["previous"], before["session_id"], "{changed}");
    assert!(changed["session_id"].is_string(), "{changed}");
    assert_ne!(changed["session_id"], before["session_id"], "{changed}");
    assert_eq!(changed["cwd"], before["cwd"], "{changed}");
    let after = until_idle(&mut rpc);
    assert_eq!(after["session_id"], changed["session_id"], "{after}");
    assert_eq!(after["holder_id"], holder, "{after}");
    assert_eq!(pane_claude(&env, holder), pid, "{after}");
    rpc.forget();

    let text = "Start after clear with a glass lantern.";
    let prompt = rpc.call("p2", json!({"type": "prompt", "text": text}));
    let end = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(end["prompt_id"], prompt["prompt_id"], "{end}");
    assert_eq!(end["aborted"], false, "{end}");
    assert_eq!(end["last_text"], "ok", "{end}");
    let user = rpc.until("new Session's user block", Duration::from_secs(20), |v| {
        v["type"] == "block" && v["kind"] == "user"
    });
    assert_eq!(user["uuid"], prompt["uuid"], "{user}");
    assert_eq!(user["text"], text, "{user}");
    let reply = rpc.until("new Session's reply block", Duration::from_secs(20), |v| {
        v["type"] == "block" && v["kind"] == "text"
    });
    assert_eq!(reply["text"], "ok", "{reply}");
    let history = rpc.call("m2", json!({"type": "get_messages"}));
    let blocks = history["blocks"]
        .as_array()
        .unwrap_or_else(|| panic!("缺少 blocks：{history}"));
    for v in [&user, &reply] {
        assert!(
            blocks
                .iter()
                .any(|b| b["uuid"] == v["uuid"] && b["text"] == v["text"]),
            "{history}"
        );
    }
    for b in blocks {
        assert!(
            b["text"] != old_text && !old_blocks.iter().any(|old| old["uuid"] == b["uuid"]),
            "清空后仍有旧块：{b}"
        );
    }
}

/// First-class `ccrpc new` launch options: invalid `--effort` and `-p`/`--print` fail immediately
/// with `fatal` (no Pane started); valid `--model`, `--permission-mode`, `--effort`,
/// `--append-system-prompt`, and `--disallowed-tools` reach Claude Code and take effect.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_launch_options() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");

    for bad_args in [
        &["new", "--effort", "bogus"][..],
        &["new", "--", "-p", "hi"][..],
    ] {
        let mut cmd = ccrpc_cmd(&env);
        cmd.args(bad_args);
        let mut rpc = Rpc::spawn(cmd);
        let f = rpc.event("fatal", Duration::from_secs(20));
        assert!(f["message"].as_str().is_some_and(|m| !m.is_empty()), "{f}");
        assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(1));
    }

    let mut rpc = Rpc::start_in(
        &env,
        &env.work,
        &[
            "--model",
            "claude-opus-4-7",
            "--permission-mode",
            "plan",
            "--effort",
            "low",
            "--append-system-prompt",
            "LAUNCH-OPT-TEST",
            "--disallowed-tools",
            "WebFetch",
        ],
    );
    start_session(&mut rpc, &env);
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    let st = rpc.call("g0", json!({"type": "get_state"}));
    assert_eq!(st["mode"], "plan", "{st}");
    assert_eq!(st["effort"], "low", "{st}");
    assert_eq!(st["model"]["id"], "claude-opus-4-7", "{st}");
}

/// Cost and turn guardrails: invalid `--max-turns` / `--max-budget-usd` fail immediately with
/// `fatal`; `--max-turns 1` caps turn 1 with `stop_reason: "max_turns"` and rejects the next
/// `prompt` with `guardrail_reached`; `set_limits` updates/clears limits and returns ledger totals;
/// `--max-budget-usd` triggers `guardrail_reached` / `stop_reason: "max_budget_usd"`.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_guardrails() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");

    for bad_args in [
        &["new", "--max-turns", "0"][..],
        &["new", "--max-budget-usd", "-1"][..],
    ] {
        let mut cmd = ccrpc_cmd(&env);
        cmd.args(bad_args);
        let mut rpc = Rpc::spawn(cmd);
        let f = rpc.event("fatal", Duration::from_secs(20));
        assert!(f["message"].as_str().is_some_and(|m| !m.is_empty()), "{f}");
        assert_eq!(rpc.wait_exit(Duration::from_secs(20)), Some(1));
    }

    let mut rpc = Rpc::start_in(&env, &env.work, &["--max-turns", "1"]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    // Turn 1 succeeds and emits stop_reason = max_turns.
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    let end1 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(end1["stop_reason"], "max_turns", "{end1}");
    until_idle(&mut rpc);

    // Prompt 2 is blocked by max_turns.
    rpc.send(json!({"id": "p2", "type": "prompt", "text": "second"}));
    let err2 = rpc.until("响应 p2", Duration::from_secs(15), |v| {
        v["type"] == "response" && v["id"] == "p2"
    });
    assert_eq!(err2["success"], false, "{err2}");
    assert_eq!(err2["error"]["code"], "guardrail_reached", "{err2}");

    // Query and raise max_turns via set_limits.
    let lim = rpc.call("l1", json!({"type": "set_limits", "max_turns": 3}));
    assert_eq!(lim["max_turns"], 3, "{lim}");
    assert_eq!(lim["turns_used"], 1, "{lim}");
    assert!(lim["cost_usd"].is_number(), "{lim}");

    // Now prompt 2 succeeds, and setting a tiny max_budget_usd blocks prompt 3.
    rpc.call(
        "p3",
        json!({"type": "prompt", "text": "second after raise"}),
    );
    let end2 = rpc.event("turn_end", Duration::from_secs(30));
    assert!(end2.get("stop_reason").is_none(), "{end2}");
    until_idle(&mut rpc);

    let lim2 = rpc.call(
        "l2",
        json!({"type": "set_limits", "max_budget_usd": 0.000001}),
    );
    assert_eq!(lim2["max_budget_usd"], 0.000001, "{lim2}");
    assert_eq!(lim2["turns_used"], 2, "{lim2}");

    rpc.send(json!({"id": "p4", "type": "prompt", "text": "over budget"}));
    let err3 = rpc.until("响应 p4", Duration::from_secs(15), |v| {
        v["type"] == "response" && v["id"] == "p4"
    });
    assert_eq!(err3["success"], false, "{err3}");
    assert_eq!(err3["error"]["code"], "guardrail_reached", "{err3}");

    // Clearing limits via null restores normal operation.
    let lim3 = rpc.call(
        "l3",
        json!({"type": "set_limits", "max_turns": null, "max_budget_usd": null}),
    );
    assert!(lim3["max_turns"].is_null(), "{lim3}");
    assert!(lim3["max_budget_usd"].is_null(), "{lim3}");
}

/// The limits hold for every way to start a turn (`slash`, `compact`), and turns that were
/// aborted are still counted after reattaching.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_turn_limit_covers_commands_and_reattach() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start_in(&env, &env.work, &["--max-turns", "2"]);
    let ready = start_session(&mut rpc, &env);
    until_idle(&mut rpc);
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    until_idle(&mut rpc);
    rpc.forget();
    rpc.call("p2", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.call("a1", json!({"type": "abort"}));
    let t = rpc.event("turn_end", Duration::from_secs(20));
    assert_eq!(t["aborted"], true, "{t}");
    assert_eq!(t["stop_reason"], "max_turns", "{t}");
    until_idle(&mut rpc);
    for (id, c) in [
        ("s1", json!({"type": "slash", "command": "init"})),
        ("c1", json!({"type": "compact"})),
    ] {
        let mut c = c;
        c["id"] = json!(id);
        rpc.send(c);
        let r = rpc.until(id, Duration::from_secs(20), |v| v["id"] == id);
        assert_eq!(r["error"]["code"], "guardrail_reached", "{r}");
    }

    // SAFETY: plain kill(2) on this test's own ccrpc child, not reaped yet.
    unsafe { libc::kill(rpc.child.id() as i32, libc::SIGTERM) };
    assert_eq!(rpc.wait_exit(Duration::from_secs(15)), Some(0));
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    let mut next = Rpc::attach(&env, &[ready["holder_id"].as_str().unwrap()]);
    next.shell_pid = shell_pid;
    next.event("ready", Duration::from_secs(20));
    until_idle(&mut next);
    let l = next.call("l1", json!({"type": "set_limits", "max_turns": 2}));
    assert_eq!(l["turns_used"], 2, "{l}");
}

/// A budget reached mid-turn aborts the turn, a tool waiting for approval included. When a panel
/// takes the Esc and the turn ends by itself, the one that queued input starts is aborted.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_budget_aborts_running_turns() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    rpc.event("turn_end", Duration::from_secs(30));
    until_idle(&mut rpc);
    rpc.forget();
    let p = rpc.call("p2", json!({"type": "prompt", "text": "MOCK-SLOW please"}));
    rpc.until("streaming", Duration::from_secs(20), |v| {
        v["type"] == "progress" && v["tokens"].as_u64().is_some_and(|n| n > 0)
    });
    rpc.call("s1", json!({"type": "steer", "text": "MOCK-SLOW again"}));
    rpc.call("s2", json!({"type": "steer", "text": "/status"}));
    let tiny = json!({"type": "set_limits", "max_budget_usd": 0.000001});
    rpc.call("l0", tiny.clone());
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["prompt_id"], p["prompt_id"], "{t}");
    assert_eq!(t["stop_reason"], "max_budget_usd", "{t}");
    rpc.event("settled", Duration::from_secs(30));
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "turn_end" && v["aborted"] == false),
        "排队的一轮跑完了：{:?}",
        rpc.seen
    );

    rpc.call("l1", json!({"type": "set_limits", "max_budget_usd": null}));
    // An aborted turn may leave its prompt in the input box.
    rpc.call(
        "p3",
        json!({"type": "prompt", "text": "MOCK-TOOL please", "keep_draft": false}),
    );
    rpc.event("permission_request", Duration::from_secs(30));
    rpc.call("l2", tiny);
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], true, "{t}");
    assert_eq!(t["stop_reason"], "max_budget_usd", "{t}");
    assert!(!env.work.join("mock-tool.txt").exists());
}

/// A prompt among claude's arguments goes in before ccrpc listens: the limits hold for its turn too.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_limits_hold_for_the_launch_prompt() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let launch = |limit: &[&str], claude: &[&str]| {
        let mut cmd = ccrpc_cmd(&env);
        cmd.args(["new", "--cwd"])
            .arg(&env.work)
            .args(limit)
            .arg("--")
            .args(claude)
            .arg("--plugin-dir")
            .arg(&env.plugin_dir);
        Rpc::spawn(cmd)
    };
    let close = |mut rpc: Rpc| {
        until_idle(&mut rpc);
        rpc.call("x", json!({"type": "exit", "close_pane": true}));
    };

    let mut rpc = launch(&["--max-budget-usd", "0.000001"], &["MOCK-TOOL please"]);
    let t = rpc.event("turn_end", Duration::from_secs(40));
    assert_eq!(t["aborted"], true, "{t}");
    assert_eq!(t["stop_reason"], "max_budget_usd", "{t}");
    assert!(!env.work.join("mock-tool.txt").exists());
    close(rpc);

    // Within the limit it is a turn like any other.
    let mut rpc = launch(&["--max-turns", "1"], &["MOCK-SLOW please"]);
    let started = rpc.event("started", Duration::from_secs(40));
    let t = rpc.event("turn_end", Duration::from_secs(40));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(t["prompt_id"].is_string(), "{t}");
    assert_eq!(t["stop_reason"], "max_turns", "{t}");
    close(rpc);

    // Resumed, its one turn is used up.
    let sid = started["session_id"].as_str().unwrap();
    let mut rpc = launch(
        &["--max-turns", "1"],
        &["--resume", sid, "MOCK-SLOW please"],
    );
    let t = rpc.event("turn_end", Duration::from_secs(40));
    assert_eq!(t["aborted"], true, "{t}");
    assert_eq!(t["stop_reason"], "max_turns", "{t}");
    close(rpc);

    // With no prompt among them, what a person types is theirs, also when it reads like an argument
    // ccrpc added itself.
    let mut rpc = launch(
        &[
            "--max-turns",
            "1",
            "--append-system-prompt",
            "MOCK-SLOW please",
        ],
        &["--resume", sid],
    );
    let ready = rpc.event("ready", Duration::from_secs(40));
    until_idle(&mut rpc);
    let mut person = person_resizes(&env, ready["holder_id"].as_str().unwrap(), 120, 40);
    for keys in ["MOCK-SLOW please", "\r"] {
        person
            .write_all(&toh_proto::Frame::Input(keys.into()).encode())
            .unwrap();
        std::thread::sleep(Duration::from_millis(500));
    }
    let t = rpc.event("turn_end", Duration::from_secs(40));
    assert_eq!(t["aborted"], false, "{t}");
    close(rpc);
}

/// Opt-in blocking `Stop` hook: delaying the reply must not trigger a premature `turn_end`,
/// and answering `block` keeps the turn alive until a subsequent `Stop` is allowed.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_stop_hook_delay_and_block() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    let sub = rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "Stop", "blocking": true}]}),
    );
    assert_eq!(sub["restart_required"], json!([]), "{sub}");

    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    let h1 = rpc.until("blocking Stop hook #1", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "Stop" && v["blocking"] == true
    });
    let rid1 = h1["request_id"].as_str().unwrap().to_string();
    // Hold the Stop hook longer than ABORT_GRACE (1500ms) and verify no premature turn_end.
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "turn_end"),
        "premature turn_end while Stop hook was pending: {:?}",
        rpc.seen
    );
    // Block the first Stop so the turn continues.
    rpc.call(
        "ah1",
        json!({"type": "answer_hook", "request_id": rid1, "decision": "block", "reason": "continue once"}),
    );
    let h2 = rpc.until("blocking Stop hook #2", Duration::from_secs(30), |v| {
        v["type"] == "hook_event"
            && v["event"] == "Stop"
            && v["blocking"] == true
            && v["request_id"] != rid1
    });
    let rid2 = h2["request_id"].as_str().unwrap().to_string();
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "turn_end"),
        "turn_end emitted despite blocked Stop: {:?}",
        rpc.seen
    );
    rpc.call(
        "ah2",
        json!({"type": "answer_hook", "request_id": rid2, "decision": "allow"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
}

/// `PreToolUse` `updated_input` rewrite + `PermissionRequest` correlation + `answer_permission`
/// validation (invalid `updated_permissions` keeps the pending request alive) and rewrite.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_pretool_rewrite_and_permission_rewrite() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "PreToolUse", "blocking": true}]}),
    );
    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "MOCK-TOOL please"}));
    let pre = rpc.until("blocking PreToolUse", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "PreToolUse" && v["blocking"] == true
    });
    let pre_id = pre["request_id"].as_str().unwrap().to_string();
    let rewritten = json!({"command": "printf pretool-rewritten > mock-tool.txt"});
    rpc.call(
        "ah1",
        json!({"type": "answer_hook", "request_id": pre_id, "decision": "ask", "updated_input": rewritten}),
    );

    // PermissionRequest must still correlate with the PreToolUse call despite input rewrite.
    let perm = rpc.event("permission_request", Duration::from_secs(30));
    let perm_id = perm["request_id"].as_str().unwrap().to_string();

    // Invalid updated_permissions (setMode) must return bad_request and keep the request alive.
    rpc.send(json!({
        "id": "bad1",
        "type": "answer_permission",
        "request_id": perm_id,
        "decision": "allow",
        "updated_permissions": [{"type": "setMode", "mode": "acceptEdits", "destination": "session"}]
    }));
    let bad = rpc.until("bad1 response", Duration::from_secs(15), |v| {
        v["id"] == "bad1"
    });
    assert_eq!(bad["error"]["code"], "bad_request", "{bad}");

    // Valid answer_permission with updated_input succeeds on the same request_id.
    rpc.call(
        "ok1",
        json!({
            "type": "answer_permission",
            "request_id": perm_id,
            "decision": "allow",
            "updated_input": {"command": "printf perm-rewritten > mock-tool.txt"}
        }),
    );
    rpc.event("turn_end", Duration::from_secs(30));
    let content = std::fs::read_to_string(env.work.join("mock-tool.txt")).unwrap();
    assert_eq!(content, "perm-rewritten");
}

/// A blocking hook nobody answers in time (Claude Code gives up on it) or whose process dies: the prompt and
/// the end of the turn went ahead, and the turn is reported like any other.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_abandoned_hooks_keep_the_turn() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    for event in ["Stop", "UserPromptSubmit"] {
        rpc.call(
            "sub",
            json!({"type": "subscribe_hooks", "events": [{"event": event, "blocking": true}]}),
        );
        rpc.forget();
        rpc.send(
            json!({"id": format!("p-{event}"), "type": "prompt", "text": format!("hello {event}")}),
        );
        rpc.until(event, Duration::from_secs(30), |v| {
            v["type"] == "hook_event" && v["event"] == event && v["blocking"] == true
        });
        kill_held_hook(&env);
        let t = rpc.event("turn_end", Duration::from_secs(45));
        assert_eq!(t["aborted"], false, "{event}: {t}");
        assert!(t["prompt_id"].is_string(), "{event}: {t}");
        until_idle(&mut rpc);
    }
}

/// Events the default plugin does not register come from the one `--subscribe-hooks` adds, and a blocked
/// prompt is reported to who sent it, without a turn.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_extra_hook_event_and_blocked_prompt() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start_in(
        &env,
        &env.work,
        &["--subscribe-hooks", "SessionEnd,UserPromptSubmit"],
    );
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.send(json!({"id": "p1", "type": "prompt", "text": "hello"}));
    let h = rpc.until("UserPromptSubmit", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "UserPromptSubmit"
    });
    rpc.call(
        "a1",
        json!({"type": "answer_hook", "request_id": h["request_id"], "decision": "block", "reason": "no"}),
    );
    let r = rpc.until("p1 response", Duration::from_secs(30), |v| v["id"] == "p1");
    assert_eq!(r["error"]["code"], "hook_blocked", "{r}");
    until_idle(&mut rpc);
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "turn_start" || v["type"] == "turn_end"),
        "{:?}",
        rpc.seen
    );

    rpc.call("s1", json!({"type": "slash", "command": "clear"}));
    let e = rpc.until("SessionEnd", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "SessionEnd"
    });
    assert_eq!(e["blocking"], false, "{e}");
    assert_eq!(e["input"]["reason"], "clear", "{e}");
}

/// Review item 1: `--subscribe-hooks` with a launch prompt receives the startup blocking
/// `UserPromptSubmit` and `Stop` hooks instead of missing them during socket startup.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_launch_prompt_subscribe_hooks() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut cmd = ccrpc_cmd(&env);
    cmd.args([
        "new",
        "--cwd",
        env.work.to_str().unwrap(),
        "--subscribe-hooks",
        "UserPromptSubmit,Stop",
        "--",
        "hello",
        "--plugin-dir",
        env.plugin_dir.to_str().unwrap(),
    ]);
    let mut rpc = Rpc::spawn(cmd);
    let ready = rpc.event("ready", Duration::from_secs(30));
    rpc.shell_pid = shell_pid(&env, ready["holder_id"].as_str().unwrap());

    let ups = rpc.until("startup UserPromptSubmit", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "UserPromptSubmit" && v["blocking"] == true
    });
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "turn_end"),
        "premature turn_end before UserPromptSubmit: {:?}",
        rpc.seen
    );
    rpc.call(
        "a1",
        json!({"type": "answer_hook", "request_id": ups["request_id"], "decision": "allow"}),
    );

    let stop = rpc.until("startup Stop", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "Stop" && v["blocking"] == true
    });
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "turn_end"),
        "premature turn_end before Stop was allowed: {:?}",
        rpc.seen
    );
    rpc.call(
        "a2",
        json!({"type": "answer_hook", "request_id": stop["request_id"], "decision": "allow"}),
    );

    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    until_idle(&mut rpc);
    rpc.call("x1", json!({"type": "exit", "close_pane": true}));
}

/// Review item 2: `abort` while a blocking `Stop` hook is pending and a steer is queued must not
/// let the killed `Stop` of turn A count as a third turn.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_abort_with_queued_steer_during_pending_stop() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "Stop", "blocking": true}]}),
    );
    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    let h1 = rpc.until("blocking Stop #1", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "Stop" && v["blocking"] == true
    });
    let rid1 = h1["request_id"].as_str().unwrap().to_string();

    rpc.call("s1", json!({"type": "steer", "text": "MOCK-STEERED next"}));
    rpc.until("non-empty queue", Duration::from_secs(20), |v| {
        v["type"] == "queue" && v["items"].as_array().is_some_and(|a| !a.is_empty())
    });

    rpc.call("ab1", json!({"type": "abort"}));
    let t1 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t1["aborted"], true, "{t1}");

    let h2 = rpc.until("blocking Stop #2", Duration::from_secs(30), |v| {
        v["type"] == "hook_event"
            && v["event"] == "Stop"
            && v["blocking"] == true
            && v["request_id"] != rid1
    });
    rpc.call(
        "a2",
        json!({"type": "answer_hook", "request_id": h2["request_id"], "decision": "allow"}),
    );
    let t2 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t2["aborted"], false, "{t2}");
    assert_eq!(t2["last_text"], "STEER-TURN", "{t2}");
    rpc.event("settled", Duration::from_secs(30));

    let extra_ends = rpc.seen.iter().filter(|v| v["type"] == "turn_end").count();
    assert_eq!(
        extra_ends, 0,
        "unexpected extra turn_end events after turn A + turn B: {:?}",
        rpc.seen
    );
}

/// Review item 3: `send_now` is rejected with `unsupported` while a blocking `Stop` hook is
/// pending, leaving the turn and queued steer intact.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_send_now_rejected_while_stop_hook_pending() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "Stop", "blocking": true}]}),
    );
    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "hello"}));
    let h1 = rpc.until("blocking Stop #1", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "Stop" && v["blocking"] == true
    });
    let rid1 = h1["request_id"].as_str().unwrap().to_string();

    rpc.call("s1", json!({"type": "steer", "text": "MOCK-STEERED next"}));
    rpc.until("non-empty queue", Duration::from_secs(20), |v| {
        v["type"] == "queue" && v["items"].as_array().is_some_and(|a| !a.is_empty())
    });

    rpc.send(json!({"id": "n1", "type": "send_now"}));
    let r = rpc.until("n1 response", Duration::from_secs(15), |v| v["id"] == "n1");
    assert_eq!(r["error"]["code"], "unsupported", "{r}");
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "turn_end"),
        "send_now must not prematurely end the turn while Stop is pending: {:?}",
        rpc.seen
    );

    rpc.call(
        "a1",
        json!({"type": "answer_hook", "request_id": rid1, "decision": "allow"}),
    );
    let t1 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t1["aborted"], false, "{t1}");

    let h2 = rpc.until("blocking Stop #2", Duration::from_secs(30), |v| {
        v["type"] == "hook_event"
            && v["event"] == "Stop"
            && v["blocking"] == true
            && v["request_id"] != rid1
    });
    rpc.call(
        "a2",
        json!({"type": "answer_hook", "request_id": h2["request_id"], "decision": "allow"}),
    );
    let t2 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t2["aborted"], false, "{t2}");
    assert_eq!(t2["last_text"], "STEER-TURN", "{t2}");
}

/// Review item 4: when `UserPromptSubmit` blocks a prompt, its restored draft in the input box is
/// cleared before the next command executes so subsequent prompts are not concatenated with it.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_blocked_prompt_clears_draft_before_next_command() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "UserPromptSubmit", "blocking": true}]}),
    );
    rpc.forget();
    rpc.send(json!({"id": "p1", "type": "prompt", "text": "hello"}));
    let h1 = rpc.until(
        "blocking UserPromptSubmit #1",
        Duration::from_secs(30),
        |v| v["type"] == "hook_event" && v["event"] == "UserPromptSubmit" && v["blocking"] == true,
    );
    let rid1 = h1["request_id"].as_str().unwrap().to_string();

    // Queue follow-up commands while p1's UserPromptSubmit is still pending.
    rpc.send(json!({"id": "s1", "type": "steer", "text": "next"}));
    rpc.send(json!({"id": "p2", "type": "prompt", "text": "world"}));

    rpc.call(
        "a1",
        json!({"type": "answer_hook", "request_id": rid1, "decision": "block", "reason": "nope"}),
    );

    let r1 = rpc.until("p1 response", Duration::from_secs(30), |v| v["id"] == "p1");
    assert_eq!(r1["error"]["code"], "hook_blocked", "{r1}");
    let rs1 = rpc.until("s1 response", Duration::from_secs(30), |v| v["id"] == "s1");
    assert_eq!(rs1["error"]["code"], "not_busy", "{rs1}");

    let h2 = rpc.until(
        "blocking UserPromptSubmit #2",
        Duration::from_secs(30),
        |v| {
            v["type"] == "hook_event"
                && v["event"] == "UserPromptSubmit"
                && v["blocking"] == true
                && v["request_id"] != rid1
        },
    );
    assert_eq!(h2["input"]["prompt"], "world", "{h2}");
    rpc.call(
        "a2",
        json!({"type": "answer_hook", "request_id": h2["request_id"], "decision": "allow"}),
    );
    let r2 = rpc.until("p2 response", Duration::from_secs(30), |v| v["id"] == "p2");
    assert_eq!(r2["success"], true, "{r2}");
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
}

/// Review item 6: a pending or blocked `SubagentStop` hook must not mark the subagent task as
/// `completed` in `get_tasks` until `SubagentStop` is allowed.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_subagent_stop_hook_defers_task_completion() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "SubagentStop", "blocking": true}]}),
    );
    rpc.forget();
    rpc.call("p1", json!({"type": "prompt", "text": "MOCK-SUBAGENT go"}));
    let pr = rpc.until("subagent permission", Duration::from_secs(60), |v| {
        v["type"] == "permission_request" && v["agent_id"].is_string()
    });
    rpc.call(
        "ap1",
        json!({"type": "answer_permission", "request_id": pr["request_id"], "decision": "allow"}),
    );

    // claude runs agents of its own too: their SubagentStop goes on.
    let agent_id = pr["agent_id"].clone();
    let mut others = 0;
    let mut its_stop = |rpc: &mut Rpc| loop {
        let h = rpc.until("blocking SubagentStop", Duration::from_secs(60), |v| {
            v["type"] == "hook_event" && v["event"] == "SubagentStop" && v["blocking"] == true
        });
        if h["input"]["agent_id"] == agent_id {
            return h["request_id"].as_str().unwrap().to_string();
        }
        others += 1;
        rpc.send(
            json!({"id": format!("other{others}"), "type": "answer_hook",
            "request_id": h["request_id"], "decision": "allow"}),
        );
    };
    let rid1 = its_stop(&mut rpc);

    let find_subagent = |tasks: &Value| -> Option<Value> {
        tasks["tasks"]
            .as_array()?
            .iter()
            .find(|t| t["kind"] == "agent" && t["id"] == agent_id)
            .cloned()
    };

    let tasks1 = rpc.call("g1", json!({"type": "get_tasks"}));
    let sub1 = find_subagent(&tasks1)
        .unwrap_or_else(|| panic!("subagent missing from get_tasks: {tasks1}"));
    assert_eq!(sub1["status"], "running", "{sub1}");

    rpc.call(
        "ah1",
        json!({"type": "answer_hook", "request_id": rid1, "decision": "block", "reason": "check once more"}),
    );
    let tasks2 = rpc.call("g2", json!({"type": "get_tasks"}));
    let sub2 =
        find_subagent(&tasks2).unwrap_or_else(|| panic!("subagent missing after block: {tasks2}"));
    assert_eq!(sub2["status"], "running", "{sub2}");

    let rid2 = its_stop(&mut rpc);
    rpc.call(
        "ah2",
        json!({"type": "answer_hook", "request_id": rid2, "decision": "allow"}),
    );
    rpc.until("subagent completed", Duration::from_secs(30), |v| {
        v["type"] == "tasks" && find_subagent(v).is_some_and(|t| t["status"] == "completed")
    });
}

/// Review item 8: `abort` while a blocking `UserPromptSubmit` hook is pending returns the in-flight
/// `prompt` response immediately instead of hanging for 30s and blocking exit.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_abort_during_pending_user_prompt_submit_returns_prompt() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start(&env);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.call(
        "sub1",
        json!({"type": "subscribe_hooks", "events": [{"event": "UserPromptSubmit", "blocking": true}]}),
    );
    rpc.forget();
    rpc.send(json!({"id": "p1", "type": "prompt", "text": "hello"}));
    rpc.until("blocking UserPromptSubmit", Duration::from_secs(30), |v| {
        v["type"] == "hook_event" && v["event"] == "UserPromptSubmit" && v["blocking"] == true
    });

    let started = Instant::now();
    rpc.call("ab1", json!({"type": "abort"}));
    let t = rpc.event("turn_end", Duration::from_secs(10));
    assert_eq!(t["aborted"], true, "{t}");
    let p1 = rpc.until("p1 response", Duration::from_secs(10), |v| v["id"] == "p1");
    assert_eq!(p1["success"], true, "{p1}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "prompt hung too long after abort: {:?}",
        started.elapsed()
    );

    // Closing stdin must let ccrpc exit promptly (not stuck waiting for prompt timeout).
    rpc.stdin.take();
    assert_eq!(rpc.wait_exit(Duration::from_secs(10)), Some(0));
}

/// Kills this test's `ccrpc hook` that waits for an answer.
fn kill_held_hook(env: &Env) {
    let script = r#"for p in $(pgrep -f 'hook --protocol'); do
        ps eww -o command= -p "$p" | grep -q "CCRPC_STATE_DIR=$1" && kill -9 "$p" && echo "$p"; done"#;
    let out = std::process::Command::new("/bin/sh")
        .args(["-c", script, "sh"])
        .arg(&env.state_dir)
        .output()
        .unwrap();
    assert!(!out.stdout.is_empty(), "no held hook found");
}

/// Step 4: calling a custom tool registered via `--tool` routes `tools/call` through the opt-in
/// MCP bridge to `tool_call_request` and delivers `answer_tool_call` back to Claude Code.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_custom_tool_call() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let tool_spec = r#"{"name":"lookup_doc","description":"Look up a document","input_schema":{"type":"object","properties":{"query":{"type":"string"}}}}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--tool", tool_spec]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-MCP-CALL lookup_doc"}),
    );
    // Claude Code may ask for permission before invoking an MCP tool; allow it if prompted.
    let req = loop {
        let ev = rpc.until(
            "tool_call_request or permission",
            Duration::from_secs(60),
            |v| v["type"] == "tool_call_request" || v["type"] == "permission_request",
        );
        if ev["type"] == "permission_request" {
            rpc.call(
                "ap1",
                json!({"type": "answer_permission", "request_id": ev["request_id"], "decision": "allow"}),
            );
            continue;
        }
        break ev;
    };
    assert_eq!(req["tool_name"], "lookup_doc", "{req}");
    assert_eq!(req["arguments"]["query"], "hello", "{req}");
    let rid = req["request_id"].as_str().unwrap().to_string();

    rpc.call(
        "at1",
        json!({"type": "answer_tool_call", "request_id": rid, "text": "doc-42"}),
    );
    rpc.until("request_end", Duration::from_secs(15), |v| {
        v["type"] == "request_end" && v["request_id"] == rid
    });
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        t["last_text"]
            .as_str()
            .unwrap_or("")
            .contains("MCP-RESULT: doc-42"),
        "{t}"
    );
}

/// Step 4: aborting a turn while an opt-in MCP custom tool call is in-flight propagates
/// `notifications/cancelled` to `tool_call_cancelled` + `request_end` and ends the turn aborted.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_custom_tool_cancel_on_abort() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let tool_spec = r#"{"name":"slow_tool","description":"Slow custom tool","input_schema":{"type":"object","properties":{"query":{"type":"string"}}}}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--tool", tool_spec]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-MCP-CALL slow_tool"}),
    );
    let req = loop {
        let ev = rpc.until(
            "tool_call_request or permission",
            Duration::from_secs(60),
            |v| v["type"] == "tool_call_request" || v["type"] == "permission_request",
        );
        if ev["type"] == "permission_request" {
            rpc.call(
                "ap1",
                json!({"type": "answer_permission", "request_id": ev["request_id"], "decision": "allow"}),
            );
            continue;
        }
        break ev;
    };
    let rid = req["request_id"].as_str().unwrap().to_string();

    rpc.call("ab1", json!({"type": "abort"}));
    rpc.until("tool_call_cancelled", Duration::from_secs(30), |v| {
        v["type"] == "tool_call_cancelled" && v["request_id"] == rid
    });
    rpc.until("request_end", Duration::from_secs(15), |v| {
        v["type"] == "request_end" && v["request_id"] == rid
    });
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], true, "{t}");
}

/// Step 4: starting with `--mcp-bridge` and no initial tools, then calling `register_tools` at
/// runtime emits `notifications/tools/list_changed` so Claude Code refreshes its tool list and
/// invokes the newly registered tool.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_custom_tool_runtime_register() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let mut rpc = Rpc::start_in(&env, &env.work, &["--mcp-bridge"]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    let initial = rpc.call("q0", json!({"type": "set_tools"}));
    assert_eq!(initial["enabled"], true, "{initial}");
    assert_eq!(initial["tools"], json!([]), "{initial}");

    let reg = rpc.call(
        "r1",
        json!({
            "type": "register_tools",
            "tools": [{
                "name": "dynamic_tool",
                "description": "Registered at runtime",
                "input_schema": {"type": "object", "properties": {"query": {"type": "string"}}}
            }]
        }),
    );
    assert_eq!(reg["enabled"], true, "{reg}");
    assert_eq!(reg["tools"].as_array().map(Vec::len), Some(1), "{reg}");

    // Give Claude Code a brief moment to process `notifications/tools/list_changed`.
    std::thread::sleep(Duration::from_millis(500));

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-MCP-CALL dynamic_tool"}),
    );
    let req = loop {
        let ev = rpc.until(
            "tool_call_request or permission",
            Duration::from_secs(60),
            |v| v["type"] == "tool_call_request" || v["type"] == "permission_request",
        );
        if ev["type"] == "permission_request" {
            rpc.call(
                "ap1",
                json!({"type": "answer_permission", "request_id": ev["request_id"], "decision": "allow"}),
            );
            continue;
        }
        break ev;
    };
    assert_eq!(req["tool_name"], "dynamic_tool", "{req}");
    let rid = req["request_id"].as_str().unwrap().to_string();
    rpc.call(
        "at1",
        json!({"type": "answer_tool_call", "request_id": rid, "text": "dynamic-ok"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        t["last_text"]
            .as_str()
            .unwrap_or("")
            .contains("MCP-RESULT: dynamic-ok"),
        "{t}"
    );
}

/// Step 4 (follow-up #1): passing 5,000 Chinese characters prefixed by 0, 1, and 2 ASCII letters
/// spans 8 KiB BufReader chunks at every UTF-8 byte alignment without disconnecting the bridge.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_custom_tool_cjk_across_8k_chunk() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let tool_spec = r#"{"name":"echo_cjk","description":"Echo CJK text","input_schema":{"type":"object","properties":{"query":{"type":"string"}}}}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--tool", tool_spec]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    let cjk = "汉".repeat(5000);
    for pad in 0..=2usize {
        let expected = format!("{}{cjk}", "a".repeat(pad));
        rpc.forget();
        rpc.call(
            &format!("p{pad}"),
            json!({"type": "prompt", "text": format!("MOCK-MCP-CJK echo_cjk {pad}")}),
        );
        let req = loop {
            let ev = rpc.until(
                "tool_call_request or permission",
                Duration::from_secs(60),
                |v| v["type"] == "tool_call_request" || v["type"] == "permission_request",
            );
            if ev["type"] == "permission_request" {
                rpc.call(
                    &format!("ap{pad}"),
                    json!({"type": "answer_permission", "request_id": ev["request_id"], "decision": "allow"}),
                );
                continue;
            }
            break ev;
        };
        assert_eq!(req["tool_name"], "echo_cjk", "{req}");
        assert_eq!(req["arguments"]["query"], expected, "pad={pad}");
        let rid = req["request_id"].as_str().unwrap().to_string();
        let reply = format!("cjk-ok-{pad}");
        rpc.call(
            &format!("at{pad}"),
            json!({"type": "answer_tool_call", "request_id": rid, "text": reply}),
        );
        let t = rpc.event("turn_end", Duration::from_secs(30));
        assert_eq!(t["aborted"], false, "{t}");
        assert!(
            t["last_text"]
                .as_str()
                .unwrap_or("")
                .contains(&format!("MCP-RESULT: cjk-ok-{pad}")),
            "{t}"
        );
        until_idle(&mut rpc);
    }
}

/// Step 4 (follow-up #6): when ccrpc exits, `mcp-bridge` clears its tools and emits
/// `notifications/tools/list_changed`, so after re-attaching Claude Code no longer exposes the
/// dead custom tools.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_custom_tool_cleared_after_disconnect() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let tool_spec = r#"{"name":"ephemeral_tool","description":"Ephemeral custom tool","input_schema":{"type":"object","properties":{"query":{"type":"string"}}}}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--tool", tool_spec]);
    let ready = start_session(&mut rpc, &env);
    let holder = ready["holder_id"].as_str().unwrap().to_string();
    until_idle(&mut rpc);

    // Confirm the tool works before disconnect.
    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-MCP-CALL ephemeral_tool"}),
    );
    let req = loop {
        let ev = rpc.until(
            "tool_call_request or permission",
            Duration::from_secs(60),
            |v| v["type"] == "tool_call_request" || v["type"] == "permission_request",
        );
        if ev["type"] == "permission_request" {
            rpc.call(
                "ap1",
                json!({"type": "answer_permission", "request_id": ev["request_id"], "decision": "allow"}),
            );
            continue;
        }
        break ev;
    };
    let rid = req["request_id"].as_str().unwrap().to_string();
    rpc.call(
        "at1",
        json!({"type": "answer_tool_call", "request_id": rid, "text": "before-disconnect"}),
    );
    let t1 = rpc.event("turn_end", Duration::from_secs(30));
    assert!(
        t1["last_text"]
            .as_str()
            .unwrap_or("")
            .contains("MCP-RESULT: before-disconnect"),
        "{t1}"
    );
    until_idle(&mut rpc);

    // Disconnect ccrpc (dropping McpBridgeServer), then re-attach.
    let shell_pid = rpc.shell_pid.take();
    drop(rpc);
    std::thread::sleep(Duration::from_millis(500));

    let mut rpc = Rpc::attach(&env, &[&holder]);
    rpc.shell_pid = shell_pid;
    rpc.event("ready", Duration::from_secs(20));
    let state = rpc.call("q1", json!({"type": "set_tools"}));
    assert_eq!(state["enabled"], false, "{state}");
    assert_eq!(state["tools"], json!([]), "{state}");

    rpc.forget();
    rpc.call(
        "p2",
        json!({"type": "prompt", "text": "MOCK-MCP-CALL ephemeral_tool"}),
    );
    let t2 = rpc.event("turn_end", Duration::from_secs(30));
    assert_eq!(t2["aborted"], false, "{t2}");
    // The request may still list the tool (Claude Code keeps the list it sent, for the prompt cache),
    // but calling it says it is gone, with no permission prompt.
    let text = t2["last_text"].as_str().unwrap_or("");
    assert!(
        text.contains("No such tool available") || text.contains("MCP-TOOL-MISSING"),
        "expected tool to be removed after disconnect, got: {t2}"
    );
}

/// Step 5: `--output-schema` exposes the internal `mcp__ccrpc__structured_output` tool, validates
/// the payload with `jsonschema`, and emits `turn_end.structured_output` without surfacing any
/// `tool_call_request` event.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_structured_output_happy_path() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--output-schema", schema]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    // Internal structured_output tool is hidden from user custom tool state.
    let tools = rpc.call("t1", json!({"type": "set_tools"}));
    assert_eq!(tools["enabled"], true, "{tools}");
    assert_eq!(tools["tools"], json!([]), "{tools}");

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-STRUCTURED-OK"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t["aborted"], false, "{t}");
    assert_eq!(
        t["structured_output"],
        json!({"answer": "forty-two", "confidence": 0.95}),
        "{t}"
    );
    assert!(t.get("structured_output_error").is_none(), "{t}");
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "tool_call_request"),
        "internal structured_output call must not emit tool_call_request"
    );
}

/// Step 5: invalid `structured_output` payload returns `isError: true` with validation errors so
/// Claude retries within the same turn and succeeds.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_structured_output_validation_retry() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--output-schema", schema]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-STRUCTURED-RETRY"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t["aborted"], false, "{t}");
    assert_eq!(
        t["structured_output"],
        json!({"answer": "fixed", "confidence": 0.9}),
        "{t}"
    );
    assert!(t.get("structured_output_error").is_none(), "{t}");
}

/// Step 5: when the model initially replies with plain text without calling `structured_output`,
/// ccrpc blocks main-line `Stop` to remind it, and `turn_end` carries the submitted result.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_structured_output_stop_retry() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--output-schema", schema]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-STRUCTURED-STOP-RETRY"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t["aborted"], false, "{t}");
    assert_eq!(
        t["structured_output"],
        json!({"answer": "after-stop", "confidence": 0.9}),
        "{t}"
    );
    assert!(t.get("structured_output_error").is_none(), "{t}");
}

/// Step 5: a Subagent calling `structured_output` must NOT be recorded as the main line's turn
/// output; when the main line never submits, `turn_end` emits `structured_output_error` instead.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_structured_output_ignores_subagent() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let mut rpc = Rpc::start_in(&env, &env.work, &["--output-schema", schema]);
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-STRUCTURED-SUBAGENT"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(90));
    assert_eq!(t["aborted"], false, "{t}");
    assert!(
        t.get("structured_output").is_none(),
        "subagent structured_output must not be accepted: {t}"
    );
    assert!(
        t.get("structured_output_error")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty()),
        "expected structured_output_error when main line never submitted: {t}"
    );
}

/// Step 5: in `plan` permission mode, `structured_output` carries `readOnlyHint: true` and must
/// not trigger any `permission_request`.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_structured_output_plan_mode_no_permission() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let mut rpc = Rpc::start_in(
        &env,
        &env.work,
        &["--permission-mode", "plan", "--output-schema", schema],
    );
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-STRUCTURED-OK"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t["aborted"], false, "{t}");
    assert_eq!(
        t["structured_output"],
        json!({"answer": "forty-two", "confidence": 0.95}),
        "{t}"
    );
    assert!(t.get("structured_output_error").is_none(), "{t}");
    assert!(
        !rpc.seen.iter().any(|v| v["type"] == "permission_request"),
        "structured_output in plan mode must not emit permission_request: {:?}",
        rpc.seen
    );
}

/// Step 5: structured output coexists cleanly with user custom tools (`--tool`) on the same MCP
/// bridge; user tools emit `tool_call_request`, while `structured_output` is handled internally.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_structured_output_coexists_with_custom_tool() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let tool_spec = r#"{"name":"lookup","description":"Lookup item","input_schema":{"type":"object","properties":{"query":{"type":"string"}}}}"#;
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let mut rpc = Rpc::start_in(
        &env,
        &env.work,
        &["--tool", tool_spec, "--output-schema", schema],
    );
    start_session(&mut rpc, &env);
    until_idle(&mut rpc);

    rpc.forget();
    rpc.call(
        "p1",
        json!({"type": "prompt", "text": "MOCK-STRUCTURED-COEXIST"}),
    );
    let req = loop {
        let ev = rpc.until(
            "tool_call_request or permission",
            Duration::from_secs(60),
            |v| v["type"] == "tool_call_request" || v["type"] == "permission_request",
        );
        if ev["type"] == "permission_request" {
            rpc.call(
                "ap1",
                json!({"type": "answer_permission", "request_id": ev["request_id"], "decision": "allow"}),
            );
            continue;
        }
        break ev;
    };
    assert_eq!(req["tool_name"], "lookup", "{req}");
    let rid = req["request_id"].as_str().unwrap().to_string();
    rpc.call(
        "at1",
        json!({"type": "answer_tool_call", "request_id": rid, "text": "lookup-data"}),
    );
    let t = rpc.event("turn_end", Duration::from_secs(60));
    assert_eq!(t["aborted"], false, "{t}");
    assert_eq!(
        t["structured_output"],
        json!({"answer": "from-lookup", "confidence": 0.8}),
        "{t}"
    );
    assert!(
        !rpc.seen
            .iter()
            .any(|v| v["type"] == "tool_call_request" && v["tool_name"] == "structured_output"),
        "structured_output must never emit tool_call_request"
    );
}

/// Lists live ToH Panes inside an isolated test `Env`. Fails loudly if `toh ls --json` fails.
fn list_env_panes(env: &Env) -> Vec<Value> {
    let mut cmd =
        std::process::Command::new(toh_bin().unwrap_or_else(|| std::path::PathBuf::from("toh")));
    cmd.args(["ls", "--json"])
        .env("TOH_STATE_DIR", &env.toh_dir)
        .env_remove("TOH_CONFIG");
    for k in HOST_TERMINAL_VARS {
        cmd.env_remove(k);
    }
    let out = cmd.output().expect("failed to execute toh ls --json");
    assert!(
        out.status.success(),
        "toh ls --json failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice::<Value>(&out.stdout)
        .expect("toh ls --json did not return valid JSON")
        .as_array()
        .expect("toh ls --json did not return a JSON array")
        .clone()
}

/// Step 6: `ccrpc run` happy path with `--hidden`, `--auto-approve`, and `--output-schema`,
/// verifying tool approval, structured JSON output, and automatic pane cleanup.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_happy_path_auto_approve_and_structured_output() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");

    // 1. Auto-approve tool permission (`MOCK-TOOL` runs `touch mock-tool.txt`).
    let out = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "--auto-approve",
            "--output-format",
            "json",
            "MOCK-TOOL",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ccrpc run --auto-approve failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["ok"], true, "{summary}");
    assert!(env.work.join("mock-tool.txt").is_file());
    assert!(
        list_env_panes(&env).is_empty(),
        "pane should be cleaned up after ccrpc run completes"
    );

    // 2. Structured output (`MOCK-STRUCTURED-OK`) in `--output-format json`.
    let schema = r#"{"type":"object","properties":{"answer":{"type":"string"},"confidence":{"type":"number"}},"required":["answer","confidence"],"additionalProperties":false}"#;
    let out2 = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "--output-schema",
            schema,
            "--output-format",
            "json",
            "MOCK-STRUCTURED-OK",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out2.status.success(),
        "ccrpc run --output-schema failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out2.stdout),
        String::from_utf8_lossy(&out2.stderr)
    );
    let summary2: Value = serde_json::from_slice(&out2.stdout).unwrap();
    assert_eq!(summary2["ok"], true, "{summary2}");
    assert_eq!(
        summary2["structured_output"],
        json!({"answer": "forty-two", "confidence": 0.95}),
        "{summary2}"
    );
    assert!(
        list_env_panes(&env).is_empty(),
        "pane should be cleaned up after structured ccrpc run"
    );
}

/// Step 6: `!` prompts and slash commands (e.g. `/status`) are rejected cleanly without hanging
/// or leaking a Pane.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_rejects_bang_and_slash_commands() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    for prompt in ["!echo should-not-run", "/status"] {
        let out = ccrpc_cmd(&env)
            .args([
                "run",
                "--cwd",
                env.work.to_str().unwrap(),
                "--hidden",
                prompt,
                "--",
                "--plugin-dir",
                env.plugin_dir.to_str().unwrap(),
            ])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert!(
            !out.status.success(),
            "expected ccrpc run {prompt:?} to fail cleanly"
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("bad_request"),
            "expected bad_request for {prompt:?}, got: {stderr}"
        );
        assert!(
            list_env_panes(&env).is_empty(),
            "rejected prompt {prompt:?} must not leave any pane behind"
        );
    }
}

/// Step 6: `ccrpc run` cleans up the Pane when `--timeout` expires mid-run and emits JSON with
/// `error.code == "timeout"` in `--output-format json`.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_cleans_up_pane_on_timeout() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let out = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "--timeout",
            "3",
            "--output-format",
            "json",
            "MOCK-SLOW",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success(), "expected timeout to exit non-zero");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("timeout"),
        "expected timeout error in stderr, got: {stderr}"
    );
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "expected JSON on stdout on timeout: {e}; stdout={}",
            String::from_utf8_lossy(&out.stdout)
        )
    });
    assert_eq!(summary["ok"], false, "{summary}");
    assert_eq!(summary["error"]["code"], "timeout", "{summary}");
    assert!(summary["holder_id"].is_string(), "{summary}");
    assert!(
        list_env_panes(&env).is_empty(),
        "pane must disappear after --timeout"
    );
}

/// Step 6: `ccrpc run` waits for a background Agent to finish and report back before exiting,
/// then cleans up the Pane.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_waits_for_background_agent() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let out = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "--auto-approve",
            "--output-format",
            "json",
            "MOCK-SUBAGENT go",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "ccrpc run MOCK-SUBAGENT failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["ok"], true, "{summary}");
    assert!(
        env.work.join("mock-tool.txt").is_file(),
        "background Agent's Bash tool should have finished before ccrpc run exited"
    );
    assert!(
        list_env_panes(&env).is_empty(),
        "pane must disappear after background Agent completes"
    );
}

/// Step 6: When a human types a draft into the input box (without pressing Enter) during a run,
/// the finished turn still outputs its result with exit code 0 while preserving the Pane.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_preserves_pane_with_draft() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let child = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "--output-format",
            "json",
            "MOCK-SLOW",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait until the Pane appears, then wait briefly for the prompt to be submitted before typing a draft.
    let deadline = Instant::now() + Duration::from_secs(20);
    let pane = loop {
        let panes = list_env_panes(&env);
        if let Some(p) = panes.first().cloned() {
            break p;
        }
        assert!(
            Instant::now() < deadline,
            "expected pane to be created before typing draft"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let holder_id = pane["id"].as_str().unwrap().to_string();
    let shell_pid = pane["shell_pid"].as_u64().unwrap() as i32;

    // Wait until Claude is busy streaming MOCK-SLOW (~8s) so we type the draft mid-turn
    // (not before prompt submission).
    let busy_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let ls_out = ccrpc_cmd(&env)
            .args(["ls", "--json"])
            .stdin(Stdio::null())
            .output()
            .unwrap();
        if ls_out.status.success()
            && let Ok(rows) = serde_json::from_slice::<Value>(&ls_out.stdout)
            && rows.as_array().is_some_and(|a| {
                a.iter()
                    .any(|r| r["holder_id"] == holder_id && r["status"] == "busy")
            })
        {
            break;
        }
        assert!(
            Instant::now() < busy_deadline,
            "expected Claude to become busy on MOCK-SLOW before typing draft"
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    let keys_out = ccrpc_cmd(&env)
        .args(["debug", "keys", &holder_id, "text:half-typed-draft"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        keys_out.status.success(),
        "debug keys failed: {}",
        String::from_utf8_lossy(&keys_out.stderr)
    );

    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // Clean up the kept pane at the end of the test regardless of assertions below.
    let panes_after = list_env_panes(&env);
    if shell_pid > 1 {
        // SAFETY: terminating the test Pane's shell after verifying it was preserved.
        unsafe { libc::kill(shell_pid, libc::SIGHUP) };
    }
    assert!(
        out.status.success(),
        "expected exit 0 when turn completed with draft: stdout={stdout} stderr={stderr}"
    );
    let summary: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(summary["ok"], true, "{summary}");
    assert_eq!(summary["pane_kept"], true, "{summary}");
    assert!(
        stderr.contains(&holder_id),
        "expected stderr to mention kept pane {holder_id}: {stderr}"
    );
    assert!(
        panes_after.iter().any(|p| p["id"] == holder_id),
        "pane {holder_id} must remain alive when input box has a draft"
    );
}

/// Step 6: `--max-budget-usd` aborting a turn mid-flight MUST exit non-zero with `ok: false`
/// and clean up the Pane.
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_fails_on_max_budget_usd() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let out = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "--auto-approve",
            "--max-budget-usd",
            "0.000001",
            "--output-format",
            "json",
            "MOCK-TOOL please",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "expected --max-budget-usd abort to exit non-zero: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let summary: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(summary["ok"], false, "{summary}");
    assert_eq!(summary["aborted"], true, "{summary}");
    assert_eq!(summary["stop_reason"], "max_budget_usd", "{summary}");
    assert_eq!(
        summary["error"]["code"], "error_max_budget_usd",
        "{summary}"
    );
    assert!(
        list_env_panes(&env).is_empty(),
        "pane must disappear after --max-budget-usd abort"
    );
}

/// Step 6: `ccrpc run` cleans up the Pane on `SIGINT` (Ctrl-C).
#[test]
#[ignore = "real Claude Code against a local mock model; needs toh and claude"]
fn mock_model_run_cleans_up_pane_on_sigint() {
    let env = setup_with("mock-key", &mock_model(), "claude-sonnet-4-5");
    let child = ccrpc_cmd(&env)
        .args([
            "run",
            "--cwd",
            env.work.to_str().unwrap(),
            "--hidden",
            "MOCK-SLOW",
            "--",
            "--plugin-dir",
            env.plugin_dir.to_str().unwrap(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait until the Pane actually appears in `toh ls --json`, then send SIGINT.
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline && list_env_panes(&env).is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        !list_env_panes(&env).is_empty(),
        "expected pane to be created before sending SIGINT"
    );
    // SAFETY: sending SIGINT to the child `ccrpc run` process spawned by this test.
    unsafe { libc::kill(child.id() as i32, libc::SIGINT) };

    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success(), "expected SIGINT to exit non-zero");
    assert!(
        list_env_panes(&env).is_empty(),
        "pane must disappear after SIGINT"
    );
}
