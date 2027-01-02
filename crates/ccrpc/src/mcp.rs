//! Opt-in MCP stdio bridge for custom tools (`ccrpc mcp-bridge` <-> `ccrpc` Engine).
//!
//! Architecture:
//! - Default interactive sessions never bind a bridge socket or pass a bridge `--mcp-config`.
//! - When `ccrpc new` is given `--mcp-bridge`, `--tool`, or `--tool-file`, `McpBridgeServer` binds
//!   a private Unix socket under `<state>/s/` and writes a private MCP config JSON pointing Claude
//!   Code to `<ccrpc> mcp-bridge --socket <sock>` under server name `"ccrpc"`.
//! - `ccrpc mcp-bridge` speaks MCP JSON-RPC 2.0 over stdio with non-blocking concurrency:
//!   - `initialize` declares `capabilities.tools = { "listChanged": true }`.
//!   - `tools/call` dispatches asynchronously over the Unix socket without blocking stdin, so
//!     `ping`, `tools/list`, concurrent `tools/call`, and `notifications/cancelled` are served
//!     promptly.
//!   - Runtime tool updates push `ToolsSync { notify: true }` from the Engine, causing the bridge
//!     to emit `notifications/tools/list_changed` to stdout.
//!   - In-flight calls are guarded by a bounded safety timeout and cleaned up on disconnect.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::wake::Wake;

/// MCP server name registered in the private `--mcp-config` JSON.
pub const MCP_SERVER_NAME: &str = "ccrpc";

/// Reserved internal tool name used by `ccrpc` structured output capture.
/// User custom tools cannot register, overwrite, or unregister this name.
pub const STRUCTURED_OUTPUT_TOOL_NAME: &str = "structured_output";

/// Full Claude Code MCP tool name for the reserved structured output tool.
pub const STRUCTURED_OUTPUT_MCP_TOOL: &str = "mcp__ccrpc__structured_output";

/// Default MCP protocol version advertised by the bridge.
pub const DEFAULT_MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Bounded safety timeout for an in-flight `tools/call` waiting on `answer_tool_call`.
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(600);

/// Bounded wait for the initial `ToolsSync` from Engine before serving `tools/list` or
/// `tools/call`.
const INITIAL_SYNC_TIMEOUT: Duration = Duration::from_secs(2);

/// Maximum size of a single wire line over the bridge Unix socket (16 MiB).
const MAX_LINE_BYTES: usize = 16 << 20;

static SOCKET_SEQ: AtomicU64 = AtomicU64::new(0);

/// Default empty object schema for a custom tool when `input_schema` is omitted.
pub fn default_input_schema() -> Value {
    json!({
        "type": "object",
        "properties": {}
    })
}

/// Builds an MCP text content block `{"type": "text", "text": ...}`.
pub fn text_content(text: &str) -> Value {
    json!({
        "type": "text",
        "text": text
    })
}

/// Definition of one custom tool exposed through the opt-in MCP bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(
        rename = "input_schema",
        alias = "inputSchema",
        default = "default_input_schema"
    )]
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

impl ToolDef {
    /// Validates a user custom tool definition (`name` identifier, not reserved, and object
    /// `input_schema`).
    pub fn validate(&self) -> Result<(), String> {
        validate_user_tool_name(&self.name)?;
        let Some(obj) = self.input_schema.as_object() else {
            return Err(format!(
                "工具 {} 的 input_schema 必须是 JSON 对象",
                self.name
            ));
        };
        if obj.get("type").and_then(Value::as_str) != Some("object") {
            return Err(format!(
                "工具 {} 的 input_schema.type 必须是 \"object\"",
                self.name
            ));
        }
        if let Some(props) = obj.get("properties")
            && !props.is_object()
        {
            return Err(format!(
                "工具 {} 的 input_schema.properties 必须是 JSON 对象",
                self.name
            ));
        }
        if let Some(req) = obj.get("required")
            && !req
                .as_array()
                .is_some_and(|a| a.iter().all(Value::is_string))
        {
            return Err(format!(
                "工具 {} 的 input_schema.required 必须是字符串数组",
                self.name
            ));
        }
        Ok(())
    }

    /// Parses a `ToolDef` from a JSON object (accepting `input_schema` or `inputSchema`).
    pub fn from_json_value(val: &Value, context: &str) -> Result<Self, String> {
        let obj = val
            .as_object()
            .ok_or_else(|| format!("{context} 必须是 JSON 对象"))?;
        if obj.keys().any(|k| {
            !matches!(
                k.as_str(),
                "name" | "description" | "input_schema" | "inputSchema"
            )
        }) {
            return Err(format!("{context} 含有不支持的字段"));
        }
        if obj.contains_key("input_schema") && obj.contains_key("inputSchema") {
            return Err(format!("{context} 不能同时给 input_schema 和 inputSchema"));
        }
        let name = match obj.get("name") {
            Some(Value::String(s)) => s.clone(),
            _ => return Err(format!("{context} 缺少字符串 name")),
        };
        let description = match obj.get("description") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(_) => return Err(format!("{context} 的 description 必须是字符串")),
        };
        let input_schema = match obj.get("input_schema").or_else(|| obj.get("inputSchema")) {
            None | Some(Value::Null) => default_input_schema(),
            Some(v) if v.is_object() => v.clone(),
            Some(_) => return Err(format!("{context} 的 input_schema 必须是 JSON 对象")),
        };
        let def = ToolDef {
            name,
            description,
            input_schema,
            annotations: None,
        };
        def.validate()?;
        Ok(def)
    }

    /// Serializes this tool in MCP `tools/list` wire format (`inputSchema`).
    pub fn to_mcp_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("name".into(), Value::String(self.name.clone()));
        if let Some(desc) = &self.description {
            obj.insert("description".into(), Value::String(desc.clone()));
        }
        obj.insert("inputSchema".into(), self.input_schema.clone());
        if let Some(ann) = &self.annotations {
            obj.insert("annotations".into(), ann.clone());
        }
        Value::Object(obj)
    }

    /// Serializes this tool in ccrpc JSONL RPC format (`input_schema`).
    pub fn to_rpc_json(&self) -> Value {
        let mut obj = Map::new();
        obj.insert("name".into(), Value::String(self.name.clone()));
        if let Some(desc) = &self.description {
            obj.insert("description".into(), Value::String(desc.clone()));
        }
        obj.insert("input_schema".into(), self.input_schema.clone());
        Value::Object(obj)
    }
}

/// Validates a custom tool name: 1..=116 ASCII letters, digits, `_`, or `-`
/// (with `mcp__ccrpc__` prefix, total length stays within Claude's 128-char limit).
pub fn validate_tool_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 116 {
        return Err(format!("工具名长度必须在 1 到 116 之间：{name:?}"));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(format!("工具名只能包含字母、数字、_、-：{name:?}"));
    }
    Ok(())
}

/// Validates a user-facing custom tool name, additionally rejecting reserved internal tool names.
pub fn validate_user_tool_name(name: &str) -> Result<(), String> {
    validate_tool_name(name)?;
    if name == STRUCTURED_OUTPUT_TOOL_NAME {
        return Err(format!("工具名 {name} 为结构化输出保留，不能注册或注销"));
    }
    Ok(())
}

/// Parses one tool object or an array of tool objects from JSON text (used by `--tool` / `--tool-file`).
pub fn parse_tools_json(text: &str, flag: &str) -> Result<Vec<ToolDef>> {
    let val: Value =
        serde_json::from_str(text).with_context(|| format!("{flag} 不是合法的 JSON"))?;
    match val {
        Value::Object(_) => {
            let def = ToolDef::from_json_value(&val, flag).map_err(anyhow::Error::msg)?;
            Ok(vec![def])
        }
        Value::Array(items) => {
            if items.is_empty() {
                bail!("{flag} 里的工具列表不能为空");
            }
            let mut out = Vec::with_capacity(items.len());
            let mut seen = HashSet::new();
            for (i, item) in items.iter().enumerate() {
                let def = ToolDef::from_json_value(item, &format!("{flag}[{i}]"))
                    .map_err(anyhow::Error::msg)?;
                if !seen.insert(def.name.clone()) {
                    bail!("{flag} 里有重复的工具名：{}", def.name);
                }
                out.push(def);
            }
            Ok(out)
        }
        _ => bail!("{flag} 必须是工具定义对象或数组"),
    }
}

/// Wire messages sent from `ccrpc mcp-bridge` to `ccrpc` Engine over the Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum BridgeToEngine {
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_id: Option<String>,
    },
    ToolCancel {
        call_id: String,
        reason: Option<String>,
    },
}

/// Wire messages sent from `ccrpc` Engine to `ccrpc mcp-bridge` over the Unix socket.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum BridgeFromEngine {
    ToolsSync {
        tools: Vec<ToolDef>,
        notify: bool,
    },
    ToolResult {
        call_id: String,
        content: Vec<Value>,
        is_error: bool,
    },
}

/// Events delivered from `McpBridgeServer` to the `ccrpc` Engine loop.
#[derive(Debug, Clone)]
pub enum BridgeEvent {
    ToolCall {
        client_id: u64,
        call_id: String,
        name: String,
        arguments: Value,
        tool_use_id: Option<String>,
    },
    ToolCancel {
        client_id: u64,
        call_id: String,
        reason: Option<String>,
    },
    ClientDisconnected {
        client_id: u64,
    },
}

struct BridgeClient {
    tx: Sender<Vec<u8>>,
}

fn encode_from_engine(msg: &BridgeFromEngine) -> Result<Vec<u8>, String> {
    let mut bytes = serde_json::to_vec(msg).map_err(|e| format!("序列化桥接消息失败：{e}"))?;
    bytes.push(b'\n');
    if bytes.len() > MAX_LINE_BYTES {
        return Err(format!(
            "消息超过桥接单行上限（{} MiB）",
            MAX_LINE_BYTES >> 20
        ));
    }
    Ok(bytes)
}

fn check_tools_sync_size(tools: &[ToolDef]) -> Result<(), String> {
    // `notify: false` is 1 byte longer than `notify: true`, so checking it covers both.
    encode_from_engine(&BridgeFromEngine::ToolsSync {
        tools: tools.to_vec(),
        notify: false,
    })
    .map(|_| ())
}

/// Validates that a serialized `ToolResult` wire line fits within [`MAX_LINE_BYTES`].
pub fn check_tool_result_size(
    call_id: &str,
    content: &[Value],
    is_error: bool,
) -> Result<(), String> {
    encode_from_engine(&BridgeFromEngine::ToolResult {
        call_id: call_id.to_string(),
        content: content.to_vec(),
        is_error,
    })
    .map(|_| ())
}

/// Engine-side Unix socket server managing connected `ccrpc mcp-bridge` stdio processes.
pub struct McpBridgeServer {
    socket_path: PathBuf,
    config_path: PathBuf,
    /// User-registered custom tools (`--tool`, `register_tools`, `set_tools`, `unregister_tools`).
    user_tools: Arc<RwLock<Vec<ToolDef>>>,
    /// Fixed reserved internal tool (e.g. `structured_output`), isolated from user tool mutations.
    internal_tool: Arc<Option<ToolDef>>,
    clients: Arc<Mutex<HashMap<u64, BridgeClient>>>,
    rx: Receiver<BridgeEvent>,
    wake: Arc<RwLock<Option<Arc<Wake>>>>,
    shutdown: Arc<AtomicBool>,
}

fn combine_tools(user: &[ToolDef], internal: Option<&ToolDef>) -> Vec<ToolDef> {
    let mut out = Vec::with_capacity(user.len() + usize::from(internal.is_some()));
    out.extend(user.iter().cloned());
    if let Some(t) = internal {
        out.push(t.clone());
    }
    out
}

impl McpBridgeServer {
    /// Binds a private Unix socket under `<state_dir>/s/` and writes the private MCP config JSON.
    pub fn start(state_dir: &Path, exe: &Path, initial_tools: Vec<ToolDef>) -> Result<Self> {
        Self::start_with_internal(state_dir, exe, initial_tools, None)
    }

    /// Binds a private Unix socket with both user custom tools and an optional reserved internal
    /// tool (such as `structured_output`).
    pub fn start_with_internal(
        state_dir: &Path,
        exe: &Path,
        initial_tools: Vec<ToolDef>,
        initial_internal_tool: Option<ToolDef>,
    ) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;

        let combined = combine_tools(&initial_tools, initial_internal_tool.as_ref());
        check_tools_sync_size(&combined).map_err(anyhow::Error::msg)?;

        let sock_dir = state_dir.join("s");
        crate::hook::private_dir(&sock_dir)?;

        let seq = SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let stem = format!("mcp.{pid}.{seq}");
        let socket_path = sock_dir.join(format!("{stem}.sock"));
        let config_path = sock_dir.join(format!("{stem}.json"));
        let _ = std::fs::remove_file(&socket_path);

        let listener = UnixListener::bind(&socket_path)
            .with_context(|| format!("绑定 MCP bridge socket {} 失败", socket_path.display()))?;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));

        let config_bytes = serde_json::to_vec_pretty(&json!({
            "mcpServers": {
                MCP_SERVER_NAME: {
                    "type": "stdio",
                    "command": exe.display().to_string(),
                    "args": [
                        "mcp-bridge",
                        "--socket",
                        socket_path.display().to_string(),
                    ],
                    "alwaysLoad": true,
                }
            }
        }))?;
        crate::hook::write_private(&config_path, &config_bytes)?;

        let user_tools = Arc::new(RwLock::new(initial_tools));
        let internal_tool = Arc::new(initial_internal_tool);
        let clients: Arc<Mutex<HashMap<u64, BridgeClient>>> = Arc::new(Mutex::new(HashMap::new()));
        let (ev_tx, ev_rx) = mpsc::channel();
        let wake: Arc<RwLock<Option<Arc<Wake>>>> = Arc::new(RwLock::new(None));
        let shutdown = Arc::new(AtomicBool::new(false));

        let accept_user_tools = user_tools.clone();
        let accept_internal_tool = internal_tool.clone();
        let accept_clients = clients.clone();
        let accept_wake = wake.clone();
        let accept_shutdown = shutdown.clone();
        std::thread::spawn(move || {
            let mut next_client_id: u64 = 0;
            for conn in listener.incoming() {
                if accept_shutdown.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = conn else { continue };
                next_client_id += 1;
                let client_id = next_client_id;
                let Ok(write_stream) = stream.try_clone() else {
                    continue;
                };
                let (c_tx, c_rx) = mpsc::channel::<Vec<u8>>();
                // Hold `clients` lock before snapshotting tools, enqueuing initial sync, and
                // registering the client so no concurrent tool update can slip through the gap.
                if let Ok(mut guard) = accept_clients.lock() {
                    let u = accept_user_tools
                        .read()
                        .map(|g| g.clone())
                        .unwrap_or_default();
                    let snapshot = combine_tools(&u, accept_internal_tool.as_ref().as_ref());
                    if let Ok(bytes) = encode_from_engine(&BridgeFromEngine::ToolsSync {
                        tools: snapshot,
                        notify: false,
                    }) {
                        let _ = c_tx.send(bytes);
                    }
                    guard.insert(client_id, BridgeClient { tx: c_tx });
                }

                // Per-client writer thread.
                std::thread::spawn(move || {
                    let mut w = write_stream;
                    while let Ok(bytes) = c_rx.recv() {
                        if w.write_all(&bytes).is_err() || w.flush().is_err() {
                            break;
                        }
                    }
                    let _ = w.shutdown(std::net::Shutdown::Both);
                });

                // Per-client reader thread.
                let r_tx = ev_tx.clone();
                let r_clients = accept_clients.clone();
                let r_wake = accept_wake.clone();
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match reader
                            .by_ref()
                            .take((MAX_LINE_BYTES + 1) as u64)
                            .read_until(b'\n', &mut buf)
                        {
                            Ok(0) | Err(_) => break,
                            Ok(_) if buf.len() > MAX_LINE_BYTES => break,
                            Ok(_) => {}
                        }
                        let trimmed = buf.trim_ascii();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(msg) = serde_json::from_slice::<BridgeToEngine>(trimmed) else {
                            continue;
                        };
                        let ev = match msg {
                            BridgeToEngine::ToolCall {
                                call_id,
                                name,
                                arguments,
                                tool_use_id,
                            } => BridgeEvent::ToolCall {
                                client_id,
                                call_id,
                                name,
                                arguments,
                                tool_use_id,
                            },
                            BridgeToEngine::ToolCancel { call_id, reason } => {
                                BridgeEvent::ToolCancel {
                                    client_id,
                                    call_id,
                                    reason,
                                }
                            }
                        };
                        if r_tx.send(ev).is_err() {
                            break;
                        }
                        bump_wake(&r_wake);
                    }
                    if let Ok(mut guard) = r_clients.lock() {
                        guard.remove(&client_id);
                    }
                    let _ = r_tx.send(BridgeEvent::ClientDisconnected { client_id });
                    bump_wake(&r_wake);
                });
            }
        });

        Ok(Self {
            socket_path,
            config_path,
            user_tools,
            internal_tool,
            clients,
            rx: ev_rx,
            wake,
            shutdown,
        })
    }

    /// Path to the generated private MCP config JSON passed to `claude --mcp-config`.
    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// Path to the private Unix socket.
    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Attaches the Engine's `Wake` handle so incoming bridge events wake the Engine loop.
    pub fn set_wake(&self, wake: Arc<Wake>) {
        if let Ok(mut guard) = self.wake.write() {
            *guard = Some(wake.clone());
        }
        wake.bump();
    }

    /// Non-blocking poll for the next bridge event.
    pub fn try_recv(&self) -> Option<BridgeEvent> {
        self.rx.try_recv().ok()
    }

    /// Returns a snapshot of the currently registered user custom tools (excluding internal tools).
    pub fn tools(&self) -> Vec<ToolDef> {
        self.user_tools
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Replaces the user tool list; broadcasts `ToolsSync { notify: true }` if it changed.
    pub fn set_tools(&self, next: Vec<ToolDef>) -> Result<Vec<ToolDef>, String> {
        let combined = combine_tools(&next, self.internal_tool.as_ref().as_ref());
        check_tools_sync_size(&combined)?;
        let changed = if let Ok(mut guard) = self.user_tools.write() {
            let changed = *guard != next;
            if changed {
                *guard = next.clone();
            }
            changed
        } else {
            false
        };
        if changed {
            self.broadcast_tools(combined);
        }
        Ok(next)
    }

    /// Adds or updates user tools by name; broadcasts `ToolsSync { notify: true }` if anything
    /// changed.
    pub fn register_tools(&self, additions: Vec<ToolDef>) -> Result<Vec<ToolDef>, String> {
        let internal = self.internal_tool.as_ref().as_ref();
        let (snapshot, combined, changed) = if let Ok(mut guard) = self.user_tools.write() {
            let mut candidate = guard.clone();
            let mut changed = false;
            for tool in additions {
                if let Some(existing) = candidate.iter_mut().find(|t| t.name == tool.name) {
                    if *existing != tool {
                        *existing = tool;
                        changed = true;
                    }
                } else {
                    candidate.push(tool);
                    changed = true;
                }
            }
            let combined = combine_tools(&candidate, internal);
            check_tools_sync_size(&combined)?;
            if changed {
                *guard = candidate.clone();
            }
            (candidate, combined, changed)
        } else {
            (Vec::new(), Vec::new(), false)
        };
        if changed {
            self.broadcast_tools(combined);
        }
        Ok(snapshot)
    }

    /// Removes user tools by name; broadcasts `ToolsSync { notify: true }` if any tool was removed.
    pub fn unregister_tools(&self, names: &[String]) -> Vec<ToolDef> {
        let internal = self.internal_tool.as_ref().as_ref();
        let (snapshot, combined, changed) = if let Ok(mut guard) = self.user_tools.write() {
            let before = guard.len();
            guard.retain(|t| !names.iter().any(|n| n == &t.name));
            let snapshot = guard.clone();
            let combined = combine_tools(&snapshot, internal);
            (snapshot, combined, guard.len() != before)
        } else {
            (Vec::new(), Vec::new(), false)
        };
        if changed {
            self.broadcast_tools(combined);
        }
        snapshot
    }

    /// Sends a tool call result back to the bridge client that originated the call.
    pub fn send_result(
        &self,
        client_id: u64,
        call_id: String,
        content: Vec<Value>,
        is_error: bool,
    ) -> Result<bool, String> {
        let bytes = encode_from_engine(&BridgeFromEngine::ToolResult {
            call_id,
            content,
            is_error,
        })?;
        let tx = self
            .clients
            .lock()
            .ok()
            .and_then(|g| g.get(&client_id).map(|c| c.tx.clone()));
        Ok(match tx {
            Some(tx) => tx.send(bytes).is_ok(),
            None => false,
        })
    }

    fn broadcast_tools(&self, tools: Vec<ToolDef>) {
        let Ok(bytes) = encode_from_engine(&BridgeFromEngine::ToolsSync {
            tools,
            notify: true,
        }) else {
            return;
        };
        if let Ok(guard) = self.clients.lock() {
            for client in guard.values() {
                let _ = client.tx.send(bytes.clone());
            }
        }
    }
}

impl Drop for McpBridgeServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::SeqCst);
        if let Ok(mut guard) = self.clients.lock() {
            guard.clear();
        }
        // Wake the blocking `listener.accept()` thread so it exits cleanly.
        let _ = UnixStream::connect(&self.socket_path);
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.config_path);
    }
}

fn bump_wake(wake: &RwLock<Option<Arc<Wake>>>) {
    if let Ok(guard) = wake.read()
        && let Some(w) = guard.as_ref()
    {
        w.bump();
    }
}

/// Entrypoint for internal subcommand `ccrpc mcp-bridge --socket <path> [--call-timeout-ms N]`.
pub fn run_stdio_bridge(args: &[String]) -> Result<()> {
    let mut socket: Option<PathBuf> = None;
    let mut timeout = DEFAULT_CALL_TIMEOUT;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--socket" => {
                socket = Some(PathBuf::from(it.next().context("--socket 需要路径")?));
            }
            "--call-timeout-ms" => {
                let ms: u64 = it
                    .next()
                    .context("--call-timeout-ms 需要毫秒数")?
                    .parse()
                    .context("--call-timeout-ms 必须是正整数")?;
                if ms == 0 {
                    bail!("--call-timeout-ms 必须大于 0");
                }
                timeout = Duration::from_millis(ms);
            }
            other => bail!("mcp-bridge：不认识的参数 {other}"),
        }
    }
    let socket = socket.context("mcp-bridge 缺少 --socket")?;
    let stream = UnixStream::connect(&socket)
        .with_context(|| format!("连不上 MCP bridge socket {}", socket.display()))?;
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    serve_stdio(stdin, stdout, stream, timeout)
}

struct InFlightCall {
    rpc_id: Value,
    deadline: Instant,
}

struct BridgeState {
    tools: Vec<ToolDef>,
    initialized: bool,
    initial_synced: bool,
    disconnected: bool,
    in_flight: HashMap<String, InFlightCall>,
    next_seq: u64,
}

/// Runs the non-blocking MCP JSON-RPC 2.0 stdio bridge over generic `reader` / `writer` and
/// `socket`. Exposed for unit testing.
pub fn serve_stdio<R, W>(
    reader: R,
    writer: W,
    socket: UnixStream,
    call_timeout: Duration,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write + Send + 'static,
{
    let socket_write = socket.try_clone().context("克隆 MCP bridge socket 失败")?;

    let state = Arc::new((
        Mutex::new(BridgeState {
            tools: Vec::new(),
            initialized: false,
            initial_synced: false,
            disconnected: false,
            in_flight: HashMap::new(),
            next_seq: 0,
        }),
        Condvar::new(),
    ));
    let shutdown = Arc::new((Mutex::new(false), Condvar::new()));

    // Dedicated stdout writer thread.
    let (out_tx, out_rx) = mpsc::channel::<String>();
    let out_handle = std::thread::spawn(move || {
        let mut w = writer;
        while let Ok(line) = out_rx.recv() {
            if w.write_all(line.as_bytes()).is_err()
                || w.write_all(b"\n").is_err()
                || w.flush().is_err()
            {
                break;
            }
        }
    });

    // Dedicated socket writer thread.
    let (sock_tx, sock_rx) = mpsc::channel::<BridgeToEngine>();
    let sock_write_handle = std::thread::spawn(move || {
        let mut w = socket_write;
        while let Ok(msg) = sock_rx.recv() {
            let Ok(mut bytes) = serde_json::to_vec(&msg) else {
                continue;
            };
            bytes.push(b'\n');
            if w.write_all(&bytes).is_err() || w.flush().is_err() {
                break;
            }
        }
        let _ = w.shutdown(std::net::Shutdown::Write);
    });

    // Timeout watchdog thread: enforces bounded safety timeout on in-flight `tools/call`s.
    let wd_state = state.clone();
    let wd_out = out_tx.clone();
    let wd_sock = sock_tx.clone();
    let wd_shutdown = shutdown.clone();
    let wd_poll = (call_timeout / 4).clamp(Duration::from_millis(10), Duration::from_millis(250));
    let wd_handle = std::thread::spawn(move || {
        let (lock, cvar) = &*wd_shutdown;
        loop {
            let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            if *guard {
                break;
            }
            let (guard, _) = cvar
                .wait_timeout(guard, wd_poll)
                .unwrap_or_else(|e| e.into_inner());
            if *guard {
                break;
            }
            drop(guard);

            let now = Instant::now();
            let expired: Vec<(String, Value)> = if let Ok(mut st) = wd_state.0.lock() {
                let ids: Vec<String> = st
                    .in_flight
                    .iter()
                    .filter(|(_, c)| now >= c.deadline)
                    .map(|(k, _)| k.clone())
                    .collect();
                ids.into_iter()
                    .filter_map(|id| st.in_flight.remove(&id).map(|c| (id, c.rpc_id)))
                    .collect()
            } else {
                Vec::new()
            };
            for (call_id, rpc_id) in expired {
                let _ = wd_out.send(jsonrpc_error(rpc_id, -32000, "tool call timed out"));
                let _ = wd_sock.send(BridgeToEngine::ToolCancel {
                    call_id,
                    reason: Some("timeout".into()),
                });
            }
        }
    });

    // Socket reader thread: receives tool sync updates and tool call results from Engine.
    let sr_state = state.clone();
    let sr_out = out_tx.clone();
    let sr_shutdown = shutdown.clone();
    let sock_read_handle = std::thread::spawn(move || {
        let mut r = BufReader::new(socket);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match r
                .by_ref()
                .take((MAX_LINE_BYTES + 1) as u64)
                .read_until(b'\n', &mut buf)
            {
                Ok(0) | Err(_) => break,
                Ok(_) if buf.len() > MAX_LINE_BYTES => break,
                Ok(_) => {}
            }
            let trimmed = buf.trim_ascii();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_slice::<BridgeFromEngine>(trimmed) else {
                continue;
            };
            match msg {
                BridgeFromEngine::ToolsSync { tools, notify } => {
                    let (lock, cvar) = &*sr_state;
                    let should_notify = if let Ok(mut st) = lock.lock() {
                        st.tools = tools;
                        if !st.initial_synced {
                            st.initial_synced = true;
                            cvar.notify_all();
                        }
                        notify && st.initialized
                    } else {
                        false
                    };
                    if should_notify {
                        let _ = sr_out.send(
                            json!({
                                "jsonrpc": "2.0",
                                "method": "notifications/tools/list_changed"
                            })
                            .to_string(),
                        );
                    }
                }
                BridgeFromEngine::ToolResult {
                    call_id,
                    content,
                    is_error,
                } => {
                    let rpc_id = sr_state
                        .0
                        .lock()
                        .ok()
                        .and_then(|mut st| st.in_flight.remove(&call_id))
                        .map(|c| c.rpc_id);
                    if let Some(id) = rpc_id {
                        let _ = sr_out.send(
                            json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": content,
                                    "isError": is_error,
                                }
                            })
                            .to_string(),
                        );
                    }
                }
            }
        }
        // Engine disconnected: mark disconnected, clear exposed tools, wake any initial-sync
        // waiters, fail all remaining in-flight tool calls, and emit `list_changed` so Claude Code
        // drops the now-dead tools.
        let (lock, cvar) = &*sr_state;
        let (orphaned, should_notify) = lock
            .lock()
            .ok()
            .map(|mut st| {
                st.disconnected = true;
                st.initial_synced = true;
                let had_tools = !st.tools.is_empty();
                st.tools.clear();
                cvar.notify_all();
                let orphaned: Vec<Value> = st.in_flight.drain().map(|(_, c)| c.rpc_id).collect();
                (orphaned, st.initialized && had_tools)
            })
            .unwrap_or_default();
        for rpc_id in orphaned {
            let _ = sr_out.send(jsonrpc_error(rpc_id, -32000, "ccrpc disconnected"));
        }
        if should_notify {
            let _ = sr_out.send(
                json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/tools/list_changed"
                })
                .to_string(),
            );
        }
        signal_shutdown(&sr_shutdown);
    });

    // Stdin reader loop (runs on the caller thread so EOF triggers clean teardown).
    let mut stdin_reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match stdin_reader
            .by_ref()
            .take((MAX_LINE_BYTES + 1) as u64)
            .read_until(b'\n', &mut buf)
        {
            Ok(0) | Err(_) => break,
            Ok(_) if buf.len() > MAX_LINE_BYTES => break,
            Ok(_) => {}
        }
        let trimmed = buf.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        let msg: Value = match serde_json::from_slice(trimmed) {
            Ok(v) => v,
            Err(_) => {
                let _ = out_tx.send(jsonrpc_error(Value::Null, -32700, "Parse error"));
                continue;
            }
        };
        handle_mcp_message(&msg, &state, &out_tx, &sock_tx, call_timeout);
    }

    // Stdin closed: cancel any still-in-flight tool calls on the Engine side and shut down.
    let remaining: Vec<String> = state
        .0
        .lock()
        .ok()
        .map(|mut st| st.in_flight.drain().map(|(k, _)| k).collect())
        .unwrap_or_default();
    for call_id in remaining {
        let _ = sock_tx.send(BridgeToEngine::ToolCancel {
            call_id,
            reason: Some("stdin closed".into()),
        });
    }
    signal_shutdown(&shutdown);
    drop(sock_tx);
    let _ = sock_write_handle.join();
    let _ = sock_read_handle.join();
    let _ = wd_handle.join();
    drop(out_tx);
    let _ = out_handle.join();
    Ok(())
}

fn wait_for_initial_sync(state: &(Mutex<BridgeState>, Condvar), timeout: Duration) {
    let (lock, cvar) = state;
    let Ok(mut st) = lock.lock() else { return };
    if st.initial_synced || st.disconnected {
        return;
    }
    let deadline = Instant::now() + timeout;
    while !st.initial_synced && !st.disconnected {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        let Ok((guard, res)) = cvar.wait_timeout(st, remaining) else {
            return;
        };
        st = guard;
        if res.timed_out() {
            break;
        }
    }
}

fn handle_mcp_message(
    msg: &Value,
    state: &Arc<(Mutex<BridgeState>, Condvar)>,
    out_tx: &Sender<String>,
    sock_tx: &Sender<BridgeToEngine>,
    call_timeout: Duration,
) {
    let Some(obj) = msg.as_object() else {
        let _ = out_tx.send(jsonrpc_error(Value::Null, -32600, "Invalid Request"));
        return;
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // Responses or malformed messages without `method` are ignored if no id.
        if let Some(id) = id {
            let _ = out_tx.send(jsonrpc_error(id, -32600, "Invalid Request"));
        }
        return;
    };
    let params = obj.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => {
            let version = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .unwrap_or(DEFAULT_MCP_PROTOCOL_VERSION);
            if let Ok(mut st) = state.0.lock() {
                st.initialized = true;
            }
            if let Some(id) = id {
                let _ = out_tx.send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": version,
                            "capabilities": {
                                "tools": {
                                    "listChanged": true
                                }
                            },
                            "serverInfo": {
                                "name": MCP_SERVER_NAME,
                                "version": env!("CARGO_PKG_VERSION")
                            }
                        }
                    })
                    .to_string(),
                );
            }
        }
        "notifications/initialized" => {
            if let Ok(mut st) = state.0.lock() {
                st.initialized = true;
            }
        }
        "ping" => {
            if let Some(id) = id {
                let _ = out_tx.send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {}
                    })
                    .to_string(),
                );
            }
        }
        "tools/list" => {
            wait_for_initial_sync(state, INITIAL_SYNC_TIMEOUT);
            let tools: Vec<Value> = state
                .0
                .lock()
                .map(|st| st.tools.iter().map(ToolDef::to_mcp_json).collect())
                .unwrap_or_default();
            if let Some(id) = id {
                let _ = out_tx.send(
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": tools
                        }
                    })
                    .to_string(),
                );
            }
        }
        "tools/call" => {
            let Some(id) = id else { return };
            let Some(name) = params.get("name").and_then(Value::as_str) else {
                let _ = out_tx.send(jsonrpc_error(id, -32602, "Missing tool name"));
                return;
            };
            let arguments = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| Value::Object(Map::new()));
            let tool_use_id = params
                .get("_meta")
                .and_then(|m| m.get("claudecode/toolUseId"))
                .and_then(Value::as_str)
                .map(str::to_string);

            wait_for_initial_sync(state, INITIAL_SYNC_TIMEOUT);

            let call_id = {
                let Ok(mut st) = state.0.lock() else {
                    let _ = out_tx.send(jsonrpc_error(id, -32603, "Internal lock error"));
                    return;
                };
                if st.disconnected {
                    let _ = out_tx.send(jsonrpc_error(id, -32000, "ccrpc disconnected"));
                    return;
                }
                if !st.tools.iter().any(|t| t.name == name) {
                    let _ =
                        out_tx.send(jsonrpc_error(id, -32602, &format!("Unknown tool: {name}")));
                    return;
                }
                st.next_seq += 1;
                let call_id = format!("mcp:{}", st.next_seq);
                st.in_flight.insert(
                    call_id.clone(),
                    InFlightCall {
                        rpc_id: id.clone(),
                        deadline: Instant::now() + call_timeout,
                    },
                );
                call_id
            };

            if sock_tx
                .send(BridgeToEngine::ToolCall {
                    call_id: call_id.clone(),
                    name: name.to_string(),
                    arguments,
                    tool_use_id,
                })
                .is_err()
            {
                if let Ok(mut st) = state.0.lock() {
                    st.in_flight.remove(&call_id);
                }
                let _ = out_tx.send(jsonrpc_error(id, -32000, "ccrpc disconnected"));
            }
        }
        "notifications/cancelled" => {
            let Some(req_id) = params.get("requestId") else {
                return;
            };
            let reason = params
                .get("reason")
                .and_then(Value::as_str)
                .map(str::to_string);
            let cancelled = if let Ok(mut st) = state.0.lock() {
                let key = st
                    .in_flight
                    .iter()
                    .find(|(_, c)| &c.rpc_id == req_id)
                    .map(|(k, _)| k.clone());
                key.and_then(|k| st.in_flight.remove(&k).map(|_| k))
            } else {
                None
            };
            if let Some(call_id) = cancelled {
                let _ = sock_tx.send(BridgeToEngine::ToolCancel { call_id, reason });
            }
        }
        _ => {
            if let Some(id) = id {
                let _ = out_tx.send(jsonrpc_error(
                    id,
                    -32601,
                    &format!("Method not found: {method}"),
                ));
            }
        }
    }
}

fn jsonrpc_error(id: Value, code: i32, message: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
    .to_string()
}

fn signal_shutdown(shutdown: &(Mutex<bool>, Condvar)) {
    if let Ok(mut guard) = shutdown.0.lock() {
        *guard = true;
        shutdown.1.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_tool(name: &str) -> ToolDef {
        ToolDef {
            name: name.into(),
            description: Some(format!("Tool {name}")),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string"}
                },
                "required": ["query"]
            }),
            annotations: None,
        }
    }

    struct BridgeHarness {
        server: McpBridgeServer,
        stdin_w: UnixStream,
        stdout_r: BufReader<UnixStream>,
        _dir: tempfile::TempDir,
        handle: Option<std::thread::JoinHandle<Result<()>>>,
    }

    impl BridgeHarness {
        fn start(initial_tools: Vec<ToolDef>, call_timeout: Duration) -> Self {
            Self::start_with_internal(initial_tools, None, call_timeout)
        }

        fn start_with_internal(
            initial_tools: Vec<ToolDef>,
            internal_tool: Option<ToolDef>,
            call_timeout: Duration,
        ) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let server = McpBridgeServer::start_with_internal(
                dir.path(),
                Path::new("/x/ccrpc"),
                initial_tools,
                internal_tool,
            )
            .unwrap();
            let (stdin_r, stdin_w) = UnixStream::pair().unwrap();
            let (stdout_r, stdout_w) = UnixStream::pair().unwrap();
            stdout_r
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let client_sock = UnixStream::connect(server.socket_path()).unwrap();
            let handle = std::thread::spawn(move || {
                serve_stdio(stdin_r, stdout_w, client_sock, call_timeout)
            });
            // Brief settle for initial ToolsSync to arrive before first tools/list.
            std::thread::sleep(Duration::from_millis(30));
            Self {
                server,
                stdin_w,
                stdout_r: BufReader::new(stdout_r),
                _dir: dir,
                handle: Some(handle),
            }
        }

        fn send(&mut self, v: Value) {
            let mut s = v.to_string();
            s.push('\n');
            self.stdin_w.write_all(s.as_bytes()).unwrap();
            self.stdin_w.flush().unwrap();
        }

        fn recv(&mut self) -> Value {
            let mut line = String::new();
            let n = self.stdout_r.read_line(&mut line).unwrap();
            assert!(n > 0, "unexpected EOF on bridge stdout");
            serde_json::from_str(&line).unwrap()
        }

        fn recv_event(&self, timeout: Duration) -> BridgeEvent {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if let Some(ev) = self.server.try_recv() {
                    return ev;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("timed out waiting for BridgeEvent");
        }

        fn initialize(&mut self) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {"protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1.0"}}
            }));
            let resp = self.recv();
            assert_eq!(resp["id"], 1);
            assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
            assert_eq!(resp["result"]["capabilities"]["tools"]["listChanged"], true);
            self.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        }

        fn close(mut self) {
            let _ = self.stdin_w.shutdown(std::net::Shutdown::Both);
            if let Some(h) = self.handle.take() {
                h.join().unwrap().unwrap();
            }
        }
    }

    #[test]
    fn initialize_tools_list_and_call_roundtrip_with_is_error() {
        let mut h = BridgeHarness::start(vec![sample_tool("echo_tool")], Duration::from_secs(5));
        h.initialize();

        h.send(json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let list = h.recv();
        assert_eq!(list["id"], 2);
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "echo_tool");
        assert!(tools[0]["inputSchema"].is_object());

        // Normal call
        h.send(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "echo_tool", "arguments": {"query": "hello"}}
        }));
        let BridgeEvent::ToolCall {
            client_id,
            call_id,
            name,
            arguments,
            ..
        } = h.recv_event(Duration::from_secs(2))
        else {
            panic!("expected ToolCall");
        };
        assert_eq!(name, "echo_tool");
        assert_eq!(arguments, json!({"query": "hello"}));
        assert!(
            h.server
                .send_result(
                    client_id,
                    call_id,
                    vec![json!({"type": "text", "text": "world"})],
                    false
                )
                .unwrap()
        );
        let res = h.recv();
        assert_eq!(res["id"], 3);
        assert_eq!(res["result"]["isError"], false);
        assert_eq!(res["result"]["content"][0]["text"], "world");

        // Error result (`isError: true`)
        h.send(json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {"name": "echo_tool", "arguments": {"query": "fail"}}
        }));
        let BridgeEvent::ToolCall {
            client_id, call_id, ..
        } = h.recv_event(Duration::from_secs(2))
        else {
            panic!("expected ToolCall");
        };
        assert!(
            h.server
                .send_result(
                    client_id,
                    call_id,
                    vec![json!({"type": "text", "text": "boom"})],
                    true
                )
                .unwrap()
        );
        let res = h.recv();
        assert_eq!(res["id"], 4);
        assert_eq!(res["result"]["isError"], true);
        assert_eq!(res["result"]["content"][0]["text"], "boom");

        h.close();
    }

    #[test]
    fn ping_and_concurrent_tools_call_do_not_block_stdio() {
        let mut h = BridgeHarness::start(
            vec![sample_tool("slow_a"), sample_tool("slow_b")],
            Duration::from_secs(5),
        );
        h.initialize();

        // Start call A and call B concurrently without answering either yet.
        h.send(json!({
            "jsonrpc": "2.0",
            "id": "call-a",
            "method": "tools/call",
            "params": {"name": "slow_a", "arguments": {"query": "a"}}
        }));
        h.send(json!({
            "jsonrpc": "2.0",
            "id": "call-b",
            "method": "tools/call",
            "params": {"name": "slow_b", "arguments": {"query": "b"}}
        }));
        // Send ping while both calls are still in flight.
        h.send(json!({"jsonrpc": "2.0", "id": "ping-1", "method": "ping"}));

        let ping_resp = h.recv();
        assert_eq!(ping_resp["id"], "ping-1");
        assert_eq!(ping_resp["result"], json!({}));

        let ev1 = h.recv_event(Duration::from_secs(2));
        let ev2 = h.recv_event(Duration::from_secs(2));
        let (c1, id1, n1) = match ev1 {
            BridgeEvent::ToolCall {
                client_id,
                call_id,
                name,
                ..
            } => (client_id, call_id, name),
            other => panic!("unexpected {other:?}"),
        };
        let (c2, id2, n2) = match ev2 {
            BridgeEvent::ToolCall {
                client_id,
                call_id,
                name,
                ..
            } => (client_id, call_id, name),
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!((n1.as_str(), n2.as_str()), ("slow_a", "slow_b"));

        // Reply to B first, then A (out-of-order completion).
        h.server
            .send_result(c2, id2, vec![json!({"type": "text", "text": "B"})], false)
            .unwrap();
        h.server
            .send_result(c1, id1, vec![json!({"type": "text", "text": "A"})], false)
            .unwrap();

        let r1 = h.recv();
        let r2 = h.recv();
        assert_eq!(r1["id"], "call-b");
        assert_eq!(r1["result"]["content"][0]["text"], "B");
        assert_eq!(r2["id"], "call-a");
        assert_eq!(r2["result"]["content"][0]["text"], "A");

        h.close();
    }

    #[test]
    fn notifications_cancelled_cancels_inflight_call_and_suppresses_late_reply() {
        let mut h = BridgeHarness::start(vec![sample_tool("slow_tool")], Duration::from_secs(5));
        h.initialize();

        h.send(json!({
            "jsonrpc": "2.0",
            "id": 42,
            "method": "tools/call",
            "params": {"name": "slow_tool", "arguments": {"query": "x"}}
        }));
        let BridgeEvent::ToolCall {
            client_id, call_id, ..
        } = h.recv_event(Duration::from_secs(2))
        else {
            panic!("expected ToolCall");
        };

        h.send(json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": {"requestId": 42, "reason": "user aborted"}
        }));

        let BridgeEvent::ToolCancel {
            call_id: cancel_id,
            reason,
            ..
        } = h.recv_event(Duration::from_secs(2))
        else {
            panic!("expected ToolCancel");
        };
        assert_eq!(cancel_id, call_id);
        assert_eq!(reason.as_deref(), Some("user aborted"));

        // A late result for the cancelled call must not be sent to stdout.
        h.server
            .send_result(
                client_id,
                call_id,
                vec![json!({"type": "text", "text": "late"})],
                false,
            )
            .unwrap();
        h.send(json!({"jsonrpc": "2.0", "id": 99, "method": "ping"}));
        let pong = h.recv();
        assert_eq!(pong["id"], 99);

        h.close();
    }

    #[test]
    fn runtime_tool_changes_emit_list_changed_notification() {
        let mut h = BridgeHarness::start(vec![], Duration::from_secs(5));
        h.initialize();

        h.server
            .register_tools(vec![sample_tool("dyn_tool")])
            .unwrap();
        let notif = h.recv();
        assert_eq!(notif["method"], "notifications/tools/list_changed");

        h.send(json!({"jsonrpc": "2.0", "id": 10, "method": "tools/list"}));
        let list = h.recv();
        assert_eq!(list["id"], 10);
        assert_eq!(list["result"]["tools"][0]["name"], "dyn_tool");

        h.server.unregister_tools(&["dyn_tool".into()]);
        let notif2 = h.recv();
        assert_eq!(notif2["method"], "notifications/tools/list_changed");

        h.send(json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"}));
        let list2 = h.recv();
        assert_eq!(list2["id"], 11);
        assert_eq!(list2["result"]["tools"].as_array().unwrap().len(), 0);

        h.close();
    }

    #[test]
    fn timeout_fails_inflight_call_and_notifies_engine() {
        let mut h = BridgeHarness::start(vec![sample_tool("hang")], Duration::from_millis(80));
        h.initialize();

        h.send(json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {"name": "hang", "arguments": {"query": "x"}}
        }));
        let BridgeEvent::ToolCall { call_id, .. } = h.recv_event(Duration::from_secs(2)) else {
            panic!("expected ToolCall");
        };

        let err = h.recv();
        assert_eq!(err["id"], 7);
        assert_eq!(err["error"]["code"], -32000);
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("timed out")
        );

        let BridgeEvent::ToolCancel {
            call_id: cancelled_id,
            reason,
            ..
        } = h.recv_event(Duration::from_secs(2))
        else {
            panic!("expected ToolCancel on timeout");
        };
        assert_eq!(cancelled_id, call_id);
        assert_eq!(reason.as_deref(), Some("timeout"));

        h.close();
    }

    #[test]
    fn engine_disconnect_fails_inflight_call_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let server =
            McpBridgeServer::start(dir.path(), Path::new("/x/ccrpc"), vec![sample_tool("t")])
                .unwrap();
        let (stdin_r, mut stdin_w) = UnixStream::pair().unwrap();
        let (stdout_r, stdout_w) = UnixStream::pair().unwrap();
        stdout_r
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let client_sock = UnixStream::connect(server.socket_path()).unwrap();
        let handle = std::thread::spawn(move || {
            serve_stdio(stdin_r, stdout_w, client_sock, Duration::from_secs(30))
        });
        std::thread::sleep(Duration::from_millis(30));

        let mut out = BufReader::new(stdout_r);
        let send = |w: &mut UnixStream, v: Value| {
            let mut s = v.to_string();
            s.push('\n');
            w.write_all(s.as_bytes()).unwrap();
            w.flush().unwrap();
        };
        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        );
        let mut line = String::new();
        out.read_line(&mut line).unwrap();

        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "t", "arguments": {}}}),
        );
        // Wait for server to receive ToolCall, then drop server to simulate ccrpc exit.
        let deadline = Instant::now() + Duration::from_secs(2);
        while server.try_recv().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        let sock_path = server.socket_path().to_path_buf();
        let cfg_path = server.config_path().to_path_buf();
        drop(server);

        line.clear();
        out.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["id"], 2);
        assert_eq!(err["error"]["code"], -32000);
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("disconnected")
        );
        assert!(!sock_path.exists());
        assert!(!cfg_path.exists());

        let _ = stdin_w.shutdown(std::net::Shutdown::Both);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn tools_list_waits_for_delayed_initial_tools_sync() {
        let (mut engine_sock, bridge_sock) = UnixStream::pair().unwrap();
        let (stdin_r, mut stdin_w) = UnixStream::pair().unwrap();
        let (stdout_r, stdout_w) = UnixStream::pair().unwrap();
        stdout_r
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let handle = std::thread::spawn(move || {
            serve_stdio(stdin_r, stdout_w, bridge_sock, Duration::from_secs(5))
        });

        let mut out = BufReader::new(stdout_r);
        let send = |w: &mut UnixStream, v: Value| {
            let mut s = v.to_string();
            s.push('\n');
            w.write_all(s.as_bytes()).unwrap();
            w.flush().unwrap();
        };

        // Send initialize + tools/list BEFORE Engine has sent initial ToolsSync.
        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        );
        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        );

        // `initialize` responds immediately without blocking on ToolsSync.
        let mut line = String::new();
        out.read_line(&mut line).unwrap();
        let init_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(init_resp["id"], 1);

        // Deliver initial ToolsSync slightly after tools/list arrived on stdin.
        std::thread::sleep(Duration::from_millis(50));
        let mut sync_bytes = serde_json::to_vec(&BridgeFromEngine::ToolsSync {
            tools: vec![sample_tool("delayed_tool")],
            notify: false,
        })
        .unwrap();
        sync_bytes.push(b'\n');
        engine_sock.write_all(&sync_bytes).unwrap();
        engine_sock.flush().unwrap();

        line.clear();
        out.read_line(&mut line).unwrap();
        let list_resp: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(list_resp["id"], 2);
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "delayed_tool");

        let _ = stdin_w.shutdown(std::net::Shutdown::Both);
        drop(engine_sock);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn tools_call_after_engine_disconnect_fails_immediately() {
        let dir = tempfile::tempdir().unwrap();
        let server =
            McpBridgeServer::start(dir.path(), Path::new("/x/ccrpc"), vec![sample_tool("t")])
                .unwrap();
        let (stdin_r, mut stdin_w) = UnixStream::pair().unwrap();
        let (stdout_r, stdout_w) = UnixStream::pair().unwrap();
        stdout_r
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let client_sock = UnixStream::connect(server.socket_path()).unwrap();
        // Long call timeout so a hang would hit the 2s stdout read timeout.
        let handle = std::thread::spawn(move || {
            serve_stdio(stdin_r, stdout_w, client_sock, Duration::from_secs(600))
        });

        let mut out = BufReader::new(stdout_r);
        let send = |w: &mut UnixStream, v: Value| {
            let mut s = v.to_string();
            s.push('\n');
            w.write_all(s.as_bytes()).unwrap();
            w.flush().unwrap();
        };

        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        );
        let mut line = String::new();
        out.read_line(&mut line).unwrap();

        // Confirm initial tool sync completed before disconnect.
        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
        );
        line.clear();
        out.read_line(&mut line).unwrap();
        let list: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(list["result"]["tools"][0]["name"], "t");

        // Engine disconnects before any tools/call arrives.
        drop(server);

        // Disconnect clears exposed tools and notifies Claude Code via list_changed.
        line.clear();
        out.read_line(&mut line).unwrap();
        let notif: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(notif["method"], "notifications/tools/list_changed");

        // Subsequent tools/list returns empty tools.
        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"}),
        );
        line.clear();
        out.read_line(&mut line).unwrap();
        let empty_list: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(empty_list["id"], 3);
        assert_eq!(empty_list["result"]["tools"], json!([]));

        // New tools/call arriving after disconnect must fail immediately (not wait 600s).
        send(
            &mut stdin_w,
            json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "t", "arguments": {}}}),
        );
        line.clear();
        out.read_line(&mut line).unwrap();
        let err: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(err["id"], 4);
        assert_eq!(err["error"]["code"], -32000);
        assert!(
            err["error"]["message"]
                .as_str()
                .unwrap()
                .contains("disconnected")
        );

        let _ = stdin_w.shutdown(std::net::Shutdown::Both);
        handle.join().unwrap().unwrap();
    }

    #[test]
    fn cjk_arguments_spanning_8k_buffer_chunks_do_not_break_bridge() {
        let mut h = BridgeHarness::start(vec![sample_tool("cjk_tool")], Duration::from_secs(5));
        h.initialize();

        let cjk = "汉".repeat(5000);
        for pad in 0..=2usize {
            let payload = format!("{}{cjk}", "a".repeat(pad));
            h.send(json!({
                "jsonrpc": "2.0",
                "id": 100 + pad,
                "method": "tools/call",
                "params": {"name": "cjk_tool", "arguments": {"query": payload}}
            }));
            let BridgeEvent::ToolCall {
                client_id,
                call_id,
                name,
                arguments,
                ..
            } = h.recv_event(Duration::from_secs(2))
            else {
                panic!("expected ToolCall for pad={pad}");
            };
            assert_eq!(name, "cjk_tool");
            assert_eq!(arguments["query"], payload);
            assert!(
                h.server
                    .send_result(
                        client_id,
                        call_id,
                        vec![text_content(&format!("ok-{pad}"))],
                        false
                    )
                    .unwrap()
            );
            let resp = h.recv();
            assert_eq!(resp["id"], 100 + pad);
            assert_eq!(resp["result"]["content"][0]["text"], format!("ok-{pad}"));
        }

        h.close();
    }

    #[test]
    fn oversized_tool_result_and_tool_sync_are_rejected_without_disconnecting() {
        let mut h = BridgeHarness::start(vec![sample_tool("big_tool")], Duration::from_secs(5));
        h.initialize();

        // 16 MiB text exceeds MAX_LINE_BYTES once wrapped in BridgeFromEngine JSON + '\n'.
        let huge_text = "x".repeat(MAX_LINE_BYTES);
        assert!(
            check_tool_result_size("mcp:1", &[text_content(&huge_text)], false).is_err(),
            "16 MiB tool result must be rejected before sending"
        );

        h.send(json!({
            "jsonrpc": "2.0",
            "id": 50,
            "method": "tools/call",
            "params": {"name": "big_tool", "arguments": {"query": "q"}}
        }));
        let BridgeEvent::ToolCall {
            client_id, call_id, ..
        } = h.recv_event(Duration::from_secs(2))
        else {
            panic!("expected ToolCall");
        };

        // Oversized send_result fails without breaking the connection; a normal result still works.
        assert!(
            h.server
                .send_result(
                    client_id,
                    call_id.clone(),
                    vec![text_content(&huge_text)],
                    false
                )
                .is_err()
        );
        assert!(
            h.server
                .send_result(client_id, call_id, vec![text_content("small-ok")], false)
                .unwrap()
        );
        let resp = h.recv();
        assert_eq!(resp["id"], 50);
        assert_eq!(resp["result"]["content"][0]["text"], "small-ok");

        // Oversized set_tools / register_tools fail and leave existing tools untouched.
        let huge_tool = ToolDef {
            name: "huge_desc".into(),
            description: Some(huge_text),
            input_schema: default_input_schema(),
            annotations: None,
        };
        assert!(h.server.set_tools(vec![huge_tool.clone()]).is_err());
        assert!(h.server.register_tools(vec![huge_tool]).is_err());
        assert_eq!(h.server.tools().len(), 1);
        assert_eq!(h.server.tools()[0].name, "big_tool");

        h.close();
    }

    #[test]
    fn tool_def_rejects_invalid_input_schema_and_accepts_omitted() {
        for bad in [
            json!({"name": "t", "input_schema": {}}),
            json!({"name": "t", "input_schema": {"type": "array"}}),
            json!({"name": "t", "input_schema": {"type": "object", "properties": []}}),
            json!({"name": "t", "input_schema": {"type": "object", "required": "query"}}),
            json!({"name": "t", "input_schema": {"type": "object", "required": [1]}}),
        ] {
            assert!(
                ToolDef::from_json_value(&bad, "test").is_err(),
                "expected invalid schema to fail: {bad}"
            );
        }

        let omitted = ToolDef::from_json_value(&json!({"name": "t"}), "test").unwrap();
        assert_eq!(omitted.input_schema, default_input_schema());

        let valid = ToolDef::from_json_value(
            &json!({
                "name": "t",
                "input_schema": {
                    "type": "object",
                    "properties": {"query": {"type": "string"}},
                    "required": ["query"]
                }
            }),
            "test",
        )
        .unwrap();
        assert_eq!(valid.name, "t");
    }

    #[test]
    fn validate_tool_name_enforces_charset_and_116_char_limit() {
        assert!(validate_tool_name("foo_bar-1").is_ok());
        assert!(validate_tool_name(&"a".repeat(116)).is_ok());
        assert!(validate_tool_name("").is_err());
        assert!(validate_tool_name("x.y").is_err());
        assert!(validate_tool_name(&"a".repeat(117)).is_err());
        assert!(validate_tool_name("bad name").is_err());
        assert!(validate_user_tool_name(STRUCTURED_OUTPUT_TOOL_NAME).is_err());
        assert!(
            ToolDef::from_json_value(&json!({"name": STRUCTURED_OUTPUT_TOOL_NAME}), "test")
                .is_err()
        );
    }

    #[test]
    fn internal_structured_output_tool_is_isolated_from_user_tools() {
        let internal = ToolDef {
            name: STRUCTURED_OUTPUT_TOOL_NAME.into(),
            description: Some("Return structured output".into()),
            input_schema: default_input_schema(),
            annotations: Some(json!({"readOnlyHint": true})),
        };
        let mut h = BridgeHarness::start_with_internal(
            vec![sample_tool("user_a")],
            Some(internal),
            Duration::from_secs(5),
        );
        h.initialize();

        // `tools()` only exposes user tools, never the internal structured_output tool.
        assert_eq!(
            h.server
                .tools()
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            vec!["user_a"]
        );

        // `tools/list` on the MCP bridge exposes both user tools and structured_output (with annotations).
        h.send(json!({"jsonrpc": "2.0", "id": 10, "method": "tools/list"}));
        let list = h.recv();
        let tools_arr = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools_arr
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(names, vec!["user_a", STRUCTURED_OUTPUT_TOOL_NAME]);
        assert_eq!(tools_arr[1]["annotations"], json!({"readOnlyHint": true}));
        assert!(tools_arr[0].get("annotations").is_none());

        // User tool mutations (register, set, unregister) never drop or overwrite internal_tool.
        h.server
            .register_tools(vec![sample_tool("user_b")])
            .unwrap();
        let _ = h.recv(); // list_changed
        h.server.set_tools(vec![sample_tool("user_c")]).unwrap();
        let _ = h.recv(); // list_changed
        h.server.unregister_tools(&["user_c".to_string()]);
        let _ = h.recv(); // list_changed
        assert!(h.server.tools().is_empty());

        h.send(json!({"jsonrpc": "2.0", "id": 11, "method": "tools/list"}));
        let list = h.recv();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(names, vec![STRUCTURED_OUTPUT_TOOL_NAME]);

        // `_meta["claudecode/toolUseId"]` is forwarded in BridgeEvent::ToolCall.
        h.send(json!({
            "jsonrpc": "2.0",
            "id": 12,
            "method": "tools/call",
            "params": {
                "name": STRUCTURED_OUTPUT_TOOL_NAME,
                "arguments": {"ok": true},
                "_meta": {"claudecode/toolUseId": "toolu_sub_42"}
            }
        }));
        let ev = h.recv_event(Duration::from_secs(2));
        match ev {
            BridgeEvent::ToolCall {
                client_id,
                call_id,
                name,
                arguments,
                tool_use_id,
            } => {
                assert_eq!(name, STRUCTURED_OUTPUT_TOOL_NAME);
                assert_eq!(arguments, json!({"ok": true}));
                assert_eq!(tool_use_id.as_deref(), Some("toolu_sub_42"));
                assert!(
                    h.server
                        .send_result(client_id, call_id, vec![text_content("ok")], false)
                        .unwrap()
                );
            }
            other => panic!("expected ToolCall, got {other:?}"),
        }
        let resp = h.recv();
        assert_eq!(resp["id"], 12);
        assert_eq!(resp["result"]["isError"], false);

        h.close();
    }
}
