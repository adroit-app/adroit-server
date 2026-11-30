//! The permission prompt tool a Claude Code session is given: a small MCP
//! server on stdio, with one tool, `approve`, that hands each request to the
//! session's driver over a socket and returns the driver's answer.

use std::path::Path;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// The server's name in Claude Code's MCP configuration: not `adroit`, which
/// names Adroit's own server, the one a delegated session reaches other
/// sessions through.
pub const SERVER: &str = "adroit-approvals";

/// The tool's full name, as `--permission-prompt-tool` takes it.
pub const TOOL: &str = "mcp__adroit-approvals__approve";

/// Serves the tool on `input` and `output` until `input` ends, asking the
/// driver at `socket` for each answer.
pub async fn serve(
    socket: &Path,
    input: impl tokio::io::AsyncRead + Unpin,
    mut output: impl tokio::io::AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut lines = BufReader::new(input).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(request) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = request.get("id").cloned() else {
            // A notification, such as `notifications/initialized`.
            continue;
        };
        let result = match request["method"].as_str() {
            Some("initialize") => Ok(json!({
                "protocolVersion": request["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER, "version": env!("CARGO_PKG_VERSION") },
            })),
            Some("tools/list") => Ok(json!({ "tools": [{
                "name": "approve",
                "description": "Asks the user, through Adroit, whether a tool may run.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "tool_name": { "type": "string" },
                        "input": { "type": "object" },
                        "tool_use_id": { "type": "string" },
                    },
                    "required": ["tool_name", "input"],
                },
            }] })),
            Some("tools/call") if request["params"]["name"] == "approve" => {
                let arguments = request["params"]["arguments"].clone();
                let decision = match ask(socket, &arguments).await {
                    Ok(answer) if answer["allow"] == true => {
                        json!({ "behavior": "allow", "updatedInput": arguments["input"] })
                    }
                    Ok(answer) => json!({
                        "behavior": "deny",
                        "message": answer["message"].as_str().unwrap_or("the user declined"),
                    }),
                    Err(error) => json!({
                        "behavior": "deny",
                        "message": format!("Adroit could not ask the user: {error}"),
                    }),
                };
                Ok(json!({ "content": [{ "type": "text", "text": decision.to_string() }] }))
            }
            _ => Err(json!({ "code": -32601, "message": "no such method" })),
        };
        let reply = match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
        };
        let mut line = reply.to_string();
        line.push('\n');
        output.write_all(line.as_bytes()).await?;
        output.flush().await?;
    }
    Ok(())
}

/// The driver's answer to one request: `{"allow": bool, "message": …}`.
async fn ask(socket: &Path, arguments: &Value) -> std::io::Result<Value> {
    let stream = UnixStream::connect(socket).await?;
    let (read, mut write) = stream.into_split();
    let mut line = arguments.to_string();
    line.push('\n');
    write.write_all(line.as_bytes()).await?;
    let mut answer = String::new();
    BufReader::new(read).read_line(&mut answer).await?;
    serde_json::from_str(&answer).map_err(std::io::Error::other)
}
