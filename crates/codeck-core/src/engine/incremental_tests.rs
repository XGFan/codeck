use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use serde_json::{Value, json};
use transcript::assemble;
use transcript::model::{Transcript, TranscriptChanges, TranscriptRequest, TranscriptScope};

use super::{Engine, EngineConfig};
use crate::model::DataRootSource;

const SID: &str = "11111111-2222-3333-4444-555555555555";

fn open_test_engine(root: &Path, cache: &Path) -> Engine {
    Engine::open(EngineConfig {
        data_root: root.to_path_buf(),
        data_root_source: DataRootSource::Settings,
        agy_root: cache.join("agy"),
        codex_root: cache.join("codex"),
        pi_root: cache.join("pi"),
        haa_home: cache.join("haa"),
        cache_dir: cache.to_path_buf(),
    })
    .unwrap()
}

fn append_lines(path: &Path, entries: &[Value]) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for e in entries {
        serde_json::to_writer(&mut f, e).unwrap();
        writeln!(f).unwrap();
    }
    f.flush().unwrap();
}

/// Applies `TranscriptChanges` to a client's cached `Transcript` (mirroring the web client).
fn apply_changes(base: &Transcript, delta: &TranscriptChanges) -> Transcript {
    let mut nodes = base.nodes[..delta.keep as usize].to_vec();
    for (idx, node) in &delta.changed {
        nodes[*idx as usize] = node.clone();
    }
    nodes.extend(delta.added.iter().cloned());
    Transcript {
        session_id: base.session_id.clone(),
        scope: base.scope.clone(),
        revision: delta.revision,
        nodes,
        branch_points: delta
            .branch_points
            .clone()
            .unwrap_or_else(|| base.branch_points.clone()),
        hidden_count: delta.hidden_count,
        inherited: delta.inherited.clone(),
        subagents: delta
            .subagents
            .clone()
            .unwrap_or_else(|| base.subagents.clone()),
        workflows: delta
            .workflows
            .clone()
            .unwrap_or_else(|| base.workflows.clone()),
        orphan_subagent_ids: delta
            .orphan_subagent_ids
            .clone()
            .unwrap_or_else(|| base.orphan_subagent_ids.clone()),
    }
}

/// Computes what a fresh full `assemble::assemble` + `assemble::transcript` + full `Fingerprint`
/// diff would produce between `before_jsonl` and `after_jsonl`.
fn fresh_full_transcript(root: &Path, req: &TranscriptRequest) -> Transcript {
    let tmp_cache = tempfile::tempdir().unwrap();
    let fresh = open_test_engine(root, tmp_cache.path());
    fresh.scan_all(&|_| {}).unwrap();
    fresh.get_transcript(req).unwrap()
}

/// Runs a sequence of append batches against a live `Engine`, comparing every single
/// `TranscriptChanges` response byte-for-byte against a fresh full rebuild.
fn run_differential_sequence(batches: &[Vec<Value>], include_hidden: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let project = root.join("projects/-test-diff");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SID}.jsonl"));

    let req = TranscriptRequest {
        session_id: SID.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden,
    };

    append_lines(&path, &batches[0]);
    let engine = open_test_engine(&root, &tmp.path().join("cache"));
    engine.scan_all(&|_| {}).unwrap();

    let mut client_view = engine.get_transcript(&req).unwrap();
    let full_initial = fresh_full_transcript(&root, &req);
    assert_eq!(client_view, full_initial);

    for (step, batch) in batches.iter().enumerate().skip(1) {
        let prev_view = client_view.clone();
        append_lines(&path, batch);

        let delta = engine
            .get_transcript_changes(&req, client_view.revision)
            .unwrap()
            .expect("client revision must be known");

        // Compare incremental TranscriptChanges against a fresh full-rebuild TranscriptChanges
        // computed from `prev_view` to a fresh full `assemble::assemble` + `assemble::transcript`.
        let full_now = fresh_full_transcript(&root, &req);
        let dummy_snap = std::sync::Arc::new(());
        let fp_prev = super::changes::Fingerprint::of(&prev_view, &dummy_snap);
        let fp_now = super::changes::Fingerprint::of(&full_now, &dummy_snap);
        let mut full_now_for_diff = full_now.clone();
        full_now_for_diff.revision = fp_now.revision();
        let expected_delta = fp_now.changes_since(&fp_prev, full_now_for_diff);

        assert_eq!(
            delta, expected_delta,
            "step {step}: TranscriptChanges struct mismatch (include_hidden={include_hidden})"
        );
        assert_eq!(
            serde_json::to_vec(&delta).unwrap(),
            serde_json::to_vec(&expected_delta).unwrap(),
            "step {step}: TranscriptChanges JSON bytes mismatch (include_hidden={include_hidden})"
        );

        client_view = apply_changes(&client_view, &delta);
        assert_eq!(
            client_view, full_now,
            "step {step}: applied Transcript mismatch (include_hidden={include_hidden})"
        );
    }
}

fn user(uuid: &str, parent: Option<&str>, text: &str, ts: &str) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "parentUuid": parent,
        "sessionId": SID,
        "cwd": "/test/diff",
        "timestamp": ts,
        "message": {"role": "user", "content": text}
    })
}

fn assistant_frag(
    uuid: &str,
    parent: &str,
    msg_id: &str,
    blocks: Vec<Value>,
    output_tokens: u64,
    ts: &str,
) -> Value {
    json!({
        "type": "assistant",
        "uuid": uuid,
        "parentUuid": parent,
        "sessionId": SID,
        "cwd": "/test/diff",
        "timestamp": ts,
        "message": {
            "id": msg_id,
            "role": "assistant",
            "model": "claude-sonnet-4-6",
            "usage": {"input_tokens": 100, "output_tokens": output_tokens},
            "content": blocks
        }
    })
}

fn tool_result_entry(uuid: &str, parent: &str, tool_use_id: &str, text: &str, ts: &str) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "parentUuid": parent,
        "sessionId": SID,
        "cwd": "/test/diff",
        "timestamp": ts,
        "message": {
            "role": "user",
            "content": [{
                "type": "tool_result",
                "tool_use_id": tool_use_id,
                "content": text
            }]
        }
    })
}

#[test]
fn differential_live_appends_match_full_rebuild_byte_for_byte() {
    let batches: Vec<Vec<Value>> = vec![
        // Step 0: initial user + first fragment of assistant reply
        vec![
            user("u0", None, "hello", "2026-10-07T10:00:00Z"),
            assistant_frag(
                "a0_1",
                "u0",
                "msg_0",
                vec![json!({"type": "thinking", "thinking": "hmm"})],
                10,
                "2026-10-07T10:00:01Z",
            ),
        ],
        // Step 1: second fragment of msg_0 (merges into earlier node a0_1)
        vec![assistant_frag(
            "a0_2",
            "a0_1",
            "msg_0",
            vec![json!({"type": "text", "text": "Hi there!"})],
            25,
            "2026-10-07T10:00:02Z",
        )],
        // Step 2: user prompt + parallel tool calls (t1, t2) in two fragments
        vec![
            user("u1", Some("a0_2"), "run two tools", "2026-10-07T10:00:03Z"),
            assistant_frag(
                "a1_1",
                "u1",
                "msg_1",
                vec![
                    json!({"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a.rs"}}),
                ],
                30,
                "2026-10-07T10:00:04Z",
            ),
            assistant_frag(
                "a1_2",
                "a1_1",
                "msg_1",
                vec![
                    json!({"type": "tool_use", "id": "t2", "name": "Read", "input": {"file_path": "b.rs"}}),
                ],
                40,
                "2026-10-07T10:00:05Z",
            ),
        ],
        // Step 3: delayed tool result for t1 (absorbs into a1_1)
        vec![tool_result_entry(
            "r1",
            "a1_2",
            "t1",
            "contents of a.rs",
            "2026-10-07T10:00:06Z",
        )],
        // Step 4: delayed tool result for t2 (absorbs into a1_1) + hidden attachment satellite
        vec![
            tool_result_entry("r2", "r1", "t2", "contents of b.rs", "2026-10-07T10:00:07Z"),
            json!({
                "type": "attachment",
                "uuid": "att1",
                "parentUuid": "r2",
                "sessionId": SID,
                "timestamp": "2026-10-07T10:00:08Z",
                "attachment": {"type": "hook_info", "content": "hook ran"}
            }),
        ],
        // Step 5: last-prompt update + follow-up assistant reply
        vec![
            json!({"type": "last-prompt", "leafUuid": "r2", "sessionId": SID}),
            assistant_frag(
                "a2",
                "r2",
                "msg_2",
                vec![json!({"type": "text", "text": "Both files read."})],
                50,
                "2026-10-07T10:00:09Z",
            ),
        ],
        // Step 6: compact boundary with logicalParentUuid + compact summary
        vec![
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": "cb1",
                "parentUuid": null,
                "logicalParentUuid": "a2",
                "sessionId": SID,
                "timestamp": "2026-10-07T10:00:10Z",
                "compactMetadata": {"trigger": "auto", "preTokens": 120000}
            }),
            json!({
                "type": "user",
                "uuid": "cs1",
                "parentUuid": "cb1",
                "isCompactSummary": true,
                "sessionId": SID,
                "timestamp": "2026-10-07T10:00:11Z",
                "message": {"role": "user", "content": "Summary of earlier turns"}
            }),
        ],
        // Step 7: branch point (rewind to u1 and send a different reply)
        vec![
            assistant_frag(
                "a1_alt",
                "u1",
                "msg_1_alt",
                vec![json!({"type": "text", "text": "Alternative branch reply"})],
                20,
                "2026-10-07T10:00:12Z",
            ),
            json!({"type": "last-prompt", "leafUuid": "a1_alt", "sessionId": SID}),
        ],
        // Step 8: continue on the new branch
        vec![
            user(
                "u2",
                Some("a1_alt"),
                "continue here",
                "2026-10-07T10:00:13Z",
            ),
            assistant_frag(
                "a3",
                "u2",
                "msg_3",
                vec![json!({"type": "text", "text": "Continuing on alt branch"})],
                15,
                "2026-10-07T10:00:14Z",
            ),
        ],
    ];

    run_differential_sequence(&batches, false);
    run_differential_sequence(&batches, true);
}

#[test]
fn differential_code_mode_live_appends() {
    let batches: Vec<Vec<Value>> = vec![
        // Step 0: user prompt + REPL call
        vec![
            user("u0", None, "run code", "2026-10-07T10:00:00Z"),
            assistant_frag(
                "a0",
                "u0",
                "msg_0",
                vec![
                    json!({"type": "tool_use", "id": "repl_1", "name": "REPL", "input": {"code": "read('x')"}}),
                ],
                10,
                "2026-10-07T10:00:01Z",
            ),
            json!({
                "type": "user",
                "uuid": "r_repl_1",
                "parentUuid": "a0",
                "sessionId": SID,
                "timestamp": "2026-10-07T10:00:02Z",
                "toolUseResult": {"evalId": 1},
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "repl_1", "content": "(dispatched #1)"}]}
            }),
        ],
        // Step 1: virtual tool call made by code
        vec![json!({
            "type": "assistant",
            "uuid": "va1",
            "parentUuid": "r_repl_1",
            "isVirtual": true,
            "sessionId": SID,
            "timestamp": "2026-10-07T10:00:03Z",
            "message": {
                "id": "vmsg_1",
                "role": "assistant",
                "content": [{"type": "tool_use", "id": "vt1", "name": "Read", "input": {"file_path": "x"}}]
            }
        })],
        // Step 2: virtual tool result
        vec![json!({
            "type": "user",
            "uuid": "vr1",
            "parentUuid": "va1",
            "isVirtual": true,
            "sessionId": SID,
            "timestamp": "2026-10-07T10:00:04Z",
            "message": {
                "role": "user",
                "content": [{"type": "tool_result", "tool_use_id": "vt1", "content": "file x"}]
            }
        })],
        // Step 3: poll_events attachment delivering repl-eval outcome
        vec![json!({
            "type": "attachment",
            "uuid": "pe1",
            "parentUuid": "vr1",
            "sessionId": SID,
            "timestamp": "2026-10-07T10:00:05Z",
            "attachment": {
                "type": "poll_events",
                "envelopes": ["<event kind=\"repl-eval\" eval=\"1\" ms=\"12\"><result>done</result></event>"]
            }
        })],
    ];

    run_differential_sequence(&batches, false);
    run_differential_sequence(&batches, true);
}

#[test]
fn simple_append_does_not_rerender_or_rehash_prefix_nodes() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let project = root.join("projects/-test-prefix");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SID}.jsonl"));

    let mut initial = Vec::new();
    for i in 0..50 {
        let parent = (i > 0).then(|| format!("a{}", i - 1));
        initial.push(user(
            &format!("u{i}"),
            parent.as_deref(),
            "prompt",
            "2026-10-07T10:00:00Z",
        ));
        initial.push(assistant_frag(
            &format!("a{i}"),
            &format!("u{i}"),
            &format!("msg_{i}"),
            vec![json!({"type": "text", "text": format!("reply {i}")})],
            10,
            "2026-10-07T10:00:01Z",
        ));
    }
    append_lines(&path, &initial);

    let engine = open_test_engine(&root, &tmp.path().join("cache"));
    engine.scan_all(&|_| {}).unwrap();
    let req = TranscriptRequest {
        session_id: SID.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let t0 = engine.get_transcript(&req).unwrap();
    assert_eq!(t0.nodes.len(), 100);

    // Append a single turn (2 nodes).
    append_lines(
        &path,
        &[
            user("u50", Some("a49"), "new prompt", "2026-10-07T10:01:00Z"),
            assistant_frag(
                "a50",
                "u50",
                "msg_50",
                vec![json!({"type": "text", "text": "new reply"})],
                12,
                "2026-10-07T10:01:01Z",
            ),
        ],
    );

    let delta = engine
        .get_transcript_changes(&req, t0.revision)
        .unwrap()
        .unwrap();
    assert_eq!(delta.keep, 100);
    assert!(delta.changed.is_empty());
    assert_eq!(delta.added.len(), 2);

    let stats = *engine.last_refresh.lock();
    assert!(stats.incremental_assemble, "expected incremental assemble");
    assert!(stats.incremental_render, "expected incremental render");
    assert_eq!(
        stats.rendered_nodes, 2,
        "unchanged prefix nodes must not be re-rendered"
    );
    assert_eq!(
        stats.hashed_nodes, 2,
        "unchanged prefix nodes must not be re-hashed"
    );
}

#[test]
fn truncation_rewrite_and_sidecar_changes_trigger_full_rebuild_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let project = root.join("projects/-test-fallback");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SID}.jsonl"));

    let turn0 = vec![
        user("u0", None, "first prompt", "2026-10-07T10:00:00Z"),
        assistant_frag(
            "a0",
            "u0",
            "msg_0",
            vec![json!({"type": "text", "text": "first reply"})],
            10,
            "2026-10-07T10:00:01Z",
        ),
    ];
    let turn1 = vec![
        user("u1", Some("a0"), "second prompt", "2026-10-07T10:00:02Z"),
        assistant_frag(
            "a1",
            "u1",
            "msg_1",
            vec![json!({"type": "text", "text": "second reply"})],
            10,
            "2026-10-07T10:00:03Z",
        ),
    ];
    append_lines(&path, &turn0);
    append_lines(&path, &turn1);

    let engine = open_test_engine(&root, &tmp.path().join("cache"));
    engine.scan_all(&|_| {}).unwrap();
    let req = TranscriptRequest {
        session_id: SID.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let mut view = engine.get_transcript(&req).unwrap();
    assert_eq!(view.nodes.len(), 4);

    // 1. File truncation: rewrite with only turn0.
    fs::write(&path, "").unwrap();
    append_lines(&path, &turn0);
    let delta = engine
        .get_transcript_changes(&req, view.revision)
        .unwrap()
        .unwrap();
    assert!(!engine.last_refresh.lock().incremental_assemble);
    view = apply_changes(&view, &delta);
    assert_eq!(view, fresh_full_transcript(&root, &req));
    assert_eq!(view.nodes.len(), 2);

    // 2. In-place rewrite (different head bytes, larger file size).
    let rewritten = vec![
        user("u0_new", None, "rewritten prompt", "2026-10-07T10:00:00Z"),
        assistant_frag(
            "a0_new",
            "u0_new",
            "msg_0_new",
            vec![json!({"type": "text", "text": "rewritten reply with more content to grow size"})],
            15,
            "2026-10-07T10:00:01Z",
        ),
    ];
    fs::write(&path, "").unwrap();
    append_lines(&path, &rewritten);
    let delta = engine
        .get_transcript_changes(&req, view.revision)
        .unwrap()
        .unwrap();
    assert!(!engine.last_refresh.lock().incremental_assemble);
    view = apply_changes(&view, &delta);
    assert_eq!(view, fresh_full_transcript(&root, &req));
    assert_eq!(view.nodes[0].id, "u0_new");

    // 3. Sidecar update: add a subagent meta file under `<project>/<SID>/subagents/`.
    let sub_dir = project.join(SID).join("subagents");
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(
        sub_dir.join("agent-sub1.meta.json"),
        r#"{"agentType":"Explore","description":"scan"}"#,
    )
    .unwrap();
    let delta = engine
        .get_transcript_changes(&req, view.revision)
        .unwrap()
        .unwrap();
    assert!(!engine.last_refresh.lock().incremental_assemble);
    view = apply_changes(&view, &delta);
    assert_eq!(view, fresh_full_transcript(&root, &req));
    assert_eq!(view.subagents.len(), 1);
    assert_eq!(view.subagents[0].agent_id, "sub1");
}

#[test]
fn cycle_and_out_of_order_logical_parent_trigger_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("data");
    let project = root.join("projects/-test-cycle");
    fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{SID}.jsonl"));

    append_lines(&path, &[user("u0", None, "start", "2026-10-07T10:00:00Z")]);
    let engine = open_test_engine(&root, &tmp.path().join("cache"));
    engine.scan_all(&|_| {}).unwrap();
    let req = TranscriptRequest {
        session_id: SID.into(),
        scope: TranscriptScope::Main,
        branch_choices: vec![],
        include_hidden: false,
    };
    let mut view = engine.get_transcript(&req).unwrap();

    // Append a 2-node parent cycle: c1 -> c2 -> c1.
    append_lines(
        &path,
        &[
            user("c1", Some("c2"), "cycle 1", "2026-10-07T10:00:01Z"),
            user("c2", Some("c1"), "cycle 2", "2026-10-07T10:00:02Z"),
        ],
    );
    let delta = engine
        .get_transcript_changes(&req, view.revision)
        .unwrap()
        .unwrap();
    assert!(
        !engine.last_refresh.lock().incremental_assemble,
        "parent cycle must fall back to full assemble"
    );
    view = apply_changes(&view, &delta);
    assert_eq!(view, fresh_full_transcript(&root, &req));

    // Append an out-of-order logicalParentUuid pointing forward within the batch: l1 -> l2.
    append_lines(
        &path,
        &[
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "uuid": "l1",
                "parentUuid": null,
                "logicalParentUuid": "l2",
                "sessionId": SID,
                "timestamp": "2026-10-07T10:00:03Z"
            }),
            user("l2", Some("u0"), "after l1", "2026-10-07T10:00:04Z"),
        ],
    );
    let delta = engine
        .get_transcript_changes(&req, view.revision)
        .unwrap()
        .unwrap();
    assert!(
        !engine.last_refresh.lock().incremental_assemble,
        "out-of-order logicalParentUuid must fall back to full assemble"
    );
    view = apply_changes(&view, &delta);
    assert_eq!(view, fresh_full_transcript(&root, &req));

    // Verify skeleton::extend itself returns None directly for out-of-order logicalParentUuid.
    let mut loaded = vec![assemble::LoadedFile {
        path: path.clone(),
        role: crate::model::FileRole::Main,
        agent_id: None,
        records: transcript::parse::parse_bytes(
            &format!("{}\n", user("u0", None, "start", "2026-10-07T10:00:00Z")).into_bytes(),
            0,
        )
        .records,
    }];
    let mut sk = assemble::build_skeleton(&loaded);
    let old_lens = vec![loaded[0].records.len()];
    let appended = format!(
        "{}\n{}\n",
        json!({"type":"system","subtype":"compact_boundary","uuid":"x1","parentUuid":null,"logicalParentUuid":"x2"}),
        user("x2", Some("u0"), "later", "2026-10-07T10:00:01Z")
    );
    loaded[0]
        .records
        .extend(transcript::parse::parse_bytes(appended.as_bytes(), 100).records);
    assert!(sk.extend(&loaded, &old_lens).is_none());
}
