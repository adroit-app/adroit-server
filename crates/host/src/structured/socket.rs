//! The work host's socket for the sessions it drives, where the link endpoint
//! relays each `session/<id>` and `sessions` stream a client opens. A
//! connection names its stream on its first line; after that each line, either
//! way, is one message of the stream.

use std::path::PathBuf;
use std::sync::Arc;

use adroit_protocol::StreamName;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use super::{Incoming, MAX_LINE, Outgoing, Sessions};

/// How many messages wait on either side before the slower one holds the
/// other back.
const QUEUED: usize = 64;

/// How long a relay waits for the work host's sessions to come up.
const COMING_UP: std::time::Duration = std::time::Duration::from_secs(15);

/// How often a relay looks again while it waits.
const LOOK_AGAIN: std::time::Duration = std::time::Duration::from_millis(100);

/// The socket, in the instance's private state folder.
pub fn path() -> PathBuf {
    adroit_model::paths::instance_state()
        .join("sessions")
        .join("sessions.sock")
}

/// What a connection says first: the stream it carries.
#[derive(Serialize, Deserialize)]
struct Opening {
    stream: String,
}

/// Answers every connection to `listener` from `sessions`.
pub async fn serve(listener: adroit_sys::local::Listener, sessions: Arc<Sessions>) {
    while let Ok(connection) = listener.accept().await {
        let sessions = sessions.clone();
        tokio::spawn(async move {
            let (read, write) = tokio::io::split(connection);
            let mut read = BufReader::new(read);
            let Ok(Some(first)) = read_line(&mut read).await else {
                return;
            };
            let Ok(opening) = serde_json::from_slice::<Opening>(&first) else {
                return;
            };
            let name = opening.stream.parse::<StreamName>();
            let (incoming, outgoing) = pump(read, write);
            match name {
                Ok(StreamName::Session(id)) => sessions.serve(incoming, outgoing, id).await,
                Ok(StreamName::Sessions) => sessions.serve_list(incoming, outgoing).await,
                _ => {}
            }
        });
    }
}

/// Relays the link `stream` to the sessions socket at `socket`, until either
/// side ends it.
pub async fn relay(stream: adroit_link::Stream, socket: &std::path::Path) -> std::io::Result<()> {
    let connection = match reach(socket).await {
        Ok(connection) => connection,
        Err(error) => {
            stream.reset(format!(
                "the work host's sessions cannot be reached: {error}"
            ));
            return Err(error);
        }
    };
    let (read, mut write) = tokio::io::split(connection);
    let mut opening = serde_json::to_vec(&Opening {
        stream: stream.name().to_string(),
    })?;
    opening.push(b'\n');
    write.write_all(&opening).await?;
    let (sender, mut receiver) = stream.split();
    let up = async move {
        while let Ok(Some(message)) = receiver.recv().await {
            write.write_all(&one_line(&message)).await?;
        }
        write.shutdown().await
    };
    let down = async move {
        let mut read = BufReader::new(read);
        while let Some(line) = read_line(&mut read).await? {
            sender.send(line).await.map_err(std::io::Error::other)?;
        }
        Ok(())
    };
    tokio::select! {
        done = up => done,
        done = down => done,
    }
}

/// The sessions socket at `socket`, waited for while the work host the
/// endpoint starts comes up, as it does just after the machine starts.
async fn reach(socket: &std::path::Path) -> std::io::Result<adroit_sys::local::Stream> {
    let deadline = tokio::time::Instant::now() + COMING_UP;
    loop {
        match adroit_sys::local::connect(socket).await {
            Ok(connection) => return Ok(connection),
            Err(error) if tokio::time::Instant::now() >= deadline => return Err(error),
            Err(_) => tokio::time::sleep(LOOK_AGAIN).await,
        }
    }
}

/// `message` as one line: JSON written again without line breaks, anything
/// else as a JSON string the work host refuses as it would have refused it.
fn one_line(message: &[u8]) -> Vec<u8> {
    let mut line = match serde_json::from_slice::<serde_json::Value>(message) {
        Ok(value) => serde_json::to_vec(&value),
        Err(_) => serde_json::to_vec(&String::from_utf8_lossy(message)),
    }
    .expect("a JSON value serializes");
    line.push(b'\n');
    line
}

/// Each line `read` gives becomes an incoming message, and each outgoing one
/// is written to `write` as a line.
fn pump<R, W>(mut read: BufReader<R>, mut write: W) -> (Incoming, Outgoing)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (incoming, received) = mpsc::channel(QUEUED);
    let (outgoing, mut sending) = mpsc::channel::<Vec<u8>>(QUEUED);
    tokio::spawn(async move {
        while let Ok(Some(line)) = read_line(&mut read).await {
            if incoming.send(line).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(mut message) = sending.recv().await {
            message.push(b'\n');
            if write.write_all(&message).await.is_err() {
                return;
            }
        }
        let _ = write.shutdown().await;
    });
    (received, outgoing)
}

/// The next line of `read` without its end, `None` at the end of it.
async fn read_line<R: AsyncRead + Unpin>(
    read: &mut BufReader<R>,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let read = AsyncReadExt::take(&mut *read, MAX_LINE as u64 + 1)
        .read_until(b'\n', &mut line)
        .await?;
    if read == 0 {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "a message too long, or cut short",
        ));
    }
    Ok(Some(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_goes_as_one_line_whatever_its_breaks() {
        assert_eq!(
            one_line(b"{\n  \"op\": \"subscribe\",\n  \"from\": 1\n}"),
            b"{\"from\":1,\"op\":\"subscribe\"}\n"
        );
        assert_eq!(one_line(b"not\njson"), b"\"not\\njson\"\n");
    }

    #[tokio::test]
    async fn lines_are_read_whole_and_a_cut_one_is_refused() {
        let mut read = BufReader::new(&b"one\ntwo\nthr"[..]);
        assert_eq!(read_line(&mut read).await.unwrap(), Some(b"one".to_vec()));
        assert_eq!(read_line(&mut read).await.unwrap(), Some(b"two".to_vec()));
        assert!(read_line(&mut read).await.is_err());
        assert_eq!(read_line(&mut read).await.unwrap(), None);
    }
}
