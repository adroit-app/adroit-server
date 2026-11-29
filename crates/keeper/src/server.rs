use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::ChildStdin;
use tokio::sync::watch;

use crate::{Answer, Buffer, Child, Exit, MAX_REQUEST, Output, Request, Signal};

/// How much of each child's output the keeper holds unread.
pub const HELD: usize = 16 << 20;

/// The most bytes one data output carries, so that its line, in base64, fits
/// what a client reads.
pub const CHUNK: usize = 256 * 1024;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

struct Held {
    pid: Option<u32>,
    buffer: Buffer,
    exited: Option<Exit>,
    /// Told the offset after the last byte, whenever the child writes or ends.
    written: watch::Sender<u64>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
}

/// The children one keeper holds.
#[derive(Clone)]
pub struct Keeper {
    children: Arc<Mutex<HashMap<String, Held>>>,
    /// Where each child's stderr goes, as `<id>.log`.
    logs: Option<PathBuf>,
    held: usize,
    shutdown: Arc<tokio::sync::Notify>,
}

impl Keeper {
    pub fn new(logs: Option<PathBuf>) -> Self {
        Self::holding(logs, HELD)
    }

    pub fn holding(logs: Option<PathBuf>, held: usize) -> Self {
        Self {
            children: Arc::default(),
            logs,
            held,
            shutdown: Arc::default(),
        }
    }

    /// Answers every connection `listener` accepts, until it fails or the
    /// keeper is asked to shut down.
    pub async fn serve(&self, listener: UnixListener) -> std::io::Result<()> {
        loop {
            let (stream, _) = tokio::select! {
                accepted = listener.accept() => accepted?,
                _ = self.shutdown.notified() => return Ok(()),
            };
            let keeper = self.clone();
            tokio::spawn(async move {
                let _ = keeper.connection(stream).await;
            });
        }
    }

    async fn connection(&self, stream: UnixStream) -> std::io::Result<()> {
        let (read, mut write) = stream.into_split();
        let mut line = String::new();
        let mut read = BufReader::new(read.take(MAX_REQUEST as u64));
        read.read_line(&mut line).await?;
        let request = match serde_json::from_str::<Request>(&line) {
            Ok(request) => request,
            Err(error) => {
                return send(
                    &mut write,
                    &Answer::Failed {
                        error: error.to_string(),
                    },
                )
                .await;
            }
        };
        if let Request::Attach { id, from } = request {
            return self.attach(&id, from, read, &mut write).await;
        }
        let answer = self.answer(request).await;
        send(&mut write, &answer).await
    }

    async fn answer(&self, request: Request) -> Answer {
        let failed = |error: String| Answer::Failed { error };
        match request {
            Request::Spawn {
                id,
                program,
                args,
                env,
                dir,
            } => match self.spawn(id, program, args, env, dir) {
                Ok(()) => Answer::Done,
                Err(error) => failed(error.to_string()),
            },
            Request::Write { id, data } => {
                let Ok(bytes) = B64.decode(data) else {
                    return failed("the data is not base64".into());
                };
                let Some(stdin) = self.stdin(&id) else {
                    return failed(format!("no child {id}"));
                };
                let mut stdin = stdin.lock().await;
                match stdin.as_mut() {
                    Some(stdin) => match stdin.write_all(&bytes).await {
                        Ok(()) => Answer::Done,
                        Err(error) => failed(error.to_string()),
                    },
                    None => failed(format!("the stdin of {id} is closed")),
                }
            }
            Request::Close { id } => match self.stdin(&id) {
                Some(stdin) => {
                    stdin.lock().await.take();
                    Answer::Done
                }
                None => failed(format!("no child {id}")),
            },
            Request::Signal { id, signal } => {
                let pid = self
                    .children
                    .lock()
                    .unwrap()
                    .get(&id)
                    .and_then(|held| held.exited.is_none().then_some(held.pid).flatten());
                match pid {
                    Some(pid) => match signalled(pid, signal) {
                        Ok(()) => Answer::Done,
                        Err(error) => failed(error.to_string()),
                    },
                    None => failed(format!("no running child {id}")),
                }
            }
            Request::List => Answer::Children {
                children: self
                    .children
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(id, held)| Child {
                        id: id.clone(),
                        pid: held.pid,
                        written: held.buffer.end(),
                        exited: held.exited,
                    })
                    .collect(),
            },
            Request::Forget { id } => {
                let mut children = self.children.lock().unwrap();
                match children.get(&id) {
                    Some(held) if held.exited.is_some() => {
                        children.remove(&id);
                        Answer::Done
                    }
                    Some(_) => failed(format!("{id} still runs")),
                    None => failed(format!("no child {id}")),
                }
            }
            Request::Shutdown => {
                self.shutdown.notify_one();
                Answer::Done
            }
            Request::Attach { .. } => unreachable!("answered as a stream"),
        }
    }

    fn stdin(&self, id: &str) -> Option<Arc<tokio::sync::Mutex<Option<ChildStdin>>>> {
        self.children
            .lock()
            .unwrap()
            .get(id)
            .map(|held| held.stdin.clone())
    }

    fn spawn(
        &self,
        id: String,
        program: PathBuf,
        args: Vec<String>,
        env: Vec<(String, String)>,
        dir: PathBuf,
    ) -> std::io::Result<()> {
        let mut children = self.children.lock().unwrap();
        if children.contains_key(&id) {
            return Err(std::io::Error::other(format!(
                "a child {id} is held already"
            )));
        }
        let stderr = match &self.logs {
            Some(logs) => {
                std::fs::create_dir_all(logs)?;
                Stdio::from(
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(logs.join(format!("{}.log", file_name(&id))))?,
                )
            }
            None => Stdio::null(),
        };
        let mut child = tokio::process::Command::new(&program)
            .args(&args)
            .envs(env)
            .current_dir(&dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(stderr)
            .spawn()?;
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().expect("piped");
        let (written, _) = watch::channel(0);
        children.insert(
            id.clone(),
            Held {
                pid: child.id(),
                buffer: Buffer::new(self.held),
                exited: None,
                written,
                stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
            },
        );
        drop(children);
        let children = self.children.clone();
        tokio::spawn(async move {
            let mut chunk = vec![0; 64 * 1024];
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Some(held) = children.lock().unwrap().get_mut(&id) {
                            held.buffer.push(&chunk[..n]);
                            held.written.send_replace(held.buffer.end());
                        }
                    }
                }
            }
            let status = child.wait().await.ok();
            if let Some(held) = children.lock().unwrap().get_mut(&id) {
                held.exited = Some(Exit {
                    code: status.and_then(|status| status.code()),
                });
                held.written.send_modify(|_| {});
            }
        });
        Ok(())
    }

    async fn attach(
        &self,
        id: &str,
        from: u64,
        mut read: impl tokio::io::AsyncRead + Unpin,
        write: &mut tokio::net::unix::OwnedWriteHalf,
    ) -> std::io::Result<()> {
        let Some(mut changed) = self
            .children
            .lock()
            .unwrap()
            .get(id)
            .map(|held| held.written.subscribe())
        else {
            return send(write, &Output::Unknown).await;
        };
        let mut at = from;
        loop {
            changed.borrow_and_update();
            let now = self.children.lock().unwrap().get(id).map(|held| {
                let (start, bytes) = held.buffer.from(at);
                (start, bytes, held.exited)
            });
            let Some((start, bytes, exited)) = now else {
                return send(write, &Output::Unknown).await;
            };
            if start > at {
                send(write, &Output::Dropped { first: start }).await?;
            }
            for (n, chunk) in bytes.chunks(CHUNK).enumerate() {
                let offset = start + (n * CHUNK) as u64;
                let data = B64.encode(chunk);
                send(write, &Output::Data { offset, data }).await?;
            }
            at = start + bytes.len() as u64;
            if let Some(exit) = exited {
                return send(write, &Output::Exited { exit }).await;
            }
            // The client says nothing after its request, so reading anything,
            // or the end, means it is gone.
            let mut byte = [0; 1];
            tokio::select! {
                changed = changed.changed() => {
                    if changed.is_err() {
                        return Ok(());
                    }
                }
                _ = read.read(&mut byte) => return Ok(()),
            }
        }
    }
}

/// `id` as a file name: anything but letters, digits, `-` and `_` taken out.
fn file_name(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn signalled(pid: u32, signal: Signal) -> std::io::Result<()> {
    let signal = match signal {
        Signal::Interrupt => libc::SIGINT,
        Signal::Terminate => libc::SIGTERM,
        Signal::Kill => libc::SIGKILL,
    };
    // SAFETY: kill has no memory preconditions; the pid is the child's own.
    if unsafe { libc::kill(pid as libc::pid_t, signal) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

async fn send(
    write: &mut tokio::net::unix::OwnedWriteHalf,
    value: &impl serde::Serialize,
) -> std::io::Result<()> {
    let mut line = serde_json::to_string(value).map_err(std::io::Error::other)?;
    line.push('\n');
    write.write_all(line.as_bytes()).await
}
