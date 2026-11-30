#![cfg(unix)]
//! The Claude Code driver as a process, against a `claude` faked by a
//! script, and its approval tool against a driver faked by a socket.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use adroit_drivers::DriverOutput;
use adroit_protocol::{Content, EventKind};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const CLAUDE: &str = r#"#!/bin/sh
printf '%s\n' "$*" > args
IFS= read -r line
printf '%s\n' "$line" > prompt
echo '{"type":"system","subtype":"init","session_id":"s-1","model":"fake"}'
echo '{"type":"stream_event","event":{"type":"message_start","message":{"id":"m1"}}}'
echo '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"hi"}}}'
echo '{"type":"stream_event","event":{"type":"message_stop"}}'
echo '{"type":"result","subtype":"success","is_error":false,"session_id":"s-1","usage":{"input_tokens":1,"output_tokens":1}}'
exec sleep 30
"#;

#[tokio::test]
async fn a_prompt_starts_claude_code_headless_and_its_turn_comes_out() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("claude");
    std::fs::write(&program, CLAUDE).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (mut requests, driver_in) = tokio::io::duplex(1 << 16);
    let (driver_out, out) = tokio::io::duplex(1 << 16);
    let driving = tokio::spawn(adroit_drivers::run::claude(
        adroit_drivers::run::ClaudeSession {
            program,
            dir: dir.path().to_path_buf(),
            model: Some("opus".into()),
            permission_mode: Some("default".into()),
            resume: None,
            first: 1,
            approver: "/bin/true".into(),
            given: Default::default(),
        },
        driver_in,
        driver_out,
    ));
    requests
        .write_all(b"{\"op\":\"prompt\",\"id\":\"r1\",\"text\":\"hello\"}\n")
        .await
        .unwrap();
    let mut lines = BufReader::new(out).lines();
    let mut got = Vec::new();
    while !got.iter().any(|out| {
        matches!(out, DriverOutput::Event { event } if matches!(event.kind, EventKind::TurnEnded { .. }))
    }) {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("in time")
            .unwrap()
            .expect("a line");
        got.push(serde_json::from_str::<DriverOutput>(&line).unwrap());
    }
    assert!(got.iter().any(
        |out| matches!(out, DriverOutput::Event { event } if event.kind == EventKind::MessageDelta {
            message: "m1".into(),
            content: Content::Text { text: "hi".into() },
        })
    ));
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    for flag in [
        "-p",
        "--input-format stream-json",
        "--output-format stream-json",
        "--permission-prompt-tool mcp__adroit-approvals__approve",
        "--model opus",
        "--permission-mode default",
    ] {
        assert!(args.contains(flag), "{flag} in {args}");
    }
    assert!(!args.contains("--resume"), "{args}");
    let prompt: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("prompt")).unwrap()).unwrap();
    assert_eq!(prompt["type"], "user");
    assert_eq!(prompt["message"]["content"][0]["text"], "hello");
    requests
        .write_all(b"{\"op\":\"stop\",\"id\":\"r2\"}\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), driving)
        .await
        .expect("the driver ends when stopped")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn claude_code_given_adroit_s_server_is_configured_with_it_beside_the_approvals_server_and_takes_the_arguments_given()
 {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("claude");
    std::fs::write(&program, CLAUDE).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (mut requests, driver_in) = tokio::io::duplex(1 << 16);
    let (driver_out, out) = tokio::io::duplex(1 << 16);
    let driving = tokio::spawn(adroit_drivers::run::claude(
        adroit_drivers::run::ClaudeSession {
            program,
            dir: dir.path().to_path_buf(),
            model: None,
            permission_mode: None,
            resume: None,
            first: 1,
            approver: "/bin/approver".into(),
            given: adroit_drivers::run::Given {
                args: vec!["--append-system-prompt".into(), "told".into()],
                mcp: Some("/bin/adroit".into()),
                instructions: None,
            },
        },
        driver_in,
        driver_out,
    ));
    requests
        .write_all(b"{\"op\":\"prompt\",\"id\":\"r1\",\"text\":\"hello\"}\n")
        .await
        .unwrap();
    // Read until the turn ends, by when Claude Code wrote how it was started.
    let mut lines = BufReader::new(out).lines();
    loop {
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("in time")
            .unwrap()
            .expect("a line");
        if line.contains("turn_ended") {
            break;
        }
    }
    let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
    assert!(
        args.trim_end().ends_with("--append-system-prompt told"),
        "{args}"
    );
    let config = args
        .split_whitespace()
        .skip_while(|arg| *arg != "--mcp-config")
        .nth(1)
        .expect("an MCP configuration");
    let config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(config).unwrap()).unwrap();
    let servers = &config["mcpServers"];
    assert_eq!(servers["adroit"]["command"], "/bin/adroit");
    assert_eq!(servers["adroit"]["args"], json!(["mcp"]));
    assert_eq!(
        servers["adroit"]["env"]["ADROIT_DELEGATION_TOKEN"],
        "${ADROIT_DELEGATION_TOKEN}"
    );
    assert_eq!(servers["adroit-approvals"]["command"], "/bin/approver");
    requests
        .write_all(b"{\"op\":\"stop\",\"id\":\"r2\"}\n")
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), driving)
        .await
        .expect("the driver ends when stopped")
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn the_approval_tool_asks_the_driver_and_answers_as_the_permission_prompt_tool_does() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("approvals.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let (read, mut write) = stream.into_split();
            let mut line = String::new();
            BufReader::new(read).read_line(&mut line).await.unwrap();
            let asked: serde_json::Value = serde_json::from_str(&line).unwrap();
            let allow = asked["input"]["command"] == "ls";
            let answer = json!({ "allow": allow, "message": "not that" });
            write
                .write_all(format!("{answer}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let (mut to_tool, tool_in) = tokio::io::duplex(1 << 16);
    let (tool_out, from_tool) = tokio::io::duplex(1 << 16);
    let serving = {
        let socket = socket.clone();
        tokio::spawn(
            async move { adroit_drivers::approvals::serve(&socket, tool_in, tool_out).await },
        )
    };
    let mut lines = BufReader::new(from_tool).lines();
    let mut call = async |request: serde_json::Value| {
        to_tool
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str::<serde_json::Value>(&line).unwrap()
    };
    let init = call(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": { "protocolVersion": "2025-06-18" } })).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    let tools = call(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" })).await;
    assert_eq!(tools["result"]["tools"][0]["name"], "approve");
    let allowed = call(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": { "name": "approve", "arguments": { "tool_name": "Bash", "input": { "command": "ls" } } } })).await;
    let decision: serde_json::Value =
        serde_json::from_str(allowed["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        decision,
        json!({ "behavior": "allow", "updatedInput": { "command": "ls" } })
    );
    let denied = call(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call",
        "params": { "name": "approve", "arguments": { "tool_name": "Bash", "input": { "command": "rm -rf /" } } } })).await;
    let decision: serde_json::Value =
        serde_json::from_str(denied["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        decision,
        json!({ "behavior": "deny", "message": "not that" })
    );
    drop(to_tool);
    serving.await.unwrap().unwrap();
}
