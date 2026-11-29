use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};

use crate::{Answer, Output, Request};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The longest line a keeper sends: the output of one read, in base64, with
/// room to spare.
const MAX_LINE: u64 = 1 << 20;

/// The way to the keeper at a socket.
#[derive(Clone, Debug)]
pub struct Client {
    socket: PathBuf,
}

impl Client {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Asks `request`, which must not be an attach.
    pub async fn ask(&self, request: &Request) -> std::io::Result<Answer> {
        let (mut lines, _write) = self.send(request).await?;
        let mut line = String::new();
        lines.read_line(&mut line).await?;
        serde_json::from_str(&line).map_err(std::io::Error::other)
    }

    /// Asks `request`, and turns an answer of failure into an error.
    pub async fn done(&self, request: &Request) -> std::io::Result<Answer> {
        match self.ask(request).await? {
            Answer::Failed { error } => Err(std::io::Error::other(error)),
            answer => Ok(answer),
        }
    }

    pub async fn write(&self, id: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.done(&Request::Write {
            id: id.into(),
            data: B64.encode(bytes),
        })
        .await
        .map(drop)
    }

    /// The child `id`'s output from `from` on.
    pub async fn attach(&self, id: &str, from: u64) -> std::io::Result<Attached> {
        let (lines, write) = self
            .send(&Request::Attach {
                id: id.into(),
                from,
            })
            .await?;
        Ok(Attached {
            lines,
            _write: write,
        })
    }

    /// Whether a keeper answers at the socket.
    pub async fn answers(&self) -> bool {
        matches!(self.ask(&Request::List).await, Ok(Answer::Children { .. }))
    }

    /// Sends `request`, and keeps the connection's write half, whose closing
    /// tells the keeper the client is gone.
    async fn send(
        &self,
        request: &Request,
    ) -> std::io::Result<(BufReader<OwnedReadHalf>, OwnedWriteHalf)> {
        let stream = UnixStream::connect(&self.socket).await?;
        let (read, mut write) = stream.into_split();
        let mut line = serde_json::to_string(request).map_err(std::io::Error::other)?;
        line.push('\n');
        write.write_all(line.as_bytes()).await?;
        Ok((BufReader::new(read), write))
    }

    /// The keeper at the socket, started as `program args` when none answers,
    /// in a session of its own so that it outlives whoever started it.
    pub async fn ensure(&self, program: &Path, args: &[String]) -> std::io::Result<()> {
        if self.answers().await {
            return Ok(());
        }
        let mut command = std::process::Command::new(program);
        command
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        command.spawn()?;
        for _ in 0..100 {
            if self.answers().await {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(std::io::Error::other("the keeper did not start"))
    }
}

/// A child's output, as an attach is sent it.
pub struct Attached {
    lines: BufReader<OwnedReadHalf>,
    _write: OwnedWriteHalf,
}

impl Attached {
    /// The next piece of output, or `None` once the keeper hung up.
    pub async fn next(&mut self) -> std::io::Result<Option<Output>> {
        let mut line = String::new();
        let read = (&mut self.lines)
            .take(MAX_LINE)
            .read_line(&mut line)
            .await?;
        if read == 0 {
            return Ok(None);
        }
        serde_json::from_str(&line)
            .map(Some)
            .map_err(std::io::Error::other)
    }

    /// The bytes of a data output.
    pub fn bytes(data: &str) -> std::io::Result<Vec<u8>> {
        B64.decode(data).map_err(std::io::Error::other)
    }
}
