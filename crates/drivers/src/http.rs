//! Just enough HTTP/1.1 to talk to an agent's server on this machine: a JSON
//! request with its answer, and a stream of server-sent events.

use std::net::SocketAddr;

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

/// The longest answer or event read.
const MAX_BODY: usize = 16 << 20;

/// Where an agent's server listens, and the password it asks for.
#[derive(Clone, Debug)]
pub struct Server {
    pub address: SocketAddr,
    /// `Authorization` header value, when the server asks for one.
    pub authorization: Option<String>,
}

impl Server {
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> std::io::Result<BufReader<TcpStream>> {
        let mut stream = TcpStream::connect(self.address).await?;
        let body = body.map(Value::to_string);
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\nAccept: application/json, text/event-stream\r\n",
            self.address
        );
        if let Some(authorization) = &self.authorization {
            head.push_str(&format!("Authorization: {authorization}\r\n"));
        }
        if let Some(body) = &body {
            head.push_str(&format!(
                "Content-Type: application/json\r\nContent-Length: {}\r\n",
                body.len()
            ));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes()).await?;
        if let Some(body) = body {
            stream.write_all(body.as_bytes()).await?;
        }
        Ok(BufReader::new(stream))
    }

    /// Sends `method path` with `body` as JSON, and reads the status and the
    /// answer, as JSON where it reads as such.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> std::io::Result<(u16, Value)> {
        let mut reader = self.send(method, path, body).await?;
        let (status, chunked, length) = head(&mut reader).await?;
        let bytes = if chunked {
            let mut bytes = Vec::new();
            while let Some(chunk) = chunk(&mut reader).await? {
                bytes.extend(chunk);
                if bytes.len() > MAX_BODY {
                    return Err(std::io::Error::other("the answer is too long"));
                }
            }
            bytes
        } else {
            let mut bytes = Vec::new();
            match length {
                Some(length) if length <= MAX_BODY => {
                    bytes.resize(length, 0);
                    reader.read_exact(&mut bytes).await?;
                }
                Some(_) => return Err(std::io::Error::other("the answer is too long")),
                None => {
                    (&mut reader)
                        .take(MAX_BODY as u64)
                        .read_to_end(&mut bytes)
                        .await?;
                }
            }
            bytes
        };
        let value = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned()));
        Ok((status, value))
    }

    /// The server-sent events at `path`, each event's data as JSON, sent to
    /// `events` until the stream ends.
    pub async fn events(
        &self,
        path: &str,
        events: tokio::sync::mpsc::UnboundedSender<Value>,
    ) -> std::io::Result<()> {
        let mut reader = self.send("GET", path, None).await?;
        let (status, chunked, _) = head(&mut reader).await?;
        if status != 200 {
            return Err(std::io::Error::other(format!(
                "the event stream answered {status}"
            )));
        }
        let mut pending = Vec::new();
        loop {
            let data = if chunked {
                match chunk(&mut reader).await? {
                    Some(data) => data,
                    None => return Ok(()),
                }
            } else {
                let mut data = vec![0; 64 * 1024];
                let read = reader.read(&mut data).await?;
                if read == 0 {
                    return Ok(());
                }
                data.truncate(read);
                data
            };
            pending.extend(data);
            while let Some(end) = find(&pending, b"\n\n") {
                let event: Vec<u8> = pending.drain(..end + 2).collect();
                let text = String::from_utf8_lossy(&event);
                let data: String = text
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(str::trim_start)
                    .collect::<Vec<_>>()
                    .join("\n");
                if let Ok(value) = serde_json::from_str(&data)
                    && events.send(value).is_err()
                {
                    return Ok(());
                }
            }
            if pending.len() > MAX_BODY {
                pending.clear();
            }
        }
    }
}

fn find(bytes: &[u8], needle: &[u8]) -> Option<usize> {
    bytes
        .windows(needle.len())
        .position(|window| window == needle)
}

/// The status line and headers: the status, whether the body is chunked,
/// and its length.
async fn head(
    reader: &mut (impl AsyncBufRead + Unpin),
) -> std::io::Result<(u16, bool, Option<usize>)> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let status = line
        .split_whitespace()
        .nth(1)
        .and_then(|status| status.parse().ok())
        .ok_or_else(|| std::io::Error::other("not an HTTP answer"))?;
    let (mut chunked, mut length) = (false, None);
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
            if name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked") {
                chunked = true;
            }
            if name == "content-length" {
                length = value.parse().ok();
            }
        }
    }
    Ok((status, chunked, length))
}

/// The next chunk of a chunked body, or `None` after the last.
async fn chunk(reader: &mut (impl AsyncBufRead + Unpin)) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = String::new();
    if reader.read_line(&mut line).await? == 0 {
        return Ok(None);
    }
    let size = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16)
        .map_err(|_| std::io::Error::other("a chunk's size does not read"))?;
    if size > MAX_BODY {
        return Err(std::io::Error::other("a chunk is too long"));
    }
    if size == 0 {
        return Ok(None);
    }
    let mut data = vec![0; size];
    reader.read_exact(&mut data).await?;
    let mut end = [0; 2];
    reader.read_exact(&mut end).await?;
    Ok(Some(data))
}
