//! A Session's conversation as Markdown (`/export`): the prompts typed, the replies, and a line per tool call.

use std::fmt::Write;

use serde_json::Value;
use transcript::model::{AssistantBlock, Node, NodeBody, PromptOrigin, ToolCall};

/// Who said what: a heading each time it changes.
#[derive(PartialEq, Clone, Copy)]
enum Who {
    You,
    Claude,
}

/// A heading for `who` when the last one was another's.
fn heading(out: &mut String, last: &mut Option<Who>, who: Who) {
    if *last == Some(who) {
        return;
    }
    out.push_str(match who {
        Who::You => "## 你\n\n",
        Who::Claude => "## Claude\n\n",
    });
    *last = Some(who);
}

/// The nodes of a transcript's shown path (hidden ones left out) as Markdown.
pub fn transcript_markdown(nodes: &[Node]) -> String {
    let mut out = String::new();
    let mut last: Option<Who> = None;
    for n in nodes.iter().filter(|n| !n.hidden) {
        match &n.body {
            NodeBody::UserPrompt {
                text,
                origin: PromptOrigin::Human | PromptOrigin::Command { .. },
                ..
            } => {
                let text = text.trim();
                if text.is_empty() {
                    continue;
                }
                heading(&mut out, &mut last, Who::You);
                let _ = writeln!(out, "{text}\n");
            }
            NodeBody::Assistant { blocks, .. } => {
                for b in blocks {
                    match b {
                        AssistantBlock::Text { text } if !text.trim().is_empty() => {
                            heading(&mut out, &mut last, Who::Claude);
                            let _ = writeln!(out, "{}\n", text.trim());
                        }
                        AssistantBlock::ToolCall(call) => {
                            heading(&mut out, &mut last, Who::Claude);
                            let _ = writeln!(out, "{}\n", tool_line(call));
                        }
                        _ => {}
                    }
                }
            }
            NodeBody::CompactSummary { .. } => {
                out.push_str("---\n\n（此处对话已压缩）\n\n");
                last = None;
            }
            _ => {}
        }
    }
    let trimmed = out.trim_end().len();
    out.truncate(trimmed);
    out.push('\n');
    out
}

/// `- 工具 \`Bash\`：git status`: the tool and what it was given, when one input says it.
fn tool_line(call: &ToolCall) -> String {
    let input: Value = serde_json::from_str(&call.input_json).unwrap_or(Value::Null);
    let what = [
        "command",
        "file_path",
        "path",
        "pattern",
        "url",
        "description",
        "prompt",
    ]
    .iter()
    .find_map(|k| input.get(k).and_then(Value::as_str))
    .map(|s| s.lines().next().unwrap_or("").trim())
    .filter(|s| !s.is_empty());
    match what {
        Some(w) => format!("- 工具 `{}`：{}", call.name, cut(w, 200)),
        None => format!("- 工具 `{}`", call.name),
    }
}

fn cut(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(body: NodeBody, hidden: bool) -> Node {
        Node {
            id: "n".into(),
            timestamp_ms: None,
            hidden,
            inherited: false,
            body,
        }
    }

    fn prompt(text: &str, origin: PromptOrigin) -> Node {
        node(
            NodeBody::UserPrompt {
                text: text.into(),
                images: vec![],
                origin,
                relayed: vec![],
            },
            false,
        )
    }

    fn reply(blocks: Vec<AssistantBlock>) -> Node {
        node(
            NodeBody::Assistant {
                message_id: None,
                model: None,
                blocks,
                usage: None,
                is_api_error: false,
            },
            false,
        )
    }

    fn call(name: &str, input: &str) -> AssistantBlock {
        AssistantBlock::ToolCall(ToolCall {
            tool_use_id: "t".into(),
            name: name.into(),
            input_json: input.into(),
            input_truncated: false,
            result: None,
            subagent_id: None,
            workflow_run_id: None,
            notification_node_id: None,
            code: None,
            via_code: None,
        })
    }

    #[test]
    fn prompts_replies_and_a_line_per_tool_call() {
        let nodes = vec![
            prompt("看看端口", PromptOrigin::Human),
            reply(vec![
                AssistantBlock::Thinking {
                    text: "想想".into(),
                },
                call("Bash", r#"{"command":"lsof -i :1420\nmore"}"#),
            ]),
            reply(vec![AssistantBlock::Text {
                text: "是 vite。".into(),
            }]),
            prompt(
                "<task-notification>done</task-notification>",
                PromptOrigin::CommandOutput,
            ),
            node(
                NodeBody::CompactSummary {
                    text: "摘要".into(),
                },
                false,
            ),
            prompt("hidden", PromptOrigin::Human),
            reply(vec![call("TodoWrite", "{}")]),
        ];
        let mut nodes = nodes;
        nodes[5].hidden = true;
        assert_eq!(
            transcript_markdown(&nodes),
            "## 你\n\n看看端口\n\n## Claude\n\n- 工具 `Bash`：lsof -i :1420\n\n是 vite。\n\n---\n\n（此处对话已压缩）\n\n## Claude\n\n- 工具 `TodoWrite`\n"
        );
    }
}
