//! Opt-in MCP custom tool bridge integration in [`Engine`]: runtime tool registration,
//! `tool_call_request` / `tool_call_cancelled` events, `answer_tool_call`, and teardown.

use serde_json::{Value, json};

use crate::mcp::{BridgeEvent, McpBridgeServer, TextContent, ToolDef};

use super::{CmdResult, Engine, err};

/// An in-flight MCP `tools/call` waiting for `answer_tool_call` (or cancellation).
pub(super) struct PendingToolCall {
    pub(super) id: String,
    pub(super) client_id: u64,
    pub(super) tool_name: String,
    pub(super) arguments: Value,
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
    pub(super) fn poll_mcp_bridge(&mut self) {
        let mut events = Vec::new();
        if let Some(bridge) = &self.mcp_bridge {
            while let Some(ev) = bridge.try_recv() {
                events.push(ev);
            }
        }
        for ev in events {
            match ev {
                BridgeEvent::ToolCall {
                    client_id,
                    call_id,
                    name,
                    arguments,
                } => {
                    crate::clog!("mcp tool_call {call_id} {name}");
                    let ev = json!({
                        "type": "tool_call_request",
                        "request_id": call_id,
                        "tool_name": name,
                        "arguments": arguments,
                    });
                    self.pending_tool_calls.push(PendingToolCall {
                        id: call_id,
                        client_id,
                        tool_name: name,
                        arguments,
                    });
                    self.emit_request(ev);
                }
                BridgeEvent::ToolCancel {
                    client_id,
                    call_id,
                    reason,
                } => {
                    let removed = self
                        .pending_tool_calls
                        .iter()
                        .position(|c| c.id == call_id && c.client_id == client_id)
                        .map(|i| self.pending_tool_calls.remove(i));
                    if removed.is_some() {
                        crate::clog!("mcp tool_cancel {call_id} reason={reason:?}");
                        self.emit(json!({
                            "type": "tool_call_cancelled",
                            "request_id": call_id,
                            "reason": reason,
                        }));
                    }
                }
                BridgeEvent::ClientDisconnected { client_id } => {
                    let mut dropped = Vec::new();
                    let mut i = 0;
                    while i < self.pending_tool_calls.len() {
                        if self.pending_tool_calls[i].client_id == client_id {
                            dropped.push(self.pending_tool_calls.remove(i));
                        } else {
                            i += 1;
                        }
                    }
                    for call in dropped {
                        crate::clog!(
                            "mcp client {client_id} disconnected with pending call {} ({})",
                            call.id,
                            call.tool_name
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
        let current = bridge.register_tools(tools.to_vec());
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
                let current = bridge.set_tools(next.to_vec());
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
        let Some(idx) = self
            .pending_tool_calls
            .iter()
            .position(|c| c.id == request_id)
        else {
            return err(
                "unknown_request",
                format!("没有挂起的自定义工具调用 {request_id}"),
            );
        };
        let call = self.pending_tool_calls.remove(idx);
        self.reported.answered(request_id);
        let sent = self.mcp_bridge.as_ref().is_some_and(|b| {
            b.send_result(call.client_id, call.id.clone(), content.to_vec(), is_error)
        });
        if !sent {
            return err(
                "unknown_request",
                format!("自定义工具调用 {request_id} 已失效（MCP 桥接已断开）"),
            );
        }
        let _ = (&call.tool_name, &call.arguments);
        Ok(json!({"state": self.state.name()}))
    }

    /// Fails and clears all pending custom tool calls on session switch or teardown so Claude Code
    /// does not wait until timeout.
    pub(super) fn clear_pending_tool_calls(&mut self) {
        let pending = std::mem::take(&mut self.pending_tool_calls);
        if pending.is_empty() {
            return;
        }
        let msg = serde_json::to_value(TextContent::new("session ended"))
            .unwrap_or_else(|_| Value::String("session ended".into()));
        if let Some(bridge) = &self.mcp_bridge {
            for call in pending {
                let _ = bridge.send_result(call.client_id, call.id, vec![msg.clone()], true);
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
