use std::io::{self, BufRead, Write};
use std::path::PathBuf;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::cmd_agent_pack::{EMBEDDED_SKILL_MD, plugin_contract_json};
use crate::cmd_scaffold::{ScaffoldOptions, scaffold_project};

const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

#[derive(Debug, Deserialize)]
struct RpcRequest {
    jsonrpc: Option<String>,
    #[serde(default)]
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct ToolCallParams {
    name: String,
    #[serde(default)]
    arguments: Value,
}

#[derive(Debug, Deserialize)]
struct ContractArgs {
    #[serde(default)]
    format: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ScaffoldArgs {
    name: String,
    #[serde(default)]
    marketplace: bool,
    #[serde(default)]
    out_dir: Option<String>,
    #[serde(default)]
    sdk_path: Option<String>,
}

/// Run the stdio JSON-RPC 2.0 MCP server (`crustcomp mcp`).
pub fn run() -> Result<(), String> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let line = line_res.map_err(|e| format!("failed to read stdin: {e}"))?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: RpcRequest = match serde_json::from_str(trimmed) {
            Ok(parsed) => parsed,
            Err(err) => {
                let err_resp = json_rpc_error(Value::Null, -32700, &format!("parse error: {err}"));
                write_rpc_line(&mut out, &err_resp)?;
                continue;
            }
        };

        if req.jsonrpc.as_deref() != Some("2.0") {
            if let Some(id) = req.id {
                let err_resp = json_rpc_error(id, -32600, "invalid jsonrpc version; expected 2.0");
                write_rpc_line(&mut out, &err_resp)?;
            }
            continue;
        }

        // JSON-RPC notifications have no `id` and expect no response.
        let Some(id) = req.id else {
            continue;
        };

        let resp = handle_request(id, &req.method, req.params);
        write_rpc_line(&mut out, &resp)?;
    }

    Ok(())
}

fn handle_request(id: Value, method: &str, params: Option<Value>) -> Value {
    match method {
        "initialize" => json_rpc_ok(
            id,
            json!({
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {
                    "tools": {
                        "listChanged": false
                    }
                },
                "serverInfo": {
                    "name": "crustcomp-mcp",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }),
        ),
        "ping" => json_rpc_ok(id, json!({})),
        "tools/list" => json_rpc_ok(
            id,
            json!({
                "tools": [
                    {
                        "name": "get_plugin_contract",
                        "description": "Return the CrustComP Plugin authoring contract, manifest schemas (plugin.toml, marketplace.toml), IPC version/topic constants (including TOPIC_EVENT and \"event-store\"), opt-in response inventory accessors, and verification steps.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "format": {
                                    "type": "string",
                                    "enum": ["markdown", "json"],
                                    "description": "Output format ('markdown' returns SKILL.md; 'json' returns structured contract constants)"
                                }
                            },
                            "additionalProperties": false
                        }
                    },
                    {
                        "name": "scaffold_plugin",
                        "description": "Scaffold a compliant CrustComP single-Plugin or multi-plugin Marketplace skeleton.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "name": {
                                    "type": "string",
                                    "description": "Plugin (or Marketplace) identifier"
                                },
                                "marketplace": {
                                    "type": "boolean",
                                    "description": "Generate multi-plugin Marketplace layout when true"
                                },
                                "out_dir": {
                                    "type": "string",
                                    "description": "Target output directory path (defaults to ./<name>)"
                                },
                                "sdk_path": {
                                    "type": "string",
                                    "description": "Optional local path override to a crustcomp-sdk checkout"
                                }
                            },
                            "required": ["name"],
                            "additionalProperties": false
                        }
                    }
                ]
            }),
        ),
        "tools/call" => handle_tools_call(id, params),
        _ => json_rpc_error(id, -32601, &format!("method not found: {method}")),
    }
}

fn handle_tools_call(id: Value, params: Option<Value>) -> Value {
    let raw_params = params.unwrap_or(Value::Null);
    let call: ToolCallParams = match serde_json::from_value(raw_params) {
        Ok(parsed) => parsed,
        Err(err) => {
            return json_rpc_error(id, -32602, &format!("invalid tools/call params: {err}"));
        }
    };

    match call.name.as_str() {
        "get_plugin_contract" => {
            let args: ContractArgs = match serde_json::from_value(if call.arguments.is_null() {
                json!({})
            } else {
                call.arguments
            }) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return json_rpc_error(
                        id,
                        -32602,
                        &format!("invalid get_plugin_contract arguments: {err}"),
                    );
                }
            };

            let text = match args.format.as_deref() {
                Some("json") => match serde_json::to_string_pretty(&plugin_contract_json()) {
                    Ok(rendered) => rendered,
                    Err(err) => return mcp_tool_error(id, &err.to_string()),
                },
                Some("markdown") | None => EMBEDDED_SKILL_MD.to_string(),
                Some(other) => {
                    return json_rpc_error(
                        id,
                        -32602,
                        &format!("unsupported format '{other}'; expected 'markdown' or 'json'"),
                    );
                }
            };

            mcp_tool_ok(id, &text)
        }
        "scaffold_plugin" => {
            let args: ScaffoldArgs = match serde_json::from_value(call.arguments) {
                Ok(parsed) => parsed,
                Err(err) => {
                    return json_rpc_error(
                        id,
                        -32602,
                        &format!("invalid scaffold_plugin arguments: {err}"),
                    );
                }
            };

            let opts = ScaffoldOptions {
                name: args.name,
                marketplace: args.marketplace,
                out_dir: args.out_dir.map(PathBuf::from),
                sdk_path: args.sdk_path.map(PathBuf::from),
            };
            match scaffold_project(&opts) {
                Ok(report) => {
                    let files: Vec<String> = report
                        .files_created
                        .iter()
                        .map(|p| p.display().to_string())
                        .collect();
                    let summary = json!({
                        "root_dir": report.root_dir.display().to_string(),
                        "files_created": files,
                    });
                    match serde_json::to_string_pretty(&summary) {
                        Ok(text) => mcp_tool_ok(id, &text),
                        Err(err) => mcp_tool_error(id, &err.to_string()),
                    }
                }
                Err(err) => mcp_tool_error(id, &err),
            }
        }
        other => json_rpc_error(id, -32602, &format!("unknown tool: {other}")),
    }
}

fn mcp_tool_ok(id: Value, text: &str) -> Value {
    json_rpc_ok(
        id,
        json!({
            "content": [{
                "type": "text",
                "text": text
            }],
            "isError": false
        }),
    )
}

fn mcp_tool_error(id: Value, err: &str) -> Value {
    json_rpc_ok(
        id,
        json!({
            "content": [{
                "type": "text",
                "text": err
            }],
            "isError": true
        }),
    )
}

fn json_rpc_ok(id: Value, result: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": result
    })
}

fn json_rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message
        }
    })
}

fn write_rpc_line(out: &mut impl Write, val: &Value) -> Result<(), String> {
    let encoded =
        serde_json::to_string(val).map_err(|e| format!("failed to serialize JSON-RPC: {e}"))?;
    writeln!(out, "{encoded}").map_err(|e| format!("failed to write stdout: {e}"))?;
    out.flush()
        .map_err(|e| format!("failed to flush stdout: {e}"))?;
    Ok(())
}
