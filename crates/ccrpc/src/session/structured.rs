//! Structured output lifecycle in [`Engine`]: session/per-turn JSON Schema state, internal
//! `structured_output` MCP tool call validation & self-correction, safe `not_idle` transitions,
//! and `turn_end` result attachment.

use serde_json::{Value, json};

use crate::mcp::{ToolDef, text_content};
use crate::rpc::{PromptOutputSchema, SchemaUpdate};
use crate::structured::{CompiledSchema, extract_json_from_text};

use super::{CmdResult, Engine};

/// Result attached to `turn_end` when a structured output schema was active for that turn.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum TurnStructuredOutcome {
    Valid(Value),
    Invalid(String),
    AbortedOrError,
}

/// Per-turn schema state, distinguishing idle from an active turn with structured output disabled.
#[derive(Default)]
enum TurnSchema {
    /// No turn is currently running.
    #[default]
    Idle,
    /// A turn is running with structured output disabled (no session schema at turn start, or
    /// explicitly disabled via `prompt.output_schema: null`).
    Disabled,
    /// A turn is running with this compiled schema frozen for its duration.
    Active(CompiledSchema),
}

/// Pure state machine for structured output across turns (unit-tested without IO).
#[derive(Default)]
pub(super) struct StructuredOutputState {
    /// Session-wide default schema (`--output-schema` / `set_output_schema`).
    session_schema: Option<CompiledSchema>,
    /// Schema frozen for the currently running turn (per-prompt override, disabled, or inherited).
    turn_schema: TurnSchema,
    /// Validated output captured via the internal `structured_output` tool during the current turn.
    turn_output: Option<Value>,
    /// Validated output from the most recently completed turn (never cleared by rejected prompts).
    last_output: Option<Value>,
}

impl StructuredOutputState {
    pub(super) fn set_initial_schema(&mut self, schema: Option<CompiledSchema>) {
        self.session_schema = schema;
    }

    pub(super) fn active_schema(&self) -> Option<&CompiledSchema> {
        match &self.turn_schema {
            TurnSchema::Idle => self.session_schema.as_ref(),
            TurnSchema::Disabled => None,
            TurnSchema::Active(schema) => Some(schema),
        }
    }

    pub(super) fn set_session_schema(&mut self, schema: Option<CompiledSchema>) {
        self.session_schema = schema;
    }

    /// Starts a structured-output turn (called ONLY after all pre-send checks such as `not_idle`,
    /// `guardrail_reached`, and `has_draft` have passed).
    pub(super) fn begin_turn(&mut self, override_schema: &PromptOutputSchema) -> Option<ToolDef> {
        self.turn_schema = match override_schema {
            PromptOutputSchema::Inherit => match &self.session_schema {
                Some(schema) => TurnSchema::Active(schema.clone()),
                None => TurnSchema::Disabled,
            },
            PromptOutputSchema::Disable => TurnSchema::Disabled,
            PromptOutputSchema::Set(schema) => TurnSchema::Active(schema.clone()),
        };
        self.turn_output = None;
        match &self.turn_schema {
            TurnSchema::Active(schema) => Some(schema.mcp_tool_def()),
            TurnSchema::Idle | TurnSchema::Disabled => None,
        }
    }

    /// Ensures a turn opened without going through `prompt` (e.g. launch prompt or TUI-typed
    /// prompt) freezes `session_schema` for its duration.
    pub(super) fn ensure_turn_started(&mut self) {
        if matches!(self.turn_schema, TurnSchema::Idle) {
            self.turn_schema = match &self.session_schema {
                Some(schema) => TurnSchema::Active(schema.clone()),
                None => TurnSchema::Disabled,
            };
            self.turn_output = None;
        }
    }

    /// Rolls back a pending per-prompt turn when submission fails (`hook_blocked`, `timeout`) or
    /// does not start a normal turn (`delivered_as == "command"` / `"queued"`).
    pub(super) fn rollback_turn(&mut self) -> Option<ToolDef> {
        self.turn_schema = TurnSchema::Idle;
        self.turn_output = None;
        self.session_schema
            .as_ref()
            .map(CompiledSchema::mcp_tool_def)
    }

    /// Handles an internal `structured_output` MCP tool call: unwraps and validates against the
    /// active compiled schema. On success, records `turn_output`; on failure, returns a concise
    /// error message so Claude can self-correct within the turn.
    pub(super) fn on_tool_call(&mut self, arguments: Value) -> Result<String, String> {
        let Some(schema) = self.active_schema().cloned() else {
            return Err("当前没有启用结构化输出 schema".into());
        };
        let value = schema.unwrap_tool_arguments(arguments)?;
        schema.validate(&value)?;
        self.turn_output = Some(value);
        Ok("Structured output accepted.".into())
    }

    /// Finalizes the turn on `turn_end`, returning the outcome to attach (if a schema was active)
    /// and the internal tool definition to sync back onto the MCP bridge for subsequent turns.
    pub(super) fn finish_turn(
        &mut self,
        last_text: Option<&str>,
        aborted: bool,
        has_error: bool,
    ) -> (Option<TurnStructuredOutcome>, Option<ToolDef>) {
        let turn_schema = std::mem::take(&mut self.turn_schema);
        let captured = self.turn_output.take();
        let next_tool = self
            .session_schema
            .as_ref()
            .map(CompiledSchema::mcp_tool_def);

        let TurnSchema::Active(schema) = turn_schema else {
            return (None, next_tool);
        };

        if let Some(val) = captured {
            self.last_output = Some(val.clone());
            return (Some(TurnStructuredOutcome::Valid(val)), next_tool);
        }

        if aborted || has_error {
            self.last_output = None;
            return (Some(TurnStructuredOutcome::AbortedOrError), next_tool);
        }

        match last_text.and_then(extract_json_from_text) {
            Some(val) => match schema.validate(&val) {
                Ok(()) => {
                    self.last_output = Some(val.clone());
                    (Some(TurnStructuredOutcome::Valid(val)), next_tool)
                }
                Err(e) => {
                    self.last_output = None;
                    (
                        Some(TurnStructuredOutcome::Invalid(format!(
                            "输出不符合 JSON Schema：{e}"
                        ))),
                        next_tool,
                    )
                }
            },
            None => {
                self.last_output = None;
                (
                    Some(TurnStructuredOutcome::Invalid(
                        "模型未提交 structured_output 且最终回复中不含合法 JSON".into(),
                    )),
                    next_tool,
                )
            }
        }
    }

    /// Resets per-turn and last output state on `session_changed` (`/clear`), keeping
    /// `session_schema`.
    pub(super) fn on_session_changed(&mut self) -> Option<ToolDef> {
        self.turn_schema = TurnSchema::Idle;
        self.turn_output = None;
        self.last_output = None;
        self.session_schema
            .as_ref()
            .map(CompiledSchema::mcp_tool_def)
    }

    pub(super) fn status_json(&self, bridge_enabled: bool) -> Value {
        json!({
            "schema": self.session_schema.as_ref().map(CompiledSchema::raw),
            "active_schema": self.active_schema().map(CompiledSchema::raw),
            "last_output": self.last_output,
            "bridge_enabled": bridge_enabled,
        })
    }
}

impl Engine {
    /// Sets the initial session-wide output schema from `ccrpc new --output-schema`.
    pub fn set_initial_output_schema(&mut self, schema: Option<CompiledSchema>) {
        self.structured.set_initial_schema(schema);
    }

    /// `set_output_schema`: queries (`Query`), clears (`Clear`), or sets (`Set`) the session-wide
    /// default structured output schema. If a turn is currently running, the in-flight turn's
    /// active schema is preserved untouched until `turn_end`.
    pub(super) fn set_output_schema(&mut self, update: &SchemaUpdate) -> CmdResult {
        match update {
            SchemaUpdate::Query => {}
            SchemaUpdate::Clear => {
                self.structured.set_session_schema(None);
                if !self.turns.active() {
                    self.sync_structured_tool(None)?;
                }
            }
            SchemaUpdate::Set(schema) => {
                if !self.turns.active() {
                    self.sync_structured_tool(Some(schema.mcp_tool_def()))?;
                }
                self.structured.set_session_schema(Some(schema.clone()));
            }
        }
        Ok(self.structured.status_json(self.mcp_bridge.is_some()))
    }

    /// Syncs the reserved internal `structured_output` tool onto the MCP bridge (if enabled).
    pub(super) fn sync_structured_tool(
        &self,
        tool: Option<ToolDef>,
    ) -> std::result::Result<(), super::CmdErr> {
        if let Some(bridge) = &self.mcp_bridge {
            bridge
                .set_internal_tool(tool)
                .map_err(|msg| ("bad_request", msg))?;
        }
        Ok(())
    }

    /// Begins a structured-output turn right before pasting/submitting a validated prompt.
    pub(super) fn begin_structured_turn(
        &mut self,
        override_schema: &PromptOutputSchema,
    ) -> std::result::Result<(), super::CmdErr> {
        let next_tool = match override_schema {
            PromptOutputSchema::Inherit => self
                .structured
                .session_schema
                .as_ref()
                .map(CompiledSchema::mcp_tool_def),
            PromptOutputSchema::Disable => None,
            PromptOutputSchema::Set(schema) => Some(schema.mcp_tool_def()),
        };
        // Validate/sync bridge tool size before mutating turn state.
        self.sync_structured_tool(next_tool)?;
        self.structured.begin_turn(override_schema);
        Ok(())
    }

    /// Rolls back a structured-output turn if prompt submission failed or did not start a turn.
    pub(super) fn rollback_structured_turn(&mut self) {
        let restored_tool = self.structured.rollback_turn();
        let _ = self.sync_structured_tool(restored_tool);
    }

    /// Handles an incoming `structured_output` MCP tool call internally without emitting
    /// `tool_call_request` to the RPC caller.
    pub(super) fn handle_structured_output_tool_call(
        &mut self,
        client_id: u64,
        call_id: String,
        arguments: Value,
    ) {
        let (msg, is_error) = match self.structured.on_tool_call(arguments) {
            Ok(ok_msg) => {
                crate::clog!("structured_output accepted (client={client_id} call={call_id})");
                (ok_msg, false)
            }
            Err(err_msg) => {
                crate::clog!(
                    "structured_output validation failed (client={client_id} call={call_id}): {err_msg}"
                );
                (err_msg, true)
            }
        };
        if let Some(bridge) = &self.mcp_bridge {
            let _ = bridge.send_result(client_id, call_id, vec![text_content(&msg)], is_error);
        }
    }

    /// Finalizes structured output at `turn_end` and attaches optional `structured_output` /
    /// `structured_output_error` fields onto the `turn_end` JSON event.
    pub(super) fn finish_structured_turn(&mut self, turn_end: &mut Value) {
        let last_text = turn_end["last_text"].as_str();
        let aborted = turn_end["aborted"] == Value::Bool(true);
        let has_error = !turn_end["error"].is_null();
        let (outcome, next_tool) = self.structured.finish_turn(last_text, aborted, has_error);
        apply_turn_outcome(turn_end, outcome);
        let _ = self.sync_structured_tool(next_tool);
    }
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

    fn schema_b() -> CompiledSchema {
        CompiledSchema::compile(json!({
            "type": "object",
            "properties": { "b": { "type": "string" } },
            "required": ["b"],
            "additionalProperties": false
        }))
        .unwrap()
    }

    #[test]
    fn tool_call_validation_allows_self_correction_within_turn() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));
        st.begin_turn(&PromptOutputSchema::Inherit);

        // Invalid payload -> error returned to Claude, nothing captured yet.
        let err = st.on_tool_call(json!({"a": "wrong-type"})).unwrap_err();
        assert!(!err.is_empty());

        // Self-corrected payload -> accepted and attached on turn_end.
        let ok = st.on_tool_call(json!({"a": 42})).unwrap();
        assert!(ok.contains("accepted"));

        let (outcome, _) = st.finish_turn(Some("done"), false, false);
        assert_eq!(
            outcome,
            Some(TurnStructuredOutcome::Valid(json!({"a": 42})))
        );
        assert_eq!(st.status_json(true)["last_output"], json!({"a": 42}));
    }

    #[test]
    fn set_session_schema_mid_turn_does_not_corrupt_inflight_turn() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));
        st.begin_turn(&PromptOutputSchema::Inherit);

        // Changing session schema mid-turn must NOT change active_schema for the in-flight turn.
        st.set_session_schema(Some(schema_b()));
        assert_eq!(st.active_schema(), Some(&schema_a()));

        // In-flight turn still validates against schema_a!
        assert!(st.on_tool_call(json!({"b": "nope"})).is_err());
        assert!(st.on_tool_call(json!({"a": 7})).is_ok());

        let (outcome, next_tool) = st.finish_turn(None, false, false);
        assert_eq!(outcome, Some(TurnStructuredOutcome::Valid(json!({"a": 7}))));
        // After turn_end, next_tool switches to schema_b for future turns.
        assert_eq!(
            next_tool.unwrap().input_schema,
            schema_b().mcp_tool_def().input_schema
        );
        assert_eq!(st.active_schema(), Some(&schema_b()));
    }

    #[test]
    fn fallback_text_extraction_validates_or_reports_error() {
        let mut st = StructuredOutputState::default();
        st.begin_turn(&PromptOutputSchema::Set(schema_a()));
        let (outcome, _) = st.finish_turn(Some("```json\n{\"a\": 9}\n```"), false, false);
        assert_eq!(outcome, Some(TurnStructuredOutcome::Valid(json!({"a": 9}))));

        // Invalid JSON text -> Invalid outcome with clear error.
        st.begin_turn(&PromptOutputSchema::Set(schema_a()));
        let (outcome, _) = st.finish_turn(Some("{\"a\": \"bad\"}"), false, false);
        assert!(matches!(outcome, Some(TurnStructuredOutcome::Invalid(_))));
        assert_eq!(st.status_json(false)["last_output"], Value::Null);

        // Aborted turn -> AbortedOrError (not Invalid).
        st.begin_turn(&PromptOutputSchema::Set(schema_a()));
        let (outcome, _) = st.finish_turn(Some("partial"), true, false);
        assert_eq!(outcome, Some(TurnStructuredOutcome::AbortedOrError));
    }

    #[test]
    fn rollback_restores_session_schema_and_preserves_last_output() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));
        st.begin_turn(&PromptOutputSchema::Inherit);
        st.on_tool_call(json!({"a": 1})).unwrap();
        st.finish_turn(None, false, false);
        assert_eq!(st.status_json(true)["last_output"], json!({"a": 1}));

        // Start a per-prompt override turn, then roll back (e.g. hook_blocked or queued).
        st.begin_turn(&PromptOutputSchema::Set(schema_b()));
        assert_eq!(st.active_schema(), Some(&schema_b()));
        let restored = st.rollback_turn();
        assert_eq!(
            restored.unwrap().input_schema,
            schema_a().mcp_tool_def().input_schema
        );
        assert_eq!(st.active_schema(), Some(&schema_a()));
        assert_eq!(st.status_json(true)["last_output"], json!({"a": 1}));
    }

    #[test]
    fn prompt_disable_overrides_session_schema_for_single_turn_and_restores() {
        let mut st = StructuredOutputState::default();
        st.set_initial_schema(Some(schema_a()));
        st.begin_turn(&PromptOutputSchema::Inherit);
        st.on_tool_call(json!({"a": 3})).unwrap();
        st.finish_turn(None, false, false);
        assert_eq!(st.status_json(true)["last_output"], json!({"a": 3}));

        // `output_schema: null` disables structured output for this turn only.
        let tool = st.begin_turn(&PromptOutputSchema::Disable);
        assert!(tool.is_none());
        assert_eq!(st.active_schema(), None);
        assert_eq!(st.status_json(true)["active_schema"], Value::Null);
        assert_eq!(st.status_json(true)["schema"], *schema_a().raw());

        // TurnOut::Opened (`ensure_turn_started`) must NOT re-enable session_schema for this turn.
        st.ensure_turn_started();
        assert_eq!(st.active_schema(), None);
        assert!(st.on_tool_call(json!({"a": 4})).is_err());

        // Finishing the disabled turn emits no structured outcome and restores session_schema's tool.
        let (outcome, next_tool) = st.finish_turn(Some("plain reply"), false, false);
        assert_eq!(outcome, None);
        assert_eq!(
            next_tool.unwrap().input_schema,
            schema_a().mcp_tool_def().input_schema
        );
        assert_eq!(st.active_schema(), Some(&schema_a()));
        assert_eq!(st.status_json(true)["last_output"], json!({"a": 3}));

        // Rollback after Disable also restores session_schema's tool.
        assert!(st.begin_turn(&PromptOutputSchema::Disable).is_none());
        assert_eq!(st.active_schema(), None);
        let restored = st.rollback_turn();
        assert_eq!(
            restored.unwrap().input_schema,
            schema_a().mcp_tool_def().input_schema
        );
        assert_eq!(st.active_schema(), Some(&schema_a()));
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

        // Legitimate `null` value from `{"type": "null"}` is preserved on Valid.
        let mut valid_null = json!({"type": "turn_end"});
        apply_turn_outcome(
            &mut valid_null,
            Some(TurnStructuredOutcome::Valid(Value::Null)),
        );
        assert_eq!(valid_null.get("structured_output"), Some(&Value::Null));
        assert!(valid_null.get("structured_output_error").is_none());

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
}
