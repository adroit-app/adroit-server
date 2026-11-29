//! Sessions driven through their agent's protocol, as a client reaches them
//! over the link endpoint, against a Codex app server faked by a script.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use adroit_protocol::{Content, EventKind, SessionReply, SessionsReply};

mod support {
    pub mod isolated;
}

use support::isolated::{Hosts, isolated};

const APP_SERVER: &str = r#"#!/bin/sh
test "$1" = app-server || exit 2
read l; echo '{"id":"adroit-1","result":{}}'
read l
read l; echo '{"id":"adroit-2","result":{"thread":{"id":"th"},"model":"fake"}}'
read l; echo '{"id":"adroit-3","result":{"turn":{"id":"t1"}}}'
echo '{"method":"turn/started","params":{"turn":{"id":"t1"}}}'
echo '{"method":"item/started","params":{"item":{"type":"agentMessage","id":"m1"}}}'
echo '{"method":"item/agentMessage/delta","params":{"itemId":"m1","delta":"hi"}}'
echo '{"method":"turn/completed","params":{"turn":{"id":"t1","status":"completed"}}}'
exec sleep 60
"#;

struct Endpoint(std::process::Child);

impl Endpoint {
    fn start(root: &Path, codex: &Path) -> Self {
        Self(
            isolated(root)
                .args(["remote", "gateway", "--listen", "127.0.0.1:0"])
                .env("ADROIT_CODEX", codex)
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    }
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn state(root: &Path) -> PathBuf {
    root.join("state/adroit/instances/headless-test")
}

async fn link(root: &Path) -> adroit_link::Connection {
    let remote = state(root).join("remote");
    for _ in 0..400 {
        if let Ok(server) = adroit_link::local::server_in(&remote)
            && let Ok(socket) =
                tokio::net::UnixStream::connect(remote.join(adroit_link::local::SOCKET_FILE)).await
        {
            let (read, write) = adroit_link::byte_stream(socket);
            if let Ok(link) =
                adroit_link::connect(read, write, &adroit_link::Identity::generate(), server).await
            {
                return link;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the endpoint did not come up");
}

async fn reply(stream: &mut adroit_link::Stream) -> SessionReply {
    let message = tokio::time::timeout(Duration::from_secs(20), stream.recv())
        .await
        .expect("in time")
        .unwrap()
        .expect("a reply");
    serde_json::from_slice(&message).unwrap()
}

/// The sessions the endpoint lists first on its sessions stream.
async fn listed(link: &adroit_link::Connection) -> Vec<adroit_protocol::SessionSummary> {
    let mut stream = link.open("sessions").unwrap();
    let message = tokio::time::timeout(Duration::from_secs(20), stream.recv())
        .await
        .expect("in time")
        .unwrap()
        .expect("a list");
    match serde_json::from_slice(&message).unwrap() {
        SessionsReply::Listed { sessions } => sessions,
        other => panic!("{other:?}"),
    }
}

async fn ask(stream: &adroit_link::Stream, request: serde_json::Value) {
    stream.send(request.to_string()).await.unwrap();
}

/// The events up to the turn's end, read from `stream`.
async fn turn(stream: &mut adroit_link::Stream) -> Vec<EventKind> {
    let mut events = Vec::new();
    loop {
        if let SessionReply::Event(event) = reply(stream).await {
            let ended = matches!(event.kind, EventKind::TurnEnded { .. });
            events.push(event.kind);
            if ended {
                return events;
            }
        }
    }
}

#[test]
fn a_session_started_on_its_stream_runs_a_turn_and_its_log_outlives_the_endpoint() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let runtime = tokio::runtime::Runtime::new().unwrap();

    let endpoint = Endpoint::start(root, &codex);
    let first = runtime.block_on(async {
        let link = link(root).await;
        let mut session = link.open("session/s1").unwrap();
        let dir = root.to_string_lossy();
        ask(
            &session,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": dir }),
        )
        .await;
        assert_eq!(
            reply(&mut session).await,
            SessionReply::Done { id: "r1".into() }
        );
        ask(
            &session,
            serde_json::json!({ "op": "subscribe", "from": 1 }),
        )
        .await;
        ask(
            &session,
            serde_json::json!({ "op": "prompt", "id": "r2", "text": "hello" }),
        )
        .await;
        let events = turn(&mut session).await;
        let listed = listed(&link).await;
        // Another subscriber is told where the logged events end.
        let mut later = link.open("session/s1").unwrap();
        ask(&later, serde_json::json!({ "op": "subscribe", "from": 1 })).await;
        let mut logged = Vec::new();
        let caught_up = loop {
            match reply(&mut later).await {
                SessionReply::Event(event) => logged.push(event.seq),
                SessionReply::CaughtUp { last } => break last,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(caught_up, listed[0].last);
        assert_eq!(logged.last(), Some(&caught_up));
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "s1");
        assert_eq!(listed[0].agent, "codex");
        assert_eq!(listed[0].conversation.as_deref(), Some("th"));
        assert!(listed[0].running && !listed[0].working);
        events
    });
    assert!(
        first.contains(&EventKind::MessageDelta {
            message: "m1".into(),
            content: Content::Text { text: "hi".into() },
        }),
        "{first:?}"
    );
    drop(endpoint);

    // A new endpoint follows the driver the keeper still holds.
    let endpoint = Endpoint::start(root, &codex);
    let again = runtime.block_on(async {
        let link = link(root).await;
        // The new endpoint lists the session from what it was started with.
        let listed = listed(&link).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].dir, root.to_string_lossy());
        let mut session = link.open("session/s1").unwrap();
        ask(
            &session,
            serde_json::json!({ "op": "subscribe", "from": 1 }),
        )
        .await;
        let events = turn(&mut session).await;
        // The agent's own TUI resumes the conversation the driver told.
        let dir = root.to_string_lossy();
        ask(
            &session,
            serde_json::json!({ "op": "start", "id": "r3", "agent": "codex", "dir": dir }),
        )
        .await;
        // The subscription caught up before or during the turn it read.
        let started = loop {
            match reply(&mut session).await {
                SessionReply::Event(_) | SessionReply::CaughtUp { .. } => continue,
                other => break other,
            }
        };
        assert_eq!(started, SessionReply::Done { id: "r3".into() });
        ask(&session, serde_json::json!({ "op": "tui", "id": "r4" })).await;
        let tui = loop {
            match reply(&mut session).await {
                SessionReply::Event(_) => continue,
                other => break other,
            }
        };
        assert_eq!(
            tui,
            SessionReply::Tui {
                id: "r4".into(),
                dir: dir.to_string(),
                command: vec![
                    codex.to_string_lossy().into_owned(),
                    "resume".into(),
                    "th".into()
                ],
            }
        );
        events
    });
    assert_eq!(again, first);
    drop(endpoint);
    runtime.block_on(async {
        let keeper = adroit_keeper::Client::new(state(root).join("keeper/keeper.sock"));
        let _ = keeper.ask(&adroit_keeper::Request::Shutdown).await;
    });
}

#[test]
fn a_start_runs_claude_in_the_permission_mode_it_names_and_codex_refuses_one() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    // A Claude Code that writes down each way it was started, then waits.
    let claude = root.join("claude");
    let started = root.join("claude-args");
    std::fs::write(
        &claude,
        format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\nexec sleep 60\n",
            started.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint(
        isolated(root)
            .args(["remote", "gateway", "--listen", "127.0.0.1:0"])
            .env("ADROIT_CODEX", &codex)
            .env("ADROIT_CLAUDE", &claude)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let dir = root.to_string_lossy();
        let mut asking = link.open("session/c1").unwrap();
        ask(
            &asking,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "claude", "dir": dir, "permission_mode": "default" }),
        )
        .await;
        assert_eq!(reply(&mut asking).await, SessionReply::Done { id: "r1".into() });
        // Claude Code's driver starts it for the first prompt.
        ask(
            &asking,
            serde_json::json!({ "op": "prompt", "id": "r1p", "text": "hello" }),
        )
        .await;
        let args = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                // The driver asks its agent things before the session runs.
                let args = std::fs::read_to_string(&started).unwrap_or_default();
                if let Some(run) = args.lines().find(|line| line.contains("--mcp-config")) {
                    return run.to_string();
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("claude started");
        assert!(args.contains("--permission-mode default"), "{args}");

        let mut refused = link.open("session/c2").unwrap();
        ask(
            &refused,
            serde_json::json!({ "op": "start", "id": "r2", "agent": "codex", "dir": dir, "permission_mode": "default" }),
        )
        .await;
        assert!(
            matches!(reply(&mut refused).await, SessionReply::Failed { id, .. } if id == "r2")
        );
    });
    drop(endpoint);
}
