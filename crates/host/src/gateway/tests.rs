use super::*;
use adroit_link::{Error, connect};

/// Hosts that answer each connection by echoing what it says after a tag of
/// their own, so a test sees which host a stream reached.
struct Echoes {
    work: PathBuf,
    terminal: PathBuf,
}

impl Hosts for Echoes {
    fn sockets(&self) -> std::io::Result<(PathBuf, PathBuf)> {
        Ok((self.work.clone(), self.terminal.clone()))
    }

    // Never the instance's own, which a test must not reach.
    fn sessions(&self) -> PathBuf {
        self.work.with_file_name("sessions.sock")
    }
}

fn echo(path: &Path, tag: &'static [u8]) {
    let listener = adroit_sys::local::Listener::bind(path).unwrap();
    tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            tokio::spawn(async move {
                let (mut read, mut write) = tokio::io::split(stream);
                let mut buffer = vec![0; 1024];
                while let Ok(n) = read.read(&mut buffer).await {
                    if n == 0 {
                        break;
                    }
                    let mut answer = tag.to_vec();
                    answer.extend_from_slice(&buffer[..n]);
                    if write.write_all(&answer).await.is_err() {
                        break;
                    }
                }
            });
        }
    });
}

async fn endpoint(dir: &Path, listen: &[std::net::SocketAddr]) -> Running {
    let hosts = Echoes {
        work: dir.join("work.sock"),
        terminal: dir.join("terminal.sock"),
    };
    echo(&hosts.work, b"work:");
    echo(&hosts.terminal, b"terminal:");
    start(
        &Files::in_dir(&dir.join("state")),
        listen,
        Some(dir.join("web")),
        Arc::new(hosts),
    )
    .await
    .unwrap()
}

async fn said(stream: Stream, what: &[u8]) -> Vec<u8> {
    let mut bytes = pipe(stream);
    bytes.write_all(what).await.unwrap();
    let mut answer = vec![0; 64];
    let n = tokio::time::timeout(Duration::from_secs(10), bytes.read(&mut answer))
        .await
        .unwrap()
        .unwrap();
    answer.truncate(n);
    answer
}

#[tokio::test]
async fn a_local_client_reaches_the_work_host_on_control_and_the_terminal_host_on_terminal() {
    let dir = tempfile::tempdir().unwrap();
    let running = endpoint(dir.path(), &[]).await;
    let state = dir.path().join("state");
    let server = adroit_link::local::server_in(&state).unwrap();
    assert_eq!(server, running.server);
    let (read, write) = byte_stream(
        tokio::net::UnixStream::connect(&running.socket)
            .await
            .unwrap(),
    );
    let link = connect(read, write, &Identity::generate(), server)
        .await
        .unwrap();
    assert_eq!(
        said(link.open("control").unwrap(), b"hello").await,
        b"work:hello"
    );
    assert_eq!(
        said(link.open("terminal/main").unwrap(), b"keys").await,
        b"terminal:keys"
    );
}

#[tokio::test]
async fn a_session_stream_reaches_the_work_hosts_sessions_one_message_a_line() {
    let dir = tempfile::tempdir().unwrap();
    // Sessions that say back each line they are sent, the stream's name first.
    let listener = adroit_sys::local::Listener::bind(dir.path().join("sessions.sock")).unwrap();
    tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            tokio::spawn(async move {
                let (read, mut write) = tokio::io::split(stream);
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if write
                        .write_all(format!("{line}\n").as_bytes())
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
    });
    let running = endpoint(dir.path(), &[]).await;
    let server = adroit_link::local::server_in(dir.path().join("state")).unwrap();
    let (read, write) = byte_stream(
        tokio::net::UnixStream::connect(&running.socket)
            .await
            .unwrap(),
    );
    let link = connect(read, write, &Identity::generate(), server)
        .await
        .unwrap();
    let mut stream = link.open("session/s1").unwrap();
    stream
        .send("{\n  \"op\": \"subscribe\",\n  \"from\": 1\n}")
        .await
        .unwrap();
    let mut next = async || {
        let message = tokio::time::timeout(Duration::from_secs(10), stream.recv());
        String::from_utf8(message.await.unwrap().unwrap().unwrap()).unwrap()
    };
    assert_eq!(next().await, r#"{"stream":"session/s1"}"#);
    assert_eq!(next().await, r#"{"from":1,"op":"subscribe"}"#);
}

#[tokio::test]
async fn a_stream_the_server_does_not_serve_is_reset() {
    let dir = tempfile::tempdir().unwrap();
    let running = endpoint(dir.path(), &[]).await;
    let server = adroit_link::local::server_in(dir.path().join("state")).unwrap();
    let (read, write) = byte_stream(
        tokio::net::UnixStream::connect(&running.socket)
            .await
            .unwrap(),
    );
    let link = connect(read, write, &Identity::generate(), server)
        .await
        .unwrap();
    let mut stream = link.open("nothing/known").unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(10), stream.recv())
            .await
            .unwrap(),
        Err(Error::Reset(_))
    ));
}

#[tokio::test]
async fn an_unpaired_client_over_tcp_is_refused_and_a_paired_one_links_over_a_web_socket() {
    use adroit_link::Peers;
    let dir = tempfile::tempdir().unwrap();
    let paired = Identity::generate();
    PeerFile::open(dir.path().join("state/peers.json"))
        .unwrap()
        .enroll(paired.fingerprint(), "browser")
        .unwrap();
    let running = endpoint(dir.path(), &["127.0.0.1:0".parse().unwrap()]).await;
    let address = running.listening[0];

    let (read, write) = byte_stream(TcpStream::connect(address).await.unwrap());
    assert!(matches!(
        connect(read, write, &Identity::generate(), running.server).await,
        Err(Error::Refused(_))
    ));

    let client = paired;
    let stream = TcpStream::connect(address).await.unwrap();
    let (socket, _) = tokio_tungstenite::client_async(format!("ws://{address}/link"), stream)
        .await
        .unwrap();
    let (read, write) = web_socket(socket);
    let link = connect(read, write, &client, running.server).await.unwrap();
    assert_eq!(
        said(link.open("control").unwrap(), b"over the web").await,
        b"work:over the web"
    );
}

#[tokio::test]
async fn a_browser_is_given_adroit_web_where_it_links() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("web")).unwrap();
    std::fs::write(dir.path().join("web/index.html"), "<!doctype html>").unwrap();
    let running = endpoint(dir.path(), &["127.0.0.1:0".parse().unwrap()]).await;
    let address = running.listening[0];

    let mut stream = TcpStream::connect(address).await.unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n")
        .await
        .unwrap();
    let mut page = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut page))
        .await
        .unwrap()
        .unwrap();
    assert!(page.starts_with("HTTP/1.1 200 OK\r\n"), "{page}");
    assert!(page.ends_with("<!doctype html>"));

    // The same port still upgrades a WebSocket, as the page's link does.
    let stream = TcpStream::connect(address).await.unwrap();
    let (socket, _) = tokio_tungstenite::client_async(format!("ws://{address}/"), stream)
        .await
        .unwrap();
    let (read, write) = web_socket(socket);
    assert!(matches!(
        connect(read, write, &Identity::generate(), running.server).await,
        Err(Error::Refused(_))
    ));
}
