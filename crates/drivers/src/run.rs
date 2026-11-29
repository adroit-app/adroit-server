//! A driver as a process: the agent started as its child, the session's
//! requests read from stdin, and its events written to stdout, numbered.

use std::path::PathBuf;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use adroit_protocol::conversation::Frames;
use adroit_protocol::{SessionEvent, SessionRequest};
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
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

/// Drives Codex's app server, started as `program app-server` in `dir`, with
/// the session's requests read from `requests` and what happens written to
/// `out`, its events numbered from `first`.
pub async fn codex(
    program: PathBuf,
    dir: PathBuf,
    model: Option<String>,
    first: u64,
    requests: impl tokio::io::AsyncRead + Unpin,
    out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut command = tokio::process::Command::new(&program);
    command.arg("app-server");
    let (codex, step) = Codex::new(dir.to_string_lossy(), model);
    drive(command, dir, codex, step, first, requests, out).await
}

/// Drives Pi's RPC mode, started as `program --mode rpc` in `dir`.
pub async fn pi(
    program: PathBuf,
    dir: PathBuf,
    model: Option<String>,
    first: u64,
    requests: impl tokio::io::AsyncRead + Unpin,
    out: impl AsyncWrite + Unpin,
) -> std::io::Result<()> {
    let mut command = tokio::process::Command::new(&program);
    command.args(["--mode", "rpc"]);
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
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
