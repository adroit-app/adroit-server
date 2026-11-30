//! Sessions driven through their agents' own protocols, as clients reach
//! them on `session/<id>` streams.
//!
//! Each session's driver is a child of the keeper, under `session-<id>`, and
//! numbers its events itself. What the driver writes is followed from the
//! keeper into the session's log; a server that starts again follows each
//! driver from the start of what the keeper holds, and so rebuilds the logs
//! with the numbers they had.
//!
//! The `sessions` stream lists them all and tells each change; what each
//! session was started with is written beside the keeper, so a server that
//! starts again lists them as they were.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use adroit_drivers::DriverOutput;
use adroit_keeper::{Answer, Attached, Client, Output, Request};
use adroit_protocol::{
    EventKind, SessionEvent, SessionReply, SessionRequest, SessionSummary, SessionsReply,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc};

/// Where a stream's messages are sent to its client, each one whole.
pub type Outgoing = mpsc::Sender<Vec<u8>>;

/// What a stream's client sends, each message whole, until it ends the stream.
pub type Incoming = mpsc::Receiver<Vec<u8>>;

/// The client of a stream has gone.
struct Gone;

pub mod delegated;
pub mod socket;

use delegated::{Delegating, Kept, Recording};

/// The prefix of a session driver's id in the keeper.
const CHILD: &str = "session-";

/// The longest line a driver writes.
const MAX_LINE: usize = 16 << 20;

/// The events a session's log holds; older ones are let go of, and a client
/// that asks for them is told where the log starts.
pub const KEPT_EVENTS: usize = 20_000;

/// How long a follower waits before attaching to its driver again.
const FOLLOW_AGAIN: Duration = Duration::from_millis(500);

/// How often the messages waiting for driven sessions are looked for.
const DELIVER_EVERY: Duration = Duration::from_millis(500);

/// The prefix of the id a message is handed to a driver under.
const MESSAGE: &str = "message-";

struct Log {
    id: String,
    events: Mutex<VecDeque<SessionEvent>>,
    /// The agent and folder the session's driver was last started with.
    started: Mutex<Option<(String, String)>>,
    name: Mutex<Option<String>>,
    /// Its record in delegation, the last its driver was started with.
    kept: Mutex<Option<Kept>>,
    /// Counts the drivers started for it, so that the follower of one that
    /// ended does not take the next for its own.
    generation: AtomicU64,
    /// The messages handed to its driver that it has not taken yet, or
    /// refused: none is handed to the same driver again.
    handed: Mutex<HashSet<adroit_model::MessageId>>,
    /// Its driver runs.
    running: AtomicBool,
    /// Told the session's id whenever how it stands changes.
    changed: broadcast::Sender<String>,
    /// Told each event as it is logged.
    told: broadcast::Sender<SessionEvent>,
    /// Where each open stream of the session is sent the answers to requests.
    answers: Mutex<Vec<mpsc::UnboundedSender<SessionReply>>>,
    /// Set once the session is forgotten, which ends the streams open on it.
    forgotten: tokio::sync::watch::Sender<bool>,
}

impl Log {
    fn new(id: &str, changed: broadcast::Sender<String>) -> Arc<Self> {
        Arc::new(Self {
            id: id.into(),
            events: Mutex::new(VecDeque::new()),
            started: Mutex::new(None),
            name: Mutex::new(None),
            kept: Mutex::new(None),
            generation: AtomicU64::new(0),
            handed: Mutex::new(HashSet::new()),
            running: AtomicBool::new(false),
            changed,
            told: broadcast::channel(1024).0,
            answers: Mutex::new(Vec::new()),
            forgotten: tokio::sync::watch::Sender::new(false),
        })
    }

    /// The agent's own id for the conversation, as its meta last told it.
    fn conversation(&self) -> Option<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::Meta {
                    conversation: Some(conversation),
                    ..
                } => Some(conversation.clone()),
                _ => None,
            })
    }

    /// Whether a turn is in flight: one started and not yet ended.
    fn working(&self) -> bool {
        let events = self.events.lock().unwrap();
        events
            .iter()
            .rev()
            .find_map(|event| match &event.kind {
                EventKind::TurnStarted { .. } => Some(true),
                EventKind::TurnEnded { .. }
                | EventKind::TurnFailed { .. }
                | EventKind::TurnInterrupted { .. } => Some(false),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// Whether an ask is open.
    fn waiting(&self) -> bool {
        let events = self.events.lock().unwrap();
        let mut open = std::collections::HashSet::new();
        for event in events.iter() {
            match &event.kind {
                EventKind::Asked { ask, .. } => {
                    open.insert(ask.clone());
                }
                EventKind::AskClosed { ask, .. } => {
                    open.remove(ask);
                }
                // A driver that started again holds no ask of the last one.
                EventKind::Meta { .. } => open.clear(),
                _ => {}
            }
        }
        !open.is_empty()
    }

    fn tell(&self) {
        let _ = self.changed.send(self.id.clone());
    }

    fn set_running(&self, running: bool) {
        if self.running.swap(running, Ordering::Relaxed) != running {
            self.tell();
        }
    }

    fn summary(&self) -> Option<SessionSummary> {
        let (agent, dir) = self.started.lock().unwrap().clone()?;
        let kept = self.kept.lock().unwrap().clone();
        Some(SessionSummary {
            id: self.id.clone(),
            agent,
            dir,
            name: self.name.lock().unwrap().clone(),
            conversation: self.conversation(),
            code: kept.as_ref().map(|kept| kept.code.to_string()),
            parent: kept
                .as_ref()
                .and_then(|kept| kept.parent_code.as_ref())
                .map(ToString::to_string),
            profile: kept.and_then(|kept| kept.profile),
            running: self.running.load(Ordering::Relaxed),
            working: self.working(),
            waiting: self.waiting(),
            last: self.next_seq() - 1,
        })
    }

    /// The number the next event of a new driver goes on from.
    fn next_seq(&self) -> u64 {
        self.events
            .lock()
            .unwrap()
            .back()
            .map_or(1, |event| event.seq + 1)
    }

    /// Logs `event`; whether it was not logged already.
    fn push(&self, event: SessionEvent) -> bool {
        let mut events = self.events.lock().unwrap();
        // A driver followed again repeats what was logged already.
        if events.back().is_some_and(|last| last.seq >= event.seq) {
            return false;
        }
        events.push_back(event.clone());
        while events.len() > KEPT_EVENTS {
            events.pop_front();
        }
        drop(events);
        let telling = matches!(
            event.kind,
            EventKind::TurnStarted { .. }
                | EventKind::TurnEnded { .. }
                | EventKind::TurnFailed { .. }
                | EventKind::TurnInterrupted { .. }
                | EventKind::Asked { .. }
                | EventKind::AskClosed { .. }
                | EventKind::Meta { .. }
        );
        let _ = self.told.send(event);
        if telling {
            self.tell();
        }
        true
    }

    fn answer(&self, reply: SessionReply) {
        self.answers
            .lock()
            .unwrap()
            .retain(|stream| stream.send(reply.clone()).is_ok());
    }

    /// The events from `from` on, and the first number held when `from` was
    /// let go of.
    fn from(&self, from: u64) -> (Option<u64>, Vec<SessionEvent>) {
        let events = self.events.lock().unwrap();
        let first = events.front().map(|event| event.seq);
        let truncated = first.filter(|first| from < *first);
        let held = events
            .iter()
            .filter(|event| event.seq >= from)
            .cloned()
            .collect();
        (truncated, held)
    }
}

/// The sessions a server drives, and how it starts their drivers.
pub struct Sessions {
    keeper: Client,
    /// The program a driver is `driver <agent> …` of.
    program: PathBuf,
    /// The agents' own programs a driver is told to start, by agent.
    agents: HashMap<String, PathBuf>,
    logs: Mutex<HashMap<String, Arc<Log>>>,
    /// Starts go one at a time, so two clients starting one session start
    /// one driver.
    starting: tokio::sync::Mutex<()>,
    changed: broadcast::Sender<String>,
    /// Where what each session was started with is written.
    record: PathBuf,
    /// Where the sessions are recorded for delegation; none to drive them
    /// apart from it.
    delegating: Option<Delegating>,
}

/// What a session was started with, as it is written beside the keeper.
#[derive(Clone, Serialize, Deserialize)]
struct Recorded {
    agent: String,
    dir: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delegation: Option<Kept>,
}

impl Sessions {
    pub fn new(
        keeper: Client,
        program: PathBuf,
        agents: HashMap<String, PathBuf>,
        delegating: Option<Delegating>,
    ) -> Arc<Self> {
        let record = keeper
            .socket()
            .parent()
            .map(|dir| dir.join("sessions.json"))
            .unwrap_or_else(|| PathBuf::from("sessions.json"));
        Arc::new(Self {
            keeper,
            program,
            agents,
            logs: Mutex::default(),
            starting: tokio::sync::Mutex::new(()),
            changed: broadcast::channel(1024).0,
            record,
            delegating,
        })
    }

    fn recorded(&self) -> HashMap<String, Recorded> {
        std::fs::read(&self.record)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn remember(&self) {
        let recorded: HashMap<String, Recorded> = self
            .logs
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(id, log)| {
                let (agent, dir) = log.started.lock().unwrap().clone()?;
                let name = log.name.lock().unwrap().clone();
                let delegation = log.kept.lock().unwrap().clone();
                Some((
                    id.clone(),
                    Recorded {
                        agent,
                        dir,
                        name,
                        delegation,
                    },
                ))
            })
            .collect();
        if let Ok(text) = serde_json::to_vec_pretty(&recorded) {
            let _ = adroit_sys::fs::replace(&self.record, text, 0o600);
        }
    }

    /// Answers the `sessions` stream: every session first, then each change,
    /// until the client ends it.
    pub async fn serve_list(self: Arc<Self>, mut receiver: Incoming, sender: Outgoing) {
        let mut changed = self.changed.subscribe();
        let sessions: Vec<SessionSummary> = {
            let logs: Vec<Arc<Log>> = self.logs.lock().unwrap().values().cloned().collect();
            logs.iter().filter_map(|log| log.summary()).collect()
        };
        if send_list(&sender, &SessionsReply::Listed { sessions })
            .await
            .is_err()
        {
            return;
        }
        loop {
            let id = tokio::select! {
                id = changed.recv() => match id {
                    Ok(id) => id,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                message = receiver.recv() => match message {
                    Some(_) => continue,
                    _ => return,
                },
            };
            let log = self.logs.lock().unwrap().get(&id).cloned();
            let told = match log {
                Some(log) => log
                    .summary()
                    .map(|session| SessionsReply::Changed { session }),
                // Told of only as it is forgotten.
                None => Some(SessionsReply::Removed { id }),
            };
            if let Some(told) = told
                && send_list(&sender, &told).await.is_err()
            {
                return;
            }
        }
    }

    /// Follows every session driver the keeper holds, as after the server
    /// started again.
    pub async fn resume(self: &Arc<Self>) -> std::io::Result<()> {
        let recorded = self.recorded();
        for (id, recorded) in &recorded {
            let log = self.log(id);
            *log.started.lock().unwrap() = Some((recorded.agent.clone(), recorded.dir.clone()));
            *log.name.lock().unwrap() = recorded.name.clone();
            *log.kept.lock().unwrap() = recorded.delegation.clone();
        }
        let mut held = HashSet::new();
        if let Answer::Children { children } = self.keeper.done(&Request::List).await? {
            for child in children {
                if let Some(id) = child.id.strip_prefix(CHILD) {
                    held.insert(id.to_string());
                    let log = self.log(id);
                    // A work host that ended between recording a session and
                    // writing so beside the keeper left only the record.
                    let unwritten = log.kept.lock().unwrap().is_none();
                    if let (true, Some(delegating), Ok(record)) =
                        (unwritten, &self.delegating, uuid_of(id))
                        && let Some(kept) = delegating.kept(record).await
                    {
                        *log.kept.lock().unwrap() = Some(kept);
                        self.remember();
                    }
                    self.follow(id, log);
                }
            }
        }
        // A driver the keeper no longer holds ended while no work host ran,
        // or never started: each session is written beside the keeper
        // before it is recorded.
        if let Some(delegating) = &self.delegating {
            for id in recorded.keys().filter(|id| !held.contains(*id)) {
                if let Ok(record) = uuid_of(id) {
                    delegating.end(record).await;
                }
            }
        }
        Ok(())
    }

    /// Ends the delegation record of the session `log` is of, once its
    /// driver ended for good, and lets go of what was handed to it.
    async fn ended(&self, log: &Log) {
        log.handed.lock().unwrap().clear();
        let kept = log.kept.lock().unwrap().clone();
        if let (Some(delegating), Some(kept)) = (&self.delegating, kept) {
            delegating.end(kept.id).await;
        }
    }

    /// What the driver of the session `log` is of said of the message
    /// prompt `id`: taken, so delivered, or refused, so left for its next
    /// driver.
    fn answered(self: &Arc<Self>, log: &Log, id: &str, taken: bool) {
        let Some(message) = id
            .strip_prefix(MESSAGE)
            .and_then(|message| message.parse::<adroit_model::MessageId>().ok())
        else {
            return;
        };
        if !taken {
            return;
        }
        let sessions = self.clone();
        let session = log.id.clone();
        tokio::spawn(async move {
            let Some(delegating) = &sessions.delegating else {
                return;
            };
            match delegating.delivered(message).await {
                Ok(()) => {
                    if let Some(log) = sessions.logs.lock().unwrap().get(&session) {
                        log.handed.lock().unwrap().remove(&message);
                    }
                }
                Err(error) => {
                    tracing::warn!(%session, %error, "cannot record a message as delivered");
                }
            }
        });
    }

    /// Records the conversation the driver of the session `log` is of told.
    fn learned(self: &Arc<Self>, log: &Log, conversation: String) {
        let Some(kept) = log.kept.lock().unwrap().clone() else {
            return;
        };
        let sessions = self.clone();
        tokio::spawn(async move {
            if let Some(delegating) = &sessions.delegating {
                delegating.learn(kept.id, conversation).await;
            }
        });
    }

    /// How many sessions have a turn in flight while their drivers run.
    pub fn at_work(&self) -> usize {
        let logs: Vec<Arc<Log>> = self.logs.lock().unwrap().values().cloned().collect();
        logs.iter()
            .filter(|log| log.running.load(Ordering::Relaxed) && log.working())
            .count()
    }

    /// The id of the driven session delegation knows as `record`, when it is
    /// one.
    pub fn driven(&self, record: adroit_model::SessionId) -> Option<String> {
        let id = record.to_string();
        let logs = self.logs.lock().unwrap();
        logs.get(&id)
            .filter(|log| log.kept.lock().unwrap().is_some())
            .map(|_| id)
    }

    /// Names the driven session `id` anew, in its log and its record, as
    /// `given` by a person or as its agent asks.
    pub async fn rename(&self, id: &str, name: &str, given: bool) -> crate::delegation::Result<()> {
        let log = self.log(id);
        let kept = log.kept.lock().unwrap().clone();
        if let (Some(delegating), Some(kept)) = (&self.delegating, kept) {
            delegating.rename(kept.id, name.to_string(), given).await?;
        }
        *log.name.lock().unwrap() = Some(name.to_string());
        self.remember();
        log.tell();
        Ok(())
    }

    /// Names the session `id` as a client asks, which is the user's name.
    async fn renamed(&self, id: &str, name: &str) -> Result<(), String> {
        let name = name.trim();
        if name.is_empty() {
            return Err("the name is empty".into());
        }
        if self.log(id).started.lock().unwrap().is_none() {
            return Err(format!("the session {id} was not started on this server"));
        }
        self.rename(id, name, true)
            .await
            .map_err(|error| error.to_string())
    }

    /// Lets go of the session `id`, whose driver ended: its log, what is
    /// written of it beside the keeper, the keeper's driver and its record.
    async fn forget(&self, id: &str) -> Result<(), String> {
        let _turn = self.starting.lock().await;
        let log = self.log(id);
        if log.running.load(Ordering::SeqCst) {
            return Err("the session runs; stop it before it is forgotten".into());
        }
        // Another driver started for it would not be this one's.
        log.generation.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .keeper
            .done(&Request::Forget {
                id: format!("{CHILD}{id}"),
            })
            .await;
        self.ended(&log).await;
        self.logs.lock().unwrap().remove(id);
        log.forgotten.send_replace(true);
        let _ = self.changed.send(id.to_string());
        self.remember();
        Ok(())
    }

    /// Writes `request` to the driver of the session `id`.
    async fn ask_driver(&self, id: &str, request: &SessionRequest) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(request).expect("a request serializes");
        line.push(b'\n');
        self.keeper.write(&format!("{CHILD}{id}"), &line).await
    }

    /// Stops the driver of the session `id`, which ends its record.
    pub async fn stop(&self, id: &str) -> std::io::Result<()> {
        let stop = SessionRequest::Stop {
            id: format!("close-{id}"),
        };
        self.ask_driver(id, &stop).await
    }

    /// Hands each driven session the messages other sessions send it, as
    /// prompts that follow the turn in flight, for as long as the future is
    /// polled. Delegation tells no one of a message as it is sent, so the
    /// records are read again every [`DELIVER_EVERY`].
    pub async fn deliver(self: Arc<Self>) {
        let Some(delegating) = &self.delegating else {
            return std::future::pending().await;
        };
        let mut every = tokio::time::interval(DELIVER_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            every.tick().await;
            let driven: Vec<(String, Kept)> = {
                let logs = self.logs.lock().unwrap();
                logs.iter()
                    .filter(|(_, log)| log.running.load(Ordering::Relaxed))
                    .filter(|(_, log)| {
                        log.started
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(|(agent, _)| delegated::delivered_by_prompts(agent))
                    })
                    .filter_map(|(id, log)| Some((id.clone(), log.kept.lock().unwrap().clone()?)))
                    .collect()
            };
            for (id, kept) in driven {
                if let Err(error) = self.hand(delegating, &id, &kept).await {
                    tracing::warn!(session = %id, %error, "cannot hand a driven session its messages");
                }
            }
        }
    }

    /// Hands the session `id` every message waiting for its record `kept`
    /// that its driver does not hold already, in the order they were sent.
    /// A message is delivered once the driver says it was taken, and waits
    /// for the next driver if this one refuses it or ends first.
    async fn hand(&self, delegating: &Delegating, id: &str, kept: &Kept) -> Result<(), String> {
        let log = self.log(id);
        loop {
            let handed: Vec<_> = log.handed.lock().unwrap().iter().copied().collect();
            let Some((message, text)) = delegating
                .next(kept.id, handed)
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(());
            };
            log.handed.lock().unwrap().insert(message);
            let prompt = SessionRequest::Prompt {
                // A driver takes a message handed twice once.
                id: format!("{MESSAGE}{message}"),
                text,
                delivery: Some(adroit_protocol::Delivery::FollowUp),
                images: Vec::new(),
            };
            if let Err(error) = self.ask_driver(id, &prompt).await {
                log.handed.lock().unwrap().remove(&message);
                return Err(format!("the session does not run: {error}"));
            }
        }
    }

    /// The session `id`'s log, kept for as long as the server runs.
    fn log(&self, id: &str) -> Arc<Log> {
        self.logs
            .lock()
            .unwrap()
            .entry(id.into())
            .or_insert_with(|| Log::new(id, self.changed.clone()))
            .clone()
    }

    /// Follows the driver of the session `id` into `log`, attaching again
    /// from where it left off whenever the way to the keeper breaks, until
    /// the driver ends.
    fn follow(self: &Arc<Self>, id: &str, log: Arc<Log>) {
        let (keeper, child) = (self.keeper.clone(), format!("{CHILD}{id}"));
        let sessions = self.clone();
        let generation = log.generation.load(Ordering::SeqCst);
        log.set_running(true);
        tokio::spawn(async move {
            let mut at = 0;
            let mut pending = Vec::new();
            loop {
                if log.generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                if let Ok(attached) = keeper.attach(&child, at).await {
                    let followed =
                        read_driver(attached, &sessions, &log, &mut at, &mut pending).await;
                    let ended = matches!(followed, Ok(Followed::Ended | Followed::Gone));
                    if ended {
                        // Starts wait meanwhile, so the driver ended is this
                        // follower's, unless a start took the id up before.
                        let _turn = sessions.starting.lock().await;
                        if log.generation.load(Ordering::SeqCst) != generation {
                            return;
                        }
                        if matches!(followed, Ok(Followed::Ended)) {
                            // The log keeps what the driver said; the keeper
                            // need not.
                            let _ = keeper.ask(&Request::Forget { id: child }).await;
                        }
                        sessions.ended(&log).await;
                        log.set_running(false);
                        return;
                    }
                }
                tokio::time::sleep(FOLLOW_AGAIN).await;
            }
        });
    }

    /// Answers the stream of the session `id` until the client ends it.
    pub async fn serve(self: Arc<Self>, mut receiver: Incoming, sender: Outgoing, id: String) {
        let log = self.log(&id);
        let (answers, mut answered) = mpsc::unbounded_channel();
        log.answers.lock().unwrap().push(answers);
        // A stream does not follow the session a start makes of a forgotten
        // one's id: its client opens one anew.
        let mut forgotten = log.forgotten.subscribe();
        let mut forwarding: Option<tokio::task::JoinHandle<()>> = None;
        loop {
            let message = tokio::select! {
                message = receiver.recv() => message,
                // It is only ever set.
                _ = forgotten.changed() => break,
                Some(reply) = answered.recv() => {
                    if send(&sender, &reply).await.is_err() {
                        break;
                    }
                    continue;
                }
            };
            let Some(message) = message else {
                break;
            };
            let request = match serde_json::from_slice::<SessionRequest>(&message) {
                Ok(request) => request,
                Err(error) => {
                    let failed = SessionReply::Failed {
                        id: String::new(),
                        error: error.to_string(),
                    };
                    let _ = send(&sender, &failed).await;
                    continue;
                }
            };
            match request {
                SessionRequest::Start {
                    id: request,
                    agent,
                    dir,
                    model,
                    resume,
                    name,
                    permission_mode,
                    profile,
                    permissions,
                    scratch,
                } => {
                    let dir = match (scratch, &self.delegating) {
                        (false, _) => dir,
                        (true, Some(delegating)) => match delegating.scratch(&id).await {
                            Ok(dir) => dir.to_string_lossy().into_owned(),
                            Err(error) => {
                                let _ = send(&sender, &SessionReply::Failed { id: request, error })
                                    .await;
                                continue;
                            }
                        },
                        (true, None) => {
                            let _ = send(&sender, &not_served(request, "scratch")).await;
                            continue;
                        }
                    };
                    let profile = match profile
                        .as_deref()
                        .map(str::parse::<adroit_model::profile::ProfileId>)
                        .transpose()
                    {
                        Ok(profile) => profile,
                        Err(error) => {
                            let error = format!("the profile is no profile id: {error}");
                            let _ =
                                send(&sender, &SessionReply::Failed { id: request, error }).await;
                            continue;
                        }
                    };
                    if name.is_some() {
                        *log.name.lock().unwrap() = name;
                    }
                    let asked = Asked {
                        model: model.as_deref(),
                        permission_mode: permission_mode.as_deref(),
                        // A name a client gives is the user's.
                        name_given: log.name.lock().unwrap().is_some(),
                        profile: profile.as_ref(),
                        permissions: permissions.as_ref(),
                        ..Asked::default()
                    };
                    let started = self.start(&id, &agent, &dir, asked, resume).await;
                    let reply = match started {
                        Ok(()) => SessionReply::Done { id: request },
                        Err(error) => SessionReply::Failed {
                            id: request,
                            error: error.to_string(),
                        },
                    };
                    let _ = send(&sender, &reply).await;
                }
                SessionRequest::Tui { id: request } => {
                    let reply = match self.tui(&id, &log).await {
                        Ok((dir, command)) => SessionReply::Tui {
                            id: request,
                            dir,
                            command,
                        },
                        Err(error) => SessionReply::Failed { id: request, error },
                    };
                    let _ = send(&sender, &reply).await;
                }
                SessionRequest::Rename { id: request, name } => {
                    let reply = match self.renamed(&id, &name).await {
                        Ok(()) => SessionReply::Done { id: request },
                        Err(error) => SessionReply::Failed { id: request, error },
                    };
                    let _ = send(&sender, &reply).await;
                }
                SessionRequest::Forget { id: request } => {
                    let reply = match self.forget(&id).await {
                        Ok(()) => SessionReply::Done { id: request },
                        Err(error) => SessionReply::Failed { id: request, error },
                    };
                    let _ = send(&sender, &reply).await;
                }
                SessionRequest::Subscribe { from } => {
                    if let Some(old) = forwarding.take() {
                        old.abort();
                    }
                    forwarding = Some(tokio::spawn(forward(log.clone(), from, sender.clone())));
                }
                request @ (SessionRequest::Prompt { .. }
                | SessionRequest::Interrupt { .. }
                | SessionRequest::Answer { .. }
                | SessionRequest::Stop { .. }) => {
                    let request_id = match &request {
                        SessionRequest::Prompt { id, .. }
                        | SessionRequest::Interrupt { id }
                        | SessionRequest::Answer { id, .. }
                        | SessionRequest::Stop { id } => id.clone(),
                        _ => unreachable!("matched above"),
                    };
                    let kept = log.kept.lock().unwrap().clone();
                    if let (SessionRequest::Prompt { .. }, Some(delegating), Some(kept)) =
                        (&request, &self.delegating, kept)
                    {
                        // What a client prompts is the user's, which words
                        // passed on to the session no longer stand for.
                        delegating.wrote(kept.id).await;
                    }
                    if let Err(error) = self.ask_driver(&id, &request).await {
                        let failed = SessionReply::Failed {
                            id: request_id,
                            error: format!("the session does not run: {error}"),
                        };
                        let _ = send(&sender, &failed).await;
                    }
                }
            }
        }
        if let Some(forwarding) = forwarding {
            forwarding.abort();
        }
    }

    /// Stops the idle session `id`'s driver and says how its agent's own TUI
    /// opens the conversation: the folder, and the command.
    async fn tui(&self, id: &str, log: &Log) -> Result<(String, Vec<String>), String> {
        let Some((agent, dir)) = log.started.lock().unwrap().clone() else {
            return Err(format!("the session {id} was not started on this server"));
        };
        if log.working() {
            return Err("the TUI opens only while the session is idle".into());
        }
        let Some(conversation) = log.conversation() else {
            return Err("the agent has not told its conversation yet".into());
        };
        let kept = log.kept.lock().unwrap().clone();
        let known = adroit_model::Agent::ALL
            .into_iter()
            .find(|known| known.key() == agent);
        let command = match (&self.delegating, kept, known) {
            // As the session was started: under its profile, with its
            // permissions.
            (Some(delegating), Some(kept), Some(known)) => {
                let program = self.agents.get(&agent).cloned();
                delegating
                    .tui(
                        &kept,
                        known,
                        std::path::Path::new(&dir),
                        &conversation,
                        program,
                    )
                    .await?
            }
            _ => self.plain_tui(&agent, conversation)?,
        };
        // The TUI and the driver must not drive the conversation at once.
        let stop = serde_json::json!({ "op": "stop", "id": format!("tui-{id}") });
        let mut line = stop.to_string().into_bytes();
        line.push(b'\n');
        self.keeper
            .write(&format!("{CHILD}{id}"), &line)
            .await
            .map_err(|error| format!("the session does not run: {error}"))?;
        Ok((dir, command))
    }

    /// The command that resumes `conversation` in `agent`'s own TUI, for a
    /// session delegation keeps no record of.
    fn plain_tui(&self, agent: &str, conversation: String) -> Result<Vec<String>, String> {
        let program = self
            .agents
            .get(agent)
            .map(|program| program.to_string_lossy().into_owned())
            .unwrap_or_else(|| agent.to_string());
        Ok(match agent {
            "claude" => vec![program, "--resume".into(), conversation],
            "codex" => vec![program, "resume".into(), conversation],
            "pi" | "opencode" => vec![program, "--session".into(), conversation],
            _ => return Err(format!("no TUI is known for {agent}")),
        })
    }

    async fn start(
        self: &Arc<Self>,
        id: &str,
        agent: &str,
        dir: &str,
        asked: Asked<'_>,
        resume: Option<String>,
    ) -> std::io::Result<()> {
        // Only Claude Code's driver starts its agent in a mode of its own;
        // any other would run in the user's mode as if it were the one asked.
        if asked.permission_mode.is_some() && agent != "claude" {
            return Err(std::io::Error::other(format!(
                "{agent} takes no permission mode"
            )));
        }
        let _turn = self.starting.lock().await;
        let child = format!("{CHILD}{id}");
        let held = match self.keeper.done(&Request::List).await? {
            Answer::Children { children } => children.into_iter().find(|held| held.id == child),
            _ => None,
        };
        let log = self.log(id);
        match held {
            Some(held) if held.exited.is_none() => {
                *log.started.lock().unwrap() = Some((agent.into(), dir.into()));
                self.remember();
                log.tell();
                return Ok(());
            }
            // An ended driver's id is taken up by its next start.
            Some(_) => {
                self.keeper
                    .done(&Request::Forget { id: child.clone() })
                    .await?;
            }
            None => {}
        }
        uuid_of(id)?;
        let mut args = vec![
            "driver".to_string(),
            agent.to_string(),
            "--dir".to_string(),
            dir.to_string(),
            "--first".to_string(),
            log.next_seq().to_string(),
        ];
        if let Some(model) = asked.model {
            args.extend(["--model".to_string(), model.to_string()]);
        }
        if let Some(mode) = asked.permission_mode {
            args.extend(["--permission-mode".to_string(), mode.to_string()]);
        }
        if let Some(conversation) = resume.or_else(|| log.conversation()) {
            args.extend(["--resume".to_string(), conversation]);
        }
        // Written beside the keeper before it is recorded, so that a work
        // host that ends meanwhile leaves no record that nothing accounts for.
        let before = log
            .started
            .lock()
            .unwrap()
            .replace((agent.into(), dir.into()));
        self.remember();
        let unstarted = |error: std::io::Error| {
            *log.started.lock().unwrap() = before.clone();
            self.remember();
            error
        };
        let mut env = Vec::new();
        let recorded = match self.record(&log, agent, dir, asked).await {
            Ok(Some(launch)) => {
                args.extend(launch.args);
                env = launch.env;
                *log.kept.lock().unwrap() = Some(launch.kept.clone());
                self.remember();
                Some(launch.kept)
            }
            Ok(None) => {
                if let Some(program) = self.agents.get(agent) {
                    args.extend([
                        "--program".to_string(),
                        program.to_string_lossy().into_owned(),
                    ]);
                }
                None
            }
            Err(error) => return Err(unstarted(error)),
        };
        log.generation.fetch_add(1, Ordering::SeqCst);
        log.handed.lock().unwrap().clear();
        let spawned = self
            .keeper
            .done(&Request::Spawn {
                id: child,
                program: self.program.clone(),
                args,
                env,
                dir: PathBuf::from(dir),
            })
            .await;
        if let Err(error) = spawned {
            if let (Some(delegating), Some(kept)) = (&self.delegating, recorded) {
                delegating.end(kept.id).await;
            }
            return Err(unstarted(error));
        }
        self.follow(id, log);
        Ok(())
    }

    /// Records the session `log` is of in delegation as its driver starts,
    /// keeping the code it had; none for an agent delegation does not know.
    async fn record(
        &self,
        log: &Log,
        agent: &str,
        dir: &str,
        asked: Asked<'_>,
    ) -> std::io::Result<Option<delegated::Launch>> {
        let Some(delegating) = &self.delegating else {
            return Ok(None);
        };
        let Some(known) = adroit_model::Agent::ALL
            .into_iter()
            .find(|known| known.key() == agent)
        else {
            return Ok(None);
        };
        let before = log.kept.lock().unwrap().clone();
        let id = uuid_of(&log.id)?;
        let name = log.name.lock().unwrap().clone().unwrap_or_else(|| {
            let folder = std::path::Path::new(dir)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            adroit_model::naming::label_of(&folder).unwrap_or_else(|| agent.to_string())
        });
        let recording = Recording {
            id,
            profile: asked.profile.cloned(),
            agent: known,
            dir: std::path::Path::new(dir),
            name,
            name_given: asked.name_given,
            model: asked.model.map(str::to_string),
            permissions: asked.permissions.cloned(),
            permission_mode: asked.permission_mode.map(str::to_string),
            program: self.agents.get(agent).cloned(),
            parent: asked
                .parent
                .or_else(|| before.as_ref().and_then(|kept| kept.parent)),
        };
        delegating
            .record(recording)
            .await
            .map(Some)
            .map_err(std::io::Error::other)
    }

    /// Starts the driven session `id` for another session, the delegation
    /// record `parent`, and sends its agent `prompt` first: the record it
    /// is kept by. Once its driver was started, a failure says the session
    /// may have run.
    pub(crate) async fn open(
        self: &Arc<Self>,
        id: &str,
        opening: Opening<'_>,
    ) -> Result<Kept, crate::starting::Failure> {
        use crate::starting::{Failure, Stage};
        let log = self.log(id);
        *log.name.lock().unwrap() = Some(opening.name.to_string());
        let asked = Asked {
            model: opening.model,
            permission_mode: opening.permission_mode,
            parent: Some(opening.parent),
            name_given: opening.name_given,
            profile: opening.profile,
            permissions: opening.permissions,
        };
        self.start(id, opening.agent, opening.dir, asked, None)
            .await
            .map_err(|error| Failure::new(Stage::NotStarted, error.to_string()))?;
        let ran = |error: String| Failure::new(Stage::MayHaveRun, error);
        let kept = log
            .kept
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| ran("the session was not recorded".into()))?;
        let prompt = SessionRequest::Prompt {
            id: format!("opened-{id}"),
            text: opening.prompt.to_string(),
            delivery: None,
            images: Vec::new(),
        };
        self.ask_driver(id, &prompt).await.map_err(|error| {
            ran(format!(
                "the session started but was not given its prompt: {error}"
            ))
        })?;
        Ok(kept)
    }
}

/// The sessions this work host drives through their agents' protocols, their
/// drivers kept by this instance's keeper and recorded for delegation at
/// `root`: none when the keeper cannot be started, which leaves the rest of
/// the work host as it is. No driver is followed before [`Sessions::resume`].
pub async fn start(root: PathBuf) -> Option<Arc<Sessions>> {
    let keeper = match crate::keeping::ensure().await {
        Ok(keeper) => keeper,
        Err(error) => {
            tracing::warn!(%error, "cannot start the keeper; sessions on streams are off");
            return None;
        }
    };
    let mut agents = HashMap::new();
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
    let program = crate::work_host::adroit_program();
    let delegating = Delegating {
        root,
        program: program.clone(),
        environment: crate::environment::current(),
    };
    let sessions = Sessions::new(keeper, program, agents, Some(delegating));
    known(&sessions);
    Some(sessions)
}

/// The sessions each work host drives, by the delegation root they are
/// recorded at, which tells one environment's from another's.
static KNOWN: std::sync::LazyLock<Mutex<HashMap<PathBuf, std::sync::Weak<Sessions>>>> =
    std::sync::LazyLock::new(Default::default);

/// Lets [`running_dirs`] find `sessions`, for as long as they are driven.
fn known(sessions: &Arc<Sessions>) {
    if let Some(delegating) = &sessions.delegating {
        let mut known = KNOWN.lock().unwrap();
        known.retain(|_, sessions| sessions.strong_count() > 0);
        known.insert(delegating.root.clone(), Arc::downgrade(sessions));
    }
}

/// The folders the sessions recorded at the delegation root `root` run in
/// while their drivers run, for the work tree to list the worktrees they
/// lie in as it lists one a session in a terminal runs in.
pub fn running_dirs(root: &std::path::Path) -> Vec<PathBuf> {
    let Some(sessions) = KNOWN
        .lock()
        .unwrap()
        .get(root)
        .and_then(std::sync::Weak::upgrade)
    else {
        return Vec::new();
    };
    let logs: Vec<Arc<Log>> = sessions.logs.lock().unwrap().values().cloned().collect();
    let mut dirs: Vec<PathBuf> = logs
        .iter()
        .filter(|log| log.running.load(Ordering::Relaxed))
        .filter_map(|log| {
            log.started
                .lock()
                .unwrap()
                .as_ref()
                .map(|(_, dir)| PathBuf::from(dir))
        })
        .collect();
    dirs.sort();
    dirs.dedup();
    dirs
}

/// Serves `sessions` on their socket for as long as the future is polled.
pub async fn serve(sessions: Arc<Sessions>) {
    let path = socket::path();
    let bound = path
        .parent()
        .map_or(Ok(()), adroit_sys::fs::private_dir)
        .and_then(|()| crate::work_host::bind_private(&path));
    match bound {
        Ok(listener) => socket::serve(listener, sessions).await,
        Err(error) => {
            tracing::warn!(%error, socket = %path.display(), "cannot serve the sessions");
            std::future::pending().await
        }
    }
}

/// What a start asks of the agent beyond which it is and where.
#[derive(Clone, Copy, Default)]
struct Asked<'a> {
    model: Option<&'a str>,
    permission_mode: Option<&'a str>,
    /// The delegation record of the session that opens it.
    parent: Option<adroit_model::SessionId>,
    /// Whether a person gave its name.
    name_given: bool,
    /// The profile of the user's settings it runs under; the agent's
    /// default when none is named.
    profile: Option<&'a adroit_model::profile::ProfileId>,
    /// What its agent may do; the profile's own when none is named.
    permissions: Option<&'a adroit_model::AgentPermissions>,
}

/// What another session opens a driven session with.
pub struct Opening<'a> {
    pub agent: &'a str,
    pub dir: &'a str,
    pub name: &'a str,
    pub name_given: bool,
    pub model: Option<&'a str>,
    pub permission_mode: Option<&'a str>,
    pub parent: adroit_model::SessionId,
    pub prompt: &'a str,
    pub profile: Option<&'a adroit_model::profile::ProfileId>,
    pub permissions: Option<&'a adroit_model::AgentPermissions>,
}

/// The answer to the request `id` asking for `what`, which this server does
/// not serve yet.
fn not_served(id: String, what: &str) -> SessionReply {
    SessionReply::Failed {
        id,
        error: format!("{what} is not served yet"),
    }
}

/// The session `id` names, which a new session's must: the UUID its client
/// chose, which delegation knows it by.
/// Only in its one written form, lower case with hyphens: another form of
/// the same UUID would name another driver in the keeper and the same record.
fn uuid_of(id: &str) -> std::io::Result<adroit_model::SessionId> {
    id.parse::<adroit_model::SessionId>()
        .ok()
        .filter(|parsed| parsed.to_string() == id)
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("a new session's id is a UUID in lower case with hyphens, not {id}"),
            )
        })
}

/// How following a driver ended.
enum Followed {
    /// The driver ended, and all it said is logged.
    Ended,
    /// The keeper holds no such driver.
    Gone,
    /// The way to the keeper broke; attach again from where it left off.
    Broken,
}

/// Logs what a driver writes, from `at` on, keeping a line cut short in
/// `pending` for the next attach.
async fn read_driver(
    mut attached: Attached,
    sessions: &Arc<Sessions>,
    log: &Log,
    at: &mut u64,
    pending: &mut Vec<u8>,
) -> std::io::Result<Followed> {
    while let Some(output) = attached.next().await? {
        let (offset, data) = match output {
            Output::Data { offset, data } => (offset, Attached::bytes(&data)?),
            Output::Dropped { first } => {
                // What the keeper let go of is gone; what follows starts
                // after a line's end.
                pending.clear();
                *at = first;
                continue;
            }
            Output::Exited { .. } => return Ok(Followed::Ended),
            Output::Unknown => return Ok(Followed::Gone),
        };
        *at = offset + data.len() as u64;
        pending.extend(data);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            match serde_json::from_slice::<DriverOutput>(&line) {
                Ok(DriverOutput::Event { event }) => {
                    let told = match &event.kind {
                        EventKind::Meta {
                            conversation: Some(conversation),
                            ..
                        } => Some(conversation.clone()),
                        _ => None,
                    };
                    if log.push(event)
                        && let Some(conversation) = told
                    {
                        sessions.learned(log, conversation);
                    }
                }
                Ok(DriverOutput::Done { id }) => {
                    sessions.answered(log, &id, true);
                    log.answer(SessionReply::Done { id });
                }
                Ok(DriverOutput::Failed { id, error }) => {
                    sessions.answered(log, &id, false);
                    log.answer(SessionReply::Failed { id, error });
                }
                Err(_) => {}
            }
        }
        if pending.len() > MAX_LINE {
            pending.clear();
        }
    }
    Ok(Followed::Broken)
}

/// Sends `log` from `from` on, then each event as it is logged.
async fn forward(log: Arc<Log>, from: u64, sender: Outgoing) {
    let mut told = log.told.subscribe();
    let (truncated, held) = log.from(from);
    if let Some(first) = truncated
        && send(&sender, &SessionReply::Truncated { first })
            .await
            .is_err()
    {
        return;
    }
    let mut last = from.saturating_sub(1);
    let mut sent = None;
    for event in held {
        last = event.seq;
        sent = Some(event.seq);
        if send(&sender, &SessionReply::Event(event)).await.is_err() {
            return;
        }
    }
    // Asked from past the end, nothing was sent: the log ends where it ends.
    let caught_up = sent.unwrap_or_else(|| last.min(log.next_seq() - 1));
    if send(&sender, &SessionReply::CaughtUp { last: caught_up })
        .await
        .is_err()
    {
        return;
    }
    loop {
        let missed = match told.recv().await {
            Ok(event) if event.seq > last => vec![event],
            Ok(_) => continue,
            // Fell behind: what the log holds after the last sent.
            Err(broadcast::error::RecvError::Lagged(_)) => log.from(last + 1).1,
            Err(broadcast::error::RecvError::Closed) => return,
        };
        for event in missed {
            last = event.seq;
            if send(&sender, &SessionReply::Event(event)).await.is_err() {
                return;
            }
        }
    }
}

async fn send(sender: &Outgoing, reply: &SessionReply) -> Result<(), Gone> {
    sender
        .send(serde_json::to_vec(reply).expect("a reply serializes"))
        .await
        .map_err(|_| Gone)
}

async fn send_list(sender: &Outgoing, reply: &SessionsReply) -> Result<(), Gone> {
    sender
        .send(serde_json::to_vec(reply).expect("a reply serializes"))
        .await
        .map_err(|_| Gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_session_whose_driver_never_started_is_said_not_to_have_run() {
        let state = tempfile::tempdir().unwrap();
        let sessions = Sessions::new(
            Client::new(state.path().join("no-keeper.sock")),
            "/bin/adroit".into(),
            HashMap::new(),
            None,
        );
        let opening = Opening {
            agent: "codex",
            dir: "/repo",
            name: "fix",
            name_given: false,
            model: None,
            permission_mode: None,
            parent: adroit_model::SessionId::new(),
            prompt: "go",
            profile: None,
            permissions: None,
        };
        let id = adroit_model::SessionId::new().to_string();
        let failed = sessions.open(&id, opening).await.unwrap_err();
        assert_eq!(failed.stage, crate::starting::Stage::NotStarted);
    }

    #[test]
    fn the_sessions_at_work_are_those_whose_driver_runs_a_turn() {
        let state = tempfile::tempdir().unwrap();
        let sessions = Sessions::new(
            Client::new(state.path().join("keeper.sock")),
            "/bin/adroit".into(),
            HashMap::new(),
            None,
        );
        let event = |seq, kind| SessionEvent { seq, at: 0, kind };
        let (working, idle, ended) = (sessions.log("a"), sessions.log("b"), sessions.log("c"));
        for log in [&working, &idle, &ended] {
            log.push(event(1, EventKind::TurnStarted { turn: "t".into() }));
        }
        idle.push(event(
            2,
            EventKind::TurnEnded {
                turn: "t".into(),
                usage: None,
            },
        ));
        working.set_running(true);
        idle.set_running(true);
        assert_eq!(sessions.at_work(), 1);
    }

    #[test]
    fn the_folders_driven_sessions_run_in_are_known_by_their_delegation_root_while_they_run() {
        let state = tempfile::tempdir().unwrap();
        let root = state.path().join("delegation");
        let delegating = Delegating {
            root: root.clone(),
            program: "/bin/adroit".into(),
            environment: None,
        };
        let sessions = Sessions::new(
            Client::new(state.path().join("keeper.sock")),
            "/bin/adroit".into(),
            HashMap::new(),
            Some(delegating),
        );
        known(&sessions);
        let (running, ended) = (sessions.log("a"), sessions.log("b"));
        *running.started.lock().unwrap() = Some(("codex".into(), "/work/api-feature".into()));
        *ended.started.lock().unwrap() = Some(("codex".into(), "/work/web".into()));
        running.set_running(true);

        assert_eq!(running_dirs(&root), [PathBuf::from("/work/api-feature")]);
        assert!(running_dirs(&state.path().join("elsewhere")).is_empty());
        drop(sessions);
        assert!(running_dirs(&root).is_empty());
    }
}
