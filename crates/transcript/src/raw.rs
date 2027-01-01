//! Tolerant serde structs for Claude Code JSONL entries.
//!
//! Every field is optional, unknown fields are ignored, and a field with an unexpected JSON type
//! becomes `None` instead of failing the line (see [`lenient`]). Heavy payloads (`input`,
//! tool_result `content`, `text`, `thinking`, image `source`, `toolUseResult`, `attachment`) stay
//! as [`RawValue`] so the light parse never builds a tree for them.

use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::value::RawValue;

/// One JSONL line.
#[derive(Deserialize, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct RawEntry {
    #[serde(rename = "type", default, deserialize_with = "lenient::string")]
    pub entry_type: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub subtype: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub uuid: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub parent_uuid: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub logical_parent_uuid: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub session_id: Option<String>,
    /// RFC 3339; see [`RawEntry::timestamp_ms`].
    #[serde(default, deserialize_with = "lenient::string")]
    pub timestamp: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub cwd: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub git_branch: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub version: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub agent_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub is_sidechain: Option<bool>,
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub is_meta: Option<bool>,
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub is_compact_summary: Option<bool>,
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub is_api_error_message: Option<bool>,
    /// Code Mode: a tool call Claude's code made (and its result), recorded as its own message.
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub(crate) is_virtual: Option<bool>,
    /// Assistant entries: the effort level the reply ran at (`low` … `max`; newer versions only).
    #[serde(default, deserialize_with = "lenient::string")]
    pub effort: Option<String>,
    /// User entries: the prompt they belong to (UserPromptSubmit's `prompt_id`).
    #[serde(default, deserialize_with = "lenient::string")]
    pub prompt_id: Option<String>,
    /// Cost Claude Code itself logged on assistant entries (older versions only).
    #[serde(rename = "costUSD", default, deserialize_with = "lenient::number")]
    pub cost_usd: Option<f64>,
    /// Assistant entries: id of the API request the reply came from (`req_…`).
    #[serde(default, deserialize_with = "lenient::string")]
    pub request_id: Option<String>,
    /// `system` entries.
    #[serde(default, deserialize_with = "lenient::string")]
    pub level: Option<String>,
    /// `queue-operation` entries: `enqueue`, `dequeue`, `remove`, …
    #[serde(default, deserialize_with = "lenient::string")]
    pub operation: Option<String>,
    /// API error messages (`isApiErrorMessage`): `server_error`, `rate_limit`, …
    #[serde(default, deserialize_with = "lenient::string")]
    pub error: Option<String>,
    /// `system` / `turn_duration`.
    #[serde(default, deserialize_with = "lenient::number")]
    pub duration_ms: Option<f64>,
    /// `system` / `queue-operation` content (usually a string).
    #[serde(default)]
    pub content: Option<Box<RawValue>>,
    #[serde(default, deserialize_with = "lenient::object")]
    pub message: Option<RawMessage>,
    /// Object, string or array depending on the tool; read lazily via [`RawEntry::tool_use_result_fields`].
    #[serde(default)]
    pub tool_use_result: Option<Box<RawValue>>,
    #[serde(
        rename = "sourceToolAssistantUUID",
        default,
        deserialize_with = "lenient::string"
    )]
    pub source_tool_assistant_uuid: Option<String>,
    #[serde(default, deserialize_with = "lenient::object")]
    pub origin: Option<RawOrigin>,
    #[serde(default)]
    pub attachment: Option<Box<RawValue>>,
    /// `last-prompt`.
    #[serde(default, deserialize_with = "lenient::string")]
    pub leaf_uuid: Option<String>,
    /// `custom-title`.
    #[serde(default, deserialize_with = "lenient::string")]
    pub custom_title: Option<String>,
    /// `ai-title`.
    #[serde(default, deserialize_with = "lenient::string")]
    pub ai_title: Option<String>,
    /// `agent-name`.
    #[serde(default, deserialize_with = "lenient::string")]
    pub agent_name: Option<String>,
    #[serde(default, deserialize_with = "lenient::object")]
    pub forked_from: Option<RawForkedFrom>,
    /// `continued-in`: the Session that carries this one on (moved to the background).
    #[serde(default, deserialize_with = "lenient::string")]
    pub continued_in_session_id: Option<String>,
    /// `compact_boundary`.
    #[serde(default, deserialize_with = "lenient::object")]
    pub compact_metadata: Option<RawCompactMetadata>,
    /// Not in the file: the entry was a `system` / `local_command` one, rewritten as the `user`
    /// entry it stands for ([`RawEntry::normalize_local_command`]).
    #[serde(skip)]
    pub system_record: bool,
}

/// `attachment` of a `queued_command` entry: input that arrived while Claude was busy (a prompt
/// typed mid-turn, a background-task notification, a teammate message), delivered on the next
/// turn. Claude Code records it only here, never as a `user` entry.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQueuedCommand {
    #[serde(rename = "type", default, deserialize_with = "lenient::string")]
    attachment_type: Option<String>,
    /// The message content: a string or content blocks (text + images).
    #[serde(default)]
    prompt: Option<Box<RawValue>>,
    /// `prompt`, `task-notification`, …
    #[serde(default, deserialize_with = "lenient::string")]
    command_mode: Option<String>,
    #[serde(default, deserialize_with = "lenient::object")]
    origin: Option<RawOrigin>,
}

/// A `queued_command` attachment: a message typed (or a background task's notification delivered)
/// while Claude was busy, recorded only as this attachment until it reaches the conversation.
#[derive(Debug)]
pub struct QueuedCommand {
    /// `{"role": "user", "content": <prompt>}`.
    pub message: RawMessage,
    /// `prompt`, `task-notification`, …
    pub command_mode: Option<String>,
    pub origin: Option<RawOrigin>,
}

impl QueuedCommand {
    /// The prompt's text: the string, or its text blocks joined by `\n`; `None` when the prompt
    /// is neither.
    pub fn text(&self) -> Option<String> {
        match self.message.content.as_ref()? {
            RawContent::Text(t) => Some(t.clone()),
            RawContent::Blocks(bs) => Some(
                bs.iter()
                    .filter_map(|b| b.text_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        }
    }
}

impl RawEntry {
    pub fn entry_type(&self) -> &str {
        self.entry_type.as_deref().unwrap_or("")
    }

    /// Turns a `queued_command` attachment into the `user` entry it stands for (same uuid,
    /// parent and timestamp), so it is classified, rendered, counted and indexed like any
    /// other user message. Older entries without `origin` get it from `commandMode`.
    pub fn normalize_queued_command(&mut self) {
        let Some(q) = self.queued_command() else {
            return;
        };
        self.entry_type = Some("user".to_owned());
        self.message = Some(q.message);
        self.origin = q.origin.or_else(|| {
            (q.command_mode.as_deref() == Some("task-notification")).then(|| RawOrigin {
                kind: Some("task-notification".to_owned()),
            })
        });
        self.attachment = None;
    }

    /// This entry as a `queued_command` attachment, if it is one.
    pub fn queued_command(&self) -> Option<QueuedCommand> {
        if self.entry_type() != "attachment" {
            return None;
        }
        let raw = self.attachment.as_deref().map(RawValue::get)?;
        if !raw.contains("\"queued_command\"") {
            return None;
        }
        let q = serde_json::from_str::<RawQueuedCommand>(raw).ok()?;
        let prompt = q
            .prompt
            .filter(|_| q.attachment_type.as_deref() == Some("queued_command"))?;
        let message = serde_json::from_str::<RawMessage>(&format!(
            r#"{{"role":"user","content":{}}}"#,
            prompt.get()
        ))
        .ok()?;
        Some(QueuedCommand {
            message,
            command_mode: q.command_mode,
            origin: q.origin,
        })
    }

    /// Turns a `system` `local_command` entry (newer Claude Code records local slash commands
    /// such as `/rename` and their output this way) into the `user` entry older versions wrote
    /// for the same thing, so the command and its output render, count and index alike.
    pub fn normalize_local_command(&mut self) {
        if self.entry_type() != "system" || self.subtype.as_deref() != Some("local_command") {
            return;
        }
        let Some(content) = self.content.take() else {
            return;
        };
        let raw = content.get();
        let known = ["<command-name>", "<command-message>", "<local-command-std"]
            .iter()
            .any(|p| raw.starts_with(&format!("\"{p}")));
        let message = known
            .then(|| {
                serde_json::from_str::<RawMessage>(&format!(r#"{{"role":"user","content":{raw}}}"#))
                    .ok()
            })
            .flatten();
        let Some(message) = message else {
            self.content = Some(content);
            return;
        };
        self.entry_type = Some("user".to_owned());
        self.subtype = None;
        self.message = Some(message);
        self.system_record = true;
    }

    /// Unix milliseconds parsed from `timestamp`.
    pub fn timestamp_ms(&self) -> Option<f64> {
        parse_timestamp_ms(self.timestamp.as_deref()?)
    }

    /// Content blocks of `message.content` (empty when content is a plain string or absent).
    pub fn blocks(&self) -> &[RawBlock] {
        match self.message.as_ref().and_then(|m| m.content.as_ref()) {
            Some(RawContent::Blocks(b)) => b,
            _ => &[],
        }
    }

    /// `message.content` when it is a plain string.
    pub fn content_text(&self) -> Option<&str> {
        match self.message.as_ref().and_then(|m| m.content.as_ref()) {
            Some(RawContent::Text(t)) => Some(t),
            _ => None,
        }
    }

    /// A user entry carrying a tool result (`toolUseResult` present or a `tool_result` block).
    pub fn is_tool_result(&self) -> bool {
        self.tool_use_result.is_some()
            || self
                .blocks()
                .iter()
                .any(|b| b.block_type() == "tool_result")
    }

    /// The few `toolUseResult` fields assembly needs; `None` unless it is a JSON object.
    pub fn tool_use_result_fields(&self) -> Option<RawToolUseResult> {
        let raw = self.tool_use_result.as_ref()?;
        if !raw.get().starts_with('{') {
            return None;
        }
        serde_json::from_str(raw.get()).ok()
    }
}

/// Parses an RFC 3339 timestamp to unix milliseconds.
pub fn parse_timestamp_ms(s: &str) -> Option<f64> {
    chrono::DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.timestamp_millis() as f64)
}

#[derive(Deserialize, Debug, Default)]
pub struct RawMessage {
    #[serde(default, deserialize_with = "lenient::string")]
    pub role: Option<String>,
    /// Assistant `message.id`; split fragments of one reply share it.
    #[serde(default, deserialize_with = "lenient::string")]
    pub id: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub model: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub stop_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_content")]
    pub content: Option<RawContent>,
    #[serde(default, deserialize_with = "lenient::object")]
    pub usage: Option<RawUsage>,
}

#[derive(Debug)]
pub enum RawContent {
    Text(String),
    Blocks(Vec<RawBlock>),
}

/// Shallow content block: identifying fields parsed, payloads kept raw.
#[derive(Deserialize, Debug, Default)]
pub struct RawBlock {
    #[serde(rename = "type", default, deserialize_with = "lenient::string")]
    pub block_type: Option<String>,
    /// tool_use id.
    #[serde(default, deserialize_with = "lenient::string")]
    pub id: Option<String>,
    /// tool_use name.
    #[serde(default, deserialize_with = "lenient::string")]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub tool_use_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub is_error: Option<bool>,
    #[serde(default)]
    pub input: Option<Box<RawValue>>,
    /// tool_result content: a string or an array of blocks.
    #[serde(default)]
    pub content: Option<Box<RawValue>>,
    #[serde(default)]
    pub text: Option<Box<RawValue>>,
    #[serde(default)]
    pub thinking: Option<Box<RawValue>>,
    /// thinking signature (base64 protobuf); says whether the block is narration, see [`RawBlock::is_narration`].
    #[serde(default, deserialize_with = "lenient::string")]
    pub signature: Option<String>,
    /// image source (`{type, media_type, data}`).
    #[serde(default)]
    pub source: Option<Box<RawValue>>,
}

impl RawBlock {
    pub fn block_type(&self) -> &str {
        self.block_type.as_deref().unwrap_or("")
    }

    /// Decodes `text` when it is a JSON string.
    pub fn text_str(&self) -> Option<String> {
        decode_str(self.text.as_deref())
    }

    /// Decodes `thinking` when it is a JSON string.
    pub fn thinking_str(&self) -> Option<String> {
        decode_str(self.thinking.as_deref())
    }

    /// A `thinking` block that is narration: the progress notes Claude writes for the reader, which Claude Code
    /// stores as thinking (text kept, real thinking is stored empty) and shows in the TUI as ordinary text. Only
    /// its signature tells: a protobuf whose kind field (8) reads `narration` rather than `thinking`.
    pub fn is_narration(&self) -> bool {
        use base64::Engine as _;
        if self.block_type() != "thinking" {
            return false;
        }
        let Some(sig) = self.signature.as_deref() else {
            return false;
        };
        // The kind sits in the first few dozen bytes; decode just that much (a whole number of base64 quads).
        let head = &sig[..sig.len().min(96) / 4 * 4];
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(head) else {
            return false;
        };
        memchr::memmem::find(&bytes, b"\x42\x09narration").is_some()
    }

    /// The text an assistant block shows as text: a `text` block's, or a narration `thinking` block's.
    pub fn assistant_text(&self) -> Option<String> {
        match self.block_type() {
            "text" => self.text_str(),
            "thinking" if self.is_narration() => self.thinking_str(),
            _ => None,
        }
    }
}

/// Decodes a raw JSON value when it is a string.
pub fn decode_str(raw: Option<&RawValue>) -> Option<String> {
    let raw = raw?;
    if !raw.get().starts_with('"') {
        return None;
    }
    serde_json::from_str(raw.get()).ok()
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
pub struct RawUsage {
    #[serde(default, deserialize_with = "lenient::number")]
    pub input_tokens: Option<f64>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub output_tokens: Option<f64>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub cache_read_input_tokens: Option<f64>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub cache_creation_input_tokens: Option<f64>,
    /// 5-minute / 1-hour split of `cache_creation_input_tokens` (priced differently).
    #[serde(default, deserialize_with = "lenient::object")]
    pub cache_creation: Option<RawCacheCreation>,
    /// `standard` or `fast` (fast mode is billed at a model-specific multiple).
    #[serde(default, deserialize_with = "lenient::string")]
    pub speed: Option<String>,
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
pub struct RawCacheCreation {
    #[serde(default, deserialize_with = "lenient::number")]
    pub ephemeral_5m_input_tokens: Option<f64>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub ephemeral_1h_input_tokens: Option<f64>,
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
pub struct RawOrigin {
    /// `human`, `task-notification`, `peer`, …
    #[serde(default, deserialize_with = "lenient::string")]
    pub kind: Option<String>,
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawForkedFrom {
    #[serde(default, deserialize_with = "lenient::string")]
    pub session_id: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub message_uuid: Option<String>,
}

#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawCompactMetadata {
    #[serde(default, deserialize_with = "lenient::string")]
    pub trigger: Option<String>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub pre_tokens: Option<f64>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub post_tokens: Option<f64>,
}

/// Subset of an object-shaped `toolUseResult`.
#[derive(Deserialize, Debug, Default, Clone, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RawToolUseResult {
    /// Agent results (`async_launched` / `completed`).
    #[serde(default, deserialize_with = "lenient::string")]
    pub agent_id: Option<String>,
    /// Teammate results (`teammate_spawned`) use snake case.
    #[serde(rename = "agent_id", default, deserialize_with = "lenient::string")]
    pub agent_id_snake: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub name: Option<String>,
    /// Teammate results: the teammate's color.
    #[serde(default, deserialize_with = "lenient::string")]
    pub color: Option<String>,
    #[serde(default, deserialize_with = "lenient::string")]
    pub persisted_output_path: Option<String>,
    #[serde(default, deserialize_with = "lenient::number")]
    pub persisted_output_size: Option<f64>,
    /// Workflow results.
    #[serde(default, deserialize_with = "lenient::string")]
    pub run_id: Option<String>,
    /// Forked Skill results: started in the background.
    #[serde(default, deserialize_with = "lenient::boolean")]
    pub background: Option<bool>,
    /// Forked Skill results: the run's final text, without the tool_result's wrapper.
    #[serde(default, deserialize_with = "lenient::string")]
    pub result: Option<String>,
    /// SendMessage results: the background Subagent that had ended and now runs again.
    #[serde(default, deserialize_with = "lenient::string")]
    pub resumed_agent_id: Option<String>,
}

fn deserialize_content<'de, D: Deserializer<'de>>(d: D) -> Result<Option<RawContent>, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
        type Value = Option<RawContent>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("message content")
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
            Ok(Some(RawContent::Text(v.to_owned())))
        }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
            Ok(Some(RawContent::Text(v)))
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut blocks = Vec::new();
            while let Some(lenient::LenientObject(b)) = seq.next_element()? {
                blocks.extend(b);
            }
            Ok(Some(RawContent::Blocks(blocks)))
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            lenient::drain_map(map)?;
            Ok(None)
        }
        fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Self::Value, D2::Error> {
            d.deserialize_any(self)
        }
        fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
    }
    d.deserialize_any(V)
}

/// `deserialize_with` helpers that turn type mismatches into `None` instead of errors.
pub mod lenient {
    use std::marker::PhantomData;

    use serde::Deserialize;
    use serde::de::value::MapAccessDeserializer;
    use serde::de::{self, Deserializer, MapAccess, SeqAccess, Visitor};

    use super::IgnoredAny;

    enum Scalar {
        Str(String),
        Bool(bool),
        I64(i64),
        U64(u64),
        F64(f64),
        Other,
    }

    impl<'de> Deserialize<'de> for Scalar {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            d.deserialize_any(ScalarVisitor)
        }
    }

    struct ScalarVisitor;

    impl<'de> Visitor<'de> for ScalarVisitor {
        type Value = Scalar;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("any JSON value")
        }
        fn visit_bool<E: de::Error>(self, v: bool) -> Result<Scalar, E> {
            Ok(Scalar::Bool(v))
        }
        fn visit_i64<E: de::Error>(self, v: i64) -> Result<Scalar, E> {
            Ok(Scalar::I64(v))
        }
        fn visit_u64<E: de::Error>(self, v: u64) -> Result<Scalar, E> {
            Ok(Scalar::U64(v))
        }
        fn visit_f64<E: de::Error>(self, v: f64) -> Result<Scalar, E> {
            Ok(Scalar::F64(v))
        }
        fn visit_str<E: de::Error>(self, v: &str) -> Result<Scalar, E> {
            Ok(Scalar::Str(v.to_owned()))
        }
        fn visit_string<E: de::Error>(self, v: String) -> Result<Scalar, E> {
            Ok(Scalar::Str(v))
        }
        fn visit_unit<E: de::Error>(self) -> Result<Scalar, E> {
            Ok(Scalar::Other)
        }
        fn visit_none<E: de::Error>(self) -> Result<Scalar, E> {
            Ok(Scalar::Other)
        }
        fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Scalar, D::Error> {
            d.deserialize_any(self)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Scalar, A::Error> {
            drain_seq(seq)?;
            Ok(Scalar::Other)
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Scalar, A::Error> {
            drain_map(map)?;
            Ok(Scalar::Other)
        }
    }

    pub(crate) fn drain_seq<'de, A: SeqAccess<'de>>(mut seq: A) -> Result<(), A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(())
    }

    pub(crate) fn drain_map<'de, A: MapAccess<'de>>(mut map: A) -> Result<(), A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(())
    }

    pub fn string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
        Ok(match Scalar::deserialize(d)? {
            Scalar::Str(s) => Some(s),
            _ => None,
        })
    }

    pub fn boolean<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
        Ok(match Scalar::deserialize(d)? {
            Scalar::Bool(b) => Some(b),
            _ => None,
        })
    }

    pub fn number<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
        Ok(match Scalar::deserialize(d)? {
            Scalar::I64(n) => Some(n as f64),
            Scalar::U64(n) => Some(n as f64),
            Scalar::F64(n) => Some(n),
            _ => None,
        })
    }

    pub fn u64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
        Ok(match Scalar::deserialize(d)? {
            Scalar::U64(n) => Some(n),
            Scalar::I64(n) => u64::try_from(n).ok(),
            _ => None,
        })
    }

    /// An array element wrapper that yields `None` for non-object JSON values.
    pub(super) struct LenientObject<T>(pub(super) Option<T>);

    impl<'de, T: Deserialize<'de>> Deserialize<'de> for LenientObject<T> {
        fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            object(d).map(Self)
        }
    }

    /// Deserializes `T` from a JSON object; any other JSON type yields `None`.
    pub fn object<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        d: D,
    ) -> Result<Option<T>, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Option<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Some)
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
                drain_seq(seq)?;
                Ok(None)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(None)
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(None)
            }
        }
        d.deserialize_any(V(PhantomData))
    }

    /// Deserializes a JSON array of objects into `Vec<T>`, skipping non-object elements;
    /// any non-array JSON value yields an empty `Vec`.
    pub fn object_vec<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        d: D,
    ) -> Result<Vec<T>, D::Error> {
        struct V<T>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>> Visitor<'de> for V<T> {
            type Value = Vec<T>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON array of objects")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(LenientObject(item)) = seq.next_element()? {
                    out.extend(item);
                }
                Ok(out)
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                drain_map(map)?;
                Ok(Vec::new())
            }
            fn visit_some<D: Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
                d.deserialize_any(self)
            }
            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(Vec::new())
            }
        }
        d.deserialize_any(V(PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Signatures shaped like Claude Code's: a protobuf whose kind field (8) is `narration` / `thinking`.
    const NARRATION_SIG: &str =
        "CAQSLwoRCBMYAjgBQgluYXJyYXRpb24SDAABAgMEBQYHCAkKCxoMDA0ODxAREhMUFRYX";
    const THINKING_SIG: &str =
        "CAQSLgoRCBMYAjgBQgh0aGlua2luZxIMAAECAwQFBgcICQoLGgwMDQ4PEBESExQVFhc=";

    fn block(json: &str) -> RawBlock {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn narration_is_told_by_the_signature_and_shows_as_text() {
        let nar = block(&format!(
            r#"{{"type":"thinking","thinking":"Checking the tests.","signature":"{NARRATION_SIG}"}}"#
        ));
        assert!(nar.is_narration());
        assert_eq!(nar.assistant_text().as_deref(), Some("Checking the tests."));

        let thinking = block(&format!(
            r#"{{"type":"thinking","thinking":"hmm","signature":"{THINKING_SIG}"}}"#
        ));
        assert!(!thinking.is_narration());
        assert_eq!(thinking.assistant_text(), None);

        for other in [
            r#"{"type":"thinking","thinking":"hmm"}"#,
            r#"{"type":"thinking","thinking":"hmm","signature":"not base64!"}"#,
        ] {
            assert!(!block(other).is_narration());
        }
        assert_eq!(
            block(r#"{"type":"text","text":"hi"}"#)
                .assistant_text()
                .as_deref(),
            Some("hi")
        );
    }

    #[derive(Deserialize, Debug, PartialEq)]
    struct U64Holder {
        #[serde(default, deserialize_with = "lenient::u64")]
        val: Option<u64>,
        #[serde(default, deserialize_with = "lenient::string")]
        tail: Option<String>,
    }

    #[derive(Deserialize, Debug, PartialEq)]
    struct NumberHolder {
        #[serde(default, deserialize_with = "lenient::number")]
        val: Option<f64>,
        #[serde(default, deserialize_with = "lenient::string")]
        tail: Option<String>,
    }

    #[derive(Deserialize, Debug, PartialEq)]
    struct Item {
        #[serde(default, deserialize_with = "lenient::string")]
        name: Option<String>,
    }

    #[derive(Deserialize, Debug, PartialEq)]
    struct ObjectVecHolder {
        #[serde(default, deserialize_with = "lenient::object_vec")]
        items: Vec<Item>,
        #[serde(default, deserialize_with = "lenient::string")]
        tail: Option<String>,
    }

    #[test]
    fn lenient_u64_preserves_precision_and_drains_invalid_values() {
        let above_2_53 = (1u64 << 53) + 1;
        let max_u64 = u64::MAX;
        for (raw, expected) in [
            (r#"{"val":0,"tail":"ok"}"#.to_owned(), Some(0)),
            (r#"{"val":42,"tail":"ok"}"#.to_owned(), Some(42)),
            (
                format!(r#"{{"val":{above_2_53},"tail":"ok"}}"#),
                Some(above_2_53),
            ),
            (format!(r#"{{"val":{max_u64},"tail":"ok"}}"#), Some(max_u64)),
            (r#"{"val":-1,"tail":"ok"}"#.to_owned(), None),
            (format!(r#"{{"val":{},"tail":"ok"}}"#, i64::MIN), None),
            (r#"{"val":1.0,"tail":"ok"}"#.to_owned(), None),
            (r#"{"val":1.5,"tail":"ok"}"#.to_owned(), None),
            (r#"{"val":"42","tail":"ok"}"#.to_owned(), None),
            (r#"{"val":true,"tail":"ok"}"#.to_owned(), None),
            (r#"{"val":null,"tail":"ok"}"#.to_owned(), None),
            (
                r#"{"val":[1,{"nested":[2,3]}],"tail":"ok"}"#.to_owned(),
                None,
            ),
            (
                r#"{"val":{"a":{"b":[1,2]},"c":true},"tail":"ok"}"#.to_owned(),
                None,
            ),
        ] {
            let parsed: U64Holder = serde_json::from_str(&raw).unwrap_or_else(|e| {
                panic!("failed to parse {raw}: {e}");
            });
            assert_eq!(parsed.val, expected, "input: {raw}");
            assert_eq!(parsed.tail.as_deref(), Some("ok"), "input: {raw}");
        }
    }

    #[test]
    fn lenient_number_handles_all_numeric_scalar_variants() {
        for (raw, expected) in [
            (r#"{"val":-7,"tail":"ok"}"#, Some(-7.0)),
            (r#"{"val":42,"tail":"ok"}"#, Some(42.0)),
            (r#"{"val":1.25,"tail":"ok"}"#, Some(1.25)),
            (r#"{"val":"42","tail":"ok"}"#, None),
            (r#"{"val":[1,2],"tail":"ok"}"#, None),
            (r#"{"val":{"a":1},"tail":"ok"}"#, None),
        ] {
            let parsed: NumberHolder = serde_json::from_str(raw).unwrap();
            assert_eq!(parsed.val, expected, "input: {raw}");
            assert_eq!(parsed.tail.as_deref(), Some("ok"), "input: {raw}");
        }
    }

    #[test]
    fn lenient_object_vec_filters_arrays_and_drains_non_arrays() {
        let mixed: ObjectVecHolder = serde_json::from_str(
            r#"{"items":[{"name":"a"},null,123,"str",true,[1,{"x":2}],{"name":"b"}],"tail":"ok"}"#,
        )
        .unwrap();
        assert_eq!(
            mixed.items,
            vec![
                Item {
                    name: Some("a".to_owned())
                },
                Item {
                    name: Some("b".to_owned())
                },
            ]
        );
        assert_eq!(mixed.tail.as_deref(), Some("ok"));

        for raw in [
            r#"{"items":null,"tail":"ok"}"#,
            r#"{"items":"not-an-array","tail":"ok"}"#,
            r#"{"items":123,"tail":"ok"}"#,
            r#"{"items":-5,"tail":"ok"}"#,
            r#"{"items":1.5,"tail":"ok"}"#,
            r#"{"items":true,"tail":"ok"}"#,
            r#"{"items":{"nested":{"a":[1,2]},"b":"c"},"tail":"ok"}"#,
        ] {
            let parsed: ObjectVecHolder = serde_json::from_str(raw).unwrap_or_else(|e| {
                panic!("failed to parse {raw}: {e}");
            });
            assert!(parsed.items.is_empty(), "input: {raw}");
            assert_eq!(parsed.tail.as_deref(), Some("ok"), "input: {raw}");
        }
    }

    #[test]
    fn deserialize_content_drops_non_object_blocks() {
        let msg: RawMessage = serde_json::from_str(
            r#"{"role":"assistant","content":[{"type":"text","text":"keep"},null,"bad",[1,2],{"type":"text","text":"also"}]}"#,
        )
        .unwrap();
        match msg.content {
            Some(RawContent::Blocks(blocks)) => {
                assert_eq!(blocks.len(), 2);
                assert_eq!(blocks[0].assistant_text().as_deref(), Some("keep"));
                assert_eq!(blocks[1].assistant_text().as_deref(), Some("also"));
            }
            other => panic!("expected Blocks, got {other:?}"),
        }
    }
}
