//! Opt-in MCP custom tool bridge integration in [`Engine`]: runtime tool registration,
//! `tool_call_request` / `tool_call_cancelled` events, `answer_tool_call`, and teardown.

use serde_json::{Value, json};

use crate::mcp::{BridgeEvent, McpBridgeServer, ToolDef, check_tool_result_size, text_content};

use super::{CmdResult, Engine, err};

/// An in-flight MCP `tools/call` waiting for `answer_tool_call` (or cancellation).
pub(super) struct PendingToolCall {
    /// Engine-assigned unique request ID (`mcp:{seq}`), exposed in `tool_call_request` /
    /// `tool_call_cancelled` / `answer_tool_call` and tracked in `Reported`.
    pub(super) id: String,
    /// Bridge-local call ID sent over the Unix socket for `client_id`.
    pub(super) bridge_call_id: String,
    pub(super) client_id: u64,
}

/// Engine-side table of in-flight custom tool calls with monotonic, collision-free `request_id`s
/// across multiple connected `mcp-bridge` clients.
#[derive(Default)]
pub(super) struct PendingToolCalls {
    next_seq: u64,
    calls: Vec<PendingToolCall>,
}

impl PendingToolCalls {
    pub(super) fn push(&mut self, client_id: u64, bridge_call_id: String) -> &PendingToolCall {
        self.next_seq += 1;
        let id = format!("mcp:{}", self.next_seq);
        self.calls.push(PendingToolCall {
            id,
            bridge_call_id,
            client_id,
        });
        self.calls.last().expect("just pushed")
    }

    pub(super) fn remove_by_bridge_id(
        &mut self,
        client_id: u64,
        bridge_call_id: &str,
    ) -> Option<PendingToolCall> {
        self.calls
            .iter()
            .position(|c| c.client_id == client_id && c.bridge_call_id == bridge_call_id)
            .map(|i| self.calls.remove(i))
    }

    pub(super) fn remove_by_client(&mut self, client_id: u64) -> Vec<PendingToolCall> {
        let mut dropped = Vec::new();
        let mut i = 0;
        while i < self.calls.len() {
            if self.calls[i].client_id == client_id {
                dropped.push(self.calls.remove(i));
            } else {
                i += 1;
            }
        }
        dropped
    }

    pub(super) fn get_by_request_id(&self, request_id: &str) -> Option<&PendingToolCall> {
        self.calls.iter().find(|c| c.id == request_id)
    }

    pub(super) fn remove_by_request_id(&mut self, request_id: &str) -> Option<PendingToolCall> {
        self.calls
            .iter()
            .position(|c| c.id == request_id)
            .map(|i| self.calls.remove(i))
    }

    pub(super) fn take_all(&mut self) -> Vec<PendingToolCall> {
        std::mem::take(&mut self.calls)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, PendingToolCall> {
        self.calls.iter()
    }
}

impl Engine {
    /// Attaches the opt-in [`McpBridgeServer`] created by `ccrpc new` and binds the Engine's wake
    /// handle so incoming tool calls wake the loop immediately.
    pub fn set_mcp_bridge(&mut self, bridge: McpBridgeServer) {
        bridge.set_wake(self.wake.clone());
        self.mcp_bridge = Some(bridge);
    }

    /// Drains pending events from the opt-in MCP bridge. Zero-overhead when `self.mcp_bridge` is
    /// `None`.
    pub(super) fn take_mcp_events(&self) -> Vec<BridgeEvent> {
        self.mcp_bridge
            .iter()
            .flat_map(|b| std::iter::from_fn(|| b.try_recv()))
            .collect()
    }

    pub(super) fn on_mcp_events(&mut self, events: Vec<BridgeEvent>) {
        for ev in events {
            match ev {
                BridgeEvent::ToolCall {
                    client_id,
                    call_id,
                    name,
                    arguments,
                    tool_use_id,
                } => {
                    if name == crate::mcp::STRUCTURED_OUTPUT_TOOL_NAME {
                        self.handle_structured_output_tool_call(
                            client_id,
                            call_id,
                            tool_use_id.as_deref(),
                            arguments,
                        );
                        continue;
                    }
                    let request_id = self
                        .pending_tool_calls
                        .push(client_id, call_id.clone())
                        .id
                        .clone();
                    crate::clog!(
                        "mcp tool_call {request_id} (client={client_id} call={call_id}) {name}"
                    );
                    let ev = json!({
                        "type": "tool_call_request",
                        "request_id": request_id,
                        "tool_name": name,
                        "arguments": arguments,
                    });
                    self.emit_request(ev);
                }
                BridgeEvent::ToolCancel {
                    client_id,
                    call_id,
                    reason,
                } => {
                    if let Some(call) = self
                        .pending_tool_calls
                        .remove_by_bridge_id(client_id, &call_id)
                    {
                        crate::clog!(
                            "mcp tool_cancel {} (client={client_id} call={call_id}) reason={reason:?}",
                            call.id
                        );
                        self.emit(json!({
                            "type": "tool_call_cancelled",
                            "request_id": call.id,
                            "reason": reason,
                        }));
                    }
                }
                BridgeEvent::ClientDisconnected { client_id } => {
                    for call in self.pending_tool_calls.remove_by_client(client_id) {
                        crate::clog!(
                            "mcp client {client_id} disconnected with pending call {}",
                            call.id
                        );
                        self.emit(json!({
                            "type": "tool_call_cancelled",
                            "request_id": call.id,
                            "reason": "bridge disconnected",
                        }));
                    }
                }
            }
        }
    }

    /// `register_tools`: adds or updates custom tools and notifies Claude Code via
    /// `notifications/tools/list_changed`.
    pub(super) fn register_tools(&mut self, tools: &[ToolDef]) -> CmdResult {
        let Some(bridge) = &self.mcp_bridge else {
            return err(
                "unsupported",
                "当前 Session 未启用 MCP 桥接；启动时请传 --mcp-bridge 或 --tool",
            );
        };
        let current = bridge
            .register_tools(tools.to_vec())
            .map_err(|msg| ("bad_request", msg))?;
        Ok(tools_response(true, &current))
    }

    /// `unregister_tools`: removes custom tools by name and notifies Claude Code via
    /// `notifications/tools/list_changed`.
    pub(super) fn unregister_tools(&mut self, names: &[String]) -> CmdResult {
        let Some(bridge) = &self.mcp_bridge else {
            return err(
                "unsupported",
                "当前 Session 未启用 MCP 桥接；启动时请传 --mcp-bridge 或 --tool",
            );
        };
        let current = bridge.unregister_tools(names);
        Ok(tools_response(true, &current))
    }

    /// `set_tools`: replaces the full custom tool list (when `tools` is `Some`), or queries the
    /// active tools and bridge status (when `None`).
    pub(super) fn set_tools(&mut self, tools: Option<&[ToolDef]>) -> CmdResult {
        match (tools, &self.mcp_bridge) {
            (Some(next), Some(bridge)) => {
                let current = bridge
                    .set_tools(next.to_vec())
                    .map_err(|msg| ("bad_request", msg))?;
                Ok(tools_response(true, &current))
            }
            (Some(_), None) => err(
                "unsupported",
                "当前 Session 未启用 MCP 桥接；启动时请传 --mcp-bridge 或 --tool",
            ),
            (None, Some(bridge)) => Ok(tools_response(true, &bridge.tools())),
            (None, None) => Ok(tools_response(false, &[])),
        }
    }

    /// `answer_tool_call`: returns a tool result to a pending `tool_call_request`.
    pub(super) fn answer_tool_call(
        &mut self,
        request_id: &str,
        content: &[Value],
        is_error: bool,
    ) -> CmdResult {
        let Some(call) = self.pending_tool_calls.get_by_request_id(request_id) else {
            return err(
                "unknown_request",
                format!("没有挂起的自定义工具调用 {request_id}"),
            );
        };
        if let Err(msg) = check_tool_result_size(&call.bridge_call_id, content, is_error) {
            return err("bad_request", msg);
        }
        let call = self
            .pending_tool_calls
            .remove_by_request_id(request_id)
            .expect("checked above");
        self.reported.answered(request_id);
        let sent = match self.mcp_bridge.as_ref() {
            Some(b) => b
                .send_result(
                    call.client_id,
                    call.bridge_call_id,
                    content.to_vec(),
                    is_error,
                )
                .map_err(|msg| ("bad_request", msg))?,
            None => false,
        };
        if !sent {
            return err(
                "unknown_request",
                format!("自定义工具调用 {request_id} 已失效（MCP 桥接已断开）"),
            );
        }
        Ok(json!({"state": self.state.name()}))
    }

    /// Fails and clears all pending custom tool calls on session switch or teardown so Claude Code
    /// does not wait until timeout.
    pub(super) fn clear_pending_tool_calls(&mut self) {
        let pending = self.pending_tool_calls.take_all();
        if pending.is_empty() {
            return;
        }
        let msg = text_content("session ended");
        if let Some(bridge) = &self.mcp_bridge {
            for call in pending {
                let _ = bridge.send_result(
                    call.client_id,
                    call.bridge_call_id,
                    vec![msg.clone()],
                    true,
                );
            }
        }
    }
}

fn tools_response(enabled: bool, tools: &[ToolDef]) -> Value {
    let entries: Vec<Value> = tools.iter().map(ToolDef::to_rpc_json).collect();
    json!({
        "enabled": enabled,
        "tools": entries,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::session::reported::{Facts, Reported};

    #[test]
    fn multi_client_same_bridge_call_id_gets_distinct_request_ids() {
        let mut pending = PendingToolCalls::default();
        let mut reported = Reported::default();

        // Two bridge clients both emit bridge-local call_id "mcp:1".
        let req1 = pending.push(1, "mcp:1".into()).id.clone();
        let req2 = pending.push(2, "mcp:1".into()).id.clone();
        assert_eq!(req1, "mcp:1");
        assert_eq!(req2, "mcp:2");

        // Both coexist cleanly in Reported without colliding.
        assert!(
            reported
                .upsert(json!({
                    "type": "tool_call_request",
                    "request_id": req1,
                    "tool_name": "echo",
                    "arguments": {"q": "from-1"}
                }))
                .is_empty()
        );
        assert!(
            reported
                .upsert(json!({
                    "type": "tool_call_request",
                    "request_id": req2,
                    "tool_name": "echo",
                    "arguments": {"q": "from-2"}
                }))
                .is_empty()
        );
        assert_eq!(reported.events().len(), 2);

        // Cancelling client 2's "mcp:1" removes Engine request "mcp:2" and keeps client 1's call.
        let cancelled = pending.remove_by_bridge_id(2, "mcp:1").unwrap();
        assert_eq!(cancelled.id, "mcp:2");
        assert_eq!(cancelled.client_id, 2);
        assert_eq!(cancelled.bridge_call_id, "mcp:1");

        let ends = reported.sync(
            &Facts {
                open_tool_calls: pending.iter().map(|c| c.id.clone()).collect(),
                ..Facts::default()
            },
            Instant::now(),
        );
        assert_eq!(ends.len(), 1);
        assert_eq!(ends[0]["request_id"], "mcp:2");

        // Answering "mcp:1" routes back to client 1 with its bridge-local "mcp:1".
        let answered = pending.remove_by_request_id("mcp:1").unwrap();
        assert_eq!(answered.client_id, 1);
        assert_eq!(answered.bridge_call_id, "mcp:1");
        assert!(pending.is_empty());
    }
}
