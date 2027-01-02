//! Structured output lifecycle in [`Engine`]: fixed process-wide JSON Schema (`ccrpc new
//! --output-schema`), internal `structured_output` MCP tool call validation & self-correction,
//! Subagent call filtering, blocking `Stop` hook enforcement, and `turn_end` result attachment.

use serde_json::{Value, json};

use crate::hook::HookSub;
use crate::mcp::{STRUCTURED_OUTPUT_MCP_TOOL, text_content};
use crate::structured::CompiledSchema;

use super::Engine;

/// Maximum number of times `ccrpc` blocks main-line `Stop` per turn to remind the model to call
/// `mcp__ccrpc__structured_output`.
pub(super) const MAX_STOP_BLOCKS: u8 = 2;

/// Reply returned to `ccrpc mcp-bridge` for an internal `structured_output` tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ToolCallReply {
    pub(super) message: String,
    pub(super) is_error: bool,
}

/// Result attached to `turn_end` when a structured output schema is configured for the session.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum TurnStructuredOutcome {
    Valid(Value),
    Invalid(String),
    AbortedOrError,
}

/// Pure state machine for structured output across turns (unit-tested without IO).
#[derive(Default)]
pub(super) struct StructuredOutputState {
    /// Fixed process-wide schema from `ccrpc new --output-schema`.
    schema: Option<CompiledSchema>,
    /// Validated output captured via a main-line `structured_output` call during the current turn.
    turn_output: Option<Value>,
    /// Most recent validation error from a main-line `structured_output` call in the current turn.
    last_validation_error: Option<String>,
    /// Number of times main-line `Stop` has been blocked for structured output in the current turn.
    stop_blocks: u8,
    /// What turns came to whose `Stop` was let through, by prompt id, until their `turn_end` goes
    /// out: that waits for the transcript, and the next turn may submit its own meanwhile.
    stopped: Vec<(String, Result<Value, String>)>,
}

impl StructuredOutputState {
    pub(super) fn set_initial_schema(&mut self, schema: Option<CompiledSchema>) {
        self.schema = schema;
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.schema.is_some()
    }

    /// Handles an internal `structured_output` MCP tool call.
    ///
    /// Subagent calls (`is_subagent == true`) are ignored without mutating turn state.
    /// Main-line calls are validated against the compiled schema: valid payloads are recorded for
    /// `turn_end`; invalid payloads return `is_error: true` so the model can self-correct.
    pub(super) fn on_tool_call(&mut self, arguments: Value, is_subagent: bool) -> ToolCallReply {
        if is_subagent {
            return ToolCallReply {
                message: "Only the main agent needs to submit structured_output; subagents do not need to call this tool."
                    .into(),
                is_error: false,
            };
        }
        let Some(schema) = &self.schema else {
            return ToolCallReply {
                message: "Structured output is not enabled for this session.".into(),
                is_error: true,
            };
        };
        match schema.validate(&arguments) {
            Ok(()) => {
                self.turn_output = Some(arguments);
                self.last_validation_error = None;
                ToolCallReply {
                    message: "Structured output accepted.".into(),
                    is_error: false,
                }
            }
            Err(err) => {
                self.last_validation_error = Some(err.clone());
                ToolCallReply {
                    message: err,
                    is_error: true,
                }
            }
        }
    }

    /// Checks whether a main-line `Stop` hook should be blocked to remind the model to invoke
    /// `mcp__ccrpc__structured_output`.
    ///
    /// Returns `Some(reason)` when blocking (at most [`MAX_STOP_BLOCKS`] times per turn), or
    /// `None` to let the turn end (when disabled, already satisfied, retries exhausted, or a turn
    /// / budget guardrail limit is already reached).
    pub(super) fn on_stop_check(
        &mut self,
        prompt_id: Option<&str>,
        limit_reached: bool,
    ) -> Option<String> {
        // Another `Stop` of a turn let through once: a hook of the user's made it go on.
        let let_through = self
            .stopped
            .iter()
            .any(|(p, _)| Some(p.as_str()) == prompt_id);
        if self.schema.is_none()
            || self.turn_output.is_some()
            || let_through
            || limit_reached
            || self.stop_blocks >= MAX_STOP_BLOCKS
        {
            return None;
        }
        self.stop_blocks += 1;
        Some(match &self.last_validation_error {
            Some(err) => format!(
                "You must call {STRUCTURED_OUTPUT_MCP_TOOL} with valid JSON matching the required schema before stopping. Previous validation error: {err}"
            ),
            None => format!(
                "You must call {STRUCTURED_OUTPUT_MCP_TOOL} to submit your final structured output before stopping."
            ),
        })
    }

    /// A `Stop` of the turn `prompt_id` was let through: what comes from now on is the next turn's.
    pub(super) fn stopped(&mut self, prompt_id: String) {
        if self.schema.is_none() {
            return;
        }
        let result = self.take_current();
        match self.stopped.iter_mut().find(|(p, _)| *p == prompt_id) {
            // Stopped again: what it submitted stands unless it submitted anew.
            Some((_, r)) if result.is_ok() => *r = result,
            Some(_) => {}
            None => self.stopped.push((prompt_id, result)),
        }
    }

    /// What the current turn came to, leaving nothing of it for the next.
    fn take_current(&mut self) -> Result<Value, String> {
        let error = self.last_validation_error.take();
        self.stop_blocks = 0;
        self.turn_output.take().ok_or_else(|| match error {
            Some(err) => format!("输出不符合 JSON Schema：{err}"),
            None => "模型未调用 structured_output 提交结果".into(),
        })
    }

    /// A prompt opens a turn: nothing an interrupted one left (never reported, when only its `Stop`
    /// would have told of it) is this one's.
    pub(super) fn prompt_submitted(&mut self) {
        let _ = self.take_current();
    }

    /// Finalizes the turn on `turn_end`, returning the outcome to attach (if enabled). One that had
    /// no `Stop` (interrupted) is the current one.
    pub(super) fn finish_turn(
        &mut self,
        prompt_id: Option<&str>,
        aborted: bool,
        has_error: bool,
    ) -> Option<TurnStructuredOutcome> {
        self.schema.as_ref()?;
        let stopped = self
            .stopped
            .iter()
            .position(|(p, _)| Some(p.as_str()) == prompt_id);
        let result = match stopped {
            Some(i) => self.stopped.remove(i).1,
            None => self.take_current(),
        };
        Some(match result {
            Ok(val) => TurnStructuredOutcome::Valid(val),
            Err(_) if aborted || has_error => TurnStructuredOutcome::AbortedOrError,
            Err(err) => TurnStructuredOutcome::Invalid(err),
        })
    }

    /// Resets per-turn state on `session_changed` (`/clear`), keeping the process-wide schema.
    pub(super) fn on_session_changed(&mut self) {
        let _ = self.take_current();
        self.stopped.clear();
    }
}

impl Engine {
    /// Sets the fixed process-wide output schema from `ccrpc new --output-schema` and enables
    /// internal blocking `Stop` hook interception when configured.
    pub fn set_initial_output_schema(&mut self, schema: Option<CompiledSchema>) {
        let enabled = schema.is_some();
        self.structured.set_initial_schema(schema);
        if let Ok(mut guard) = self.hook_subs.write() {
            let internal = if enabled {
                vec![HookSub {
                    event: "Stop".into(),
                    blocking: true,
                    matcher: None,
                }]
            } else {
                Vec::new()
            };
            guard.set_internal_blocking(internal);
        }
    }

    /// Handles an incoming `structured_output` MCP tool call internally without emitting
    /// `tool_call_request` to the RPC caller. Subagent calls (identified via `PreToolUse`
    /// `agent_id` matched on `tool_use_id`) are ignored.
    pub(super) fn handle_structured_output_tool_call(
        &mut self,
        client_id: u64,
        call_id: String,
        tool_use_id: Option<&str>,
        arguments: Value,
    ) {
        let is_subagent = is_subagent_tool_use(&self.pre_tools, tool_use_id);
        let reply = self.structured.on_tool_call(arguments, is_subagent);
        if is_subagent {
            crate::clog!(
                "structured_output ignored for subagent (client={client_id} call={call_id} tool_use={})",
                tool_use_id.unwrap_or("-")
            );
        } else if reply.is_error {
            crate::clog!(
                "structured_output validation failed (client={client_id} call={call_id}): {}",
                reply.message
            );
        } else {
            crate::clog!("structured_output accepted (client={client_id} call={call_id})");
        }
        if let Some(bridge) = &self.mcp_bridge {
            let _ = bridge.send_result(
                client_id,
                call_id,
                vec![text_content(&reply.message)],
                reply.is_error,
            );
        }
    }

    /// Returns a `Stop` block reason if structured output is enabled for this session and this
    /// main-line `Stop` should be blocked to prompt the model to call `structured_output`.
    pub(super) fn structured_stop_block_reason(&mut self, input: &Value) -> Option<String> {
        if !self.structured.is_enabled() || !input["agent_id"].is_null() {
            return None;
        }
        let pid = input["prompt_id"].as_str().filter(|p| !p.is_empty());
        let turn = self.turns.stopping(pid)?;
        let limit_reached = self.guardrails.limit_reached().is_some();
        let reason = self.structured.on_stop_check(Some(&turn), limit_reached);
        if let Some(r) = &reason {
            crate::clog!("structured_output blocking Stop: {r}");
        }
        reason
    }

    /// Finalizes structured output at `turn_end` and attaches optional `structured_output` /
    /// `structured_output_error` fields onto the `turn_end` JSON event.
    pub(super) fn finish_structured_turn(&mut self, turn_end: &mut Value) {
        let aborted = turn_end["aborted"] == Value::Bool(true);
        let has_error = !turn_end["error"].is_null();
        let pid = turn_end["prompt_id"].as_str();
        let outcome = self.structured.finish_turn(pid, aborted, has_error);
        apply_turn_outcome(turn_end, outcome);
    }
}

fn is_subagent_tool_use(
    pre_tools: &std::collections::VecDeque<super::requests::PreTool>,
    tool_use_id: Option<&str>,
) -> bool {
    tool_use_id.is_some_and(|tid| {
        pre_tools
            .iter()
            .rev()
            .find(|p| p.id == tid)
            .is_some_and(|p| p.agent_id.is_some())
    })
}

fn apply_turn_outcome(turn_end: &mut Value, outcome: Option<TurnStructuredOutcome>) {
    match outcome {
        Some(TurnStructuredOutcome::Valid(val)) => {
            turn_end["structured_output"] = val;
        }
        Some(TurnStructuredOutcome::Invalid(err_msg)) => {
            turn_end["structured_output_error"] = json!(err_msg);
        }
        Some(TurnStructuredOutcome::AbortedOrError) | None => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema_a() -> CompiledSchema {
        CompiledSchema::compile(json!({
            "type": "object",
            "properties": { "a": { "type": "integer" } },
            "required": ["a"],
            "additionalProperties": false
        }))
        .unwrap()
    }

    #[test]
    fn tool_call_validation_allows_self_correction_within_turn() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));

        // Invalid payload -> error returned to Claude, nothing captured yet.
        let r1 = st.on_tool_call(json!({"a": "wrong-type"}), false);
        assert!(r1.is_error);
        assert!(!r1.message.is_empty());

        // Self-corrected payload -> accepted and attached on turn_end.
        let r2 = st.on_tool_call(json!({"a": 42}), false);
        assert!(!r2.is_error);
        assert!(r2.message.contains("accepted"));

        let outcome = st.finish_turn(None, false, false);
        assert_eq!(
            outcome,
            Some(TurnStructuredOutcome::Valid(json!({"a": 42})))
        );
    }

    #[test]
    fn subagent_tool_call_is_ignored_and_does_not_satisfy_turn_or_stop() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));

        // Subagent submits a valid payload -> ignored (not an error, but not recorded).
        let r = st.on_tool_call(json!({"a": 99}), true);
        assert!(!r.is_error);
        assert!(r.message.contains("main agent"), "got: {}", r.message);

        // Stop still sees no valid main-line output and blocks.
        let reason = st.on_stop_check(None, false);
        assert!(reason.is_some());
        assert!(reason.unwrap().contains(STRUCTURED_OUTPUT_MCP_TOOL));

        // Finishing without a main-line call emits Invalid, NOT the subagent's value.
        let outcome = st.finish_turn(None, false, false);
        assert!(matches!(outcome, Some(TurnStructuredOutcome::Invalid(_))));
    }

    #[test]
    fn stop_blocks_without_output_passes_with_output_and_caps_at_two() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));

        // 1st Stop without output -> blocks with tool name reminder.
        let r1 = st.on_stop_check(None, false).unwrap();
        assert!(r1.contains(STRUCTURED_OUTPUT_MCP_TOOL), "{r1}");

        // Invalid call records validation error, which is included in the 2nd Stop block reason.
        let bad = st.on_tool_call(json!({"a": "nope"}), false);
        assert!(bad.is_error);
        let r2 = st.on_stop_check(None, false).unwrap();
        assert!(r2.contains(STRUCTURED_OUTPUT_MCP_TOOL), "{r2}");
        assert!(r2.contains(&bad.message), "{r2}");

        // 3rd Stop -> retries exhausted (max 2), lets turn end with structured_output_error.
        assert_eq!(st.on_stop_check(None, false), None);
        let outcome = st.finish_turn(None, false, false);
        assert!(matches!(outcome, Some(TurnStructuredOutcome::Invalid(_))));

        // Next turn starts with fresh retry counter; valid output -> Stop does NOT block.
        let ok = st.on_tool_call(json!({"a": 7}), false);
        assert!(!ok.is_error);
        assert_eq!(st.on_stop_check(None, false), None);
        assert_eq!(
            st.finish_turn(None, false, false),
            Some(TurnStructuredOutcome::Valid(json!({"a": 7})))
        );
    }

    #[test]
    fn stop_does_not_block_when_guardrail_limit_reached_or_disabled() {
        let mut st = StructuredOutputState::default();
        // Disabled -> never blocks.
        assert_eq!(st.on_stop_check(None, false), None);

        st.set_initial_schema(Some(schema_a()));
        // Guardrail limit reached -> does not block.
        assert_eq!(st.on_stop_check(None, true), None);
        let outcome = st.finish_turn(None, false, false);
        assert!(matches!(outcome, Some(TurnStructuredOutcome::Invalid(_))));
    }

    /// `turn_end` waits for the transcript: what the next turn submits meanwhile is its own.
    #[test]
    fn a_turn_keeps_its_result_while_the_next_one_runs() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));
        st.on_tool_call(json!({"a": 1}), false);
        assert_eq!(st.on_stop_check(Some("p1"), false), None);
        st.stopped("p1".into());
        // Stopped once more (a hook of the user's made claude go on): it submitted already.
        assert_eq!(st.on_stop_check(Some("p1"), false), None);
        st.stopped("p1".into());

        assert!(st.on_stop_check(Some("p2"), false).is_some());
        st.on_tool_call(json!({"a": 2}), false);
        st.stopped("p2".into());
        for (pid, a) in [("p1", 1), ("p2", 2)] {
            assert_eq!(
                st.finish_turn(Some(pid), false, false),
                Some(TurnStructuredOutcome::Valid(json!({"a": a})))
            );
        }

        // Interrupted after it submitted, and never reported: not the next prompt's.
        st.on_tool_call(json!({"a": 3}), false);
        st.prompt_submitted();
        assert!(st.on_stop_check(Some("p4"), false).is_some());
        st.stopped("p4".into());
        assert!(matches!(
            st.finish_turn(Some("p4"), false, false),
            Some(TurnStructuredOutcome::Invalid(_))
        ));
    }

    #[test]
    fn apply_turn_outcome_omits_structured_output_on_invalid_and_aborted() {
        let mut valid = json!({"type": "turn_end"});
        apply_turn_outcome(
            &mut valid,
            Some(TurnStructuredOutcome::Valid(json!({"a": 1}))),
        );
        assert_eq!(valid["structured_output"], json!({"a": 1}));
        assert!(valid.get("structured_output_error").is_none());

        // Invalid sets only `structured_output_error` and omits `structured_output`.
        let mut invalid = json!({"type": "turn_end"});
        apply_turn_outcome(
            &mut invalid,
            Some(TurnStructuredOutcome::Invalid("bad schema".into())),
        );
        assert!(invalid.get("structured_output").is_none());
        assert_eq!(invalid["structured_output_error"], json!("bad schema"));

        // AbortedOrError omits both fields.
        let mut aborted = json!({"type": "turn_end"});
        apply_turn_outcome(&mut aborted, Some(TurnStructuredOutcome::AbortedOrError));
        assert!(aborted.get("structured_output").is_none());
        assert!(aborted.get("structured_output_error").is_none());

        // None omits both fields.
        let mut inactive = json!({"type": "turn_end"});
        apply_turn_outcome(&mut inactive, None);
        assert!(inactive.get("structured_output").is_none());
        assert!(inactive.get("structured_output_error").is_none());
    }

    #[test]
    fn subagent_tool_use_id_matches_pre_tools_agent_id() {
        use super::super::requests::PreTool;
        use std::collections::VecDeque;

        let mut pre = VecDeque::new();
        pre.push_back(PreTool {
            id: "toolu_main".into(),
            name: STRUCTURED_OUTPUT_MCP_TOOL.into(),
            input: json!({"a": 1}),
            original_input: None,
            agent_id: None,
        });
        pre.push_back(PreTool {
            id: "toolu_sub".into(),
            name: STRUCTURED_OUTPUT_MCP_TOOL.into(),
            input: json!({"a": 2}),
            original_input: None,
            agent_id: Some("agent_1".into()),
        });

        assert!(is_subagent_tool_use(&pre, Some("toolu_sub")));
        assert!(!is_subagent_tool_use(&pre, Some("toolu_main")));
        assert!(!is_subagent_tool_use(&pre, Some("toolu_unknown")));
        assert!(!is_subagent_tool_use(&pre, None));
    }
}
