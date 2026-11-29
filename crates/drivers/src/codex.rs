//! Codex, driven through `codex app-server`: JSON-RPC on its stdio, one
//! thread per session.
//!
//! [`Codex`] is the translation alone, with no process: it is told each
//! request and each message of the app server, and says what to send the app
//! server and what the session's events are.

use std::collections::{HashMap, HashSet, VecDeque};

use adroit_protocol::{
    Content, Delivery, EventKind, FileDiff, PlanItem, PlanSource, PlanStatus, Question, Reply,
    Role, SessionRequest, Usage,
};
use serde_json::{Value, json};

/// What one step of a driver says, before the driver numbers its events.
#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Event(EventKind),
    Done { id: String },
    Failed { id: String, error: String },
}

/// The agent's name in events that fit no common type.
pub const AGENT: &str = "codex";

#[derive(Debug)]
enum Call {
    Initialize,
    ThreadStart,
    Turn { request: String },
    Steer { request: String },
    Interrupt { request: String },
}

/// What one step says to do.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// The messages to send the app server, in order.
    pub to_agent: Vec<Value>,
    /// What the driver writes out.
    pub out: Vec<Said>,
}

impl Step {
    fn event(&mut self, event: EventKind) {
        self.out.push(Said::Event(event));
    }
}

/// One session's thread on a Codex app server.
#[derive(Debug)]
pub struct Codex {
    dir: String,
    model: Option<String>,
    thread: Option<String>,
    turn: Option<String>,
    next: u64,
    calls: HashMap<String, Call>,
    /// The app server's open approval requests, by the ask's id: their
    /// JSON-RPC id, and what kind each is.
    asks: HashMap<String, (Value, String)>,
    /// What the last turn's tokens came to, told before the turn ends.
    usage: Option<Usage>,
    /// Prompts asked before the thread started, or as follow-ups to the turn
    /// in flight: sent in order once it can take them.
    waiting: VecDeque<(String, String)>,
    /// A `turn/start` was sent and its turn has not been told started yet.
    starting: bool,
    /// Why the thread could not start; every prompt fails with it.
    broken: Option<String>,
    /// What each request that was carried out or failed came to, so that a
    /// request sent again under its id is answered the same and done once.
    answered: HashMap<String, Said>,
    answered_order: VecDeque<String>,
    /// The requests in flight, by id.
    pending: HashSet<String>,
}

/// How many answered requests a session remembers.
const REMEMBERED: usize = 1024;

impl Codex {
    /// A session in `dir`, and the first message to send the app server.
    pub fn new(dir: impl Into<String>, model: Option<String>) -> (Self, Step) {
        let mut codex = Self {
            dir: dir.into(),
            model,
            thread: None,
            turn: None,
            next: 0,
            calls: HashMap::new(),
            asks: HashMap::new(),
            usage: None,
            waiting: VecDeque::new(),
            starting: false,
            broken: None,
            answered: HashMap::new(),
            answered_order: VecDeque::new(),
            pending: HashSet::new(),
        };
        let mut step = Step::default();
        let initialize = codex.call(
            Call::Initialize,
            "initialize",
            json!({
                "clientInfo": { "name": "adroit", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": false, "requestAttestation": false },
            }),
        );
        step.to_agent.push(initialize);
        (codex, step)
    }

    fn call(&mut self, call: Call, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = format!("adroit-{}", self.next);
        self.calls.insert(id.clone(), call);
        json!({ "id": id, "method": method, "params": params })
    }

    fn input(text: &str) -> Value {
        json!([{ "type": "text", "text": text, "text_elements": [] }])
    }

    fn start_turn(&mut self, step: &mut Step, request: String, text: &str) {
        if let Some(error) = &self.broken {
            step.out.push(Said::Failed {
                id: request,
                error: error.clone(),
            });
            return;
        }
        let Some(thread) = self.thread.clone() else {
            self.waiting.push_back((request, text.into()));
            return;
        };
        let call = self.call(
            Call::Turn { request },
            "turn/start",
            json!({ "threadId": thread, "input": Self::input(text) }),
        );
        self.starting = true;
        step.to_agent.push(call);
    }

    /// Takes the next prompt waiting, once the thread can take one.
    fn next_waiting(&mut self, step: &mut Step) {
        if let Some((request, text)) = self.waiting.pop_front() {
            step.event(EventKind::Dequeued {
                id: request.clone(),
            });
            self.start_turn(step, request, &text);
        }
    }

    /// Remembers what the requests `step` answered came to.
    fn settle(&mut self, step: &Step) {
        for said in &step.out {
            if let Said::Done { id } | Said::Failed { id, .. } = said {
                self.pending.remove(id);
                if self.answered.insert(id.clone(), said.clone()).is_none() {
                    self.answered_order.push_back(id.clone());
                }
                while self.answered_order.len() > REMEMBERED {
                    if let Some(old) = self.answered_order.pop_front() {
                        self.answered.remove(&old);
                    }
                }
            }
        }
    }

    /// What `request` from a client comes to. A request sent again under an
    /// id already answered is answered the same; one still in flight, not
    /// again.
    pub fn request(&mut self, request: SessionRequest) -> Step {
        let id = match &request {
            SessionRequest::Prompt { id, .. }
            | SessionRequest::Interrupt { id }
            | SessionRequest::Answer { id, .. }
            | SessionRequest::Start { id, .. }
            | SessionRequest::Stop { id } => Some(id.clone()),
            SessionRequest::Subscribe { .. } => None,
        };
        if let Some(id) = &id {
            if let Some(said) = self.answered.get(id) {
                return Step {
                    to_agent: Vec::new(),
                    out: vec![said.clone()],
                };
            }
            if self.pending.contains(id) {
                return Step::default();
            }
        }
        let step = self.carry_out(request);
        if let Some(id) = id {
            self.pending.insert(id);
        }
        self.settle(&step);
        step
    }

    fn carry_out(&mut self, request: SessionRequest) -> Step {
        let mut step = Step::default();
        let in_flight = self.turn.is_some() || self.starting;
        match request {
            SessionRequest::Prompt { id, text, delivery } => match (&self.turn, delivery) {
                _ if !in_flight => self.start_turn(&mut step, id, &text),
                (Some(turn), Some(Delivery::Steer)) => {
                    let (thread, turn) = (self.thread.clone(), turn.clone());
                    let call = self.call(
                        Call::Steer { request: id },
                        "turn/steer",
                        json!({ "threadId": thread, "input": Self::input(&text), "expectedTurnId": turn }),
                    );
                    step.to_agent.push(call);
                }
                _ => {
                    step.event(EventKind::Queued {
                        id: id.clone(),
                        delivery: Delivery::FollowUp,
                        text: text.clone(),
                    });
                    self.waiting.push_back((id, text));
                }
            },
            SessionRequest::Interrupt { id } => match (&self.thread, &self.turn) {
                (Some(thread), Some(turn)) => {
                    let params = json!({ "threadId": thread, "turnId": turn });
                    let call = self.call(Call::Interrupt { request: id }, "turn/interrupt", params);
                    step.to_agent.push(call);
                }
                _ => step.out.push(Said::Failed {
                    id,
                    error: "no turn is in flight".into(),
                }),
            },
            SessionRequest::Answer { id, ask, reply } => match self.asks.remove(&ask) {
                Some((rpc, _kind)) => {
                    let decision = match reply {
                        Reply::Allow { always: false } => "accept",
                        Reply::Allow { always: true } => "acceptForSession",
                        _ => "decline",
                    };
                    step.to_agent
                        .push(json!({ "id": rpc, "result": { "decision": decision } }));
                    step.event(EventKind::AskClosed {
                        ask,
                        answer: Some(reply),
                    });
                    step.out.push(Said::Done { id });
                }
                None => step.out.push(Said::Failed {
                    id,
                    error: format!("no ask {ask} is open"),
                }),
            },
            SessionRequest::Start { id, .. } | SessionRequest::Stop { id } => {
                step.out.push(Said::Done { id });
            }
            SessionRequest::Subscribe { .. } => {}
        }
        step
    }

    /// What a message of the app server comes to.
    pub fn message(&mut self, message: Value) -> Step {
        let mut step = Step::default();
        let method = message["method"].as_str().map(str::to_string);
        match (method, message.get("id")) {
            (Some(method), Some(id)) => {
                self.server_request(&mut step, &method, id.clone(), &message)
            }
            (Some(method), None) => self.notification(&mut step, &method, &message),
            (None, Some(id)) => self.response(&mut step, id, &message),
            (None, None) => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message,
            }),
        }
        self.settle(&step);
        step
    }

    fn response(&mut self, step: &mut Step, id: &Value, message: &Value) {
        let Some(call) = id.as_str().and_then(|id| self.calls.remove(id)) else {
            return;
        };
        let error = message.get("error").map(|error| {
            error["message"]
                .as_str()
                .unwrap_or("the app server refused")
                .to_string()
        });
        let result = &message["result"];
        match call {
            Call::Initialize => {
                step.to_agent.push(json!({ "method": "initialized" }));
                let mut params = json!({ "cwd": self.dir });
                if let Some(model) = &self.model {
                    params["model"] = json!(model);
                }
                let call = self.call(Call::ThreadStart, "thread/start", params);
                step.to_agent.push(call);
            }
            Call::ThreadStart => {
                if let Some(error) = error {
                    let error = format!("the thread did not start: {error}");
                    step.event(EventKind::TurnFailed {
                        turn: String::new(),
                        error: error.clone(),
                    });
                    for (request, _) in self.waiting.drain(..) {
                        step.out.push(Said::Failed {
                            id: request,
                            error: error.clone(),
                        });
                    }
                    self.broken = Some(error);
                    return;
                }
                self.thread = result["thread"]["id"].as_str().map(str::to_string);
                step.event(EventKind::Meta {
                    model: result["model"].as_str().map(str::to_string),
                    permission_mode: result["approvalPolicy"].as_str().map(str::to_string),
                    commands: None,
                });
                if let Some((request, text)) = self.waiting.pop_front() {
                    self.start_turn(step, request, &text);
                }
            }
            Call::Turn { request } => match error {
                None => step.out.push(Said::Done { id: request }),
                Some(error) => {
                    self.starting = false;
                    step.out.push(Said::Failed { id: request, error });
                    self.next_waiting(step);
                }
            },
            Call::Steer { request } | Call::Interrupt { request } => {
                step.out.push(match error {
                    None => Said::Done { id: request },
                    Some(error) => Said::Failed { id: request, error },
                });
            }
        }
    }

    fn server_request(&mut self, step: &mut Step, method: &str, id: Value, message: &Value) {
        let params = &message["params"];
        let question = match method {
            "item/commandExecution/requestApproval" | "execCommandApproval" => {
                Question::Permission {
                    tool: "command".into(),
                    summary: params["command"]
                        .as_str()
                        .or(params["reason"].as_str())
                        .unwrap_or("run a command")
                        .into(),
                }
            }
            "item/fileChange/requestApproval" | "applyPatchApproval" => Question::Permission {
                tool: "file_change".into(),
                summary: params["reason"].as_str().unwrap_or("change files").into(),
            },
            _ => {
                // What Adroit cannot answer is declined, so the turn goes on.
                step.to_agent.push(json!({
                    "id": id,
                    "error": { "code": -32601, "message": "adroit does not answer this request" },
                }));
                step.event(EventKind::Other {
                    agent: AGENT.into(),
                    raw: message.clone(),
                });
                return;
            }
        };
        let ask = ask_id(&id);
        self.asks.insert(ask.clone(), (id, method.into()));
        step.event(EventKind::Asked { ask, question });
    }

    fn notification(&mut self, step: &mut Step, method: &str, message: &Value) {
        let params = &message["params"];
        let item = &params["item"];
        let item_id = || item["id"].as_str().unwrap_or_default().to_string();
        match method {
            "turn/started" => {
                let turn = params["turn"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.turn = Some(turn.clone());
                self.starting = false;
                self.usage = None;
                step.event(EventKind::TurnStarted { turn });
            }
            "turn/completed" => {
                let turn = &params["turn"];
                let id = turn["id"].as_str().unwrap_or_default().to_string();
                self.turn = None;
                step.event(match turn["status"].as_str() {
                    Some("interrupted") => EventKind::TurnInterrupted { turn: id },
                    Some("failed") => EventKind::TurnFailed {
                        turn: id,
                        error: turn["error"]["message"]
                            .as_str()
                            .unwrap_or("the turn failed")
                            .into(),
                    },
                    _ => EventKind::TurnEnded {
                        turn: id,
                        usage: self.usage.take(),
                    },
                });
                self.next_waiting(step);
            }
            "thread/tokenUsage/updated" => {
                let usage = &params["tokenUsage"];
                let last = &usage["last"];
                let count = |value: &Value| value.as_u64().unwrap_or(0);
                self.usage = Some(Usage {
                    input_tokens: count(&last["inputTokens"]),
                    output_tokens: count(&last["outputTokens"]),
                    cache_read_tokens: count(&last["cachedInputTokens"]),
                    cache_write_tokens: count(&last["cacheWriteInputTokens"]),
                    cost_usd: None,
                    context_tokens: usage["total"]["totalTokens"].as_u64(),
                    context_limit: usage["modelContextWindow"].as_u64(),
                });
            }
            "item/started" => match item["type"].as_str() {
                Some("agentMessage") | Some("reasoning") => step.event(EventKind::MessageStarted {
                    message: item_id(),
                    role: Role::Assistant,
                }),
                Some("userMessage") => {
                    let message = item_id();
                    step.event(EventKind::MessageStarted {
                        message: message.clone(),
                        role: Role::User,
                    });
                    for part in item["content"].as_array().into_iter().flatten() {
                        if let Some(text) = part["text"].as_str() {
                            step.event(EventKind::MessageDelta {
                                message: message.clone(),
                                content: Content::Text { text: text.into() },
                            });
                        }
                    }
                }
                Some("commandExecution") => step.event(EventKind::ToolCalled {
                    tool: item_id(),
                    parent: None,
                    name: "command".into(),
                    input: json!({ "command": item["command"], "cwd": item["cwd"] }),
                }),
                Some("fileChange") => step.event(EventKind::ToolCalled {
                    tool: item_id(),
                    parent: None,
                    name: "file_change".into(),
                    input: json!({ "changes": item["changes"] }),
                }),
                Some("mcpToolCall") => step.event(EventKind::ToolCalled {
                    tool: item_id(),
                    parent: None,
                    name: format!(
                        "{}/{}",
                        item["server"].as_str().unwrap_or_default(),
                        item["tool"].as_str().unwrap_or_default()
                    ),
                    input: item["arguments"].clone(),
                }),
                _ => step.event(EventKind::Other {
                    agent: AGENT.into(),
                    raw: message.clone(),
                }),
            },
            "item/agentMessage/delta" => step.event(EventKind::MessageDelta {
                message: params["itemId"].as_str().unwrap_or_default().into(),
                content: Content::Text {
                    text: params["delta"].as_str().unwrap_or_default().into(),
                },
            }),
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                step.event(EventKind::MessageDelta {
                    message: params["itemId"].as_str().unwrap_or_default().into(),
                    content: Content::Thinking {
                        text: params["delta"].as_str().unwrap_or_default().into(),
                    },
                })
            }
            "item/completed" => match item["type"].as_str() {
                Some("agentMessage") | Some("reasoning") | Some("userMessage") => {
                    step.event(EventKind::MessageEnded { message: item_id() })
                }
                Some("commandExecution") => step.event(EventKind::ToolFinished {
                    tool: item_id(),
                    output: item["aggregatedOutput"].as_str().unwrap_or_default().into(),
                    failed: item["status"] != "completed"
                        || item["exitCode"].as_i64().is_some_and(|code| code != 0),
                    diffs: Vec::new(),
                }),
                Some("fileChange") => step.event(EventKind::ToolFinished {
                    tool: item_id(),
                    output: String::new(),
                    failed: item["status"] != "completed",
                    diffs: item["changes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|change| FileDiff {
                            path: change["path"].as_str().unwrap_or_default().into(),
                            patch: change["diff"].as_str().unwrap_or_default().into(),
                            created: change["kind"]["type"] == "add",
                            deleted: change["kind"]["type"] == "delete",
                        })
                        .collect(),
                }),
                Some("mcpToolCall") => step.event(EventKind::ToolFinished {
                    tool: item_id(),
                    output: match (&item["result"], &item["error"]) {
                        (_, Value::Object(error)) => error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        (result, _) => result["content"].to_string(),
                    },
                    failed: item["error"].is_object(),
                    diffs: Vec::new(),
                }),
                _ => {}
            },
            "turn/plan/updated" => step.event(EventKind::Plan {
                source: PlanSource::Agent,
                items: params["plan"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|entry| PlanItem {
                        title: entry["step"].as_str().unwrap_or_default().into(),
                        status: match entry["status"].as_str() {
                            Some("completed") => PlanStatus::Completed,
                            Some("inProgress") => PlanStatus::InProgress,
                            _ => PlanStatus::Pending,
                        },
                    })
                    .collect(),
            }),
            "serverRequest/resolved" => {
                let ask = ask_id(&params["requestId"]);
                if self.asks.remove(&ask).is_some() {
                    step.event(EventKind::AskClosed { ask, answer: None });
                }
            }
            _ => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message.clone(),
            }),
        }
    }
}

/// An ask's id, from the JSON-RPC id of the request it answers.
fn ask_id(id: &Value) -> String {
    match id {
        Value::String(id) => id.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
