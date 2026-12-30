//! Pure-Rust JSON Schema validation and structured output helpers (ADR-0007).
//!
//! Validates model-produced structured output against a caller-provided JSON Schema without
//! relying on `claude -p`. Used both by the internal `StructuredOutput` MCP tool (so Claude can
//! self-correct on validation errors within the same turn) and as a fallback extractor on the
//! final assistant text block.

use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::mcp::ToolDef;

/// Name of the internal MCP tool registered when `--json-schema` or `prompt.output_schema` is set.
pub const STRUCTURED_OUTPUT_TOOL: &str = "StructuredOutput";

/// Parses a `--json-schema` CLI argument: either an inline JSON object or `@path/to/schema.json`.
pub fn parse_schema_arg(raw: &str) -> Result<Value> {
    let text = if let Some(path) = raw.strip_prefix('@') {
        std::fs::read_to_string(Path::new(path))
            .with_context(|| format!("--json-schema 读不了文件 {path}"))?
    } else {
        raw.to_string()
    };
    let val: Value = serde_json::from_str(&text).context("--json-schema 不是合法的 JSON")?;
    if !val.is_object() {
        bail!("--json-schema 必须是 JSON 对象");
    }
    Ok(val)
}

/// Builds the internal `StructuredOutput` MCP tool definition for a given JSON Schema.
pub fn structured_output_tool_def(schema: Value) -> ToolDef {
    ToolDef {
        name: STRUCTURED_OUTPUT_TOOL.to_string(),
        description: "Submit the final structured JSON response matching the required schema. Call this tool once you have the final answer.".to_string(),
        input_schema: schema,
    }
}

/// Builds the system-prompt instruction nudging Claude to submit structured output via the
/// `StructuredOutput` MCP tool.
pub fn structured_output_instruction(schema: &Value) -> String {
    format!(
        "When you are ready to provide your final answer, you MUST call the `mcp__ccrpc__{STRUCTURED_OUTPUT_TOOL}` tool with arguments strictly matching this JSON Schema: {schema}"
    )
}

/// Attempts to extract a JSON value from raw assistant text (either the whole text or a fenced
/// ```json ... ``` / ``` ... ``` code block).
pub fn extract_json_from_text(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
        return Some(v);
    }
    // Try fenced code blocks, preferring the last valid JSON block.
    let mut best: Option<Value> = None;
    let mut rest = trimmed;
    while let Some(start) = rest.find("```") {
        let after = &rest[start + 3..];
        let body_start = after.find('\n').map(|i| i + 1).unwrap_or(0);
        let body = &after[body_start..];
        let Some(end) = body.find("```") else {
            break;
        };
        let candidate = body[..end].trim();
        if let Ok(v) = serde_json::from_str::<Value>(candidate) {
            best = Some(v);
        }
        rest = &body[end + 3..];
    }
    best
}

/// Validates `instance` against `schema` (supporting standard JSON Schema Draft-07 / 2020-12
/// keywords). Returns `Ok(())` on match or `Err(description)` with a JSON-pointer-like path.
pub fn validate(schema: &Value, instance: &Value) -> std::result::Result<(), String> {
    validate_at(schema, schema, instance, "$", 0)
}

const MAX_DEPTH: usize = 64;

fn validate_at(
    root: &Value,
    schema: &Value,
    instance: &Value,
    path: &str,
    depth: usize,
) -> std::result::Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("{path}: schema recursion limit exceeded"));
    }
    match schema {
        Value::Bool(true) => return Ok(()),
        Value::Bool(false) => return Err(format!("{path}: value disallowed by false schema")),
        Value::Object(obj) => validate_obj(root, obj, instance, path, depth),
        _ => Err(format!(
            "{path}: invalid schema (expected object or boolean)"
        )),
    }
}

fn resolve_ref<'a>(root: &'a Value, ref_str: &str) -> Option<&'a Value> {
    let ptr = ref_str.strip_prefix("#/")?;
    let mut cur = root;
    for seg in ptr.split('/') {
        let key = seg.replace("~1", "/").replace("~0", "~");
        cur = cur.get(&key)?;
    }
    Some(cur)
}

fn type_matches(expected: &str, v: &Value) -> bool {
    match expected {
        "null" => v.is_null(),
        "boolean" => v.is_boolean(),
        "integer" => match v {
            Value::Number(n) => {
                n.is_i64()
                    || n.is_u64()
                    || n.as_f64()
                        .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
            }
            _ => false,
        },
        "number" => v.is_number(),
        "string" => v.is_string(),
        "array" => v.is_array(),
        "object" => v.is_object(),
        _ => true,
    }
}

fn validate_obj(
    root: &Value,
    obj: &Map<String, Value>,
    instance: &Value,
    path: &str,
    depth: usize,
) -> std::result::Result<(), String> {
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        let target = resolve_ref(root, ref_str)
            .ok_or_else(|| format!("{path}: unresolved $ref {ref_str}"))?;
        validate_at(root, target, instance, path, depth + 1)?;
    }

    if let Some(c) = obj.get("const")
        && instance != c
    {
        return Err(format!("{path}: expected constant {c}, got {instance}"));
    }

    if let Some(Value::Array(variants)) = obj.get("enum")
        && !variants.iter().any(|v| v == instance)
    {
        return Err(format!("{path}: value {instance} is not in enum"));
    }

    if let Some(t) = obj.get("type") {
        let ok = match t {
            Value::String(s) => type_matches(s, instance),
            Value::Array(arr) => arr
                .iter()
                .filter_map(Value::as_str)
                .any(|s| type_matches(s, instance)),
            _ => true,
        };
        if !ok {
            return Err(format!("{path}: expected type {t}, got {instance}"));
        }
    }

    if let Some(Value::Array(all)) = obj.get("allOf") {
        for sub in all {
            validate_at(root, sub, instance, path, depth + 1)?;
        }
    }
    if let Some(Value::Array(any)) = obj.get("anyOf")
        && !any
            .iter()
            .any(|sub| validate_at(root, sub, instance, path, depth + 1).is_ok())
    {
        return Err(format!("{path}: value did not match anyOf schemas"));
    }
    if let Some(Value::Array(one)) = obj.get("oneOf") {
        let matches = one
            .iter()
            .filter(|sub| validate_at(root, sub, instance, path, depth + 1).is_ok())
            .count();
        if matches != 1 {
            return Err(format!(
                "{path}: expected exactly 1 oneOf match, got {matches}"
            ));
        }
    }
    if let Some(not_schema) = obj.get("not")
        && validate_at(root, not_schema, instance, path, depth + 1).is_ok()
    {
        return Err(format!("{path}: value matched forbidden 'not' schema"));
    }

    if let Some(s) = instance.as_str() {
        let len = s.chars().count();
        if let Some(min) = obj.get("minLength").and_then(Value::as_u64)
            && (len as u64) < min
        {
            return Err(format!("{path}: string length {len} < minLength {min}"));
        }
        if let Some(max) = obj.get("maxLength").and_then(Value::as_u64)
            && (len as u64) > max
        {
            return Err(format!("{path}: string length {len} > maxLength {max}"));
        }
    }

    if let Some(n) = instance.as_f64() {
        if let Some(min) = obj.get("minimum").and_then(Value::as_f64)
            && n < min
        {
            return Err(format!("{path}: {n} < minimum {min}"));
        }
        if let Some(max) = obj.get("maximum").and_then(Value::as_f64)
            && n > max
        {
            return Err(format!("{path}: {n} > maximum {max}"));
        }
        if let Some(emin) = obj.get("exclusiveMinimum").and_then(Value::as_f64)
            && n <= emin
        {
            return Err(format!("{path}: {n} <= exclusiveMinimum {emin}"));
        }
        if let Some(emax) = obj.get("exclusiveMaximum").and_then(Value::as_f64)
            && n >= emax
        {
            return Err(format!("{path}: {n} >= exclusiveMaximum {emax}"));
        }
    }

    if let Some(arr) = instance.as_array() {
        if let Some(min) = obj.get("minItems").and_then(Value::as_u64)
            && (arr.len() as u64) < min
        {
            return Err(format!(
                "{path}: array length {} < minItems {min}",
                arr.len()
            ));
        }
        if let Some(max) = obj.get("maxItems").and_then(Value::as_u64)
            && (arr.len() as u64) > max
        {
            return Err(format!(
                "{path}: array length {} > maxItems {max}",
                arr.len()
            ));
        }
        if let Some(items_schema) = obj.get("items")
            && (items_schema.is_object() || items_schema.is_boolean())
        {
            for (i, item) in arr.iter().enumerate() {
                validate_at(root, items_schema, item, &format!("{path}[{i}]"), depth + 1)?;
            }
        }
    }

    if let Some(map) = instance.as_object() {
        if let Some(min) = obj.get("minProperties").and_then(Value::as_u64)
            && (map.len() as u64) < min
        {
            return Err(format!(
                "{path}: object has {} properties < minProperties {min}",
                map.len()
            ));
        }
        if let Some(max) = obj.get("maxProperties").and_then(Value::as_u64)
            && (map.len() as u64) > max
        {
            return Err(format!(
                "{path}: object has {} properties > maxProperties {max}",
                map.len()
            ));
        }
        if let Some(Value::Array(req)) = obj.get("required") {
            for r in req.iter().filter_map(Value::as_str) {
                if !map.contains_key(r) {
                    return Err(format!("{path}: missing required property '{r}'"));
                }
            }
        }
        let props = obj.get("properties").and_then(Value::as_object);
        let addl = obj.get("additionalProperties");
        for (k, v) in map {
            let child_path = format!("{path}.{k}");
            if let Some(ps) = props.and_then(|p| p.get(k)) {
                validate_at(root, ps, v, &child_path, depth + 1)?;
            } else if let Some(addl_schema) = addl {
                match addl_schema {
                    Value::Bool(false) => {
                        return Err(format!("{child_path}: additional property not allowed"));
                    }
                    Value::Bool(true) => {}
                    s => validate_at(root, s, v, &child_path, depth + 1)?,
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn validates_objects_arrays_refs_and_bounds() {
        let schema = json!({
            "$defs": {
                "tag": { "type": "string", "minLength": 1 }
            },
            "type": "object",
            "properties": {
                "name": { "type": "string", "minLength": 2 },
                "score": { "type": "integer", "minimum": 0, "maximum": 100 },
                "status": { "enum": ["ok", "fail"] },
                "tags": { "type": "array", "items": { "$ref": "#/$defs/tag" }, "minItems": 1 }
            },
            "required": ["name", "score"],
            "additionalProperties": false
        });

        assert!(
            validate(
                &schema,
                &json!({"name": "alice", "score": 95, "status": "ok", "tags": ["rust"]})
            )
            .is_ok()
        );
        assert!(validate(&schema, &json!({"name": "a", "score": 95})).is_err());
        assert!(validate(&schema, &json!({"name": "alice", "score": 101})).is_err());
        assert!(validate(&schema, &json!({"name": "alice", "score": 10.5})).is_err());
        assert!(validate(&schema, &json!({"name": "alice"})).is_err());
        assert!(validate(&schema, &json!({"name": "alice", "score": 10, "extra": 1})).is_err());
        assert!(
            validate(
                &schema,
                &json!({"name": "alice", "score": 10, "tags": [""]})
            )
            .is_err()
        );
    }

    #[test]
    fn validates_combinators() {
        let schema = json!({
            "anyOf": [
                { "type": "string" },
                { "type": "integer" }
            ],
            "not": { "const": "forbidden" }
        });
        assert!(validate(&schema, &json!("ok")).is_ok());
        assert!(validate(&schema, &json!(42)).is_ok());
        assert!(validate(&schema, &json!(true)).is_err());
        assert!(validate(&schema, &json!("forbidden")).is_err());
    }

    #[test]
    fn extracts_json_from_plain_or_fenced_text() {
        assert_eq!(extract_json_from_text(r#"{"a": 1}"#), Some(json!({"a": 1})));
        assert_eq!(
            extract_json_from_text("Here is the result:\n```json\n{\"ok\": true}\n```\n"),
            Some(json!({"ok": true}))
        );
        assert_eq!(extract_json_from_text("no json here"), None);
    }
}
