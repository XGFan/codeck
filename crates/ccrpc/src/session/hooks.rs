//! Opt-in hook forwarding: subscriptions, pending blocking hooks, and `answer_hook`.

use std::os::unix::net::UnixStream;

use serde_json::{Map, Value, json};

use crate::hook::{self, HookSub, HookSubscriptions};
use crate::recognize;
use crate::rpc::HookDecision;

use super::{CmdErr, CmdResult, Engine, err};

/// A blocking hook held open waiting for the caller's `answer_hook`.
pub(super) struct PendingHook {
    pub(super) id: String,
    pub(super) event: String,
    pub(super) input: Value,
    pub(super) reply: UnixStream,
    /// Whether the Session was busy/waiting when the hook arrived (used for deferred turn tracking).
    pub(super) busy: bool,
}

/// Validates and builds the Claude Code hook stdout JSON for `answer_hook`.
/// Returns `Ok(None)` for a pure pass-through (empty stdout).
#[allow(clippy::too_many_arguments)]
pub(super) fn build_hook_output(
    event: &str,
    decision: HookDecision,
    reason: Option<&str>,
    updated_input: Option<&Value>,
    additional_context: Option<&str>,
    cont: Option<bool>,
    stop_reason: Option<&str>,
    system_message: Option<&str>,
) -> std::result::Result<Option<Value>, CmdErr> {
    if let Some(u) = updated_input {
        if event != "PreToolUse" {
            return err("bad_request", "updated_input 只适用于 PreToolUse");
        }
        if !u.is_object() {
            return err("bad_request", "updated_input 必须是 JSON 对象");
        }
        if decision == HookDecision::Deny {
            return err("bad_request", "decision=deny 时不能同时提供 updated_input");
        }
    }

    match event {
        "PreToolUse" => {
            if decision == HookDecision::Block {
                return err("bad_request", "PreToolUse 不支持 decision=block，请用 deny");
            }
        }
        "UserPromptSubmit" | "Stop" | "SubagentStop" | "PostToolUse" | "PostToolUseFailure" => {
            if matches!(decision, HookDecision::Deny | HookDecision::Ask) {
                return err(
                    "bad_request",
                    format!(
                        "{event} 不支持 decision={}，请用 pass/allow/block",
                        decision.name()
                    ),
                );
            }
        }
        _ => {
            if decision != HookDecision::Pass {
                return err("bad_request", format!("{event} 不支持拦截决策"));
            }
        }
    }

    if decision == HookDecision::Block && cont == Some(false) {
        return err(
            "bad_request",
            "decision=block 不能与 continue=false 同时使用",
        );
    }

    if additional_context.is_some()
        && !matches!(
            event,
            "PreToolUse" | "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure"
        )
    {
        return err("bad_request", format!("{event} 不支持 additional_context"));
    }

    let mut obj = Map::new();
    if let Some(c) = cont {
        obj.insert("continue".into(), json!(c));
    }
    if let Some(sr) = stop_reason {
        obj.insert("stopReason".into(), json!(sr));
    }
    if let Some(sm) = system_message {
        obj.insert("systemMessage".into(), json!(sm));
    }

    match event {
        "PreToolUse" => {
            let has_decision = decision != HookDecision::Pass;
            if has_decision || updated_input.is_some() || additional_context.is_some() {
                let mut hso = Map::new();
                hso.insert("hookEventName".into(), json!("PreToolUse"));
                match decision {
                    HookDecision::Allow => {
                        hso.insert("permissionDecision".into(), json!("allow"));
                    }
                    HookDecision::Deny => {
                        hso.insert("permissionDecision".into(), json!("deny"));
                    }
                    HookDecision::Ask => {
                        hso.insert("permissionDecision".into(), json!("ask"));
                    }
                    HookDecision::Pass => {}
                    HookDecision::Block => unreachable!(),
                }
                if has_decision && let Some(r) = reason {
                    hso.insert("permissionDecisionReason".into(), json!(r));
                }
                if let Some(u) = updated_input {
                    hso.insert("updatedInput".into(), u.clone());
                }
                if let Some(ctx) = additional_context {
                    hso.insert("additionalContext".into(), json!(ctx));
                }
                obj.insert("hookSpecificOutput".into(), Value::Object(hso));
            }
        }
        "UserPromptSubmit" | "Stop" | "SubagentStop" | "PostToolUse" | "PostToolUseFailure" => {
            if decision == HookDecision::Block {
                obj.insert("decision".into(), json!("block"));
                obj.insert("reason".into(), json!(reason.unwrap_or("Blocked by hook")));
            }
            if let Some(ctx) = additional_context {
                obj.insert(
                    "hookSpecificOutput".into(),
                    json!({"hookEventName": event, "additionalContext": ctx}),
                );
            }
        }
        _ => {}
    }

    if obj.is_empty() {
        Ok(None)
    } else {
        Ok(Some(Value::Object(obj)))
    }
}

impl Engine {
    /// Applies `--subscribe-hooks` from `ccrpc new` before connecting.
    pub fn set_initial_hooks(&mut self, subs: Vec<HookSub>, extra_registered: Vec<String>) {
        self.extra_hook_events = extra_registered.into_iter().collect();
        if !subs.is_empty()
            && let Ok(mut guard) = self.hook_subs.write()
        {
            *guard = HookSubscriptions::new(subs);
        }
    }

    /// `subscribe_hooks`: updates (when `events` is `Some`) or queries (`None`) the active
    /// hook subscriptions.
    pub(super) fn subscribe_hooks(&mut self, events: Option<&[HookSub]>) -> CmdResult {
        if let Some(list) = events {
            if let Ok(mut guard) = self.hook_subs.write() {
                let mut next = guard.clone();
                next.set(list.to_vec());
                // The marker makes hooks wait: without it a blocking one would just go on.
                if let Some(h) = &self.hooks
                    && let Err(e) = h.sync_subscriptions(&next)
                {
                    return err("io", format!("订阅没有生效：{e:#}"));
                }
                *guard = next;
            }
            // Any pending blocking hooks whose event is no longer subscribed as blocking are
            // released immediately so Claude Code does not hang waiting for them.
            let mut released = Vec::new();
            let mut i = 0;
            while i < self.pending_hooks.len() {
                let keep = self.hook_subs.read().is_ok_and(|g| {
                    g.is_user_blocking(&self.pending_hooks[i].event, &self.pending_hooks[i].input)
                });
                if keep {
                    i += 1;
                } else {
                    released.push(self.pending_hooks.remove(i));
                }
            }
            for h in released {
                self.reported.answered(&h.id);
                if h.event == "Stop" && h.input["agent_id"].is_null() {
                    self.resolve_allowed_stop(h.reply, None, &h.input, h.busy);
                } else {
                    let _ = hook::send_reply(h.reply, None);
                    self.finish_allowed_hook(&h.event, &h.input, h.busy);
                }
            }
        }
        let subs: Vec<HookSub> = self
            .hook_subs
            .read()
            .map(|g| g.list().to_vec())
            .unwrap_or_default();
        let restart_required: Vec<String> = subs
            .iter()
            .filter(|s| {
                !hook::CORE_HOOK_EVENTS.contains(&s.event.as_str())
                    && !self.extra_hook_events.contains(&s.event)
            })
            .map(|s| s.event.clone())
            .collect();
        let entries: Vec<Value> = subs
            .into_iter()
            .map(|s| json!({"event": s.event, "blocking": s.blocking, "matcher": s.matcher}))
            .collect();
        Ok(json!({
            "subscriptions": entries,
            "restart_required": restart_required,
        }))
    }

    /// `answer_hook`: validates and replies to a pending blocking `hook_event`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_hook(
        &mut self,
        request_id: &str,
        decision: HookDecision,
        reason: Option<&str>,
        updated_input: Option<&Value>,
        additional_context: Option<&str>,
        cont: Option<bool>,
        stop_reason: Option<&str>,
        system_message: Option<&str>,
    ) -> CmdResult {
        let Some(idx) = self.pending_hooks.iter().position(|h| h.id == request_id) else {
            return err(
                "unknown_request",
                format!("没有挂起的 hook 请求 {request_id}"),
            );
        };
        let event = self.pending_hooks[idx].event.clone();
        // Validate BEFORE removing from `pending_hooks` so invalid answers keep the hook alive.
        let output = build_hook_output(
            &event,
            decision,
            reason,
            updated_input,
            additional_context,
            cont,
            stop_reason,
            system_message,
        )?;
        let prompt_blocked = decision == HookDecision::Block || cont == Some(false);
        // Looked at before the reply: on it Claude Code puts the prompt back in the box.
        let over_draft = prompt_blocked
            && event == "UserPromptSubmit"
            && self
                .screen()
                .ok()
                .and_then(|s| recognize::input_text(&s))
                .is_some_and(|t| !t.is_empty());
        let pending = self.pending_hooks.remove(idx);
        let stop_blocked = stop_hook_keeps_turn_alive(decision, cont);
        let structured_blocked = pending.event == "Stop"
            && pending.input["agent_id"].is_null()
            && !stop_blocked
            && cont != Some(false);
        let (reply_output, effective_stop_blocked) = if structured_blocked
            && let Some(reason) = self.structured_stop_block_reason(&pending.input)
        {
            (Some(merge_stop_block_output(output, &reason)), true)
        } else {
            (output, stop_blocked)
        };
        let send_res = hook::send_reply(pending.reply, reply_output);
        self.reported.answered(request_id);
        if send_res.is_err() {
            // Peer already closed: as in [`Self::prune_dead_hooks`].
            self.finish_allowed_hook(&pending.event, &pending.input, pending.busy);
            return err(
                "unknown_request",
                format!("hook 请求 {request_id} 已失效（对端已关闭）"),
            );
        }

        match pending.event.as_str() {
            "PreToolUse" => {
                if let Some(upd) = updated_input
                    && let Some(tool_use_id) = pending.input["tool_use_id"].as_str()
                    && let Some(pt) = self
                        .pre_tools
                        .iter_mut()
                        .rev()
                        .find(|p| p.id == tool_use_id)
                {
                    if pt.original_input.is_none() {
                        pt.original_input = Some(pt.input.clone());
                    }
                    pt.input = upd.clone();
                }
            }
            "UserPromptSubmit" => {
                if prompt_blocked {
                    self.blocked_prompt_seq += 1;
                    self.blocked_over_draft = over_draft;
                    self.turns.drop_provisional();
                } else {
                    self.apply_user_prompt_submit(&pending.input, pending.busy);
                }
            }
            "Stop" if pending.input["agent_id"].is_null() => {
                if effective_stop_blocked {
                    // The turn continues because Stop was blocked; reset idle timer so ABORT_GRACE
                    // does not fire while Claude Code resumes.
                    self.idle_at = None;
                } else {
                    self.apply_stop("Stop", &pending.input, pending.busy);
                }
            }
            "SubagentStop" if !stop_blocked => {
                self.apply_subagent_stop(&pending.input);
            }
            _ => {}
        }

        Ok(json!({"state": self.state.name()}))
    }

    /// Resolves a main-line `Stop` hook that was not blocked by a caller subscription: checks
    /// whether structured output requires blocking `Stop`, replies on `reply`, and either keeps
    /// the turn alive (`self.idle_at = None`) or forwards to `apply_stop`.
    pub(super) fn resolve_allowed_stop(
        &mut self,
        reply: UnixStream,
        base_output: Option<Value>,
        input: &Value,
        busy: bool,
    ) {
        if let Some(reason) = self.structured_stop_block_reason(input) {
            let out = merge_stop_block_output(base_output, &reason);
            if hook::send_reply(reply, Some(out)).is_ok() {
                self.idle_at = None;
                return;
            }
        } else {
            let _ = hook::send_reply(reply, base_output);
        }
        self.apply_stop("Stop", input, busy);
    }

    /// Runs deferred turn-tracking side effects when a blocking hook is released without blocking.
    fn finish_allowed_hook(&mut self, event: &str, input: &Value, busy: bool) {
        match event {
            "UserPromptSubmit" => self.apply_user_prompt_submit(input, busy),
            "Stop" if input["agent_id"].is_null() => self.apply_stop("Stop", input, busy),
            "SubagentStop" => self.apply_subagent_stop(input),
            _ => {}
        }
    }

    /// Emits a `hook_event` for a subscribed hook; when `reply` is `Some`, holds it in
    /// `self.pending_hooks` and tracks it via `emit_request`.
    pub(super) fn emit_hook_event(
        &mut self,
        event: String,
        input: Value,
        reply: Option<UnixStream>,
        busy: bool,
    ) {
        if let Some(stream) = reply {
            self.pending_hook_seq += 1;
            let id = format!("hook:{}", self.pending_hook_seq);
            let ev = json!({
                "type": "hook_event",
                "event": event,
                "request_id": id,
                "blocking": true,
                "input": input,
            });
            self.pending_hooks.push(PendingHook {
                id,
                event,
                input,
                reply: stream,
                busy,
            });
            self.emit_request(ev);
        } else {
            self.emit(json!({
                "type": "hook_event",
                "event": event,
                "request_id": null,
                "blocking": false,
                "input": input,
            }));
        }
    }

    /// Drops pending blocking hooks whose peer closed: nobody answered before Claude Code's timeout,
    /// or the hook was killed. Claude Code went on as if it had passed, so the turn is tracked so too
    /// (one the user aborted ends as aborted, like with no hook held).
    pub(super) fn prune_dead_hooks(&mut self) {
        let mut dead = Vec::new();
        let mut i = 0;
        while i < self.pending_hooks.len() {
            if hook::peer_gone(&self.pending_hooks[i].reply) {
                dead.push(self.pending_hooks.remove(i));
            } else {
                i += 1;
            }
        }
        for h in dead {
            crate::clog!("hook {} ({}) peer gone", h.id, h.event);
            self.finish_allowed_hook(&h.event, &h.input, h.busy);
        }
    }

    /// Releases all pending blocking hooks (Session switched or exited).
    pub(super) fn clear_pending_hooks(&mut self) {
        for h in self.pending_hooks.drain(..) {
            let _ = hook::send_reply(h.reply, None);
        }
    }

    /// Whether a blocking hook for `event` is currently pending.
    pub(super) fn has_pending_blocking_hook(&self, event: &str) -> bool {
        self.pending_hooks.iter().any(|h| h.event == event)
    }
}

/// In Claude Code's hook protocol, `decision: "block"` on `Stop` prevents stopping (keeps the turn
/// running), whereas `continue: false` halts execution (turn ends).
fn stop_hook_keeps_turn_alive(decision: HookDecision, cont: Option<bool>) -> bool {
    decision == HookDecision::Block && cont != Some(false)
}

/// Merges `decision: "block"` and `reason` into an optional existing hook output JSON object
/// (preserving fields such as `systemMessage` supplied by a caller's `answer_hook`).
fn merge_stop_block_output(base: Option<Value>, reason: &str) -> Value {
    let mut obj = match base {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    obj.insert("decision".into(), json!("block"));
    obj.insert("reason".into(), json!(reason));
    Value::Object(obj)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn build_hook_output_pass_is_none() {
        let out = build_hook_output(
            "PreToolUse",
            HookDecision::Pass,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(out, None);

        let out = build_hook_output(
            "Stop",
            HookDecision::Allow,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(out, None);
    }

    #[test]
    fn build_hook_output_pretool_allow_with_updated_input() {
        let upd = json!({"command": "echo safe"});
        let out = build_hook_output(
            "PreToolUse",
            HookDecision::Allow,
            Some("sanitized"),
            Some(&upd),
            Some("note"),
            None,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            out,
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "PreToolUse",
                    "permissionDecision": "allow",
                    "permissionDecisionReason": "sanitized",
                    "updatedInput": {"command": "echo safe"},
                    "additionalContext": "note"
                }
            })
        );
    }

    #[test]
    fn build_hook_output_stop_block() {
        let out = build_hook_output(
            "Stop",
            HookDecision::Block,
            Some("run tests first"),
            None,
            None,
            None,
            None,
            Some("system note"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            out,
            json!({
                "decision": "block",
                "reason": "run tests first",
                "systemMessage": "system note"
            })
        );
    }

    #[test]
    fn build_hook_output_rejects_invalid_combinations() {
        // updated_input on non-PreToolUse
        assert!(
            build_hook_output(
                "Stop",
                HookDecision::Pass,
                None,
                Some(&json!({"a": 1})),
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // block on PreToolUse
        assert!(
            build_hook_output(
                "PreToolUse",
                HookDecision::Block,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // deny on Stop
        assert!(
            build_hook_output(
                "Stop",
                HookDecision::Deny,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // updated_input with deny on PreToolUse
        assert!(
            build_hook_output(
                "PreToolUse",
                HookDecision::Deny,
                None,
                Some(&json!({"a": 1})),
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // additional_context on Stop
        assert!(
            build_hook_output(
                "Stop",
                HookDecision::Pass,
                None,
                None,
                Some("ctx"),
                None,
                None,
                None,
            )
            .is_err()
        );
        // deny/ask on PostToolUseFailure
        assert!(
            build_hook_output(
                "PostToolUseFailure",
                HookDecision::Deny,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        assert!(
            build_hook_output(
                "PostToolUseFailure",
                HookDecision::Ask,
                None,
                None,
                None,
                None,
                None,
                None,
            )
            .is_err()
        );
        // block + continue: false is contradictory (Claude halts on continue: false)
        let err = build_hook_output(
            "Stop",
            HookDecision::Block,
            Some("keep going"),
            None,
            None,
            Some(false),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.0, "bad_request");
        let err = build_hook_output(
            "SubagentStop",
            HookDecision::Block,
            None,
            None,
            None,
            Some(false),
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.0, "bad_request");
    }

    #[test]
    fn build_hook_output_post_tool_use_failure() {
        let allow = build_hook_output(
            "PostToolUseFailure",
            HookDecision::Allow,
            None,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(allow, None);

        let block_with_ctx = build_hook_output(
            "PostToolUseFailure",
            HookDecision::Block,
            Some("retry with fallback"),
            None,
            Some("stderr hint"),
            None,
            None,
            None,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            block_with_ctx,
            json!({
                "decision": "block",
                "reason": "retry with fallback",
                "hookSpecificOutput": {
                    "hookEventName": "PostToolUseFailure",
                    "additionalContext": "stderr hint"
                }
            })
        );
    }

    #[test]
    fn stop_hook_continue_false_ends_turn_while_block_keeps_it_alive() {
        assert!(stop_hook_keeps_turn_alive(HookDecision::Block, None));
        assert!(stop_hook_keeps_turn_alive(HookDecision::Block, Some(true)));
        assert!(!stop_hook_keeps_turn_alive(
            HookDecision::Block,
            Some(false)
        ));
        assert!(!stop_hook_keeps_turn_alive(HookDecision::Pass, Some(false)));
        assert!(!stop_hook_keeps_turn_alive(
            HookDecision::Allow,
            Some(false)
        ));
        assert!(!stop_hook_keeps_turn_alive(HookDecision::Pass, None));
    }
}
