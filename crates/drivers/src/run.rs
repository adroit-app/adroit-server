//! A driver as a process: the agent started as its child, the session's
//! requests read from stdin, and its events written to stdout, numbered.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use adroit_protocol::conversation::Frames;
use adroit_protocol::{SessionEvent, SessionRequest};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::DriverOutput;
use crate::codex::Codex;
use crate::pi::Pi;
use crate::step::{Driver, Said, Step};

/// Numbers what a driver's steps say, from the number its session's log
/// goes on from.
struct Numbering {
    next: u64,
}

impl Numbering {
    fn output(&mut self, said: Said) -> DriverOutput {
        match said {
            Said::Event(kind) => {
                let event = SessionEvent {
                    seq: self.next,
                    at: now(),
                    kind,
                };
                self.next += 1;
                DriverOutput::Event { event }
            }
            Said::Done { id } => DriverOutput::Done { id },
            Said::Failed { id, error } => DriverOutput::Failed { id, error },
        }
    }
}

/// What the work host gives a session's agent beyond the session itself: the
/// arguments that give it Adroit's MCP server and instructions, in the words
/// its own adapter has for them.
#[derive(Clone, Debug, Default)]
pub struct Given {
    /// Handed to the agent after the driver's own arguments.
    pub args: Vec<String>,
    /// The adroit whose `mcp` serves Adroit's MCP server, for Claude Code,
    /// whose MCP configuration the driver writes itself.
    pub mcp: Option<PathBuf>,
    /// What Codex's thread is told after the developer instructions Codex is
    /// configured with.
    pub instructions: Option<String>,
}

/// One session's agent, as a driver starts it.
pub struct Session {
    /// The agent's own program.
    pub program: PathBuf,
    pub dir: PathBuf,
    pub model: Option<String>,
    /// The agent's conversation to go on with.
    pub resume: Option<String>,
    /// The number the session's log goes on from.
    pub first: u64,
    pub given: Given,
}

/// Drives Codex's app server, started as `program app-server` in `dir`, with
/// the session's requests read from `requests` and what happens written to
/// `out`, its events numbered from `first`.
pub async fn codex(
    session: Session,
    requests: impl tokio::io::AsyncRead + Unpin,
    out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let Session {
        program,
        dir,
        model,
        resume,
        first,
        given,
    } = session;
    let mut command = tokio::process::Command::new(&program);
    // Codex takes its root options after a subcommand too.
    command.arg("app-server").args(&given.args);
    let (codex, step) = Codex::resuming(dir.to_string_lossy(), model, resume);
    let codex = codex.instructed(given.instructions);
    drive(command, dir, codex, step, first, requests, out).await
}

/// Drives Pi's RPC mode, started as `program --mode rpc` in `dir`.
pub async fn pi(
    session: Session,
    requests: impl tokio::io::AsyncRead + Unpin,
    out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let Session {
        program,
        dir,
        model,
        resume,
        first,
        given,
    } = session;
    let mut command = tokio::process::Command::new(&program);
    command.args(["--mode", "rpc"]);
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
    if let Some(session) = resume {
        command.arg("--session").arg(session);
    }
    command.args(&given.args);
    let (pi, step) = Pi::new();
    drive(command, dir, pi, step, first, requests, out).await
}

/// Runs `command` in `dir` as the agent `driver` translates, until the
/// requests end, a client stops the session, or the agent ends.
async fn drive(
    mut command: tokio::process::Command,
    dir: PathBuf,
    mut driver: impl Driver,
    first_step: Step,
    first: u64,
    requests: impl tokio::io::AsyncRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut agent = command
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let mut to_agent = agent.stdin.take().expect("piped");
    // Written apart from reading, so that a long message to the agent never
    // stops what it says from being read.
    let (sending, mut queued) = mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        while let Some(message) = queued.recv().await {
            let mut line = message.to_string();
            line.push('\n');
            if to_agent.write_all(line.as_bytes()).await.is_err() || to_agent.flush().await.is_err()
            {
                return;
            }
        }
    });
    let mut from_agent = Frames::new(BufReader::new(agent.stdout.take().expect("piped")));
    let mut requests = Frames::new(BufReader::new(requests));
    let mut numbering = Numbering { next: first };
    deliver(first_step, &sending, &mut numbering, &mut out).await?;
    loop {
        let step = tokio::select! {
            line = requests.next() => match line {
                Ok(Some(line)) => match serde_json::from_str::<SessionRequest>(line.trim_end()) {
                    Ok(SessionRequest::Stop { id }) => {
                        write(&mut out, &DriverOutput::Done { id }).await?;
                        break;
                    }
                    Ok(request) => driver.request(request),
                    Err(error) => Step {
                        to_agent: Vec::new(),
                        out: vec![Said::Failed { id: String::new(), error: error.to_string() }],
                    },
                },
                _ => break,
            },
            line = from_agent.next() => match line {
                Ok(Some(line)) => match serde_json::from_str::<Value>(line.trim_end()) {
                    Ok(message) => driver.message(message),
                    Err(_) => continue,
                },
                _ => break,
            },
        };
        deliver(step, &sending, &mut numbering, &mut out).await?;
    }
    drop(sending);
    writer.abort();
    let _ = agent.start_kill();
    let _ = agent.wait().await;
    Ok(())
}

async fn deliver(
    step: Step,
    to_agent: &mpsc::UnboundedSender<Value>,
    numbering: &mut Numbering,
    out: &mut (impl AsyncWrite + Unpin),
) -> std::io::Result<()> {
    for message in step.to_agent {
        let _ = to_agent.send(message);
    }
    for said in step.out {
        write(out, &numbering.output(said)).await?;
    }
    Ok(())
}

async fn write(out: &mut (impl AsyncWrite + Unpin), output: &DriverOutput) -> std::io::Result<()> {
    let mut line = serde_json::to_string(output).map_err(std::io::Error::other)?;
    line.push('\n');
    out.write_all(line.as_bytes()).await?;
    out.flush().await
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// How a Claude Code session is driven.
pub struct ClaudeSession {
    /// The user's own `claude`.
    pub program: PathBuf,
    pub dir: PathBuf,
    pub model: Option<String>,
    /// The permission mode it runs in; the user's settings decide without one.
    pub permission_mode: Option<String>,
    /// Claude Code's conversation to go on with.
    pub resume: Option<String>,
    /// The number the session's log goes on from.
    pub first: u64,
    /// The program whose `approvals <socket>` serves the permission prompt
    /// tool.
    pub approver: PathBuf,
    pub given: Given,
}

/// The variables Adroit's MCP server finds the session's credential in,
/// handed on from the driver's own environment.
const DELEGATION_ENV: [&str; 2] = ["ADROIT_DELEGATION_TOKEN", "ADROIT_DELEGATION_ROOT"];

/// Claude Code's MCP configuration: the approvals server `approver` runs on
/// `socket`, and Adroit's own server when `mcp` names the adroit to run it.
fn claude_mcp(approver: &Path, socket: &Path, mcp: Option<&Path>) -> Value {
    let mut servers = serde_json::Map::new();
    servers.insert(
        crate::approvals::SERVER.into(),
        serde_json::json!({ "command": approver, "args": ["approvals", socket] }),
    );
    if let Some(program) = mcp {
        // Named in the configuration, the credential would be written to a
        // file; Claude Code puts the variables in from its environment.
        let env: serde_json::Map<String, Value> = DELEGATION_ENV
            .iter()
            .map(|name| (name.to_string(), Value::String(format!("${{{name}}}"))))
            .collect();
        servers.insert(
            "adroit".into(),
            serde_json::json!({
                "type": "stdio", "command": program, "args": ["mcp"], "env": env,
            }),
        );
    }
    serde_json::json!({ "mcpServers": servers })
}

/// Drives Claude Code headless: `program -p` with stream-json, in `dir`,
/// started when a prompt comes and resumed by its session id when it ended.
/// Its approvals are asked through `approver approvals <socket>`, the MCP
/// server [`crate::approvals`] serves, run as Claude Code's permission prompt
/// tool.
pub async fn claude(
    session: ClaudeSession,
    requests: impl tokio::io::AsyncRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let ClaudeSession {
        program,
        dir,
        model,
        permission_mode,
        resume,
        first,
        approver,
        given,
    } = session;
    use std::collections::HashMap;
    use tokio::net::UnixListener;

    // A folder of this driver's own, readable by its user alone, for the
    // approvals socket and the MCP configuration naming it.
    let private = tempfile::Builder::new()
        .prefix("adroit-claude-")
        .tempdir()?;
    let socket = private.path().join("approvals.sock");
    let listener = UnixListener::bind(&socket)?;
    let config = private.path().join("mcp.json");
    std::fs::write(
        &config,
        claude_mcp(&approver, &socket, given.mcp.as_deref()).to_string(),
    )?;

    let mut driver = crate::claude::Claude::resuming(resume);
    let mut numbering = Numbering { next: first };
    let mut requests = Frames::new(BufReader::new(requests));
    let mut agent: Option<Agent> = None;
    let mut waiting: HashMap<String, tokio::net::unix::OwnedWriteHalf> = HashMap::new();
    let mut asked = 0u64;
    loop {
        let step = tokio::select! {
            line = requests.next() => match line {
                Ok(Some(line)) => match serde_json::from_str::<SessionRequest>(line.trim_end()) {
                    Ok(SessionRequest::Stop { id }) => {
                        write(&mut out, &DriverOutput::Done { id }).await?;
                        break;
                    }
                    Ok(request) => driver.request(request),
                    Err(error) => Step {
                        to_agent: Vec::new(),
                        out: vec![Said::Failed { id: String::new(), error: error.to_string() }],
                    },
                },
                _ => break,
            },
            line = async {
                match agent.as_mut() {
                    Some(agent) => agent.lines.next().await,
                    None => std::future::pending().await,
                }
            } => match line {
                Ok(Some(line)) => match serde_json::from_str::<Value>(line.trim_end()) {
                    Ok(message) => driver.message(message),
                    Err(_) => continue,
                },
                _ => {
                    if let Some(mut ended) = agent.take() {
                        let _ = ended.child.wait().await;
                    }
                    driver.message(serde_json::json!({ "adroit": "exited" }))
                }
            },
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let (read, write) = stream.into_split();
                let mut line = String::new();
                if BufReader::new(read).read_line(&mut line).await.is_err() {
                    continue;
                }
                let Ok(mut approval) = serde_json::from_str::<Value>(&line) else { continue };
                asked += 1;
                let id = format!("approval-{asked}");
                waiting.insert(id.clone(), write);
                approval["adroit"] = serde_json::json!("approval");
                approval["id"] = serde_json::json!(id);
                driver.message(approval)
            },
        };
        for message in step.to_agent {
            match message["adroit"].as_str() {
                Some("answer") => {
                    let id = message["id"].as_str().unwrap_or_default();
                    if let Some(mut write) = waiting.remove(id) {
                        let mut line = message.to_string();
                        line.push('\n');
                        let _ = write.write_all(line.as_bytes()).await;
                    }
                }
                Some("interrupt") => {
                    // As the headless docs say to: Claude Code ends the turn.
                    if let Some(pid) = agent.as_ref().and_then(|agent| agent.child.id()) {
                        // SAFETY: kill only sends a signal to the child.
                        unsafe { libc::kill(pid as libc::pid_t, libc::SIGINT) };
                    }
                }
                _ => {
                    if agent.is_none() {
                        agent = Some(Agent::start(
                            &program,
                            &dir,
                            model.as_deref(),
                            permission_mode.as_deref(),
                            driver.session.as_deref(),
                            &config,
                            &given.args,
                        )?);
                    }
                    if let Some(agent) = agent.as_mut() {
                        let mut line = message.to_string();
                        line.push('\n');
                        agent.stdin.write_all(line.as_bytes()).await?;
                        agent.stdin.flush().await?;
                    }
                }
            }
        }
        for said in step.out {
            write(&mut out, &numbering.output(said)).await?;
        }
    }
    if let Some(mut agent) = agent {
        let _ = agent.child.start_kill();
        let _ = agent.child.wait().await;
    }
    Ok(())
}

/// One run of Claude Code.
struct Agent {
    child: tokio::process::Child,
    stdin: tokio::process::ChildStdin,
    lines: Frames<BufReader<tokio::process::ChildStdout>>,
}

impl Agent {
    fn start(
        program: &std::path::Path,
        dir: &std::path::Path,
        model: Option<&str>,
        permission_mode: Option<&str>,
        session: Option<&str>,
        config: &std::path::Path,
        given: &[String],
    ) -> std::io::Result<Self> {
        let mut command = tokio::process::Command::new(program);
        command
            .args([
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .args(["--verbose", "--include-partial-messages"])
            .arg("--mcp-config")
            .arg(config)
            .args(["--permission-prompt-tool", crate::approvals::TOOL]);
        if let Some(model) = model {
            command.arg("--model").arg(model);
        }
        if let Some(mode) = permission_mode {
            command.arg("--permission-mode").arg(mode);
        }
        if let Some(session) = session {
            command.arg("--resume").arg(session);
        }
        command.args(given);
        let mut child = command
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        Ok(Self {
            stdin: child.stdin.take().expect("piped"),
            lines: Frames::new(BufReader::new(child.stdout.take().expect("piped"))),
            child,
        })
    }
}

/// Drives OpenCode's server, started as `program serve` in `dir` on a port of
/// its choosing, with a password of this driver's own, so that no one else on
/// the machine reaches it.
pub async fn opencode(
    session: Session,
    requests: impl tokio::io::AsyncRead + Unpin,
    mut out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    use base64::Engine as _;

    let Session {
        program,
        dir,
        model,
        resume,
        first,
        given,
    } = session;
    let password = {
        let mut bytes = [0u8; 24];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut random| std::io::Read::read_exact(&mut random, &mut bytes))?;
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let mut agent = tokio::process::Command::new(&program)
        .args(["serve", "--port", "0", "--hostname", "127.0.0.1"])
        .args(&given.args)
        .env("OPENCODE_SERVER_PASSWORD", &password)
        .current_dir(&dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let mut said = BufReader::new(agent.stdout.take().expect("piped")).lines();
    let address = loop {
        let Some(line) = said.next_line().await? else {
            return Err(std::io::Error::other("OpenCode ended before it listened"));
        };
        if let Some(url) = line.split("listening on http://").nth(1)
            && let Ok(address) = url.trim().trim_end_matches('/').parse()
        {
            break address;
        }
    };
    let server = crate::http::Server {
        address,
        authorization: Some(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("opencode:{password}"))
        )),
    };
    let (events, mut told) = mpsc::unbounded_channel::<Value>();
    let following = {
        let (server, events) = (server.clone(), events.clone());
        tokio::spawn(async move { server.events("/event", events).await })
    };
    let (mut driver, first_step) = crate::opencode::OpenCode::resuming(model.as_deref(), resume);
    let mut numbering = Numbering { next: first };
    let mut requests = Frames::new(BufReader::new(requests));
    let mut pending = Some(first_step);
    loop {
        let step = match pending.take() {
            Some(step) => step,
            None => tokio::select! {
                line = requests.next() => match line {
                    Ok(Some(line)) => match serde_json::from_str::<SessionRequest>(line.trim_end()) {
                        Ok(SessionRequest::Stop { id }) => {
                            write(&mut out, &DriverOutput::Done { id }).await?;
                            break;
                        }
                        Ok(request) => driver.request(request),
                        Err(error) => Step {
                            to_agent: Vec::new(),
                            out: vec![Said::Failed { id: String::new(), error: error.to_string() }],
                        },
                    },
                    _ => break,
                },
                Some(message) = told.recv() => driver.message(message),
                _ = agent.wait() => break,
            },
        };
        for message in step.to_agent {
            let http = &message["http"];
            let (server, events) = (server.clone(), events.clone());
            let call = http["call"].clone();
            let method = http["method"].as_str().unwrap_or("GET").to_string();
            let path = http["path"].as_str().unwrap_or("/").to_string();
            let body = http.get("body").filter(|body| !body.is_null()).cloned();
            tokio::spawn(async move {
                let answer = match server.request(&method, &path, body.as_ref()).await {
                    Ok((status, body)) => serde_json::json!({
                        "adroit": "response", "call": call, "status": status, "body": body,
                    }),
                    Err(error) => serde_json::json!({
                        "adroit": "response", "call": call, "status": 0, "body": error.to_string(),
                    }),
                };
                let _ = events.send(answer);
            });
        }
        for said in step.out {
            write(&mut out, &numbering.output(said)).await?;
        }
    }
    following.abort();
    let _ = agent.start_kill();
    let _ = agent.wait().await;
    Ok(())
}
