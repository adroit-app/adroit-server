//! Codex, driven through `codex app-server`: JSON-RPC on its stdio, one
//! thread per session.
//!
//! [`Codex`] is the translation alone, with no process: it is told each
//! request and each message of the app server, and says what to send the app
//! server and what the session's events are.

use std::collections::{HashMap, VecDeque};

use adroit_protocol::{
    Content, Delivery, EventKind, FileDiff, PlanItem, PlanSource, PlanStatus, PromptImage,
    Question, Reply, Role, SessionRequest, Usage,
};
use serde_json::{Value, json};

use crate::step::{Answers, Driver};
pub use crate::step::{Said, Step};

/// The agent's name in events that fit no common type.
pub const AGENT: &str = "codex";

#[derive(Debug)]
enum Call {
    Initialize,
    ConfigRead,
    ThreadStart,
    Turn { request: String },
    Steer { request: String },
    Interrupt { request: String },
}

/// One session's thread on a Codex app server.
#[derive(Debug)]
pub struct Codex {
    dir: String,
    model: Option<String>,
    /// The thread a start goes on with, instead of starting one.
    resume: Option<String>,
    /// What the thread is told after the developer instructions Codex is
    /// configured with.
    instructions: Option<String>,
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
    /// The images of each prompt not yet sent, by its request.
    images: HashMap<String, Vec<PromptImage>>,
    /// A `turn/start` was sent and its turn has not been told started yet.
    starting: bool,
    /// Why the thread could not start; every prompt fails with it.
    broken: Option<String>,
    answers: Answers,
}

impl Codex {
    /// A session in `dir`, and the first message to send the app server.
    pub fn new(dir: impl Into<String>, model: Option<String>) -> (Self, Step) {
        Self::resuming(dir, model, None)
    }

    /// A session going on with the thread `resume` when one is named.
    pub fn resuming(
        dir: impl Into<String>,
        model: Option<String>,
        resume: Option<String>,
    ) -> (Self, Step) {
        let mut codex = Self {
            dir: dir.into(),
            model,
            resume,
            instructions: None,
            thread: None,
            turn: None,
            next: 0,
            calls: HashMap::new(),
            asks: HashMap::new(),
            usage: None,
            waiting: VecDeque::new(),
            images: HashMap::new(),
            starting: false,
            broken: None,
            answers: Answers::default(),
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

    /// The session, its thread told `instructions` besides the developer
    /// instructions Codex is configured with.
    pub fn instructed(mut self, instructions: Option<String>) -> Self {
        self.instructions = instructions;
        self
    }

    /// Starts or resumes the thread, told `configured`, the developer
    /// instructions Codex's configuration holds, before this session's own.
    fn start_thread(&mut self, step: &mut Step, configured: Option<&str>) {
        let mut params = json!({ "cwd": self.dir });
        if let Some(model) = &self.model {
            params["model"] = json!(model);
        }
        // Given in the request, they would stand in for the configured ones.
        if let Some(own) = &self.instructions {
            params["developerInstructions"] = json!(match configured {
                Some(configured) if !configured.trim().is_empty() =>
                    format!("{configured}\n\n{own}"),
                _ => own.clone(),
            });
        }
        let call = match self.resume.clone() {
            Some(thread) => {
                params["threadId"] = json!(thread);
                self.call(Call::ThreadStart, "thread/resume", params)
            }
            None => self.call(Call::ThreadStart, "thread/start", params),
        };
        step.to_agent.push(call);
    }

    fn call(&mut self, call: Call, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = format!("adroit-{}", self.next);
        self.calls.insert(id.clone(), call);
        json!({ "id": id, "method": method, "params": params })
    }

    fn input(text: &str, images: &[PromptImage]) -> Value {
        let mut input = vec![json!({ "type": "text", "text": text, "text_elements": [] })];
        input.extend(images.iter().map(|image| {
            json!({ "type": "image", "url": format!("data:{};base64,{}", image.mime, image.data) })
        }));
        Value::Array(input)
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
        let images = self.images.remove(&request).unwrap_or_default();
        let call = self.call(
            Call::Turn { request },
            "turn/start",
            json!({ "threadId": thread, "input": Self::input(text, &images) }),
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

    /// What `request` from a client comes to. A request sent again under an
    /// id already answered is answered the same; one still in flight, not
    /// again.
    pub fn request(&mut self, request: SessionRequest) -> Step {
        let id = Answers::id(&request);
        if let Some(again) = id.as_deref().and_then(|id| self.answers.again(id)) {
            return again;
        }
        let step = self.carry_out(request);
        if let Some(id) = id {
            self.answers.sent(id);
        }
        self.answers.settle(&step);
        step
    }

    fn carry_out(&mut self, request: SessionRequest) -> Step {
        let mut step = Step::default();
        let in_flight = self.turn.is_some() || self.starting;
        match request {
            SessionRequest::Prompt {
                id,
                text,
                delivery,
                images,
            } => {
                if !images.is_empty() {
                    self.images.insert(id.clone(), images);
                }
                match (&self.turn, delivery) {
                    _ if !in_flight => self.start_turn(&mut step, id, &text),
                    (Some(turn), Some(Delivery::Steer)) => {
                        let (thread, turn) = (self.thread.clone(), turn.clone());
                        let images = self.images.remove(&id).unwrap_or_default();
                        let call = self.call(
                        Call::Steer { request: id },
                        "turn/steer",
                        json!({ "threadId": thread, "input": Self::input(&text, &images), "expectedTurnId": turn }),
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
                }
            }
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
            SessionRequest::Start { id, .. }
            | SessionRequest::Rename { id, .. }
            | SessionRequest::Forget { id }
            | SessionRequest::Stop { id }
            | SessionRequest::Tui { id } => {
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
        self.answers.settle(&step);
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
                if self.instructions.is_some() {
                    let params = json!({ "cwd": self.dir, "includeLayers": false });
                    let call = self.call(Call::ConfigRead, "config/read", params);
                    step.to_agent.push(call);
                } else {
                    self.start_thread(step, None);
                }
            }
            Call::ConfigRead => {
                let configured = result["config"]["developer_instructions"].as_str();
                let configured = configured.map(str::to_string);
                self.start_thread(step, configured.as_deref());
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
                    conversation: self.thread.clone(),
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
            method if notice(method) => {}
            _ => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message.clone(),
            }),
        }
    }
}

/// Whether the notification `method` only tells how the app server or the
/// thread stands for the moment, or what an item or a turn told in full
/// already: limits, statuses, settings, a command's output as it comes, a
/// hook, and the like, which no client shows in the conversation. Warnings,
/// errors and what is not known yet still come out as they came.
fn notice(method: &str) -> bool {
    matches!(
        method,
        "account/rateLimits/updated"
            | "account/updated"
            | "account/login/completed"
            | "account/gatewayOAuth/changed"
            | "app/list/updated"
            | "skills/changed"
            | "project/changed"
            | "fs/changed"
            | "remoteControl/status/changed"
            | "mcpServer/startupStatus/updated"
            | "mcpServer/oauthLogin/completed"
            | "externalAgentConfig/import/progress"
            | "externalAgentConfig/import/completed"
            | "fuzzyFileSearch/sessionUpdated"
            | "fuzzyFileSearch/sessionCompleted"
            | "command/exec/outputDelta"
            | "process/outputDelta"
            | "process/exited"
            | "thread/status/changed"
            | "thread/started"
            | "thread/settings/updated"
            | "thread/name/updated"
            | "thread/queue/changed"
            | "thread/prediction/updated"
            | "thread/attachment/updated"
            | "thread/project/updated"
            | "thread/environment/connected"
            | "thread/environment/disconnected"
            | "turn/diff/updated"
            | "turn/moderationMetadata"
            | "model/safetyBuffering/updated"
            | "item/commandExecution/outputDelta"
            | "item/commandExecution/terminalInteraction"
            | "item/fileChange/outputDelta"
            | "item/fileChange/patchUpdated"
            | "item/mcpToolCall/progress"
            | "item/reasoning/summaryPartAdded"
            | "item/plan/delta"
            | "item/autoApprovalReview/started"
            | "item/autoApprovalReview/completed"
            | "hook/started"
            | "hook/completed"
            | "rawResponse/completed"
            | "rawResponseItem/completed"
    )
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

impl Driver for Codex {
    fn request(&mut self, request: SessionRequest) -> Step {
        Codex::request(self, request)
    }

    fn message(&mut self, message: Value) -> Step {
        Codex::message(self, message)
    }
}
