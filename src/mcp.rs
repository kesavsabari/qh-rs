//! MCP client over stdio: each `[mcp.<name>]` server (cmd, args, env, trusted, read_only,
//! read_only_tools) is started on first use, its tools listed and offered to the model as
//! `<name>__<tool>`. Newline-delimited JSON-RPC 2.0; a reader thread per server lets every
//! request time out instead of hanging.
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct ServerCfg {
    pub name: String,
    pub cmd: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub trusted: bool, // run its tools without asking
    pub read_only: bool, // every tool on this server is read-only (parallel-safe when trusted)
    pub read_only_tools: Vec<String>, // specific tool names on this server that are read-only
}

struct Conn {
    name: String,
    _child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    id: u64,
}

struct Server {
    cfg: ServerCfg,
    tools: Vec<Value>,
    // only I/O locks, so metadata checks and parallel calls to other servers never block
    conn: Mutex<Conn>,
}

impl Conn {
    fn send(&mut self, v: &Value) -> Result<(), String> {
        writeln!(self.stdin, "{v}").and_then(|_| self.stdin.flush()).map_err(|e| format!("mcp {}: {e}", self.name))
    }

    fn request(&mut self, method: &str, params: Value, secs: u64) -> Result<Value, String> {
        self.id += 1;
        let id = self.id;
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))?;
        let deadline = std::time::Instant::now() + Duration::from_secs(secs);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let line = self.lines.recv_timeout(left)
                .map_err(|_| format!("mcp {}: no answer to {method} within {secs} s", self.name))?;
            let Ok(v) = serde_json::from_str::<Value>(&line) else { continue }; // logs on stdout
            if v["id"].as_u64() != Some(id) {
                continue; // notifications, or a reply to a request that already timed out
            }
            if let Some(e) = v.get("error") {
                return Err(format!("mcp {}: {}", self.name, e["message"].as_str().unwrap_or(&e.to_string())));
            }
            return Ok(v["result"].clone());
        }
    }
}

impl Server {
    fn start(cfg: &ServerCfg) -> Result<Server, String> {
        let mut child = Command::new(&cfg.cmd).args(&cfg.args).envs(cfg.env.iter().cloned())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn()
            .map_err(|e| format!("mcp {}: can't start {}: {e}", cfg.name, cfg.cmd))?;
        let (tx, lines) = channel();
        let out = child.stdout.take().ok_or("no stdout")?;
        std::thread::spawn(move || {
            for l in BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(l).is_err() { break }
            }
        });
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let mut conn = Conn { name: cfg.name.clone(), _child: child, stdin, lines, id: 0 };
        conn.request("initialize", json!({"protocolVersion": "2025-06-18", "capabilities": {},
            "clientInfo": {"name": "qh", "version": env!("CARGO_PKG_VERSION")}}), 60)?;
        conn.send(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))?;
        let list = conn.request("tools/list", json!({}), 30)?;
        let tools = list["tools"].as_array().cloned().unwrap_or_default();
        Ok(Server { cfg: cfg.clone(), tools, conn: Mutex::new(conn) })
    }
}

static SERVERS: OnceLock<Vec<Server>> = OnceLock::new();
static CFGS: OnceLock<Vec<ServerCfg>> = OnceLock::new();
static ERRORS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Start every configured server (in parallel, once). Failures are kept for `/mcp`.
pub fn init(cfgs: &[ServerCfg]) {
    let _ = CFGS.set(cfgs.to_vec());
    SERVERS.get_or_init(|| {
        let started: Vec<_> = std::thread::scope(|sc| {
            let hs: Vec<_> = cfgs.iter().map(|c| sc.spawn(move || Server::start(c))).collect();
            hs.into_iter().map(|h| h.join().unwrap_or_else(|_| Err("panicked".into()))).collect()
        });
        started.into_iter().filter_map(|r| r.map_err(|e| ERRORS.lock().unwrap().push(e)).ok()).collect()
    });
}

fn servers() -> &'static [Server] {
    SERVERS.get().map(|v| v.as_slice()).unwrap_or(&[])
}

pub const SEP: &str = "__";

pub fn is_mcp(name: &str) -> bool {
    let Some((srv, _)) = name.split_once(SEP) else { return false };
    servers().iter().any(|s| s.cfg.name == srv)
}

pub fn trusted(name: &str) -> bool {
    let Some((srv, _)) = name.split_once(SEP) else { return false };
    CFGS.get().into_iter().flatten().any(|c| c.trusted && c.name == srv)
}

/// True when an MCP `tools/list` entry marks `annotations.readOnlyHint == true`
/// without `annotations.destructiveHint == true`.
pub fn tool_is_read_only(tool: &Value) -> bool {
    let ann = &tool["annotations"];
    ann["readOnlyHint"].as_bool() == Some(true) && ann["destructiveHint"].as_bool() != Some(true)
}

fn entry_read_only(cfg: &ServerCfg, tools: &[Value], tool: &str) -> bool {
    cfg.read_only
        || cfg.read_only_tools.iter().any(|t| t == tool)
        || tools.iter().any(|t| t["name"].as_str() == Some(tool) && tool_is_read_only(t))
}

pub fn is_read_only(name: &str) -> bool {
    let Some((srv, tool)) = name.split_once(SEP) else { return false };
    if let Some(s) = servers().iter().find(|s| s.cfg.name == srv) {
        return entry_read_only(&s.cfg, &s.tools, tool);
    }
    CFGS.get().into_iter().flatten().any(|c| c.name == srv && entry_read_only(c, &[], tool))
}

/// Tool schemas in the function-calling shape.
pub fn schemas() -> Vec<Value> {
    let mut out = vec![];
    for s in servers() {
        for t in &s.tools {
            let mut params = t["inputSchema"].clone();
            if !params.is_object() { params = json!({"type": "object", "properties": {}}) }
            out.push(json!({"type": "function", "function": {
                "name": format!("{}{SEP}{}", s.cfg.name, t["name"].as_str().unwrap_or("")),
                "description": t["description"].as_str().unwrap_or("").chars().take(300).collect::<String>(),
                "parameters": params}}));
        }
    }
    out
}

pub fn call(name: &str, args: &Value) -> String {
    let Some((srv, tool)) = name.split_once(SEP) else { return format!("error: unknown tool {name}") };
    let Some(s) = servers().iter().find(|s| s.cfg.name == srv) else {
        return format!("error: MCP server {srv} is not running (/mcp shows why)");
    };
    let mut conn = s.conn.lock().unwrap();
    match conn.request("tools/call", json!({"name": tool, "arguments": args}), 120) {
        Ok(r) => {
            let text: Vec<String> = r["content"].as_array().into_iter().flatten().map(|c| match c["type"].as_str() {
                Some("text") => c["text"].as_str().unwrap_or("").to_string(),
                Some(t) => format!("[{t} content not shown]"),
                None => c.to_string(),
            }).collect();
            let text = text.join("\n");
            if r["isError"].as_bool() == Some(true) { format!("error: {text}") } else { crate::tools::cap(text) }
        }
        Err(e) => format!("error: {e}"),
    }
}

/// One line per server for `/mcp`.
pub fn status() -> String {
    let mut rows: Vec<String> = servers().iter().map(|s| {
        let mut flags = vec![];
        if s.cfg.trusted { flags.push("trusted"); }
        if s.cfg.read_only { flags.push("read-only"); }
        let note = if flags.is_empty() { String::new() } else { format!(" ({})", flags.join(", ")) };
        format!("{}: {} tools{note}", s.cfg.name, s.tools.len())
    }).collect();
    rows.extend(ERRORS.lock().unwrap().iter().map(|e| format!("failed: {e}")));
    if rows.is_empty() { "no MCP servers: add [mcp.<name>] with cmd and args to config.toml".into() } else { rows.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(name: &str, trusted: bool, read_only: bool, read_only_tools: &[&str]) -> ServerCfg {
        ServerCfg {
            name: name.into(),
            cmd: "true".into(),
            args: vec![],
            env: vec![],
            trusted,
            read_only,
            read_only_tools: read_only_tools.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn annotations_read_only_hint() {
        assert!(tool_is_read_only(&json!({"name": "get", "annotations": {"readOnlyHint": true}})));
        assert!(tool_is_read_only(&json!({"name": "get", "annotations": {"readOnlyHint": true, "destructiveHint": false}})));
        assert!(!tool_is_read_only(&json!({"name": "wipe", "annotations": {"readOnlyHint": true, "destructiveHint": true}})));
        assert!(!tool_is_read_only(&json!({"name": "set", "annotations": {"readOnlyHint": false}})));
        assert!(!tool_is_read_only(&json!({"name": "plain"})));
        assert!(!tool_is_read_only(&json!({"name": "bad", "annotations": {"readOnlyHint": "true"}})));
    }

    #[test]
    fn entry_read_only_combines_config_and_annotations() {
        let tools = vec![
            json!({"name": "hint_ro", "annotations": {"readOnlyHint": true}}),
            json!({"name": "hint_bad", "annotations": {"readOnlyHint": true, "destructiveHint": true}}),
            json!({"name": "plain"}),
        ];
        let all_ro = cfg("docs", true, true, &[]);
        assert!(entry_read_only(&all_ro, &tools, "plain"));
        assert!(entry_read_only(&all_ro, &tools, "anything"));
        let selective = cfg("lin", true, false, &["plain"]);
        assert!(entry_read_only(&selective, &tools, "plain"));
        assert!(entry_read_only(&selective, &tools, "hint_ro"));
        assert!(!entry_read_only(&selective, &tools, "hint_bad"));
        assert!(!entry_read_only(&selective, &tools, "other"));
        let untrusted = cfg("ext", false, true, &[]);
        assert!(entry_read_only(&untrusted, &tools, "plain"));
        assert!(!is_read_only("no_separator"));
        assert!(!is_read_only("unknown__tool"));
        assert!(!is_mcp("unknown__tool"));
        assert!(!trusted("unknown__tool"));
    }
}
