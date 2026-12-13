//! MCP (Model Context Protocol) client — connect to MCP servers over stdio,
//! discover their tools, and expose them as native agent tools.
//!
//! ## Architecture
//!
//! ```text
//! Config.toml → McpClientManager
//!   ├── Server "filesystem" → StdioTransport (process)
//!   │   ├── initialize     ← JSON-RPC handshake
//!   │   ├── tools/list     ← discover tools
//!   │   └── tools/call     ← invoke on demand
//!   └── Server "github"  → StdioTransport (process)
//!       └── ...
//!
//! ToolRegistry ← McpTool (implements Tool trait)
//!   ├── mcp__filesystem__read_file
//!   ├── mcp__filesystem__write_file
//!   └── mcp__github__search_repos
//! ```
//!
//! Tool names are prefixed: `mcp__<server>__<tool>` to avoid conflicts.

pub mod channel;
pub mod http;
pub mod protocol;
pub mod sse;
pub mod tool;
pub mod transport;

pub use channel::McpChannel;
pub use tool::McpTool;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

use self::http::StreamableHttpTransport;
use self::protocol::{
    ClientCapabilities, ClientInfo, ContentItem, InitializeParams, InitializeResult,
    JsonRpcResponse, ToolCallParams, ToolCallResult, ToolsCapability, ToolsListResult,
};
use self::sse::SseTransport;
use self::transport::StdioTransport;

/// Backward-compatible transport enum.
/// New code uses `McpServerConfig` directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum McpTransport {
    Stdio,
    Sse,
}

// ── Config ───────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpConfig {
    /// List of MCP servers to connect to.
    #[serde(default)]
    pub servers: Vec<McpServerConfig>,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            servers: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    /// Transport: "stdio", "sse", or "http". Defaults to "stdio".
    #[serde(default = "default_transport")]
    pub transport: String,
    /// For stdio: the command to spawn.
    #[serde(default)]
    pub command: String,
    /// For stdio: command-line arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// For sse/http: the base URL of the MCP server.
    #[serde(default)]
    pub url: String,
    /// Environment variables to pass to the server process (stdio only).
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// HTTP headers for remote transports (sse/http), e.g. Authorization.
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_transport() -> String {
    "stdio".to_string()
}

fn default_true() -> bool {
    true
}

// ── Tool definition ──────────────────────────────────────────────────

/// A tool discovered from an MCP server.
#[derive(Debug, Clone)]
pub struct McpToolDef {
    pub server: String,
    pub name: String,
    pub description: String,
    pub parameters: Value,
}

impl McpToolDef {
    /// Full qualified name: `mcp__<server>__<tool>`
    pub fn qualified_name(&self) -> String {
        format!("mcp__{}__{}", self.server, self.name)
    }
}

// ── Server connection ────────────────────────────────────────────────

/// A connected MCP server — holds the transport + discovered tools.
enum Transport {
    Stdio(StdioTransport),
    Sse(SseTransport),
    Http(StreamableHttpTransport),
}

struct McpConnection {
    config: McpServerConfig,
    transport: Transport,
    tools: Vec<McpToolDef>,
}

// ── Client Manager ───────────────────────────────────────────────────

/// Manages connections to multiple MCP servers.
///
/// Usage:
/// ```ignore
/// let mut manager = McpClientManager::new();
/// manager.add_server(McpServerConfig { ... });
/// manager.connect_all().await?;
/// let tools = manager.all_tools();
/// // Register tools into ToolRegistry
/// ```
pub struct McpClientManager {
    servers: Vec<McpServerConfig>,
    connections: HashMap<String, Arc<McpConnection>>,
}

impl McpClientManager {
    pub fn new() -> Self {
        Self {
            servers: Vec::new(),
            connections: HashMap::new(),
        }
    }

    /// Add a server configuration.
    pub fn add_server(&mut self, config: McpServerConfig) {
        self.servers.push(config);
    }

    /// Load servers from config.
    pub fn from_config(config: &McpConfig) -> Self {
        let mut manager = Self::new();
        for server in &config.servers {
            if server.enabled {
                manager.add_server(server.clone());
            }
        }
        manager
    }

    /// Number of configured servers.
    pub fn server_count(&self) -> usize {
        self.servers.len()
    }

    /// Connect to all configured servers in parallel and discover their tools.
    /// Returns (server_name → Vec<error_messages>) for partial failures.
    pub async fn connect_all(&mut self) -> HashMap<String, Vec<String>> {
        let mut errors = HashMap::new();
        let configs = self.servers.clone();

        let results = futures::future::join_all(configs.into_iter().map(|config| async move {
            let name = config.name.clone();
            let res = Self::connect_one(&config).await;
            (name, res)
        }))
        .await;

        for (name, outcome) in results {
            match outcome {
                Ok(conn) => {
                    let tool_count = conn.tools.len();
                    tracing::info!(server = %name, tool_count, "MCP server connected");
                    self.connections.insert(name, Arc::new(conn));
                }
                Err(e) => {
                    let msg = format!("{}", e);
                    tracing::warn!(server = %name, error = %msg, "MCP server connection failed");
                    errors.entry(name).or_insert_with(Vec::new).push(msg);
                }
            }
        }

        errors
    }

    /// Connect to a single MCP server.
    async fn connect_one(config: &McpServerConfig) -> Result<McpConnection> {
        let transport = match config.transport.as_str() {
            "sse" => {
                let sse = SseTransport::new(&config.url, &config.headers)?;
                sse.connect().await?;
                Transport::Sse(sse)
            }
            "http" | "https" | "streamable" | "streamable-http" | "streamable_http" => {
                let http = StreamableHttpTransport::new(&config.url, &config.headers)?;
                http.connect().await?;
                Transport::Http(http)
            }
            _ => {
                let stdio =
                    StdioTransport::spawn(&config.command, &config.args, &config.env).await?;
                Transport::Stdio(stdio)
            }
        };

        // Initialize handshake
        let init_params = serde_json::to_value(InitializeParams {
            protocol_version: "2024-11-05".to_string(),
            capabilities: ClientCapabilities {
                tools: Some(ToolsCapability {
                    list_changed: false,
                }),
                resources: None,
            },
            client_info: ClientInfo {
                name: "agent_core".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
            },
        })?;

        let response = transport_request(&transport, "initialize", init_params).await?;
        let _init_result: InitializeResult = serde_json::from_value(response.into_result()?)?;

        transport_notify(
            &transport,
            "notifications/initialized",
            serde_json::json!({}),
        )
        .await?;

        // Discover tools
        let tools_response =
            transport_request(&transport, "tools/list", serde_json::json!({})).await?;
        let tools_list: ToolsListResult = serde_json::from_value(tools_response.into_result()?)?;

        let tools: Vec<McpToolDef> = tools_list
            .tools
            .into_iter()
            .map(|t| McpToolDef {
                server: config.name.clone(),
                name: t.name,
                description: t.description,
                parameters: t.input_schema,
            })
            .collect();

        Ok(McpConnection {
            config: config.clone(),
            transport,
            tools,
        })
    }

    /// Get all discovered tools across all connected servers.
    pub fn all_tools(&self) -> Vec<McpToolDef> {
        self.connections
            .values()
            .flat_map(|conn| conn.tools.clone())
            .collect()
    }

    /// Call a tool concurrently without holding the global `McpClientManager` lock
    /// across network/IPC I/O or reconnect backoffs.
    ///
    /// Multiple MCP tool calls targeting HTTP/SSE servers or distinct stdio servers
    /// execute in full parallel; calls targeting the same stdio server serialize on
    /// that transport's per-server `request_lock` without stalling any other server.
    pub async fn call_tool_concurrent(
        manager: &Arc<tokio::sync::Mutex<Self>>,
        server: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<String> {
        let mut conn = {
            let mgr = manager.lock().await;
            mgr.connections
                .get(server)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("MCP server '{}' not connected", server))?
        };

        if !transport_is_alive(&conn.transport).await {
            tracing::warn!(server = %server, "MCP server died, attempting reconnect");
            // Check if another concurrent task already reconnected this server.
            let already_replaced = {
                let mgr = manager.lock().await;
                mgr.connections
                    .get(server)
                    .filter(|current| !Arc::ptr_eq(current, &conn))
                    .cloned()
            };
            if let Some(fresh) = already_replaced {
                conn = fresh;
            } else {
                // Reconnect outside the global lock so healthy servers stay responsive.
                let fresh = Arc::new(
                    Self::connect_with_backoff(&conn.config)
                        .await
                        .map_err(|e| {
                            anyhow::anyhow!("MCP server '{}' reconnect failed: {}", server, e)
                        })?,
                );
                let mut mgr = manager.lock().await;
                if let Some(existing) = mgr.connections.get(server)
                    && !Arc::ptr_eq(existing, &conn)
                {
                    // Another task beat us to reconnecting — shut down our duplicate and reuse theirs.
                    let winner = existing.clone();
                    drop(mgr);
                    let _ = transport_shutdown(&fresh.transport).await;
                    conn = winner;
                } else {
                    mgr.connections.insert(server.to_string(), fresh.clone());
                    conn = fresh;
                }
            }
        }

        Self::execute_on_connection(&conn, tool_name, args).await
    }

    /// Call a tool on a specific server (direct `&mut self` variant).
    ///
    /// If the server's transport has died, tries to reconnect with exponential
    /// backoff (up to 3 attempts: 100ms, 200ms, 400ms) before failing.
    pub async fn call_tool(
        &mut self,
        server: &str,
        tool_name: &str,
        args: Value,
    ) -> Result<String> {
        let need_reconnect = {
            let conn = self
                .connections
                .get(server)
                .ok_or_else(|| anyhow::anyhow!("MCP server '{}' not connected", server))?;
            !transport_is_alive(&conn.transport).await
        };

        if need_reconnect {
            tracing::warn!(server = %server, "MCP server died, attempting reconnect");
            self.reconnect_server(server)
                .await
                .map_err(|e| anyhow::anyhow!("MCP server '{}' reconnect failed: {}", server, e))?;
        }

        let conn = self.connections.get(server).unwrap().clone();
        Self::execute_on_connection(&conn, tool_name, args).await
    }

    async fn execute_on_connection(
        conn: &McpConnection,
        tool_name: &str,
        args: Value,
    ) -> Result<String> {
        // Orchestrator injects `_parent_run_id` / `_session_id` / etc. for native
        // tools. Strict remote MCP schemas (e.g. Google Maps) reject unknown fields.
        let arguments = normalize_mcp_tool_args(tool_name, args);
        let params = serde_json::to_value(ToolCallParams {
            name: tool_name.to_string(),
            arguments,
        })?;

        let response = transport_request(&conn.transport, "tools/call", params).await?;
        let call_result: ToolCallResult = serde_json::from_value(response.into_result()?)?;

        if call_result.is_error {
            let text = call_result
                .content
                .iter()
                .filter_map(|c| match c {
                    ContentItem::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            anyhow::bail!("MCP tool error: {}", text);
        }

        // Extract text content
        let text = call_result
            .content
            .iter()
            .filter_map(|c| match c {
                ContentItem::Text { text } => Some(text.as_str()),
                ContentItem::Image { mime_type, .. } => Some(mime_type.as_str()),
                ContentItem::Resource { .. } => Some("[resource]"),
            })
            .collect::<Vec<_>>()
            .join("\n");

        Ok(text)
    }

    /// Connect with exponential backoff (up to 3 attempts) without borrowing `self`.
    async fn connect_with_backoff(config: &McpServerConfig) -> Result<McpConnection> {
        let max_retries = 3;
        let mut last_err = None;

        for attempt in 1..=max_retries {
            match Self::connect_one(config).await {
                Ok(conn) => {
                    tracing::info!(server = %config.name, attempt, tools = conn.tools.len(), "MCP server reconnected");
                    return Ok(conn);
                }
                Err(e) => {
                    tracing::warn!(server = %config.name, attempt, max_retries, "MCP reconnect failed: {}", e);
                    last_err = Some(e);
                    if attempt < max_retries {
                        let delay =
                            std::time::Duration::from_millis(100 * 2u64.pow(attempt as u32 - 1));
                        tokio::time::sleep(delay).await;
                    }
                }
            }
        }

        Err(anyhow::anyhow!("{}", last_err.unwrap()))
    }

    /// Try to reconnect a dead server with exponential backoff.
    /// Uses the stored config from the last successful connection.
    async fn reconnect_server(&mut self, server: &str) -> Result<()> {
        let config = self
            .connections
            .get(server)
            .map(|c| c.config.clone())
            .ok_or_else(|| anyhow::anyhow!("Server '{}' not found in connections", server))?;

        let conn = Self::connect_with_backoff(&config).await?;
        self.connections.insert(server.to_string(), Arc::new(conn));
        Ok(())
    }

    /// List connected server names.
    pub fn connected_servers(&self) -> Vec<&str> {
        self.connections.keys().map(|s| s.as_str()).collect()
    }

    /// Shut down all connections in parallel, continuing even if one server reports an error.
    pub async fn shutdown_all(&mut self) -> Result<()> {
        let drained: Vec<(String, Arc<McpConnection>)> = self.connections.drain().collect();
        futures::future::join_all(drained.into_iter().map(|(name, conn)| async move {
            tracing::info!(server = %name, "shutting down MCP server");
            if let Err(e) = transport_shutdown(&conn.transport).await {
                tracing::warn!(server = %name, error = %e, "MCP server shutdown error");
            }
        }))
        .await;
        Ok(())
    }

    /// Get total tool count.
    pub fn tool_count(&self) -> usize {
        self.connections.values().map(|c| c.tools.len()).sum()
    }
}

impl Drop for McpClientManager {
    fn drop(&mut self) {
        // Connections will be killed on drop via kill_on_drop
    }
}

impl Default for McpClientManager {
    fn default() -> Self {
        Self::new()
    }
}

// ── Transport dispatch helpers ────────────────────────────────────────

async fn transport_request(
    transport: &Transport,
    method: &str,
    params: Value,
) -> Result<JsonRpcResponse> {
    match transport {
        Transport::Stdio(t) => t.request(method, params).await,
        Transport::Sse(t) => t.request(method, params).await,
        Transport::Http(t) => t.request(method, params).await,
    }
}

async fn transport_notify(transport: &Transport, method: &str, params: Value) -> Result<()> {
    match transport {
        Transport::Stdio(t) => t.notify(method, params).await,
        Transport::Sse(t) => t.notify(method, params).await,
        Transport::Http(t) => t.notify(method, params).await,
    }
}

async fn transport_is_alive(transport: &Transport) -> bool {
    match transport {
        Transport::Stdio(t) => t.is_alive().await,
        Transport::Sse(t) => t.is_connected().await,
        Transport::Http(t) => t.is_connected().await,
    }
}

async fn transport_shutdown(transport: &Transport) -> Result<()> {
    match transport {
        Transport::Stdio(t) => t.shutdown().await,
        Transport::Sse(t) => t.shutdown().await,
        Transport::Http(t) => t.shutdown().await,
    }
}

/// Remove runtime-injected keys (`_parent_call_id`, `_session_id`, …) before
/// forwarding arguments to a remote MCP server.
pub(crate) fn strip_internal_tool_args(args: Value) -> Value {
    match args {
        Value::Object(mut map) => {
            map.retain(|k, _| !k.starts_with('_'));
            Value::Object(map)
        }
        other => other,
    }
}

/// Strip internal keys and coerce known Google Maps MCP argument shapes the
/// model often gets wrong (e.g. `resolve_names` queries as bare strings).
pub(crate) fn normalize_mcp_tool_args(tool_name: &str, args: Value) -> Value {
    let mut args = strip_internal_tool_args(args);
    if tool_name == "resolve_names" || tool_name.ends_with("__resolve_names") {
        if let Some(obj) = args.as_object_mut() {
            if let Some(queries) = obj.get_mut("queries") {
                *queries = normalize_resolve_names_queries(queries.take());
            }
        }
    }
    // Grounding Lite SearchTextRequest uses camelCase `textQuery`.
    if tool_name == "search_places" || tool_name.ends_with("__search_places") {
        if let Some(obj) = args.as_object_mut() {
            if !obj.contains_key("textQuery") {
                if let Some(Value::String(q)) = obj.remove("text_query") {
                    obj.insert("textQuery".to_string(), Value::String(q));
                }
            }
        }
    }
    args
}

fn normalize_resolve_names_queries(queries: Value) -> Value {
    let Value::Array(items) = queries else {
        return queries;
    };
    let mapped: Vec<Value> = items
        .into_iter()
        .map(|item| match item {
            Value::String(text) => serde_json::json!({ "text": text }),
            Value::Object(mut map) => {
                if map.contains_key("text") {
                    Value::Object(map)
                } else if let Some(Value::String(q)) =
                    map.remove("query").or_else(|| map.remove("name"))
                {
                    map.insert("text".to_string(), Value::String(q));
                    Value::Object(map)
                } else {
                    Value::Object(map)
                }
            }
            other => other,
        })
        .collect();
    Value::Array(mapped)
}

// ── Tests ────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tool_def_qualified_name() {
        let def = McpToolDef {
            server: "filesystem".to_string(),
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({}),
        };
        assert_eq!(def.qualified_name(), "mcp__filesystem__read_file");
    }

    #[test]
    fn test_config_default_empty() {
        let config = McpConfig::default();
        assert!(config.servers.is_empty());
    }

    #[test]
    fn test_manager_new_is_empty() {
        let mgr = McpClientManager::new();
        assert_eq!(mgr.server_count(), 0);
        assert_eq!(mgr.tool_count(), 0);
        assert!(mgr.connected_servers().is_empty());
    }

    #[test]
    fn test_add_server() {
        let mut mgr = McpClientManager::new();
        mgr.add_server(McpServerConfig {
            name: "test".to_string(),
            transport: "stdio".to_string(),
            command: "echo".to_string(),
            args: vec!["hello".to_string()],
            url: String::new(),
            env: HashMap::new(),
            headers: HashMap::new(),
            enabled: true,
        });
        assert_eq!(mgr.server_count(), 1);
    }

    #[test]
    fn test_server_config_deserializes_headers() {
        let json = r#"{
            "name": "tikhub",
            "transport": "http",
            "url": "https://mcp.tikhub.io/xiaohongshu/mcp",
            "headers": {
                "Authorization": "Bearer sk-test"
            }
        }"#;
        let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
        assert_eq!(cfg.name, "tikhub");
        assert_eq!(cfg.transport, "http");
        assert_eq!(
            cfg.headers.get("Authorization").map(String::as_str),
            Some("Bearer sk-test")
        );
        assert!(cfg.env.is_empty());
        assert!(cfg.enabled);
    }

    #[test]
    fn test_server_config_headers_default_empty() {
        let json = r#"{"name":"plain","transport":"http","url":"https://example.com/mcp"}"#;
        let cfg: McpServerConfig = serde_json::from_str(json).unwrap();
        assert!(cfg.headers.is_empty());
    }

    #[test]
    fn test_strip_internal_tool_args_removes_underscore_keys() {
        let args = serde_json::json!({
            "origin": { "address": "Googleplex" },
            "destination": { "address": "SFO" },
            "travel_mode": "DRIVE",
            "_parent_call_id": "call-1",
            "_parent_run_id": "run-1",
            "_session_id": "sess",
            "_prompt_id": "p1",
            "_working_dir": "/tmp"
        });
        let cleaned = strip_internal_tool_args(args);
        let obj = cleaned.as_object().unwrap();
        assert!(obj.contains_key("origin"));
        assert!(obj.contains_key("destination"));
        assert!(obj.contains_key("travel_mode"));
        assert!(!obj.keys().any(|k| k.starts_with('_')));
    }

    #[test]
    fn test_normalize_resolve_names_wraps_string_queries() {
        let args = serde_json::json!({
            "queries": [
                "Tin Hau MTR Station Hong Kong",
                { "text": "already ok" },
                { "query": "from query key" }
            ],
            "_parent_call_id": "x"
        });
        let cleaned = normalize_mcp_tool_args("resolve_names", args);
        assert_eq!(
            cleaned["queries"],
            serde_json::json!([
                { "text": "Tin Hau MTR Station Hong Kong" },
                { "text": "already ok" },
                { "text": "from query key" }
            ])
        );
        assert!(cleaned.get("_parent_call_id").is_none());
    }

    #[test]
    fn test_normalize_search_places_text_query_alias() {
        let args = serde_json::json!({
            "text_query": "coffee in SF",
            "_session_id": "s"
        });
        let cleaned = normalize_mcp_tool_args("search_places", args);
        assert_eq!(cleaned["textQuery"], "coffee in SF");
        assert!(cleaned.get("text_query").is_none());
        assert!(cleaned.get("_session_id").is_none());
    }

    #[tokio::test]
    async fn concurrent_http_mcp_calls_execute_in_parallel_not_serialized() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        // Tiny local HTTP mock MCP server: replies immediately to initialize & tools/list,
        // sleeps 150ms on each tools/call so 4 parallel calls finish in ~150ms instead of ~600ms.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let server_task = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
                    let json: Value = serde_json::from_str(body).unwrap_or_default();
                    let id = json.get("id").cloned().unwrap_or(Value::Null);
                    let method = json.get("method").and_then(|v| v.as_str()).unwrap_or("");

                    let resp_body = match method {
                        "initialize" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "protocolVersion": "2024-11-05",
                                "capabilities": { "tools": {} },
                                "serverInfo": { "name": "mock-http", "version": "0.1" }
                            }
                        })
                        .to_string(),
                        "tools/list" => serde_json::json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "tools": [{
                                    "name": "slow_echo",
                                    "description": "sleeps briefly then echoes",
                                    "inputSchema": { "type": "object", "properties": {} }
                                }]
                            }
                        })
                        .to_string(),
                        "tools/call" => {
                            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                            serde_json::json!({
                                "jsonrpc": "2.0",
                                "id": id,
                                "result": {
                                    "content": [{ "type": "text", "text": "ok" }],
                                    "isError": false
                                }
                            })
                            .to_string()
                        }
                        _ => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} })
                            .to_string(),
                    };

                    let http = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        resp_body.len(),
                        resp_body
                    );
                    let _ = socket.write_all(http.as_bytes()).await;
                });
            }
        });

        let mut mgr = McpClientManager::new();
        mgr.add_server(McpServerConfig {
            name: "mock-http".into(),
            transport: "http".into(),
            url: format!("http://{addr}/mcp"),
            command: String::new(),
            args: vec![],
            env: HashMap::new(),
            headers: HashMap::new(),
            enabled: true,
        });
        let errs = mgr.connect_all().await;
        assert!(errs.is_empty(), "connect_all errors: {errs:?}");

        let shared = Arc::new(tokio::sync::Mutex::new(mgr));
        let t0 = std::time::Instant::now();
        let (r1, r2, r3, r4) = tokio::join!(
            McpClientManager::call_tool_concurrent(&shared, "mock-http", "slow_echo", serde_json::json!({})),
            McpClientManager::call_tool_concurrent(&shared, "mock-http", "slow_echo", serde_json::json!({})),
            McpClientManager::call_tool_concurrent(&shared, "mock-http", "slow_echo", serde_json::json!({})),
            McpClientManager::call_tool_concurrent(&shared, "mock-http", "slow_echo", serde_json::json!({})),
        );
        let elapsed = t0.elapsed();
        assert_eq!(r1.unwrap(), "ok");
        assert_eq!(r2.unwrap(), "ok");
        assert_eq!(r3.unwrap(), "ok");
        assert_eq!(r4.unwrap(), "ok");
        assert!(
            elapsed < std::time::Duration::from_millis(450),
            "4x 150ms HTTP MCP calls should run concurrently (<450ms), took {:?}",
            elapsed
        );

        shared.lock().await.shutdown_all().await.unwrap();
        server_task.abort();
    }
}
