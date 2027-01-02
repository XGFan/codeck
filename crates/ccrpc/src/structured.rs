//! Structured output JSON Schema compilation and validation.
//!
//! Uses the `jsonschema` crate with external `$ref` retrieval disabled (no network or filesystem
//! I/O during schema compilation or validation; internal JSON Pointer `$ref`s such as
//! `#/$defs/...` remain supported).

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::mcp::{STRUCTURED_OUTPUT_TOOL_NAME, ToolDef};

const MAX_ERROR_ITEMS: usize = 5;

const STRUCTURED_OUTPUT_TOOL_DESCRIPTION: &str = "REQUIRED: You MUST call this tool once to submit your final answer whenever you finish responding. The caller ONLY reads the arguments passed to this tool and ignores plain text responses.";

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

/// A compiled object-root JSON Schema ready for fast, side-effect-free validation.
#[derive(Clone)]
pub struct CompiledSchema {
    raw: Value,
    validator: Arc<jsonschema::Validator>,
}

impl fmt::Debug for CompiledSchema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompiledSchema")
            .field("raw", &self.raw)
            .finish()
    }
}

impl PartialEq for CompiledSchema {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl CompiledSchema {
    /// Validates and compiles an object-root JSON Schema immediately.
    ///
    /// - Rejects non-object root schemas (`type != "object"`), instructing callers to wrap
    ///   non-object payloads in an object schema.
    /// - Rejects external `$ref` URIs (HTTP/HTTPS/file/relative) without performing I/O.
    pub fn compile(schema: Value) -> Result<Self, String> {
        let Some(obj) = schema.as_object() else {
            return Err("output_schema 必须是 JSON 对象".into());
        };
        if obj.get("type").and_then(Value::as_str) != Some("object") {
            return Err(
                "output_schema 根节点必须是 type: \"object\" 的对象 schema；非对象结果请包成对象（例如 {\"type\":\"object\",\"properties\":{\"value\":...},\"required\":[\"value\"]}）"
                    .into(),
            );
        }
        let validator = jsonschema::options()
            .with_retriever(RejectExternalRefs)
            .build(&schema)
            .map_err(|e| format!("output_schema 不是合法的 JSON Schema：{e}"))?;
        Ok(Self {
            raw: schema,
            validator: Arc::new(validator),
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
        ToolDef {
            name: STRUCTURED_OUTPUT_TOOL_NAME.to_string(),
            description: Some(STRUCTURED_OUTPUT_TOOL_DESCRIPTION.to_string()),
            input_schema: self.raw.clone(),
            annotations: Some(json!({ "readOnlyHint": true })),
        }
    }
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

        let tool = schema.mcp_tool_def();
        assert_eq!(tool.name, STRUCTURED_OUTPUT_TOOL_NAME);
        assert_eq!(tool.annotations, Some(json!({"readOnlyHint": true})));
        assert_eq!(
            tool.to_mcp_json()["annotations"],
            json!({"readOnlyHint": true})
        );
        let desc = tool.description.as_deref().unwrap_or_default();
        assert!(desc.contains("MUST call"), "unexpected description: {desc}");
    }

    #[test]
    fn rejects_non_object_root_schemas_with_wrapping_guidance() {
        for bad in [
            json!({"type": "array", "items": {"type": "string"}}),
            json!({"type": "string"}),
            json!({"type": "integer"}),
            json!({"type": "boolean"}),
            json!({"type": "null"}),
            json!({"$ref": "#/$defs/Item", "$defs": {"Item": {"type": "object"}}}),
            json!({}),
            json!({"properties": {"a": {"type": "string"}}}),
        ] {
            let err = CompiledSchema::compile(bad.clone()).unwrap_err();
            assert!(
                err.contains("object") && err.contains("包成对象"),
                "expected object-root error for {bad}, got: {err}"
            );
        }
    }

    #[test]
    fn rejects_invalid_json_schemas_immediately() {
        for bad in [
            json!("not-an-object"),
            json!([1, 2, 3]),
            json!(true),
            json!({"type": "not-a-valid-type"}),
            json!({"type": "object", "minimum": "not-a-number"}),
            json!({"type": "object", "required": 123}),
            json!({"type": "object", "properties": "not-an-object"}),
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
