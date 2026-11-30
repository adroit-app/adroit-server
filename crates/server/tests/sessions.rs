//! Sessions driven through their agent's protocol, as a client reaches them
//! over the link endpoint, against a Codex app server faked by a script.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use adroit_protocol::{Content, EventKind, SessionReply, SessionsReply};

mod support {
    pub mod at_socket;
    pub mod isolated;
}

use support::isolated::{Hosts, isolated, remote_info};

// The ids clients choose for new sessions.
const S1: &str = "0b9f7d4e-6c1a-4f3e-9a52-1d8e7c6b5a40";
const C1: &str = "5e2a1c9d-3b7f-4a68-8e0d-2f4c6a8b1e93";
const C2: &str = "9c4e7a2b-1d5f-4b83-a6e9-0c3d5f7a9b21";
const A: &str = "3f8b2d6a-7e1c-4d95-b0a4-6e2c8f1a3d57";

/// A Codex app server that answers each call by its id, runs each turn at
/// once, and writes down beside itself, under its process id, how it was
/// started, its environment and every line it was sent.
const APP_SERVER: &str = r#"#!/bin/sh
case " $* " in *" app-server "*) ;; *) exit 2 ;; esac
log="$(dirname "$0")/codex-$$"
env > "$log.env"
printf '%s\n' "$*" > "$log.args"
turns=0
while IFS= read -r l; do
  printf '%s\n' "$l" >> "$log.in"
  id=${l#*\"id\":\"}; id=${id%%\"*}
  case "$l" in
    *'"method":"initialize"'*) echo "{\"id\":\"$id\",\"result\":{}}" ;;
    *'"method":"config/read"'*) echo "{\"id\":\"$id\",\"result\":{\"config\":{}}}" ;;
    *'"method":"thread/'*) echo "{\"id\":\"$id\",\"result\":{\"thread\":{\"id\":\"th\"},\"model\":\"fake\"}}" ;;
    *'"method":"turn/start"'*REFUSE*) echo "{\"id\":\"$id\",\"error\":{\"message\":\"refused\"}}" ;;
    *'"method":"turn/start"'*)
      turns=$((turns + 1)); t="t$turns"
      echo "{\"id\":\"$id\",\"result\":{\"turn\":{\"id\":\"$t\"}}}"
      echo "{\"method\":\"turn/started\",\"params\":{\"turn\":{\"id\":\"$t\"}}}"
      echo '{"method":"item/started","params":{"item":{"type":"agentMessage","id":"m1"}}}'
      echo '{"method":"item/agentMessage/delta","params":{"itemId":"m1","delta":"hi"}}'
      echo "{\"method\":\"turn/completed\",\"params\":{\"turn\":{\"id\":\"$t\",\"status\":\"completed\"}}}" ;;
  esac
done
"#;

/// What one fake app server in `root` wrote down: how it was started, its
/// environment, and the lines it was sent.
struct Faked {
    args: String,
    env: String,
    sent: String,
}

/// What each fake app server in `root` wrote down so far.
fn faked(root: &Path) -> Vec<Faked> {
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    std::fs::read_dir(root)
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let stem = name.strip_suffix(".args")?.to_string();
            Some(Faked {
                args: read(root.join(format!("{stem}.args"))),
                env: read(root.join(format!("{stem}.env"))),
                sent: read(root.join(format!("{stem}.in"))),
            })
        })
        .collect()
}

/// The first fake app server in `root` that was sent `text`, once one has.
async fn sent(root: &Path, text: &str) -> Faked {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(found) = faked(root)
                .into_iter()
                .find(|faked| faked.sent.contains(text))
            {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no app server was sent {text}"))
}

/// The value `name` has in `env`, as `env` prints it.
fn variable(env: &str, name: &str) -> String {
    env.lines()
        .find_map(|line| line.strip_prefix(&format!("{name}=")))
        .unwrap_or_else(|| panic!("no {name} in {env}"))
        .to_string()
}

/// Adroit's MCP server, run as the agent of the session whose environment
/// `env` is runs it.
struct Mcp {
    child: std::process::Child,
    lines: std::io::Lines<std::io::BufReader<std::process::ChildStdout>>,
    next: u64,
}

impl Mcp {
    fn start(root: &Path, env: &str) -> Self {
        use std::io::BufRead;
        use std::process::Stdio;
        let mut child = isolated(root)
            .arg("mcp")
            .env(
                "ADROIT_DELEGATION_TOKEN",
                variable(env, "ADROIT_DELEGATION_TOKEN"),
            )
            .env(
                "ADROIT_DELEGATION_ROOT",
                variable(env, "ADROIT_DELEGATION_ROOT"),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let lines = std::io::BufReader::new(child.stdout.take().unwrap()).lines();
        let mut mcp = Self {
            child,
            lines,
            next: 0,
        };
        mcp.ask(
            "initialize",
            serde_json::json!({ "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "test", "version": "1" } }),
        );
        mcp.write(serde_json::json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
        mcp
    }

    fn write(&mut self, message: serde_json::Value) {
        use std::io::Write;
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn ask(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.next += 1;
        let id = self.next;
        self.write(
            serde_json::json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        );
        loop {
            let line = self.lines.next().expect("an answer").unwrap();
            let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == id {
                return answer["result"].clone();
            }
        }
    }

    /// What the tool `name` answers `arguments` with.
    fn call(&mut self, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        let (text, failed) = self.call_from(None, name, arguments);
        assert!(!failed, "{text}");
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text))
    }

    /// What the tool `name` answers `arguments` with, called from the agent's
    /// conversation `thread`, and whether it failed.
    fn call_from(
        &mut self,
        thread: Option<&str>,
        name: &str,
        arguments: serde_json::Value,
    ) -> (String, bool) {
        let mut params = serde_json::json!({ "name": name, "arguments": arguments });
        if let Some(thread) = thread {
            params["_meta"] = serde_json::json!({ "threadId": thread });
        }
        let result = self.ask("tools/call", params);
        let text = result["content"][0]["text"].as_str().unwrap_or_default();
        (text.to_string(), result["isError"] == true)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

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
        let mut session = link.open(format!("session/{S1}")).unwrap();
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
        let mut later = link.open(format!("session/{S1}")).unwrap();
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
        assert_eq!(listed[0].id, S1);
        assert_eq!(listed[0].agent, "codex");
        assert_eq!(listed[0].conversation.as_deref(), Some("th"));
        assert!(listed[0].running && !listed[0].working);
        assert!(listed[0].code.is_some(), "{listed:?}");
        (events, listed[0].code.clone())
    });
    let (first, code) = first;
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
        // Its record outlives the endpoint too.
        assert_eq!(listed[0].code, code);
        let mut session = link.open(format!("session/{S1}")).unwrap();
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
                    "th".into(),
                    // As a session in a terminal resumes it.
                    "--no-alt-screen".into()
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
        let mut asking = link.open(format!("session/{C1}")).unwrap();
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

        let mut refused = link.open(format!("session/{C2}")).unwrap();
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

#[test]
fn a_new_session_whose_id_is_no_uuid_is_refused_and_runs_no_agent() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint::start(root, &codex);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let dir = root.to_string_lossy();
        // The same UUID in capitals would be another driver of one record.
        for named in ["s1".to_string(), S1.to_uppercase()] {
            let mut session = link.open(format!("session/{named}")).unwrap();
            ask(
                &session,
                serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": dir }),
            )
            .await;
            match reply(&mut session).await {
                SessionReply::Failed { id, error } => {
                    assert_eq!(id, "r1");
                    assert!(error.contains("UUID"), "{named}: {error}");
                }
                other => panic!("{named}: {other:?}"),
            }
        }
        assert!(listed(&link).await.is_empty());
    });
    assert!(faked(root).is_empty());
    drop(endpoint);
}

#[test]
fn a_driven_session_opens_another_through_adroit_s_server_and_its_message_reaches_that_one_as_a_prompt()
 {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint::start(root, &codex);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let mut session = link.open(format!("session/{A}")).unwrap();
        let dir = root.to_string_lossy();
        ask(
            &session,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": dir, "name": "alpha" }),
        )
        .await;
        assert_eq!(
            reply(&mut session).await,
            SessionReply::Done { id: "r1".into() }
        );

        // Its agent is given Adroit's server and the credential it acts
        // with, and its thread what every Adroit session is told.
        let alpha = sent(root, "\"thread/start\"").await;
        assert!(
            alpha.args.contains("mcp_servers.adroit.command="),
            "{}",
            alpha.args
        );
        assert!(!alpha.args.contains("ADROIT_DELEGATION_TOKEN="), "{}", alpha.args);
        let thread = alpha
            .sent
            .lines()
            .find(|line| line.contains("\"thread/start\""))
            .unwrap();
        assert!(thread.contains("You run in Adroit"), "{thread}");

        // The session it opens is driven too, and runs its first prompt.
        let mut mcp = Mcp::start(root, &alpha.env);
        let started = mcp.call(
            "start_session",
            serde_json::json!({ "prompt": "build the thing", "agent": "codex", "name": "beta" }),
        );
        assert_eq!(started["name"], "beta", "{started}");
        let code = started["code"].as_str().unwrap().to_string();
        sent(root, "build the thing").await;
        let listed = listed(&link).await;
        assert_eq!(listed.len(), 2, "{listed:?}");
        let alpha_listed = listed.iter().find(|session| session.id == A).unwrap();
        let beta_listed = listed.iter().find(|session| session.id != A).unwrap();
        // Delegation knows a driven session by the id its client chose.
        assert_eq!(started["id"], beta_listed.id.as_str(), "{started}");
        assert_eq!(beta_listed.name.as_deref(), Some("beta"));
        assert!(beta_listed.running);
        assert_eq!(beta_listed.code.as_deref(), Some(code.as_str()));
        assert!(alpha_listed.code.is_some(), "{alpha_listed:?}");
        assert_eq!(beta_listed.parent, alpha_listed.code, "{listed:?}");
        assert_eq!(alpha_listed.parent, None);

        // What alpha sends beta reaches beta's agent as a prompt of its own.
        mcp.call(
            "send",
            serde_json::json!({ "to": code, "body": "the schema changed" }),
        );
        let beta = sent(root, "the schema changed").await;
        let delivered = beta
            .sent
            .lines()
            .find(|line| line.contains("the schema changed"))
            .unwrap();
        assert!(delivered.contains("\"turn/start\""), "{delivered}");
        assert!(delivered.contains("[message] from alpha"), "{delivered}");

        // Only alpha's own conversation acts for it, not a subagent's.
        let sending = |body: &str| serde_json::json!({ "to": code, "body": body });
        let (refused, failed) = mcp.call_from(Some("subagent"), "send", sending("from a subagent"));
        assert!(failed && refused.contains("own conversation"), "{refused}");
        let (sent_back, failed) = mcp.call_from(Some("th"), "send", sending("from alpha itself"));
        assert!(!failed, "{sent_back}");

        // A message beta's agent refuses waits for beta's next driver, which
        // takes over its record from the driver before.
        mcp.call(
            "send",
            serde_json::json!({ "to": code, "body": "REFUSE this" }),
        );
        sent(root, "REFUSE this").await;
        let beta_id = beta_listed.id.clone();
        let mut beta = link.open(format!("session/{beta_id}")).unwrap();
        ask(&beta, serde_json::json!({ "op": "stop", "id": "b1" })).await;
        assert_eq!(reply(&mut beta).await, SessionReply::Done { id: "b1".into() });
        tokio::time::timeout(Duration::from_secs(20), async {
            while self::listed(&link)
                .await
                .iter()
                .any(|session| session.id == beta_id && session.running)
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("beta's driver ended");
        ask(
            &beta,
            serde_json::json!({ "op": "start", "id": "b2", "agent": "codex", "dir": dir }),
        )
        .await;
        assert_eq!(reply(&mut beta).await, SessionReply::Done { id: "b2".into() });
        tokio::time::timeout(Duration::from_secs(20), async {
            while faked(root)
                .iter()
                .filter(|faked| faked.sent.contains("REFUSE this"))
                .count()
                < 2
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the refused message reached beta's next driver");
        mcp.call(
            "send",
            serde_json::json!({ "to": code, "body": "after the restart" }),
        );
        sent(root, "after the restart").await;
    });
    drop(endpoint);
}

/// The work host's conversation, as a window's details reach it.
struct Work {
    link: adroit_protocol::conversation::Connection,
    stamp: adroit_protocol::MutationStamp,
    asked: u64,
}

impl Work {
    async fn open(hosts: &Hosts) -> Self {
        use adroit_protocol::{Event, Request, SPOKEN};
        let info = remote_info(hosts);
        let socket = Path::new(info["work"]["socket"].as_str().unwrap());
        let mut link = support::at_socket::Connection::open(socket).await.unwrap();
        let epoch = link.hello.mutation_epoch.unwrap();
        link.requests
            .send(&Request::Hello {
                versions: SPOKEN.to_vec(),
            })
            .await
            .unwrap();
        while !matches!(
            link.events.next().await.unwrap(),
            Some(Event::Welcome { .. })
        ) {}
        let stamp = adroit_protocol::MutationStamp {
            instance: info["instance"].as_str().unwrap().into(),
            work: info["work"]["generation"].as_str().unwrap().into(),
            terminal: info["terminal"]["generation"].as_str().unwrap().into(),
            epoch,
            id: String::new(),
        };
        Self {
            link,
            stamp,
            asked: 0,
        }
    }

    /// What the work host answers when it carries out `request`.
    async fn apply(&mut self, request: adroit_protocol::Request) -> adroit_protocol::Answer {
        use adroit_protocol::{Answer, Ask, Event, MutationState, Request};
        self.asked += 1;
        let asked = self.asked;
        let stamp = adroit_protocol::MutationStamp {
            id: format!("{asked:032x}"),
            ..self.stamp.clone()
        };
        let ask = Ask::Apply {
            stamp,
            request: Box::new(request),
        };
        self.link
            .requests
            .send(&Request::Ask {
                asked,
                ask: Box::new(ask),
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(Event::Answer { asked: a, answer }) =
                    self.link.events.next().await.unwrap()
                    && a == asked
                {
                    match answer {
                        Answer::Mutation {
                            status: MutationState::Result { answer },
                        } => return *answer,
                        Answer::Mutation { .. } => panic!("{answer:?}"),
                        other => return other,
                    }
                }
            }
        })
        .await
        .expect("answered in time")
    }

    /// The requesters the details of `session` list, once `wanted` holds of
    /// them.
    async fn requesters(
        &mut self,
        session: &str,
        wanted: impl Fn(&[adroit_model::Requester]) -> bool,
    ) -> Vec<adroit_model::Requester> {
        use adroit_protocol::{Change, DetailsChange, Event, Request, Sight};
        let sight = Sight {
            details: true,
            session: Some(session.into()),
            ..Sight::default()
        };
        self.link
            .requests
            .send(&Request::Watch(Box::new(sight)))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let Some(Event::Patch(patch)) = self.link.events.next().await.unwrap() else {
                    continue;
                };
                for change in patch.changes {
                    if let Change::Details(DetailsChange::Notes {
                        session: of,
                        requesters,
                        ..
                    }) = change
                        && of == session
                        && wanted(&requesters)
                    {
                        return requesters;
                    }
                }
            }
        })
        .await
        .expect("the details listed the requesters in time")
    }
}

#[test]
fn a_driven_session_takes_requests_and_hears_words_passed_on_as_the_user_decides_in_the_details() {
    use adroit_protocol::{Answer, Request};
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint::start(root, &codex);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let mut alpha_stream = link.open(format!("session/{A}")).unwrap();
        let dir = root.to_string_lossy();
        ask(
            &alpha_stream,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": dir, "name": "alpha" }),
        )
        .await;
        assert_eq!(answer(&mut alpha_stream).await, SessionReply::Done { id: "r1".into() });
        let alpha_env = sent(root, "\"thread/start\"").await.env;
        let mut alpha = Mcp::start(root, &alpha_env);
        let started = alpha.call(
            "start_session",
            serde_json::json!({ "prompt": "build the thing", "agent": "codex", "name": "beta" }),
        );
        let beta_code = started["code"].as_str().unwrap().to_string();
        let beta_id = started["id"].as_str().unwrap().to_string();
        let mut beta = Mcp::start(root, &sent(root, "build the thing").await.env);
        let alpha_code = listed(&link)
            .await
            .into_iter()
            .find(|session| session.id == A)
            .and_then(|session| session.code)
            .unwrap();
        let mut work = Work::open(&hosts).await;

        // Alpha takes up what beta asks of it once the user lets beta ask.
        let asking = serde_json::json!({ "to": alpha_code, "body": "review it" });
        assert_eq!(beta.call("request", asking.clone())["taken_up"], false);
        let listed = work
            .requesters(A, |requesters| !requesters.is_empty())
            .await;
        assert_eq!(listed[0].code.as_str(), beta_code);
        assert!(!listed[0].taken_up);
        let letting = Request::TakeRequests {
            id: A.into(),
            from: beta_code.parse().unwrap(),
            taken_up: true,
        };
        assert_eq!(work.apply(letting).await, Answer::Done);
        work.requesters(A, |requesters| requesters.iter().any(|r| r.taken_up))
            .await;
        assert_eq!(beta.call("request", asking)["taken_up"], true);

        // What alpha proposes reaches beta as the user's words once approved.
        let proposing = |to: &str, body: &str| serde_json::json!({ "to": [to], "body": body });
        let proposed = alpha.call("propose_relay", proposing(&beta_code, "use tabs"));
        let relay: adroit_model::MessageId =
            serde_json::from_value(proposed["proposed"].clone()).unwrap();
        let approving = Request::ApproveRelay {
            id: relay,
            to: vec![beta_code.parse().unwrap()],
        };
        assert_eq!(work.apply(approving).await, Answer::Done);
        let heard = sent(root, "use tabs").await.sent;
        assert!(heard.contains("[user] through alpha"), "{heard}");

        // Words that came through alpha are not beta's to pass on, until the
        // user writes to beta.
        let (refused, failed) =
            beta.call_from(None, "propose_relay", proposing(&alpha_code, "use tabs"));
        assert!(failed && refused.contains("through another session"), "{refused}");
        let mut beta_stream = link.open(format!("session/{beta_id}")).unwrap();
        ask(
            &beta_stream,
            serde_json::json!({ "op": "prompt", "id": "b1", "text": "tell alpha to use spaces" }),
        )
        .await;
        assert_eq!(answer(&mut beta_stream).await, SessionReply::Done { id: "b1".into() });
        let proposed = beta.call("propose_relay", proposing(&alpha_code, "use spaces"));

        // What the user declines is passed on to nobody.
        let relay: adroit_model::MessageId =
            serde_json::from_value(proposed["proposed"].clone()).unwrap();
        assert_eq!(work.apply(Request::DeclineRelay { id: relay }).await, Answer::Done);
        let late = Request::ApproveRelay {
            id: relay,
            to: vec![alpha_code.parse().unwrap()],
        };
        assert!(matches!(work.apply(late).await, Answer::Failed { .. }));
    });
    drop(endpoint);
}

/// The next reply on `stream` that is no event of the log.
async fn answer(stream: &mut adroit_link::Stream) -> SessionReply {
    loop {
        match reply(stream).await {
            SessionReply::Event(_) | SessionReply::CaughtUp { .. } => continue,
            other => return other,
        }
    }
}

/// Waits until `link` lists the session `id` as its driver not running.
async fn stopped(link: &adroit_link::Connection, id: &str) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while listed(link)
            .await
            .iter()
            .any(|session| session.id == id && session.running)
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the driver ended");
}

#[test]
fn a_session_renamed_keeps_its_name_and_one_forgotten_once_its_driver_ended_is_gone_for_good() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint::start(root, &codex);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let mut session = link.open(format!("session/{S1}")).unwrap();
        let dir = root.to_string_lossy();
        ask(
            &session,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": dir }),
        )
        .await;
        assert_eq!(
            answer(&mut session).await,
            SessionReply::Done { id: "r1".into() }
        );
        let mut watching = link.open("sessions").unwrap();
        let _first = reply_list(&mut watching).await;
        ask(
            &session,
            serde_json::json!({ "op": "rename", "id": "r2", "name": "the fix" }),
        )
        .await;
        assert_eq!(
            answer(&mut session).await,
            SessionReply::Done { id: "r2".into() }
        );
        // The change is told on the sessions stream.
        loop {
            if let SessionsReply::Changed { session } = reply_list(&mut watching).await
                && session.name.as_deref() == Some("the fix")
            {
                break;
            }
        }
        // Its agent's tools see the name the user gave.
        let env = sent(root, "\"thread/start\"").await.env;
        let mut mcp = Mcp::start(root, &env);
        let listed_by_tools = mcp.call("sessions", serde_json::json!({}));
        assert_eq!(listed_by_tools[0]["name"], "the fix", "{listed_by_tools}");

        // A session whose driver runs is not forgotten.
        ask(&session, serde_json::json!({ "op": "forget", "id": "r3" })).await;
        assert!(
            matches!(answer(&mut session).await, SessionReply::Failed { id, .. } if id == "r3")
        );
        ask(&session, serde_json::json!({ "op": "stop", "id": "r4" })).await;
        assert_eq!(
            answer(&mut session).await,
            SessionReply::Done { id: "r4".into() }
        );
        stopped(&link, S1).await;
        // Another stream open on the session all along.
        let mut other = link.open(format!("session/{S1}")).unwrap();
        ask(&other, serde_json::json!({ "op": "subscribe", "from": 1 })).await;
        while !matches!(reply(&mut other).await, SessionReply::CaughtUp { .. }) {}
        ask(&session, serde_json::json!({ "op": "forget", "id": "r5" })).await;
        assert_eq!(
            answer(&mut session).await,
            SessionReply::Done { id: "r5".into() }
        );
        assert!(listed(&link).await.is_empty());
        // Those watching the sessions are told it is gone.
        loop {
            if let SessionsReply::Removed { id } = reply_list(&mut watching).await {
                assert_eq!(id, S1);
                break;
            }
        }
        // The streams open on it end, for their clients to open them anew on
        // the session a start makes of the id.
        for stream in [&mut session, &mut other] {
            let ended = tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    match stream.recv().await {
                        Ok(Some(_)) => continue,
                        _ => return,
                    }
                }
            })
            .await;
            assert!(ended.is_ok(), "the stream stays open");
        }
        let mut again = link.open(format!("session/{S1}")).unwrap();
        let dir = root.to_string_lossy();
        ask(
            &again,
            serde_json::json!({ "op": "start", "id": "r6", "agent": "codex", "dir": dir }),
        )
        .await;
        assert_eq!(
            answer(&mut again).await,
            SessionReply::Done { id: "r6".into() }
        );
        ask(&again, serde_json::json!({ "op": "subscribe", "from": 1 })).await;
        ask(
            &again,
            serde_json::json!({ "op": "prompt", "id": "r7", "text": "anew" }),
        )
        .await;
        assert_eq!(
            answer(&mut again).await,
            SessionReply::Done { id: "r7".into() }
        );
        ask(&again, serde_json::json!({ "op": "stop", "id": "r8" })).await;
        assert_eq!(
            answer(&mut again).await,
            SessionReply::Done { id: "r8".into() }
        );
        stopped(&link, S1).await;
        ask(&again, serde_json::json!({ "op": "forget", "id": "r9" })).await;
        assert_eq!(
            answer(&mut again).await,
            SessionReply::Done { id: "r9".into() }
        );
    });
    drop(endpoint);
    // Nor does a work host that starts again list it.
    let endpoint = Endpoint::start(root, &codex);
    runtime.block_on(async {
        let link = link(root).await;
        assert!(listed(&link).await.is_empty());
    });
    drop(endpoint);
}

async fn reply_list(stream: &mut adroit_link::Stream) -> SessionsReply {
    let message = tokio::time::timeout(Duration::from_secs(20), stream.recv())
        .await
        .expect("in time")
        .unwrap()
        .expect("a reply");
    serde_json::from_slice(&message).unwrap()
}

#[test]
fn a_start_runs_its_agent_under_the_profile_and_with_the_permissions_it_names() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let settings = root.join("config/adroit/settings.toml");
    std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
    std::fs::write(
        &settings,
        "[[profiles]]\nid = \"claude\"\nagent = \"claude\"\n\n[[profiles]]\nid = \"careful\"\nagent = \"claude\"\n[profiles.launch.env]\nMARK = \"careful\"\n[profiles.claude]\npermission_mode = \"plan\"\n",
    )
    .unwrap();
    // A Claude Code that writes down how the driver started it, then waits;
    // the work host asks it other things besides.
    let claude = root.join("claude");
    std::fs::write(
        &claude,
        format!(
            "#!/bin/sh\ncase \"$*\" in *--mcp-config*) ;; *) exit 0 ;; esac\nprintf '%s\\n' \"$*\" > '{0}/claude.args.tmp'\nenv > '{0}/claude.env'\nmv '{0}/claude.args.tmp' '{0}/claude.args'\nexec sleep 60\n",
            root.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint(
        isolated(root)
            .args(["remote", "gateway", "--listen", "127.0.0.1:0"])
            .env("ADROIT_CLAUDE", &claude)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap(),
    );
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let dir = root.to_string_lossy();
        let mut session = link.open(format!("session/{C1}")).unwrap();
        ask(
            &session,
            serde_json::json!({
                "op": "start", "id": "r1", "agent": "claude", "dir": dir, "profile": "careful",
                "permissions": { "profile": "custom", "options": {
                    "agent": "claude", "permission_mode": "acceptEdits", "disallowed_tools": ["Bash"] } },
            }),
        )
        .await;
        assert_eq!(answer(&mut session).await, SessionReply::Done { id: "r1".into() });
        ask(
            &session,
            serde_json::json!({ "op": "prompt", "id": "r2", "text": "hello" }),
        )
        .await;
        let args = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Ok(args) = std::fs::read_to_string(root.join("claude.args")) {
                    return args;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("claude started");
        assert!(args.contains("--permission-mode acceptEdits"), "{args}");
        assert!(!args.contains("--permission-mode plan"), "{args}");
        assert!(args.contains("--disallowedTools Bash"), "{args}");
        let env = std::fs::read_to_string(root.join("claude.env")).unwrap();
        assert!(env.lines().any(|line| line == "MARK=careful"), "{env}");
        let listed = listed(&link).await;
        assert_eq!(listed[0].profile.as_deref(), Some("careful"));

        // A profile that is not defined starts nothing.
        let mut refused = link.open(format!("session/{C2}")).unwrap();
        ask(
            &refused,
            serde_json::json!({ "op": "start", "id": "r3", "agent": "claude", "dir": dir, "profile": "gone" }),
        )
        .await;
        match answer(&mut refused).await {
            SessionReply::Failed { error, .. } => assert!(error.contains("gone"), "{error}"),
            other => panic!("{other:?}"),
        }
    });
    drop(endpoint);
}

#[test]
fn a_scratch_session_runs_in_a_folder_of_its_own_under_the_scratch_folder_and_is_told_so() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let endpoint = Endpoint::start(root, &codex);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let mut session = link.open(format!("session/{S1}")).unwrap();
        ask(
            &session,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": "", "scratch": true }),
        )
        .await;
        assert_eq!(answer(&mut session).await, SessionReply::Done { id: "r1".into() });
        let listed = listed(&link).await;
        let dir = PathBuf::from(&listed[0].dir);
        assert_eq!(dir.file_name().unwrap(), S1, "{dir:?}");
        assert!(dir.is_dir(), "{dir:?}");
        assert!(dir.starts_with(root), "{dir:?}");
        let thread = sent(root, "\"thread/start\"").await;
        let started = thread
            .sent
            .lines()
            .find(|line| line.contains("\"thread/start\""))
            .unwrap();
        assert!(started.contains("scratch folder"), "{started}");
        assert!(started.contains(&*dir.to_string_lossy()), "{started}");

        // A prompt's images reach its agent with its text.
        ask(
            &session,
            serde_json::json!({ "op": "prompt", "id": "r2", "text": "what is this",
                "images": [{ "mime": "image/png", "data": "iVBORw0K" }] }),
        )
        .await;
        let turn = sent(root, "what is this").await;
        assert!(
            turn.sent.contains("data:image/png;base64,iVBORw0K"),
            "{}",
            turn.sent
        );
    });
    drop(endpoint);
}

#[test]
fn a_session_opened_in_a_new_worktree_is_driven_in_the_worktree_made_for_it() {
    let hosts = Hosts::new();
    let root = hosts.0.path();
    let codex = root.join("codex");
    std::fs::write(&codex, APP_SERVER).unwrap();
    std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    ] {
        let made = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(made.success());
    }
    let endpoint = Endpoint::start(root, &codex);
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let link = link(root).await;
        let session = link.open(format!("session/{A}")).unwrap();
        ask(
            &session,
            serde_json::json!({ "op": "start", "id": "r1", "agent": "codex", "dir": repo.to_string_lossy() }),
        )
        .await;
        let alpha = sent(root, "\"thread/start\"").await;
        let mut mcp = Mcp::start(root, &alpha.env);
        let started = mcp.call(
            "start_session",
            serde_json::json!({ "prompt": "build the feature", "agent": "codex", "name": "feature", "worktree": true }),
        );
        let dir = PathBuf::from(started["dir"].as_str().unwrap());
        assert_ne!(dir, repo, "{started}");
        assert!(dir.join(".git").exists(), "{started}");
        sent(root, "build the feature").await;
        let listed = listed(&link).await;
        let beta = listed.iter().find(|session| session.id != A).unwrap();
        assert_eq!(PathBuf::from(&beta.dir), dir);
    });
    drop(endpoint);
}
