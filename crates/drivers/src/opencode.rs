//! OpenCode, driven through `opencode serve`: HTTP requests to its server
//! and the server-sent events of `/event`.
//!
//! [`OpenCode`] is the translation alone. It says what to send as messages
//! with an `http` field — the method, path and body of a request, and the
//! call it answers — and is told each answer as a message whose `adroit`
//! field is `response`, beside the server's events.

use std::collections::{HashMap, HashSet, VecDeque};

use adroit_protocol::{
    Content, EventKind, PromptImage, Question, Reply, Role, SessionRequest, Usage,
};
use serde_json::{Value, json};

use crate::step::{Answers, Driver, Said, Step};

/// The agent's name in events that fit no common type.
pub const AGENT: &str = "opencode";

#[derive(Debug)]
enum Call {
    CreateSession,
    Prompt { request: String },
    Abort { request: String },
    Reply { request: String },
}

/// What a part of a message is, as its first update says.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Reasoning,
    Tool,
}

/// One session of an OpenCode server.
#[derive(Debug, Default)]
pub struct OpenCode {
    model: Option<Value>,
    session: Option<String>,
    next: u64,
    calls: HashMap<String, Call>,
    turns: u64,
    turn: Option<String>,
    /// Prompts asked before the session was made, or while a turn runs.
    waiting: VecDeque<(String, String)>,
    /// The images of each prompt not yet sent, by its request.
    images: HashMap<String, Vec<PromptImage>>,
    /// The assistant messages told started, and those told ended.
    messages: HashSet<String>,
    ended: HashSet<String>,
    parts: HashMap<String, Kind>,
    tools: HashSet<String>,
    usage: Option<Usage>,
    asks: HashSet<String>,
    answers: Answers,
}

impl OpenCode {
    /// A session, with `model` as `provider/model` when one is named, and the
    /// request that makes it on the server.
    pub fn new(model: Option<&str>) -> (Self, Step) {
        Self::resuming(model, None)
    }

    /// A session going on with OpenCode's session `resume` when one is
    /// named, else in one made for it.
    pub fn resuming(model: Option<&str>, resume: Option<String>) -> (Self, Step) {
        let mut opencode = Self {
            model: model
                .and_then(|model| model.split_once('/'))
                .map(|(provider, model)| json!({ "providerID": provider, "modelID": model })),
            ..Self::default()
        };
        let mut step = Step::default();
        match resume {
            Some(session) => {
                step.event(Self::meta(&session));
                opencode.session = Some(session);
            }
            None => {
                let call = opencode.call(
                    Call::CreateSession,
                    "POST",
                    "/session".into(),
                    Some(json!({})),
                );
                step.to_agent.push(call);
            }
        }
        (opencode, step)
    }

    fn meta(session: &str) -> EventKind {
        EventKind::Meta {
            model: None,
            permission_mode: None,
            commands: None,
            conversation: Some(session.into()),
        }
    }

    fn call(&mut self, call: Call, method: &str, path: String, body: Option<Value>) -> Value {
        self.next += 1;
        let id = format!("adroit-{}", self.next);
        self.calls.insert(id.clone(), call);
        json!({ "http": { "call": id, "method": method, "path": path, "body": body } })
    }

    fn prompt(&mut self, step: &mut Step, request: String, text: &str) {
        let Some(session) = self.session.clone() else {
            self.waiting.push_back((request, text.into()));
            return;
        };
        self.turns += 1;
        let turn = format!("turn-{}", self.turns);
        self.turn = Some(turn.clone());
        self.usage = None;
        step.event(EventKind::TurnStarted { turn });
        let message = format!("prompt-{}", self.turns);
        step.event(EventKind::MessageStarted {
            message: message.clone(),
            role: Role::User,
        });
        step.event(EventKind::MessageDelta {
            message: message.clone(),
            content: Content::Text { text: text.into() },
        });
        step.event(EventKind::MessageEnded { message });
        let mut parts = vec![json!({ "type": "text", "text": text })];
        parts.extend(
            self.images
                .remove(&request)
                .unwrap_or_default()
                .iter()
                .map(|image| {
                    json!({
                        "type": "file",
                        "mime": image.mime,
                        "url": format!("data:{};base64,{}", image.mime, image.data),
                    })
                }),
        );
        let mut body = json!({ "parts": parts });
        if let Some(model) = &self.model {
            body["model"] = model.clone();
        }
        let call = self.call(
            Call::Prompt { request },
            "POST",
            format!("/session/{session}/prompt_async"),
            Some(body),
        );
        step.to_agent.push(call);
    }

    fn next_waiting(&mut self, step: &mut Step) {
        if let Some((request, text)) = self.waiting.pop_front() {
            step.event(EventKind::Dequeued {
                id: request.clone(),
            });
            self.prompt(step, request, &text);
        }
    }

    fn carry_out(&mut self, request: SessionRequest) -> Step {
        let mut step = Step::default();
        match request {
            SessionRequest::Prompt {
                id, text, images, ..
            } => {
                if !images.is_empty() {
                    self.images.insert(id.clone(), images);
                }
                if self.turn.is_some() {
                    step.event(EventKind::Queued {
                        id: id.clone(),
                        delivery: adroit_protocol::Delivery::FollowUp,
                        text: text.clone(),
                    });
                    self.waiting.push_back((id, text));
                } else {
                    self.prompt(&mut step, id, &text);
                }
            }
            SessionRequest::Interrupt { id } => match (&self.session, &self.turn) {
                (Some(session), Some(_)) => {
                    let path = format!("/session/{session}/abort");
                    let call = self.call(Call::Abort { request: id }, "POST", path, None);
                    step.to_agent.push(call);
                }
                _ => step.out.push(Said::Failed {
                    id,
                    error: "no turn is in flight".into(),
                }),
            },
            SessionRequest::Answer { id, ask, reply } => {
                if self.asks.remove(&ask) {
                    let answer = match &reply {
                        Reply::Allow { always: false } => "once",
                        Reply::Allow { always: true } => "always",
                        _ => "reject",
                    };
                    let mut body = json!({ "reply": answer });
                    if let Reply::Deny {
                        reason: Some(reason),
                    } = &reply
                    {
                        body["message"] = json!(reason);
                    }
                    let path = format!("/permission/{ask}/reply");
                    let call = self.call(Call::Reply { request: id }, "POST", path, Some(body));
                    step.to_agent.push(call);
                    step.event(EventKind::AskClosed {
                        ask,
                        answer: Some(reply),
                    });
                } else {
                    step.out.push(Said::Failed {
                        id,
                        error: format!("no ask {ask} is open"),
                    });
                }
            }
            SessionRequest::Start { id, .. }
            | SessionRequest::Rename { id, .. }
            | SessionRequest::Forget { id }
            | SessionRequest::Stop { id }
            | SessionRequest::Tui { id } => step.out.push(Said::Done { id }),
            SessionRequest::Subscribe { .. } => {}
        }
        step
    }

    fn response(&mut self, step: &mut Step, message: &Value) {
        let Some(call) = message["call"]
            .as_str()
            .and_then(|call| self.calls.remove(call))
        else {
            return;
        };
        let ok = message["status"]
            .as_u64()
            .is_some_and(|status| (200..300).contains(&status));
        let error = || {
            let body = &message["body"];
            body["data"]["message"]
                .as_str()
                .or(body["message"].as_str())
                .or(body.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("OpenCode answered {}", message["status"]))
        };
        match call {
            Call::CreateSession => {
                if ok && let Some(session) = message["body"]["id"].as_str() {
                    step.event(Self::meta(session));
                    self.session = Some(session.into());
                    if let Some((request, text)) = self.waiting.pop_front() {
                        self.prompt(step, request, &text);
                    }
                } else {
                    let error = format!("the session did not start: {}", error());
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
                }
            }
            Call::Prompt { request } => {
                if ok {
                    step.out.push(Said::Done { id: request });
                } else {
                    if let Some(turn) = self.turn.take() {
                        step.event(EventKind::TurnFailed {
                            turn,
                            error: error(),
                        });
                    }
                    step.out.push(Said::Failed {
                        id: request,
                        error: error(),
                    });
                    self.next_waiting(step);
                }
            }
            Call::Abort { request } | Call::Reply { request } => step.out.push(if ok {
                Said::Done { id: request }
            } else {
                Said::Failed {
                    id: request,
                    error: error(),
                }
            }),
        }
    }

    fn event(&mut self, step: &mut Step, message: &Value) {
        let properties = &message["properties"];
        let session = properties["sessionID"]
            .as_str()
            .or(properties["part"]["sessionID"].as_str())
            .or(properties["info"]["sessionID"].as_str());
        // What belongs to no session, or to another, is not this session's.
        if session.is_none() || session != self.session.as_deref() {
            return;
        }
        match message["type"].as_str() {
            Some("message.updated") => {
                let info = &properties["info"];
                if info["role"] == "assistant" {
                    let id = info["id"].as_str().unwrap_or_default().to_string();
                    if self.messages.insert(id.clone()) {
                        step.event(EventKind::MessageStarted {
                            message: id.clone(),
                            role: Role::Assistant,
                        });
                    }
                    let tokens = &info["tokens"];
                    let count = |value: &Value| value.as_u64().unwrap_or(0);
                    if tokens.is_object() {
                        self.usage = Some(Usage {
                            input_tokens: count(&tokens["input"]),
                            output_tokens: count(&tokens["output"]),
                            cache_read_tokens: count(&tokens["cache"]["read"]),
                            cache_write_tokens: count(&tokens["cache"]["write"]),
                            cost_usd: info["cost"].as_f64(),
                            context_tokens: tokens["total"].as_u64(),
                            context_limit: None,
                        });
                    }
                    if info["time"]["completed"].is_u64() && self.ended.insert(id.clone()) {
                        step.event(EventKind::MessageEnded { message: id });
                    }
                }
            }
            Some("message.part.updated") => {
                let part = &properties["part"];
                let id = part["id"].as_str().unwrap_or_default().to_string();
                let kind = match part["type"].as_str() {
                    Some("text") => Kind::Text,
                    Some("reasoning") => Kind::Reasoning,
                    Some("tool") => Kind::Tool,
                    _ => return,
                };
                self.parts.insert(id, kind);
                if kind == Kind::Tool {
                    let call = part["callID"].as_str().unwrap_or_default().to_string();
                    let state = &part["state"];
                    match state["status"].as_str() {
                        // A pending call's input is not filled in yet.
                        Some("running") => {
                            if self.tools.insert(call.clone()) {
                                step.event(EventKind::ToolCalled {
                                    tool: call,
                                    parent: None,
                                    name: part["tool"].as_str().unwrap_or_default().into(),
                                    input: state["input"].clone(),
                                });
                            }
                        }
                        Some("completed") | Some("error") => {
                            if self.tools.insert(call.clone()) {
                                step.event(EventKind::ToolCalled {
                                    tool: call.clone(),
                                    parent: None,
                                    name: part["tool"].as_str().unwrap_or_default().into(),
                                    input: state["input"].clone(),
                                });
                            }
                            let failed = state["status"] == "error";
                            step.event(EventKind::ToolFinished {
                                tool: call,
                                output: state[if failed { "error" } else { "output" }]
                                    .as_str()
                                    .unwrap_or_default()
                                    .into(),
                                failed,
                                diffs: Vec::new(),
                            });
                        }
                        _ => {}
                    }
                }
            }
            Some("message.part.delta") => {
                let kind = properties["partID"]
                    .as_str()
                    .and_then(|part| self.parts.get(part))
                    .copied()
                    .unwrap_or(Kind::Text);
                let text = properties["delta"].as_str().unwrap_or_default().to_string();
                let content = match kind {
                    Kind::Reasoning => Content::Thinking { text },
                    Kind::Text => Content::Text { text },
                    Kind::Tool => return,
                };
                step.event(EventKind::MessageDelta {
                    message: properties["messageID"].as_str().unwrap_or_default().into(),
                    content,
                });
            }
            Some("permission.asked") => {
                let ask = properties["id"].as_str().unwrap_or_default().to_string();
                let patterns: Vec<&str> = properties["patterns"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                self.asks.insert(ask.clone());
                step.event(EventKind::Asked {
                    ask,
                    question: Question::Permission {
                        tool: properties["permission"].as_str().unwrap_or_default().into(),
                        summary: patterns.join(" "),
                    },
                });
            }
            Some("permission.replied") => {
                let ask = properties["requestID"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if self.asks.remove(&ask) {
                    step.event(EventKind::AskClosed { ask, answer: None });
                }
            }
            Some("session.idle") => {
                if let Some(turn) = self.turn.take() {
                    step.event(EventKind::TurnEnded {
                        turn,
                        usage: self.usage.take(),
                    });
                }
                self.next_waiting(step);
            }
            Some("session.error") => {
                let error = &properties["error"];
                if let Some(turn) = self.turn.take() {
                    step.event(if error["name"] == "MessageAbortedError" {
                        EventKind::TurnInterrupted { turn }
                    } else {
                        EventKind::TurnFailed {
                            turn,
                            error: error["data"]["message"]
                                .as_str()
                                .unwrap_or("the turn failed")
                                .into(),
                        }
                    });
                }
            }
            Some(
                "session.status"
                | "session.created"
                | "session.updated"
                | "session.diff"
                | "message.part.removed"
                | "file.edited",
            ) => {}
            _ => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message.clone(),
            }),
        }
    }
}

impl Driver for OpenCode {
    fn request(&mut self, request: SessionRequest) -> Step {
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

    fn message(&mut self, message: Value) -> Step {
        let mut step = Step::default();
        if message["adroit"] == "response" {
            self.response(&mut step, &message);
        } else {
            self.event(&mut step, &message);
        }
        self.answers.settle(&step);
        step
    }
}

#[cfg(test)]
mod tests;
