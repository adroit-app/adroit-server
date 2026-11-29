//! The link endpoint: where Adroit's clients reach this instance's hosts,
//! over Adroit Link, and the private socket its operator manages it through.
//!
//! A client of this user on this machine links through the local socket and
//! is registered with no pairing; any other links over TCP, as a raw byte
//! stream or a WebSocket, once it has paired. Every `control` stream a link
//! opens is relayed to the work host's socket, and every `terminal/<name>`
//! stream to the terminal host's, as bytes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use adroit_link::{
    Accepted, Connection, Fingerprint, Identity, Origin, PairingCode, PeerFile, Server, Stream,
    byte_stream, pipe, web_socket,
};
use adroit_protocol::StreamName;

use crate::structured::Sessions;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

/// The port a link endpoint listens on unless told another.
pub const DEFAULT_PORT: u16 = 7413;

/// How long `pair` keeps pairing open for a request to come.
pub const PAIRING_PERIOD: Duration = Duration::from_secs(300);

const MAX_ADMIN_LINE: u64 = 4096;

/// The files of a link endpoint, in the instance's private state folder.
pub struct Files {
    pub dir: PathBuf,
    pub key: PathBuf,
    pub peers: PathBuf,
    pub socket: PathBuf,
    pub admin: PathBuf,
}

impl Files {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            key: dir.join("link.key"),
            peers: dir.join("peers.json"),
            socket: dir.join("link.sock"),
            admin: dir.join("link-admin.sock"),
        }
    }
}

/// What the operator asks of a running endpoint on its admin socket.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Admin {
    Open { seconds: u64 },
    Close,
    Status,
    Requests,
    Approve { id: u64, code: String },
    Reject { id: u64 },
    Forget { client: Fingerprint },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
enum AdminAnswer {
    Done,
    Status {
        server: Fingerprint,
        listening: Vec<String>,
        open: bool,
    },
    Requests {
        waiting: Vec<Waiting>,
    },
    Paired {
        client: Fingerprint,
    },
    Failed {
        text: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct Waiting {
    id: u64,
    name: String,
    client: Fingerprint,
}

/// A link endpoint serving its listeners and its admin socket.
pub struct Running {
    pub server: Fingerprint,
    pub listening: Vec<std::net::SocketAddr>,
    pub socket: PathBuf,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    admin: PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.tasks.iter().for_each(|task| task.abort());
        let _ = std::fs::remove_file(&self.admin);
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Where a relayed stream goes on this machine.
pub trait Hosts: Send + Sync + 'static {
    /// The work host's socket and the terminal host's.
    fn sockets(&self) -> std::io::Result<(PathBuf, PathBuf)>;
}

/// Starts an endpoint with the files in `files`, listening on its local
/// socket and on `listen`, where a browser is given Adroit Web from `web`.
pub async fn start(
    files: &Files,
    listen: &[std::net::SocketAddr],
    web: Option<PathBuf>,
    hosts: Arc<dyn Hosts>,
    sessions: Option<Arc<Sessions>>,
) -> std::io::Result<Running> {
    let web: Option<Arc<Path>> = web.map(Into::into);
    adroit_sys::fs::private_dir(&files.dir)?;
    let identity = Identity::load_or_create(&files.key).map_err(std::io::Error::other)?;
    let peers = Arc::new(PeerFile::open(&files.peers)?);
    adroit_link::local::publish(&files.dir, &identity)?;
    let server = Arc::new(Server::new(identity.clone(), peers.clone()));
    let mut tasks = Vec::new();

    let _ = std::fs::remove_file(&files.socket);
    let local = tokio::net::UnixListener::bind(&files.socket)?;
    {
        let (server, hosts, sessions) = (server.clone(), hosts.clone(), sessions.clone());
        tasks.push(tokio::spawn(async move {
            while let Ok((stream, _)) = local.accept().await {
                let origin = adroit_link::local::origin_of(&stream).unwrap_or(Origin::Elsewhere);
                let (server, hosts, sessions) = (server.clone(), hosts.clone(), sessions.clone());
                tokio::spawn(async move {
                    let (read, write) = byte_stream(stream);
                    if let Ok(Accepted::Link(connection)) = server.accept(read, write, origin).await
                    {
                        relay(connection, hosts, sessions).await;
                    }
                });
            }
        }));
    }

    let mut listening = Vec::new();
    for address in listen {
        let listener = TcpListener::bind(address).await?;
        listening.push(listener.local_addr()?);
        let (server, hosts, sessions, web) =
            (server.clone(), hosts.clone(), sessions.clone(), web.clone());
        tasks.push(tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (server, hosts, sessions, web) =
                    (server.clone(), hosts.clone(), sessions.clone(), web.clone());
                tokio::spawn(async move {
                    if let Ok(Some(connection)) = admit_tcp(&server, stream, web.as_deref()).await {
                        relay(connection, hosts, sessions).await;
                    }
                });
            }
        }));
    }

    let admin = crate::work_host::bind_private(&files.admin)?;
    {
        let served = Arc::new(Admins {
            server: server.clone(),
            peers,
            listening: listening.iter().map(ToString::to_string).collect(),
        });
        tasks.push(tokio::spawn(async move {
            while let Ok(stream) = admin.accept().await {
                let served = served.clone();
                tokio::spawn(async move {
                    let _ = served.answer(stream).await;
                });
            }
        }));
    }
    Ok(Running {
        server: identity.fingerprint(),
        listening,
        socket: files.socket.clone(),
        tasks,
        admin: files.admin.clone(),
    })
}

/// Answers a TCP connection as a raw link, or, when it opens with an HTTP
/// request, which a link's first message never does, as a WebSocket if it
/// asks to become one and with Adroit Web's files from `web` if not.
async fn admit_tcp(
    server: &Server,
    mut stream: TcpStream,
    web: Option<&Path>,
) -> Result<Option<Connection>, adroit_link::PairError> {
    let mut first = [0; 4];
    let peeked = tokio::time::timeout(adroit_link::HANDSHAKE, stream.peek(&mut first))
        .await
        .map_err(|_| adroit_link::Error::Timeout)??;
    let accepted = if matches!(&first[..peeked], b"GET " | b"HEAD") {
        let head = tokio::time::timeout(adroit_link::HANDSHAKE, crate::web::read_head(&mut stream))
            .await
            .map_err(|_| adroit_link::Error::Timeout)??;
        if !crate::web::is_upgrade(&head) {
            crate::web::answer(&head, web, &mut stream).await?;
            return Ok(None);
        }
        let socket = tokio_tungstenite::accept_async(crate::web::Prefixed::new(head, stream))
            .await
            .map_err(std::io::Error::other)?;
        let (read, write) = web_socket(socket);
        server.accept(read, write, Origin::Elsewhere).await?
    } else {
        let (read, write) = byte_stream(stream);
        server.accept(read, write, Origin::Elsewhere).await?
    };
    Ok(match accepted {
        Accepted::Link(connection) => Some(connection),
        Accepted::Paired(_) => None,
    })
}

/// Relays every stream `connection` opens to the host it names, until the
/// link closes.
pub async fn relay(
    mut connection: Connection,
    hosts: Arc<dyn Hosts>,
    sessions: Option<Arc<Sessions>>,
) {
    while let Some(stream) = connection.accept().await {
        let (hosts, sessions) = (hosts.clone(), sessions.clone());
        tokio::spawn(async move {
            match (stream.name().parse::<StreamName>(), sessions) {
                (Ok(StreamName::Session(id)), Some(sessions)) => {
                    return sessions.serve(stream, id).await;
                }
                (Ok(StreamName::File), _) => return crate::files::serve(stream).await,
                (Ok(StreamName::Sessions), Some(sessions)) => {
                    return sessions.serve_list(stream).await;
                }
                _ => {}
            }
            let _ = relay_stream(stream, hosts.as_ref()).await;
        });
    }
}

async fn relay_stream(stream: Stream, hosts: &dyn Hosts) -> std::io::Result<()> {
    let target = match stream.name().parse::<StreamName>() {
        Ok(StreamName::Control) => hosts.sockets().map(|(work, _)| work),
        Ok(StreamName::Terminal(_)) => hosts.sockets().map(|(_, terminal)| terminal),
        _ => {
            stream.reset("this server does not serve that stream yet");
            return Ok(());
        }
    };
    let socket = match target {
        Ok(socket) => socket,
        Err(error) => {
            stream.reset(format!("the hosts cannot be reached: {error}"));
            return Err(error);
        }
    };
    let mut host = match adroit_sys::local::connect(&socket).await {
        Ok(host) => host,
        Err(error) => {
            stream.reset(format!("the host cannot be reached: {error}"));
            return Err(error);
        }
    };
    let mut bytes = pipe(stream);
    tokio::io::copy_bidirectional(&mut bytes, &mut host).await?;
    Ok(())
}

struct Admins {
    server: Arc<Server>,
    peers: Arc<PeerFile>,
    listening: Vec<String>,
}

impl Admins {
    async fn answer(&self, stream: adroit_sys::local::Stream) -> std::io::Result<()> {
        let (read, mut write) = tokio::io::split(stream);
        let mut lines = BufReader::new(read.take(MAX_ADMIN_LINE));
        let mut line = String::new();
        lines.read_line(&mut line).await?;
        let answer = match serde_json::from_str::<Admin>(&line) {
            Ok(asked) => self.handle(asked).await,
            Err(error) => AdminAnswer::Failed {
                text: error.to_string(),
            },
        };
        let mut text = serde_json::to_string(&answer).map_err(std::io::Error::other)?;
        text.push('\n');
        write.write_all(text.as_bytes()).await
    }

    async fn handle(&self, asked: Admin) -> AdminAnswer {
        let pairing = self.server.pairing();
        match asked {
            Admin::Open { seconds } => {
                pairing.open(Duration::from_secs(seconds));
                AdminAnswer::Done
            }
            Admin::Close => {
                pairing.close();
                AdminAnswer::Done
            }
            Admin::Status => AdminAnswer::Status {
                server: self.server.identity().fingerprint(),
                listening: self.listening.clone(),
                open: pairing.is_open(),
            },
            Admin::Requests => AdminAnswer::Requests {
                waiting: pairing
                    .requests()
                    .into_iter()
                    .map(|request| Waiting {
                        id: request.id,
                        name: request.name,
                        client: request.client,
                    })
                    .collect(),
            },
            Admin::Approve { id, code } => match code.parse::<PairingCode>() {
                Ok(code) => match pairing.approve(id, code).await {
                    Ok(client) => AdminAnswer::Paired { client },
                    Err(error) => AdminAnswer::Failed {
                        text: error.to_string(),
                    },
                },
                Err(error) => AdminAnswer::Failed {
                    text: error.to_string(),
                },
            },
            Admin::Reject { id } => match pairing.reject(id) {
                Ok(()) => AdminAnswer::Done,
                Err(error) => AdminAnswer::Failed {
                    text: error.to_string(),
                },
            },
            Admin::Forget { client } => match self.peers.forget(&client) {
                Ok(true) => AdminAnswer::Done,
                Ok(false) => AdminAnswer::Failed {
                    text: "no paired client has that fingerprint".into(),
                },
                Err(error) => AdminAnswer::Failed {
                    text: error.to_string(),
                },
            },
        }
    }
}

async fn ask(admin: &Path, asked: &Admin) -> std::io::Result<AdminAnswer> {
    let stream = adroit_sys::local::connect(admin).await?;
    let (read, mut write) = tokio::io::split(stream);
    let mut text = serde_json::to_string(asked).map_err(std::io::Error::other)?;
    text.push('\n');
    write.write_all(text.as_bytes()).await?;
    let mut line = String::new();
    BufReader::new(read.take(1 << 20))
        .read_line(&mut line)
        .await?;
    serde_json::from_str(&line).map_err(std::io::Error::other)
}

/// How often the endpoint looks whether the instance's hosts run.
const LOOK_AGAIN: Duration = Duration::from_secs(2);

/// Start the instance's work host, which starts its terminal host, whenever
/// none runs, so that clients find them after the machine starts. One already
/// running is left as it is whatever its build.
async fn keep_hosts_up() {
    use crate::work_host::{adroit_program, serve_args, socket, standing, start};
    loop {
        if standing(&socket()).await == adroit_protocol::WorkHost::Absent
            && let Err(e) = start(&socket(), &adroit_program(), &serve_args()).await
        {
            tracing::warn!(error = %e, "cannot start the work host");
        }
        tokio::time::sleep(LOOK_AGAIN).await;
    }
}

/// The hosts of this instance, found through their discovery files.
struct Discovered;

impl Hosts for Discovered {
    fn sockets(&self) -> std::io::Result<(PathBuf, PathBuf)> {
        let info = crate::remote::info()?;
        Ok((info.work.socket, info.terminal.socket))
    }
}

/// Runs `adroit-server remote gateway`, `pair`, `devices` or `revoke`.
pub fn cli(operation: crate::cli::RemoteCommand) -> i32 {
    use crate::cli::RemoteCommand;
    let dir = crate::remote::root();
    let done = (|| -> std::io::Result<i32> {
        adroit_sys::fs::private_dir(&dir)?;
        let files = Files::in_dir(&dir);
        use crate::cli::block_on;
        match operation {
            RemoteCommand::Gateway { listen, web, .. } => block_on(serve(&files, listen, web))?,
            RemoteCommand::Pair => block_on(pair(&files))?,
            RemoteCommand::Devices => devices(&files),
            RemoteCommand::Revoke(prefix) => block_on(revoke(&files, &prefix))?,
            _ => unreachable!("not a gateway command"),
        }
    })();
    done.unwrap_or_else(|error| crate::cli::failed(error, 1))
}

async fn serve(files: &Files, listen: Option<String>, web: Option<String>) -> std::io::Result<i32> {
    let web = web.map(PathBuf::from).or_else(crate::web::installed);
    let addresses: Vec<std::net::SocketAddr> = match listen {
        Some(address) => vec![address.parse().map_err(std::io::Error::other)?],
        // Every interface: a client is let in only with a paired key, so a
        // narrower bind would buy little and break on a changed address.
        None => vec![(std::net::Ipv6Addr::UNSPECIFIED, DEFAULT_PORT).into()],
    };
    let hosts: Arc<dyn Hosts> = Arc::new(Discovered);
    let sessions = structured_sessions().await;
    let running = match start(
        files,
        &addresses,
        web.clone(),
        hosts.clone(),
        sessions.clone(),
    )
    .await
    {
        Err(error) if addresses == [(std::net::Ipv6Addr::UNSPECIFIED, DEFAULT_PORT).into()] => {
            let fallback = [(std::net::Ipv4Addr::UNSPECIFIED, DEFAULT_PORT).into()];
            start(files, &fallback, web.clone(), hosts, sessions)
                .await
                .map_err(|_| error)?
        }
        running => running?,
    };
    let listening: Vec<String> = running.listening.iter().map(ToString::to_string).collect();
    tracing::info!(
        server = %running.server,
        listening = %listening.join(", "),
        socket = %running.socket.display(),
        "link endpoint listening"
    );
    keep_hosts_up().await;
    Ok(0)
}

/// The sessions this endpoint drives through their agents' protocols, their
/// drivers kept by this instance's keeper: none when the keeper cannot be
/// started, which leaves the hosts reachable all the same.
async fn structured_sessions() -> Option<Arc<Sessions>> {
    let keeper = match crate::keeping::ensure().await {
        Ok(keeper) => keeper,
        Err(error) => {
            tracing::warn!(%error, "cannot start the keeper; sessions on streams are off");
            return None;
        }
    };
    let mut agents = std::collections::HashMap::new();
    // Each agent's program `ADROIT_<AGENT>` names, else the one on `PATH`.
    for (agent, variable) in [
        ("codex", "ADROIT_CODEX"),
        ("pi", "ADROIT_PI"),
        ("claude", "ADROIT_CLAUDE"),
        ("opencode", "ADROIT_OPENCODE"),
    ] {
        if let Some(program) = std::env::var_os(variable).filter(|program| !program.is_empty()) {
            agents.insert(agent.to_string(), PathBuf::from(program));
        }
    }
    let sessions = Sessions::new(keeper, crate::work_host::adroit_program(), agents);
    if let Err(error) = sessions.resume().await {
        tracing::warn!(%error, "cannot follow the sessions the keeper holds");
    }
    Some(sessions)
}

fn short(fingerprint: &Fingerprint) -> String {
    fingerprint.to_string()[..16].to_string()
}

async fn pair(files: &Files) -> std::io::Result<i32> {
    let not_running = |error: std::io::Error| {
        std::io::Error::other(format!(
            "cannot reach the link endpoint ({error}); start it with `adroit-server remote gateway`"
        ))
    };
    ask(
        &files.admin,
        &Admin::Open {
            seconds: PAIRING_PERIOD.as_secs(),
        },
    )
    .await
    .map_err(not_running)?;
    if let AdminAnswer::Status {
        server, listening, ..
    } = ask(&files.admin, &Admin::Status).await?
    {
        println!("This work machine is {}", short(&server));
        println!("Listening on {}", listening.join(", "));
    }
    println!("Waiting for a pairing request; press Ctrl-C to stop.");
    let result = loop {
        let waiting = match ask(&files.admin, &Admin::Requests).await? {
            AdminAnswer::Requests { waiting } => waiting,
            AdminAnswer::Failed { text } => break Err(std::io::Error::other(text)),
            _ => break Err(std::io::Error::other("unexpected answer")),
        };
        let Some(request) = waiting.into_iter().next() else {
            if !matches!(
                ask(&files.admin, &Admin::Status).await?,
                AdminAnswer::Status { open: true, .. }
            ) {
                break Err(std::io::Error::other(
                    "pairing closed before a request came",
                ));
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
            continue;
        };
        println!(
            "Request from \"{}\" ({})",
            request.name,
            short(&request.client)
        );
        print!("Type the code shown on that machine, or press Enter to refuse: ");
        std::io::Write::flush(&mut std::io::stdout())?;
        let typed = tokio::task::spawn_blocking(|| {
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map(|read| (read > 0).then_some(line))
        })
        .await
        .map_err(std::io::Error::other)??;
        let Some(typed) = typed else {
            ask(&files.admin, &Admin::Reject { id: request.id }).await?;
            break Err(std::io::Error::other(
                "the input closed before a code was typed",
            ));
        };
        let typed = typed.trim();
        if typed.is_empty() {
            ask(&files.admin, &Admin::Reject { id: request.id }).await?;
            println!("Refused.");
            continue;
        }
        let approve = Admin::Approve {
            id: request.id,
            code: typed.to_string(),
        };
        match ask(&files.admin, &approve).await? {
            AdminAnswer::Paired { client } => {
                println!("Paired \"{}\" ({})", request.name, short(&client));
                break Ok(0);
            }
            AdminAnswer::Failed { text } => println!("Not paired: {text}"),
            _ => println!("Not paired."),
        }
    };
    let _ = ask(&files.admin, &Admin::Close).await;
    result
}

fn devices(files: &Files) -> std::io::Result<i32> {
    let peers = PeerFile::open(&files.peers)?.list();
    if peers.is_empty() {
        println!("No client is paired with this work machine");
    }
    for (fingerprint, peer) in peers {
        println!("{fingerprint}  {}", peer.name);
    }
    Ok(0)
}

async fn revoke(files: &Files, prefix: &str) -> std::io::Result<i32> {
    if prefix.len() < 8 {
        return Err(std::io::Error::other(
            "name at least the first 8 characters of the fingerprint",
        ));
    }
    let peers = PeerFile::open(&files.peers)?;
    let matching: Vec<_> = peers
        .list()
        .into_iter()
        .filter(|(fingerprint, _)| fingerprint.to_string().starts_with(prefix))
        .collect();
    let [(fingerprint, peer)] = matching.as_slice() else {
        return Err(std::io::Error::other(if matching.is_empty() {
            "no paired client has that fingerprint"
        } else {
            "more than one paired client starts with that; give more of it"
        }));
    };
    // A running endpoint forgets the client itself, so links it admits from
    // now on leave the client out; with none running, the file is enough.
    match ask(
        &files.admin,
        &Admin::Forget {
            client: *fingerprint,
        },
    )
    .await
    {
        Ok(AdminAnswer::Done) => {}
        Ok(AdminAnswer::Failed { text }) => return Err(std::io::Error::other(text)),
        Ok(_) => return Err(std::io::Error::other("unexpected answer")),
        Err(_) => {
            peers.forget(fingerprint)?;
        }
    }
    println!("Revoked \"{}\" ({})", peer.name, short(fingerprint));
    Ok(0)
}

#[cfg(test)]
mod tests;
