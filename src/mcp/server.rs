use anyhow::Result;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};
use std::path::Path;

use crate::index::SymbolIndex;
use crate::security::policy::{evaluate_file_edit, evaluate_shell_command, Decision};
use crate::security::AgentMode;
use crate::storage::snapshots::SnapshotStore;
use crate::tools::{fs as fs_tools, search as search_tools};

/// Handles a single JSON-RPC 2.0 MCP request line and returns an optional response Value.
///
/// SECURITY: Never accepts or trusts an `approved` argument on any tool call.
/// Any action whose policy decision is `Ask` or `Deny` fails closed with `APPROVAL_REQUIRED` / `DENIED`.
pub fn handle_mcp_request(project_root: &Path, line: &str) -> Option<Value> {
    let req: Value = serde_json::from_str(line).ok()?;
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");

    // Notifications (no `id`) receive no response.
    if id.is_none() && method.starts_with("notifications/") {
        return None;
    }

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "master-agent-mcp",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "tools/list" => Ok(json!({ "tools": mcp_tool_schemas() })),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(json!({}));
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            Ok(dispatch_mcp_tool(project_root, name, &args))
        }
        other => Err((-32601, format!("Method not found: {}", other))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, msg)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": msg }
        }),
    })
}

pub fn mcp_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "read_file",
            "description": "Read a file inside the project root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "start_line": { "type": "integer" },
                    "end_line": { "type": "integer" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "list_dir",
            "description": "List files inside a project directory.",
            "inputSchema": {
                "type": "object",
                "properties": { "path": { "type": "string" } }
            }
        }),
        json!({
            "name": "search_text",
            "description": "Regex search across files inside the project root.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "path": { "type": "string" },
                    "max_results": { "type": "integer" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "find_symbols",
            "description": "Search the persistent tree-sitter + SQLite symbol index.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "kind": { "type": "string" },
                    "language": { "type": "string" },
                    "max_results": { "type": "integer" }
                },
                "required": ["query"]
            }
        }),
        json!({
            "name": "edit_file",
            "description": "Edit a file inside the project root. Always requires out-of-band user approval; no `approved` argument is accepted.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "target": { "type": "string" },
                    "replacement": { "type": "string" }
                },
                "required": ["path", "target", "replacement"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "run_command",
            "description": "Run a shell command inside the project root. Always requires out-of-band user approval; no `approved` argument is accepted.",
            "inputSchema": {
                "type": "object",
                "properties": { "command": { "type": "string" } },
                "required": ["command"],
                "additionalProperties": false
            }
        }),
        json!({
            "name": "snapshots",
            "description": "List pre-edit snapshots in the project.",
            "inputSchema": { "type": "object", "properties": {} }
        }),
    ]
}

fn text_result(text: String, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": is_error
    })
}

fn dispatch_mcp_tool(project_root: &Path, name: &str, args: &Value) -> Value {
    // Explicitly ignore any spoofed `approved` field from MCP callers.
    match name {
        "read_file" => {
            let Some(path) = args.get("path").and_then(|v| v.as_str()) else {
                return text_result("error: missing `path`".into(), true);
            };
            let s = args.get("start_line").and_then(|v| v.as_u64()).map(|n| n as usize);
            let e = args.get("end_line").and_then(|v| v.as_u64()).map(|n| n as usize);
            match fs_tools::read_file(project_root, path, s, e) {
                Ok(out) => text_result(out, false),
                Err(err) => text_result(format!("error: {}", err), true),
            }
        }
        "list_dir" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            match fs_tools::list_dir(project_root, path) {
                Ok(out) => text_result(out, false),
                Err(err) => text_result(format!("error: {}", err), true),
            }
        }
        "search_text" => {
            let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
                return text_result("error: missing `query`".into(), true);
            };
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
            let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(40) as usize;
            match search_tools::search_text(project_root, query, path, max) {
                Ok(out) => text_result(out, false),
                Err(err) => text_result(format!("error: {}", err), true),
            }
        }
        "find_symbols" => {
            let Some(query) = args.get("query").and_then(|v| v.as_str()) else {
                return text_result("error: missing `query`".into(), true);
            };
            let kind = args.get("kind").and_then(|v| v.as_str());
            let lang = args.get("language").and_then(|v| v.as_str());
            let max = args.get("max_results").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
            match SymbolIndex::open(project_root).and_then(|mut idx| {
                let _ = idx.sync();
                idx.search(query, kind, lang, max)
            }) {
                Ok(hits) if hits.is_empty() => {
                    text_result(format!("No symbols matching `{}`.", query), false)
                }
                Ok(hits) => {
                    let body = hits
                        .into_iter()
                        .map(|h| {
                            format!("{}:{}-{} {} {}", h.file_path, h.start_line, h.end_line, h.kind, h.name)
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    text_result(body, false)
                }
                Err(err) => text_result(format!("error: {}", err), true),
            }
        }
        "edit_file" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let decision = evaluate_file_edit(AgentMode::Ask, project_root, path);
            let reason = match decision {
                Decision::Ask { reason, .. } | Decision::Deny { reason } => reason,
                Decision::Allow => "Edit requires explicit user approval.".into(),
            };
            text_result(
                format!(
                    "APPROVAL_REQUIRED: {} MCP cannot accept an `approved` argument; run or approve this action directly in the master-agent CLI or authenticated localhost dashboard.",
                    reason
                ),
                true,
            )
        }
        "run_command" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let decision = evaluate_shell_command(AgentMode::Ask, cmd, project_root, project_root);
            let reason = match decision {
                Decision::Ask { reason, .. } | Decision::Deny { reason } => reason,
                Decision::Allow => format!("Command requires explicit user approval: `{}`", cmd),
            };
            text_result(
                format!(
                    "APPROVAL_REQUIRED: {} MCP cannot accept an `approved` argument; run or approve this action directly in the master-agent CLI or authenticated localhost dashboard.",
                    reason
                ),
                true,
            )
        }
        "snapshots" => match SnapshotStore::new(project_root).list() {
            Ok(list) => {
                let s = serde_json::to_string_pretty(&list).unwrap_or_else(|_| "[]".into());
                text_result(s, false)
            }
            Err(err) => text_result(format!("error: {}", err), true),
        },
        other => text_result(format!("error: unknown MCP tool `{}`", other), true),
    }
}

pub fn run_stdio_server(project_root: &Path) -> Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        if let Some(resp) = handle_mcp_request(project_root, &line) {
            writeln!(out, "{}", serde_json::to_string(&resp)?)?;
            out.flush()?;
        }
    }
    Ok(())
}
