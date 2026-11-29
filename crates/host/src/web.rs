//! Adroit Web's own files, answered on the link's TCP port to whatever asks
//! for them over plain HTTP, so a browser that opens the server's address
//! gets the client that links back to it. The files are public; only the
//! link, behind them, admits anyone.

use std::io;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};

/// The longest request head read before it is refused.
pub const MAX_HEAD: usize = 16 * 1024;

/// The folder Adroit Web is installed in beside the running program: `web`
/// next to it, as a release tarball unpacks, or `share/adroit-server/web`
/// under the prefix whose `bin` holds it.
pub fn installed() -> Option<PathBuf> {
    beside(&std::env::current_exe().ok()?)
}

fn beside(program: &Path) -> Option<PathBuf> {
    let folder = program.parent()?;
    let unpacked = folder.join("web");
    let prefixed = folder
        .parent()
        .map(|prefix| prefix.join("share/adroit-server/web"));
    [Some(unpacked), prefixed]
        .into_iter()
        .flatten()
        .find(|web| web.is_dir())
}

/// Reads an HTTP request head, up to and with its blank line, from `stream`.
pub async fn read_head<R: AsyncRead + Unpin>(stream: &mut R) -> io::Result<Vec<u8>> {
    let mut head = Vec::new();
    let mut byte = [0; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request head too long",
            ));
        }
        if stream.read(&mut byte).await? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        head.push(byte[0]);
    }
    Ok(head)
}

/// Whether `head` asks to become a WebSocket.
pub fn is_upgrade(head: &[u8]) -> bool {
    String::from_utf8_lossy(head)
        .split("\r\n")
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .any(|(name, value)| {
            name.trim().eq_ignore_ascii_case("upgrade")
                && value
                    .split(',')
                    .any(|token| token.trim().eq_ignore_ascii_case("websocket"))
        })
}

/// Answers the request `head` from the files under `root`, then ends.
pub async fn answer<W: AsyncWrite + Unpin>(
    head: &[u8],
    root: Option<&Path>,
    out: &mut W,
) -> io::Result<()> {
    let text = String::from_utf8_lossy(head);
    let mut words = text.split("\r\n").next().unwrap_or("").split(' ');
    let (method, target) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    if method != "GET" && method != "HEAD" {
        return respond(
            out,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"",
            true,
        )
        .await;
    }
    let found = root.and_then(|root| resolve(root, target));
    let Some(path) = found else {
        let body: &[u8] = if root.is_some() {
            b"not found\n"
        } else {
            b"this server has no Adroit Web installed\n"
        };
        return respond(
            out,
            "404 Not Found",
            "text/plain; charset=utf-8",
            body,
            method == "GET",
        )
        .await;
    };
    let body = tokio::fs::read(&path).await?;
    respond(out, "200 OK", content_type(&path), &body, method == "GET").await
}

async fn respond<W: AsyncWrite + Unpin>(
    out: &mut W,
    status: &str,
    kind: &str,
    body: &[u8],
    with_body: bool,
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
         Cache-Control: no-cache\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        body.len()
    );
    out.write_all(head.as_bytes()).await?;
    if with_body {
        out.write_all(body).await?;
    }
    out.flush().await?;
    out.shutdown().await
}

/// The file under `root` that `target` names, `index.html` for a folder;
/// `None` for anything that would leave `root`, symbolic links included.
fn resolve(root: &Path, target: &str) -> Option<PathBuf> {
    let path = target.split(['?', '#']).next()?;
    let relative = path.strip_prefix('/')?;
    if relative.contains('\\') || relative.contains('\0') {
        return None;
    }
    let mut candidate = root.to_path_buf();
    for component in Path::new(relative).components() {
        match component {
            Component::Normal(part) => candidate.push(part),
            _ => return None,
        }
    }
    if candidate.is_dir() {
        candidate.push("index.html");
    }
    let root = root.canonicalize().ok()?;
    let candidate = candidate.canonicalize().ok()?;
    (candidate.starts_with(&root) && candidate.is_file()).then_some(candidate)
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        // Browsers compile a module as it streams in only under this type.
        "wasm" => "application/wasm",
        "json" | "webmanifest" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// `inner` with `prefix` read first: a request head already read, given
/// back to what reads the request itself.
pub struct Prefixed<S> {
    prefix: Vec<u8>,
    at: usize,
    inner: S,
}

impl<S> Prefixed<S> {
    pub fn new(prefix: Vec<u8>, inner: S) -> Self {
        Self {
            prefix,
            at: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Prefixed<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.at < self.prefix.len() {
            let n = buffer.remaining().min(self.prefix.len() - self.at);
            let at = self.at;
            buffer.put_slice(&self.prefix[at..at + n]);
            self.at += n;
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(context, buffer)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Prefixed<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(context)
    }
}

#[cfg(test)]
mod tests;
