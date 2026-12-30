//! JSONL-bridged custom tool MCP server (ADR-0006).
//!
//! When `--mcp-bridge`, `--tool`, or `--json-schema` is active, `ccrpc` starts a private
//! [`McpBridgeServer`] Unix socket and passes a temporary `--mcp-config` JSON file to Claude Code
//! pointing at `ccrpc mcp-bridge --socket <path>`. Claude Code speaks standard stdio MCP
//! (JSON-RPC 2.0) to `ccrpc mcp-bridge`, which relays `tools/list` and `tools/call` over the Unix
//! socket to the controlling `ccrpc` process, which in turn emits `tool_call` events over JSONL
//! and waits for `answer_tool_call` commands (or handles built-in tools like `StructuredOutput`
//! internally).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::wake::Wake;

/// Name of the MCP server exposed to Claude Code (`mcp__ccrpc__<tool>`).
pub const MCP_SERVER_NAME: &str = "ccrpc";

static BRIDGE_SEQ: AtomicU64 = AtomicU64::new(1);

/// A custom tool definition exposed over the MCP bridge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(
        rename = "inputSchema",
        alias = "input_schema",
        default = "default_input_schema"
    )]
    pub input_schema: Value,
}

#[derive(Serialize)]
struct DefaultInputSchema {
    #[serde(rename = "type")]
    kind: &'static str,
    properties: serde_json::Map<String, Value>,
}

fn default_input_schema() -> Value {
    serde_json::to_value(DefaultInputSchema {
        kind: "object",
        properties: serde_json::Map::new(),
    })
    .unwrap_or(Value::Null)
}

impl ToolDef {
    /// Parses a `--tool` specification: either an inline JSON object or `@path/to/tool.json`.
    pub fn parse_spec(raw: &str) -> Result<Self> {
        let content = if let Some(path) = raw.strip_prefix('@') {
            std::fs::read_to_string(path).with_context(|| format!("读不了工具定义文件 {path}"))?
        } else {
            raw.to_string()
        };
        let def: ToolDef =
            serde_json::from_str(&content).context("工具定义不是合法的 JSON（需要 name 字段）")?;
        def.validate()?;
        Ok(def)
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            bail!("工具名不能为空");
        }
        if !self
            .name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        {
            bail!("工具名 {} 只能包含字母、数字、_ 或 -", self.name);
        }
        if !self.input_schema.is_object() {
            bail!("工具 {} 的 input_schema 必须是 JSON 对象", self.name);
        }
        Ok(())
    }
}

/// An incoming `tools/call` from Claude Code waiting for a result.
pub struct ToolCallMsg {
    pub tool_name: String,
    pub arguments: Value,
    pub reply: UnixStream,
}

/// Typed MCP text content block.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TextContent {
    #[serde(rename = "type")]
    pub kind: String,
    pub text: String,
}

impl TextContent {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            kind: "text".into(),
            text: text.into(),
        }
    }
}

/// Normalizes a caller-provided `answer_tool_call.content` (string or array of content blocks)
/// into a JSON array of MCP content blocks.
pub fn normalize_tool_content(content: Value) -> Value {
    match content {
        Value::String(s) => serde_json::to_value(vec![TextContent::new(s)]).unwrap_or(json!([])),
        Value::Array(arr) => Value::Array(arr),
        other => {
            serde_json::to_value(vec![TextContent::new(other.to_string())]).unwrap_or(json!([]))
        }
    }
}

/// Sends a tool call result back to the waiting `ccrpc mcp-bridge` process.
pub fn send_tool_result(
    mut stream: UnixStream,
    content: Value,
    is_error: bool,
) -> std::io::Result<()> {
    let payload = BridgeCallReply {
        content: normalize_tool_content(content),
        is_error,
    };
    let line = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into());
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeReq {
    op: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeListReply {
    tools: Vec<ToolDef>,
}

#[derive(Debug, Serialize, Deserialize)]
struct BridgeCallReply {
    content: Value,
    #[serde(rename = "isError", default)]
    is_error: bool,
}

#[derive(Debug, Serialize)]
struct McpConfigFile {
    #[serde(rename = "mcpServers")]
    mcp_servers: std::collections::BTreeMap<String, McpServerEntry>,
}

#[derive(Debug, Serialize)]
struct McpServerEntry {
    command: String,
    args: Vec<String>,
}

/// Private Unix-socket server inside `ccrpc` that backs the stdio `ccrpc mcp-bridge` subprocess.
pub struct McpBridgeServer {
    socket_path: PathBuf,
    config_path: PathBuf,
    rx: Receiver<ToolCallMsg>,
    tools: Arc<RwLock<Vec<ToolDef>>>,
    stop: Arc<AtomicBool>,
}

impl McpBridgeServer {
    /// Starts the bridge server and writes a temporary `--mcp-config` JSON file.
    pub fn start(state_dir: &Path, wake: Arc<Wake>, initial_tools: Vec<ToolDef>) -> Result<Self> {
        let dir = state_dir.join("mcp");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("建不了 MCP 状态目录 {}", dir.display()))?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));

        let seq = BRIDGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let socket_path = dir.join(format!("{pid}-{seq}.sock"));
        let config_path = dir.join(format!("{pid}-{seq}.mcp.json"));
        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_file(&config_path);

        let listener = UnixListener::bind(&socket_path)
            .with_context(|| format!("监听不了 MCP 桥接 socket {}", socket_path.display()))?;
        let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));

        let exe = std::env::current_exe()
            .context("找不到当前 ccrpc 可执行文件路径")?
            .to_string_lossy()
            .into_owned();
        let mut servers = std::collections::BTreeMap::new();
        servers.insert(
            MCP_SERVER_NAME.to_string(),
            McpServerEntry {
                command: exe,
                args: vec![
                    "mcp-bridge".into(),
                    "--socket".into(),
                    socket_path.to_string_lossy().into_owned(),
                ],
            },
        );
        let cfg = McpConfigFile {
            mcp_servers: servers,
        };
        std::fs::write(&config_path, serde_json::to_vec_pretty(&cfg)?)
            .with_context(|| format!("写不了 MCP 配置文件 {}", config_path.display()))?;
        let _ = std::fs::set_permissions(&config_path, std::fs::Permissions::from_mode(0o600));

        let (tx, rx) = mpsc::channel();
        let tools = Arc::new(RwLock::new(initial_tools));
        let stop = Arc::new(AtomicBool::new(false));
        let tools_t = tools.clone();
        let stop_t = stop.clone();

        std::thread::spawn(move || {
            for conn in listener.incoming() {
                if stop_t.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = conn else { continue };
                let (tx, wake, tools_t) = (tx.clone(), wake.clone(), tools_t.clone());
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut line = String::new();
                    let read_ok = {
                        let mut reader = BufReader::new(&stream);
                        reader.read_line(&mut line).is_ok() && !line.is_empty()
                    };
                    if !read_ok {
                        return;
                    }
                    let Ok(req) = serde_json::from_str::<BridgeReq>(&line) else {
                        return;
                    };
                    match req.op.as_str() {
                        "list" => {
                            let list = tools_t.read().map(|g| g.clone()).unwrap_or_default();
                            let reply = BridgeListReply { tools: list };
                            if let Ok(s) = serde_json::to_string(&reply) {
                                let _ = stream.write_all(s.as_bytes());
                                let _ = stream.write_all(b"\n");
                                let _ = stream.flush();
                            }
                        }
                        "call" => {
                            let _ = stream.set_read_timeout(None);
                            let tool_name = req.name.unwrap_or_default();
                            let arguments = req.arguments.unwrap_or_else(|| json!({}));
                            if tx
                                .send(ToolCallMsg {
                                    tool_name,
                                    arguments,
                                    reply: stream,
                                })
                                .is_ok()
                            {
                                wake.bump();
                            }
                        }
                        _ => {}
                    }
                });
            }
        });

        Ok(Self {
            socket_path,
            config_path,
            rx,
            tools,
            stop,
        })
    }

    pub fn mcp_config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub fn set_tools(&self, new_tools: Vec<ToolDef>) {
        if let Ok(mut g) = self.tools.write() {
            *g = new_tools;
        }
    }

    pub fn upsert_tool(&self, tool: ToolDef) {
        if let Ok(mut g) = self.tools.write() {
            if let Some(existing) = g.iter_mut().find(|t| t.name == tool.name) {
                *existing = tool;
            } else {
                g.push(tool);
            }
        }
    }

    pub fn remove_tool(&self, name: &str) {
        if let Ok(mut g) = self.tools.write() {
            g.retain(|t| t.name != name);
        }
    }

    pub fn tools(&self) -> Vec<ToolDef> {
        self.tools.read().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn try_recv(&self) -> Option<ToolCallMsg> {
        self.rx.try_recv().ok()
    }
}

impl Drop for McpBridgeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = UnixStream::connect(&self.socket_path);
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.config_path);
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcSuccess {
    jsonrpc: &'static str,
    id: Value,
    result: Value,
}

#[derive(Debug, Serialize)]
struct JsonRpcErrorObj {
    code: i64,
    message: String,
}

#[derive(Debug, Serialize)]
struct JsonRpcFailure {
    jsonrpc: &'static str,
    id: Value,
    error: JsonRpcErrorObj,
}

fn rpc_ok(id: Value, result: Value) -> String {
    serde_json::to_string(&JsonRpcSuccess {
        jsonrpc: "2.0",
        id,
        result,
    })
    .unwrap_or_else(|_| "{}".into())
}

fn rpc_err(id: Value, code: i64, message: impl Into<String>) -> String {
    serde_json::to_string(&JsonRpcFailure {
        jsonrpc: "2.0",
        id,
        error: JsonRpcErrorObj {
            code,
            message: message.into(),
        },
    })
    .unwrap_or_else(|_| "{}".into())
}

fn socket_list_tools(socket: &Path) -> Result<Vec<ToolDef>> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("连不上 MCP 桥接 socket {}", socket.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let req = BridgeReq {
        op: "list".into(),
        name: None,
        arguments: None,
    };
    let line = serde_json::to_string(&req)?;
    stream.write_all(line.as_bytes())?;
    stream.write_all(b"\n")?;
    stream.flush()?;
    let mut resp = String::new();
    BufReader::new(&stream).read_line(&mut resp)?;
    let reply: BridgeListReply = serde_json::from_str(&resp)?;
    Ok(reply.tools)
}

fn socket_call_tool(socket: &Path, name: String, arguments: Value) -> BridgeCallReply {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return BridgeCallReply {
            content: normalize_tool_content(Value::String(
                "ccrpc MCP bridge socket is unavailable".into(),
            )),
            is_error: true,
        };
    };
    let req = BridgeReq {
        op: "call".into(),
        name: Some(name),
        arguments: Some(arguments),
    };
    let Ok(line) = serde_json::to_string(&req) else {
        return BridgeCallReply {
            content: normalize_tool_content(Value::String("failed to serialize tool call".into())),
            is_error: true,
        };
    };
    if stream.write_all(line.as_bytes()).is_err()
        || stream.write_all(b"\n").is_err()
        || stream.flush().is_err()
    {
        return BridgeCallReply {
            content: normalize_tool_content(Value::String(
                "failed to send tool call to ccrpc".into(),
            )),
            is_error: true,
        };
    }
    let mut resp = String::new();
    if BufReader::new(&stream).read_line(&mut resp).is_err() || resp.trim().is_empty() {
        return BridgeCallReply {
            content: normalize_tool_content(Value::String(
                "ccrpc closed the tool call without a response".into(),
            )),
            is_error: true,
        };
    }
    serde_json::from_str::<BridgeCallReply>(&resp).unwrap_or_else(|_| BridgeCallReply {
        content: normalize_tool_content(Value::String("invalid tool response from ccrpc".into())),
        is_error: true,
    })
}

/// Handles one stdio MCP JSON-RPC 2.0 request line, returning an optional response line.
pub fn handle_rpc_line(socket: &Path, line: &str) -> Option<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
        Ok(r) => r,
        Err(e) => return Some(rpc_err(Value::Null, -32700, format!("parse error: {e}"))),
    };
    // JSON-RPC notifications have no `id` and expect no reply.
    let id = req.id?;
    match req.method.as_str() {
        "initialize" => {
            let version = req
                .params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2024-11-05");
            Some(rpc_ok(
                id,
                json!({
                    "protocolVersion": version,
                    "capabilities": {
                        "tools": { "listChanged": true }
                    },
                    "serverInfo": {
                        "name": MCP_SERVER_NAME,
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ))
        }
        "ping" => Some(rpc_ok(id, json!({}))),
        "tools/list" => match socket_list_tools(socket) {
            Ok(tools) => Some(rpc_ok(id, json!({ "tools": tools }))),
            Err(e) => Some(rpc_err(id, -32603, format!("tools/list failed: {e}"))),
        },
        "tools/call" => {
            let name = req
                .params
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if name.is_empty() {
                return Some(rpc_err(id, -32602, "missing tool name"));
            }
            let arguments = req
                .params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let reply = socket_call_tool(socket, name, arguments);
            Some(rpc_ok(
                id,
                serde_json::to_value(reply).unwrap_or_else(|_| json!({})),
            ))
        }
        other => Some(rpc_err(id, -32601, format!("method not found: {other}"))),
    }
}

/// Entrypoint for `ccrpc mcp-bridge --socket <path>`.
pub fn run_bridge(args: &[String]) -> Result<()> {
    let mut socket: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--socket" => {
                socket = Some(PathBuf::from(
                    it.next().context("--socket 需要 socket 路径")?,
                ));
            }
            other => bail!("用法：ccrpc mcp-bridge --socket <path>（未知参数 {other}）"),
        }
    }
    let Some(socket) = socket else {
        bail!("用法：ccrpc mcp-bridge --socket <path>");
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if let Some(resp) = handle_rpc_line(&socket, &line) {
            if writeln!(out, "{resp}").is_err() || out.flush().is_err() {
                break;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_tool_spec_inline_and_file() {
        let t = ToolDef::parse_spec(
            r#"{"name":"lookup_user","description":"Find a user","input_schema":{"type":"object","properties":{"id":{"type":"string"}}}}"#,
        )
        .unwrap();
        assert_eq!(t.name, "lookup_user");
        assert_eq!(t.description, "Find a user");
        assert!(t.input_schema.is_object());

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("tool.json");
        std::fs::write(
            &file,
            r#"{"name":"calc","description":"Math","inputSchema":{"type":"object"}}"#,
        )
        .unwrap();
        let t2 = ToolDef::parse_spec(&format!("@{}", file.display())).unwrap();
        assert_eq!(t2.name, "calc");

        assert!(ToolDef::parse_spec(r#"{"name":"bad name"}"#).is_err());
    }

    #[test]
    fn mcp_bridge_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let wake = Wake::new();
        let tool = ToolDef {
            name: "echo".into(),
            description: "Echo input".into(),
            input_schema: json!({"type": "object", "properties": {"msg": {"type": "string"}}}),
        };
        let server = McpBridgeServer::start(dir.path(), wake, vec![tool.clone()]).unwrap();
        assert!(server.mcp_config_path().exists());
        let sock = server.socket_path().to_path_buf();

        // initialize + notification + ping
        let init = handle_rpc_line(
            &sock,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05"}}"#,
        )
        .unwrap();
        let init_v: Value = serde_json::from_str(&init).unwrap();
        assert_eq!(init_v["result"]["serverInfo"]["name"], MCP_SERVER_NAME);
        assert!(
            handle_rpc_line(
                &sock,
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#
            )
            .is_none()
        );
        let ping = handle_rpc_line(&sock, r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&ping).unwrap()["result"],
            json!({})
        );

        // tools/list
        let list =
            handle_rpc_line(&sock, r#"{"jsonrpc":"2.0","id":3,"method":"tools/list"}"#).unwrap();
        let list_v: Value = serde_json::from_str(&list).unwrap();
        assert_eq!(list_v["result"]["tools"][0]["name"], "echo");

        // tools/call round-trip
        let sock2 = sock.clone();
        let caller = std::thread::spawn(move || {
            handle_rpc_line(
                &sock2,
                r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"echo","arguments":{"msg":"hi"}}}"#,
            )
            .unwrap()
        });
        let msg = loop {
            if let Some(m) = server.try_recv() {
                break m;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(msg.tool_name, "echo");
        assert_eq!(msg.arguments["msg"], "hi");
        send_tool_result(msg.reply, Value::String("echoed: hi".into()), false).unwrap();

        let call_resp: Value = serde_json::from_str(&caller.join().unwrap()).unwrap();
        assert_eq!(call_resp["result"]["isError"], false);
        assert_eq!(call_resp["result"]["content"][0]["text"], "echoed: hi");

        // Dynamic tool update
        server.set_tools(vec![]);
        let list2 =
            handle_rpc_line(&sock, r#"{"jsonrpc":"2.0","id":5,"method":"tools/list"}"#).unwrap();
        let list2_v: Value = serde_json::from_str(&list2).unwrap();
        assert_eq!(list2_v["result"]["tools"], json!([]));

        let cfg_path = server.mcp_config_path().to_path_buf();
        drop(server);
        assert!(!sock.exists());
        assert!(!cfg_path.exists());
    }
}
