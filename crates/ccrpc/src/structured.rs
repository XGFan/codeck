//! Structured output JSON Schema compilation, validation, and extraction.
//!
//! Uses the `jsonschema` crate with external `$ref` retrieval disabled (no network or filesystem
//! I/O during schema compilation or validation; internal JSON Pointer `$ref`s such as
//! `#/$defs/...` remain supported).

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::mcp::{STRUCTURED_OUTPUT_TOOL_NAME, ToolDef};

const MAX_ERROR_ITEMS: usize = 5;

/// Custom `jsonschema::Retrieve` implementation that unconditionally refuses external `$ref`
/// resolution so untrusted schemas can never trigger filesystem or network I/O.
struct RejectExternalRefs;

impl jsonschema::Retrieve for RejectExternalRefs {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        Err(format!("外部 $ref 已被禁用：{uri}").into())
    }
}

/// A compiled JSON Schema ready for fast, side-effect-free validation.
#[derive(Clone)]
pub struct CompiledSchema {
    raw: Value,
    validator: Arc<jsonschema::Validator>,
    /// True when the root schema is not an object schema (`type == "object"`), so the MCP tool
    /// wraps the payload in `{"value": <schema>}`.
    wrapped: bool,
}

impl fmt::Debug for CompiledSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledSchema")
            .field("raw", &self.raw)
            .field("wrapped", &self.wrapped)
            .finish()
    }
}

impl PartialEq for CompiledSchema {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl CompiledSchema {
    /// Validates and compiles a JSON Schema object immediately.
    ///
    /// External `$ref` URIs (HTTP/HTTPS/file/relative) are rejected without performing I/O.
    pub fn compile(schema: Value) -> Result<Self, String> {
        let Some(obj) = schema.as_object() else {
            return Err("output_schema 必须是 JSON 对象".into());
        };
        let validator = jsonschema::options()
            .with_retriever(RejectExternalRefs)
            .build(&schema)
            .map_err(|e| format!("output_schema 不是合法的 JSON Schema：{e}"))?;
        let wrapped = obj.get("type").and_then(Value::as_str) != Some("object");
        Ok(Self {
            raw: schema,
            validator: Arc::new(validator),
            wrapped,
        })
    }

    /// Parses an inline JSON object or `@path/to/file.json` CLI argument and compiles it.
    pub fn parse_arg(flag: &str, raw: &str) -> Result<Self, String> {
        let text = if let Some(path) = raw.strip_prefix('@') {
            std::fs::read_to_string(Path::new(path))
                .map_err(|e| format!("{flag} 读不了文件 {path}：{e}"))?
        } else {
            raw.to_string()
        };
        let val: Value =
            serde_json::from_str(&text).map_err(|e| format!("{flag} 不是合法的 JSON：{e}"))?;
        Self::compile(val).map_err(|e| format!("{flag}：{e}"))
    }

    /// Returns the original raw JSON Schema value.
    pub fn raw(&self) -> &Value {
        &self.raw
    }

    /// Whether the MCP tool wraps non-object schemas inside `{"value": ...}`.
    pub fn is_wrapped(&self) -> bool {
        self.wrapped
    }

    /// Validates `instance` against the compiled JSON Schema.
    pub fn validate(&self, instance: &Value) -> Result<(), String> {
        let mut errors = Vec::new();
        for err in self.validator.iter_errors(instance) {
            if errors.len() >= MAX_ERROR_ITEMS {
                errors.push("…".to_string());
                break;
            }
            let path = err.instance_path().to_string();
            if path.is_empty() {
                errors.push(err.to_string());
            } else {
                errors.push(format!("{path}: {err}"));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    /// Builds the reserved internal MCP [`ToolDef`] exposed to Claude Code for this schema.
    pub fn mcp_tool_def(&self) -> ToolDef {
        let input_schema = if !self.wrapped {
            self.raw.clone()
        } else {
            // MCP requires tool inputSchema to be a JSON object schema.
            let mut props = Map::new();
            props.insert("value".into(), self.raw.clone());
            let mut wrapper = Map::new();
            wrapper.insert("type".into(), Value::String("object".into()));
            wrapper.insert("properties".into(), Value::Object(props));
            wrapper.insert(
                "required".into(),
                Value::Array(vec![Value::String("value".into())]),
            );
            wrapper.insert("additionalProperties".into(), Value::Bool(false));
            Value::Object(wrapper)
        };
        let description = if self.wrapped {
            "Submit the final structured output inside the `value` field matching the required JSON Schema."
        } else {
            "Submit the final structured output matching the required JSON Schema."
        };
        ToolDef {
            name: STRUCTURED_OUTPUT_TOOL_NAME.to_string(),
            description: Some(description.to_string()),
            input_schema,
        }
    }

    /// Unwraps arguments received from the internal `structured_output` MCP tool call.
    pub fn unwrap_tool_arguments(&self, args: Value) -> Result<Value, String> {
        if !self.wrapped {
            return Ok(args);
        }
        let Some(mut obj) = args.as_object().cloned() else {
            return Err("structured_output 参数必须是 JSON 对象".into());
        };
        let Some(val) = obj.remove("value") else {
            return Err("structured_output 缺少 value 字段".into());
        };
        if !obj.is_empty() {
            return Err("structured_output 只允许包含 value 字段".into());
        }
        Ok(val)
    }
}

/// Fallback JSON extraction from an assistant's final text reply when the internal MCP tool was
/// not invoked (e.g. session without MCP bridge, or model replied directly with JSON).
///
/// Accepts either a raw JSON document or the last valid JSON fenced code block (```` ```json ````
/// or ```` ``` ````).
pub fn extract_json_from_text(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
        return Some(val);
    }
    // Extract fenced code blocks (preferring the last valid JSON block).
    let mut best: Option<Value> = None;
    let mut in_fence = false;
    let mut buf = String::new();
    for line in trimmed.lines() {
        let stripped = line.trim_start();
        if stripped.starts_with("```") {
            if in_fence {
                if let Ok(val) = serde_json::from_str::<Value>(buf.trim()) {
                    best = Some(val);
                }
                buf.clear();
                in_fence = false;
            } else {
                buf.clear();
                in_fence = true;
            }
        } else if in_fence {
            buf.push_str(line);
            buf.push('\n');
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn compiles_and_validates_object_schema_and_internal_refs() {
        let schema = CompiledSchema::compile(json!({
            "type": "object",
            "properties": {
                "answer": { "type": "integer", "minimum": 1 },
                "item": { "$ref": "#/$defs/Item" }
            },
            "required": ["answer"],
            "additionalProperties": false,
            "$defs": {
                "Item": {
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }
            }
        }))
        .unwrap();

        assert!(!schema.is_wrapped());
        assert!(schema.validate(&json!({"answer": 42})).is_ok());
        assert!(
            schema
                .validate(&json!({"answer": 1, "item": {"name": "ok"}}))
                .is_ok()
        );
        assert!(schema.validate(&json!({"answer": 0})).is_err());
        assert!(schema.validate(&json!({"answer": "42"})).is_err());
        assert!(
            schema
                .validate(&json!({"answer": 1, "extra": true}))
                .is_err()
        );
        assert!(
            schema
                .validate(&json!({"answer": 1, "item": {"name": 99}}))
                .is_err()
        );
    }

    #[test]
    fn rejects_invalid_json_schemas_immediately() {
        for bad in [
            json!("not-an-object"),
            json!([1, 2, 3]),
            json!(true),
            json!({"type": "not-a-valid-type"}),
            json!({"minimum": "not-a-number"}),
            json!({"required": 123}),
            json!({"properties": "not-an-object"}),
        ] {
            assert!(
                CompiledSchema::compile(bad.clone()).is_err(),
                "expected invalid schema to fail: {bad}"
            );
        }
    }

    #[test]
    fn blocks_external_file_and_network_refs_without_io() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.json");
        std::fs::write(&secret, r#"{"type": "string"}"#).unwrap();

        let file_ref = format!("file://{}", secret.display());
        let file_err = CompiledSchema::compile(json!({
            "type": "object",
            "properties": {
                "x": { "$ref": file_ref }
            }
        }))
        .unwrap_err();
        assert!(
            file_err.contains("外部 $ref 已被禁用") || file_err.contains("JSON Schema"),
            "unexpected error: {file_err}"
        );

        let http_err = CompiledSchema::compile(json!({
            "type": "object",
            "properties": {
                "x": { "$ref": "https://example.invalid/schema.json" }
            }
        }))
        .unwrap_err();
        assert!(
            http_err.contains("外部 $ref 已被禁用") || http_err.contains("JSON Schema"),
            "unexpected error: {http_err}"
        );
    }

    #[test]
    fn wraps_non_object_root_schema_for_mcp_tool() {
        let schema = CompiledSchema::compile(json!({
            "type": "array",
            "items": { "type": "string" },
            "minItems": 1
        }))
        .unwrap();
        assert!(schema.is_wrapped());
        let tool = schema.mcp_tool_def();
        assert_eq!(tool.name, STRUCTURED_OUTPUT_TOOL_NAME);
        assert_eq!(tool.input_schema["type"], "object");
        assert_eq!(tool.input_schema["required"], json!(["value"]));

        let unwrapped = schema
            .unwrap_tool_arguments(json!({"value": ["a", "b"]}))
            .unwrap();
        assert!(schema.validate(&unwrapped).is_ok());
        assert!(schema.unwrap_tool_arguments(json!({"other": 1})).is_err());
        assert!(
            schema
                .unwrap_tool_arguments(json!({"value": ["a"], "extra": 1}))
                .is_err()
        );
    }

    #[test]
    fn extracts_json_from_raw_and_fenced_text() {
        assert_eq!(
            extract_json_from_text(r#"{"ok": true}"#),
            Some(json!({"ok": true}))
        );
        assert_eq!(
            extract_json_from_text("Here is the result:\n```json\n{\"n\": 7}\n```\nDone."),
            Some(json!({"n": 7}))
        );
        assert_eq!(extract_json_from_text("plain text without json"), None);
    }

    #[test]
    fn parses_schema_from_at_file() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("schema.json");
        std::fs::write(
            &file,
            r#"{"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"]}"#,
        )
        .unwrap();
        let arg = format!("@{}", file.display());
        let compiled = CompiledSchema::parse_arg("--output-schema", &arg).unwrap();
        assert!(compiled.validate(&json!({"ok": true})).is_ok());
        assert!(compiled.validate(&json!({})).is_err());
    }
}
