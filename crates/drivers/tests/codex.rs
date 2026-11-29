#![cfg(unix)]
//! The Codex driver as a process, against an app server faked by a script.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use adroit_drivers::DriverOutput;
use adroit_protocol::{Content, EventKind};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const APP_SERVER: &str = r#"#!/bin/sh
test "$1" = app-server || exit 2
read l; echo '{"id":"adroit-1","result":{}}'
read l
read l; echo '{"id":"adroit-2","result":{"thread":{"id":"th"},"model":"fake"}}'
read l; printf '%s\n' "$l" > turn
echo '{"id":"adroit-3","result":{"turn":{"id":"t1"}}}'
echo '{"method":"turn/started","params":{"turn":{"id":"t1"}}}'
echo '{"method":"item/started","params":{"item":{"type":"agentMessage","id":"m1"}}}'
echo '{"method":"item/agentMessage/delta","params":{"itemId":"m1","delta":"hi"}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t1","status":"completed"}}}'
exec sleep 30
"#;

#[tokio::test]
async fn a_prompt_runs_a_turn_whose_events_come_out_one_per_line() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("codex");
    std::fs::write(&program, APP_SERVER).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let (mut requests, driver_in) = tokio::io::duplex(1 << 16);
    let (driver_out, out) = tokio::io::duplex(1 << 16);
    let driving = tokio::spawn(adroit_drivers::run::codex(
        program,
        dir.path().to_path_buf(),
        None,
        None,
        1,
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
    assert!(got.contains(&DriverOutput::Done { id: "r1".into() }));
    assert!(got.iter().any(
        |out| matches!(out, DriverOutput::Event { event } if event.kind == EventKind::MessageDelta {
            message: "m1".into(),
            content: Content::Text { text: "hi".into() },
        })
    ));
    let numbers: Vec<u64> = got
        .iter()
        .filter_map(|out| match out {
            DriverOutput::Event { event } => Some(event.seq),
            _ => None,
        })
        .collect();
    assert_eq!(numbers, (1..=numbers.len() as u64).collect::<Vec<_>>());
    let turn = std::fs::read_to_string(dir.path().join("turn")).unwrap();
    assert!(
        turn.contains("\"turn/start\"") && turn.contains("hello"),
        "{turn}"
    );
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
