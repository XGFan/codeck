//! Read-only views of built-in commands' terminal panels (`/status`, `/hooks`, `/permissions`, `/skills`), read by
//! the headless claude the slash command list comes from (in the Session's directory), and `/export`'s Markdown.
//! What describes that claude process itself (its Session id, its model, the hooks it was started without) is left
//! out: the client shows the connected Session's own.

use codeck_core::model::{
    AppError, BranchChoice, ErrorCode, SlashView, SlashViewRow, SlashViewSection,
    TranscriptRequest, TranscriptScope,
};
use serde_json::Value;

use crate::Host;
use crate::commands::{CmdResult, internal};

/// Rows per view, and characters per value: what a panel could show.
const MAX_ROWS: usize = 500;
const MAX_VALUE_CHARS: usize = 300;

/// `get_status` rows about the probe process, not the Session.
const PROBE_ROWS: &[&str] = &[
    "Session ID",
    "Session kind",
    "Peer address",
    "cwd",
    "Model",
    "Setting sources",
    "Code Mode",
];

fn text(v: &Value) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    match s.char_indices().nth(MAX_VALUE_CHARS) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s,
    }
}

fn row(label: impl Into<String>, value: String, note: Option<String>) -> SlashViewRow {
    SlashViewRow {
        label: label.into(),
        value,
        note: note.filter(|n| !n.is_empty()),
    }
}

/// `User settings (~/.claude/settings.json)` → `User settings`.
fn short_source(label: &str) -> String {
    label.split(" (").next().unwrap_or(label).to_owned()
}

fn status(body: &Value) -> Vec<SlashViewSection> {
    body["sections"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| SlashViewSection {
            title: text(&s["title"]),
            rows: s["rows"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| !PROBE_ROWS.contains(&r["label"].as_str().unwrap_or("")))
                .map(|r| row(text(&r["label"]), text(&r["value"]), None))
                .collect(),
        })
        .filter(|s| !s.rows.is_empty())
        .collect()
}

/// By event in claude's order; `disabled` is left out (the probe runs with hooks off).
fn hooks(body: &Value) -> Vec<SlashViewSection> {
    let mut sections: Vec<SlashViewSection> = Vec::new();
    for h in body["hooks"].as_array().into_iter().flatten() {
        let event = text(&h["event"]);
        let note = h["pluginName"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| h["sourceLabel"].as_str().map(short_source));
        let r = row(
            h["matcher"].as_str().unwrap_or("").to_owned(),
            text(&h["displayText"]),
            note,
        );
        match sections.iter_mut().find(|s| s.title == event) {
            Some(s) => s.rows.push(r),
            None => sections.push(SlashViewSection {
                title: event,
                rows: vec![r],
            }),
        }
    }
    sections
}

fn permissions(body: &Value) -> Vec<SlashViewSection> {
    let state = &body["state"];
    let mut sections = Vec::new();
    for (behavior, title) in [("allow", "允许"), ("ask", "先问"), ("deny", "拒绝")] {
        let rows: Vec<SlashViewRow> = state["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|r| r["behavior"] == behavior)
            .map(|r| {
                let d = &r["description"];
                let what = [&d["prefix"], &d["emphasis"], &d["suffix"]]
                    .iter()
                    .filter_map(|p| p.as_str())
                    .collect::<String>();
                row(
                    text(&r["rule"]),
                    what,
                    r["source"].as_str().map(str::to_owned),
                )
            })
            .collect();
        if !rows.is_empty() {
            sections.push(SlashViewSection {
                title: title.into(),
                rows,
            });
        }
    }
    let dirs: Vec<SlashViewRow> = state["workspaceDirectories"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| row(text(d.get("path").unwrap_or(d)), String::new(), None))
        .collect();
    if !dirs.is_empty() {
        sections.push(SlashViewSection {
            title: "其他工作目录".into(),
            rows: dirs,
        });
    }
    sections
}

/// One section; the ` (user)` claude ends a description with is the note.
fn skills(body: &Value) -> Vec<SlashViewSection> {
    let rows: Vec<SlashViewRow> = body["skills"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let d = s["description"].as_str().unwrap_or("").trim();
            let (desc, note) = match d.rfind(" (") {
                Some(i) if d.ends_with(')') => (&d[..i], Some(d[i + 2..d.len() - 1].to_owned())),
                _ => (d, None),
            };
            row(text(&s["name"]), text(&Value::from(desc)), note)
        })
        .collect();
    if rows.is_empty() {
        return vec![];
    }
    vec![SlashViewSection {
        title: "Skills".into(),
        rows,
    }]
}

/// Reads a control request's answer as a view's sections.
type Read = fn(&Value) -> Vec<SlashViewSection>;

/// The control request answering `name`'s panel, and how to read its answer.
fn view_of(name: &str) -> Option<(&'static str, Read)> {
    Some(match name {
        "status" => ("get_status", status as Read),
        "hooks" => ("get_hooks_listing", hooks),
        "permissions" => ("list_permission_rules", permissions),
        "skills" => ("reload_skills", skills),
        _ => return None,
    })
}

fn capped(mut sections: Vec<SlashViewSection>) -> SlashView {
    let mut left = MAX_ROWS;
    for s in &mut sections {
        s.rows.truncate(left);
        left -= s.rows.len();
    }
    sections.retain(|s| !s.rows.is_empty());
    SlashView { sections }
}

impl Host {
    /// A read-only view of built-in command `name`'s panel for a Session started in `cwd`.
    pub async fn slash_view(&self, cwd: Option<String>, name: String) -> CmdResult<SlashView> {
        let Some((subtype, read)) = view_of(&name) else {
            return Err(AppError {
                code: ErrorCode::InvalidQuery,
                message: format!("/{name} 没有只读视图"),
            });
        };
        let host = self.me.upgrade().ok_or_else(|| internal("host 已释放"))?;
        let body = tokio::task::spawn_blocking(move || host.slash.request(cwd.as_deref(), subtype))
            .await
            .map_err(internal)?
            .ok_or_else(|| AppError {
                code: ErrorCode::Io,
                message: "没有读到 claude 的回答".into(),
            })?;
        Ok(capped(read(&body)))
    }

    /// Session `session_id`'s conversation (its current Branch) as Markdown, for `/export`.
    pub async fn export_markdown(&self, session_id: String) -> CmdResult<String> {
        self.with_engine(move |e| {
            let t = e.get_transcript(&TranscriptRequest {
                session_id,
                scope: TranscriptScope::Main,
                branch_choices: Vec::<BranchChoice>::new(),
                include_hidden: false,
            })?;
            Ok(codeck_core::export::transcript_markdown(&t.nodes))
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn status_leaves_out_what_describes_the_probe() {
        let body = json!({"sections": [
            {"title": "Session", "rows": [
                {"label": "Version", "value": "2.1.337"},
                {"label": "Session ID", "value": "probe"},
                {"label": "cwd", "value": "/tmp/x"},
                {"label": "Login method", "value": "Claude Max account"}
            ]},
            {"title": "Environment", "rows": [{"label": "Model", "value": "probe-model"}]}
        ]});
        let s = status(&body);
        assert_eq!(s.len(), 1);
        let labels: Vec<&str> = s[0].rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(labels, ["Version", "Login method"]);
    }

    #[test]
    fn hooks_by_event_with_where_they_come_from() {
        let body = json!({"hooks": [
            {"event": "PreToolUse", "matcher": "Bash", "sourceLabel": "User settings (~/.claude/settings.json)",
             "displayText": "guard.sh", "disabled": true},
            {"event": "Stop", "displayText": "notify", "pluginName": "kit@kit", "sourceLabel": "Plugin hooks"},
            {"event": "PreToolUse", "matcher": "*", "displayText": "log", "sourceLabel": "Project settings"}
        ]});
        let s = hooks(&body);
        assert_eq!(
            s.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
            ["PreToolUse", "Stop"]
        );
        assert_eq!(
            s[0].rows[0],
            row("Bash", "guard.sh".into(), Some("User settings".into()))
        );
        assert_eq!(s[0].rows.len(), 2);
        assert_eq!(s[1].rows[0].note.as_deref(), Some("kit@kit"));
    }

    #[test]
    fn permissions_by_behavior_then_directories() {
        let body = json!({"state": {"rules": [
            {"behavior": "deny", "source": "projectSettings", "rule": "Bash(rm:*)",
             "description": {"prefix": "Any Bash command starting with ", "emphasis": "rm"}},
            {"behavior": "ask", "source": "userSettings", "rule": "WebFetch",
             "description": {"prefix": "Any use of the ", "emphasis": "WebFetch", "suffix": " tool"}}
        ], "workspaceDirectories": ["/tmp/extra"]}});
        let s = permissions(&body);
        assert_eq!(
            s.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
            ["先问", "拒绝", "其他工作目录"]
        );
        assert_eq!(s[0].rows[0].value, "Any use of the WebFetch tool");
        assert_eq!(s[1].rows[0].note.as_deref(), Some("projectSettings"));
        assert_eq!(s[2].rows[0].label, "/tmp/extra");
    }

    #[test]
    fn skills_with_their_source_as_the_note() {
        let body = json!({"skills": [
            {"name": "greet", "description": "Say hi (project)"},
            {"name": "plain", "description": "No source"}
        ]});
        let s = skills(&body);
        assert_eq!(
            s[0].rows[0],
            row("greet", "Say hi".into(), Some("project".into()))
        );
        assert_eq!(s[0].rows[1].note, None);
        assert!(skills(&json!({})).is_empty());
    }

    /// `cargo test -p codeck-host --lib real_views -- --ignored --nocapture`
    #[test]
    #[ignore = "runs the installed claude"]
    fn real_views() {
        let tmp = tempfile::tempdir().unwrap();
        let cat = crate::slash_catalog::SlashCatalog::new(None, codeck_core::ProbePids::default());
        let dir = tmp.path().to_str().unwrap();
        for name in ["status", "hooks", "permissions", "skills"] {
            let (subtype, read) = view_of(name).unwrap();
            let body = cat
                .request(Some(dir), subtype)
                .unwrap_or_else(|| panic!("{subtype} 没有回答"));
            let v = capped(read(&body));
            let rows: usize = v.sections.iter().map(|s| s.rows.len()).sum();
            println!("{name}: {} 段 {rows} 行", v.sections.len());
            if name == "status" {
                assert!(rows > 0, "get_status 的结构变了");
            }
        }
        cat.shutdown();
    }

    #[test]
    fn a_view_keeps_at_most_max_rows() {
        let rows = |n: usize| {
            (0..n)
                .map(|i| row(i.to_string(), String::new(), None))
                .collect()
        };
        let v = capped(vec![
            SlashViewSection {
                title: "a".into(),
                rows: rows(MAX_ROWS - 1),
            },
            SlashViewSection {
                title: "b".into(),
                rows: rows(5),
            },
            SlashViewSection {
                title: "c".into(),
                rows: rows(5),
            },
        ]);
        assert_eq!(v.sections.len(), 2);
        assert_eq!(v.sections[1].rows.len(), 1);
    }
}
