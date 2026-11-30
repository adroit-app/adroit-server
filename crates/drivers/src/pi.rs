//! Pi, driven through `pi --mode rpc`: JSONL commands on its stdin, its
//! session's events on its stdout.
//!
//! Pi has no approvals of its own; the dialogs its extensions open
//! (`extension_ui_request`) are the session's asks, Adroit's own extension's
//! among them.

use std::collections::HashMap;

use adroit_protocol::{Content, Delivery, EventKind, Question, Reply, Role, SessionRequest, Usage};
use serde_json::{Value, json};

use crate::step::{Answers, Driver, Said, Step};

/// The agent's name in events that fit no common type.
pub const AGENT: &str = "pi";

/// An extension's dialog, waiting for a client's answer.
#[derive(Debug)]
enum Dialog {
    Confirm,
    Select(Vec<String>),
    Input,
}

/// One session of Pi's RPC mode.
#[derive(Debug, Default)]
pub struct Pi {
    next: u64,
    /// The client's request each of Pi's commands answers, by command id.
    calls: HashMap<String, String>,
    /// Pi runs: between `agent_start` and `agent_settled`, or once a prompt
    /// that starts it was sent.
    running: bool,
    turns: u64,
    turn: Option<String>,
    messages: u64,
    message: Option<String>,
    usage: Option<Usage>,
    dialogs: HashMap<String, Dialog>,
    answers: Answers,
}

impl Pi {
    /// A session, and what to ask Pi first: its state, which names its model.
    pub fn new() -> (Self, Step) {
        let mut pi = Self::default();
        let mut step = Step::default();
        step.to_agent
            .push(json!({ "id": "adroit-state", "type": "get_state" }));
        pi.next = 0;
        (pi, step)
    }

    fn command(&mut self, request: String, mut command: Value) -> Value {
        self.next += 1;
        let id = format!("adroit-{}", self.next);
        self.calls.insert(id.clone(), request);
        command["id"] = json!(id);
        command
    }

    fn carry_out(&mut self, request: SessionRequest) -> Step {
        let mut step = Step::default();
        match request {
            SessionRequest::Prompt {
                id,
                text,
                delivery,
                images,
            } => {
                let mut command = match (self.running, delivery) {
                    (false, _) => {
                        self.running = true;
                        json!({ "type": "prompt", "message": text })
                    }
                    (true, Some(Delivery::Steer)) => json!({ "type": "steer", "message": text }),
                    (true, _) => json!({ "type": "follow_up", "message": text }),
                };
                if !images.is_empty() {
                    command["images"] = images
                        .iter()
                        .map(|image| json!({ "type": "image", "data": image.data, "mimeType": image.mime }))
                        .collect();
                }
                let command = self.command(id, command);
                step.to_agent.push(command);
            }
            SessionRequest::Interrupt { id } => {
                let command = self.command(id, json!({ "type": "abort" }));
                step.to_agent.push(command);
            }
            SessionRequest::Answer { id, ask, reply } => match self.dialogs.remove(&ask) {
                Some(dialog) => {
                    let mut response = json!({ "type": "extension_ui_response", "id": ask });
                    match (&dialog, &reply) {
                        (Dialog::Confirm, Reply::Allow { .. }) => {
                            response["confirmed"] = json!(true)
                        }
                        (Dialog::Confirm, Reply::Deny { .. }) => {
                            response["confirmed"] = json!(false)
                        }
                        (Dialog::Select(options), Reply::Chosen { indices }) => {
                            match indices.first().and_then(|index| options.get(*index)) {
                                Some(option) => response["value"] = json!(option),
                                None => response["cancelled"] = json!(true),
                            }
                        }
                        (Dialog::Input | Dialog::Select(_), Reply::Text { text }) => {
                            response["value"] = json!(text)
                        }
                        _ => response["cancelled"] = json!(true),
                    }
                    step.to_agent.push(response);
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
            | SessionRequest::Tui { id } => step.out.push(Said::Done { id }),
            SessionRequest::Subscribe { .. } => {}
        }
        step
    }

    fn response(&mut self, step: &mut Step, message: &Value) {
        let id = message["id"].as_str().unwrap_or_default();
        if id == "adroit-state" {
            let model = &message["data"]["model"];
            step.event(EventKind::Meta {
                model: model["provider"]
                    .as_str()
                    .zip(model["id"].as_str())
                    .map(|(provider, id)| format!("{provider}/{id}")),
                permission_mode: None,
                commands: None,
                conversation: message["data"]["sessionId"].as_str().map(str::to_string),
            });
            return;
        }
        let Some(request) = self.calls.remove(id) else {
            return;
        };
        if message["success"] == true {
            step.out.push(Said::Done { id: request });
            if message["data"]["disposition"] == "handled" {
                self.running = false;
            }
        } else {
            if message["command"] == "prompt" {
                self.running = false;
            }
            step.out.push(Said::Failed {
                id: request,
                error: message["error"]
                    .as_str()
                    .unwrap_or("Pi refused the command")
                    .into(),
            });
        }
    }

    fn event(&mut self, step: &mut Step, kind: &str, message: &Value) {
        match kind {
            "agent_start" => {
                self.running = true;
                self.turns += 1;
                let turn = format!("turn-{}", self.turns);
                self.turn = Some(turn.clone());
                self.usage = None;
                step.event(EventKind::TurnStarted { turn });
            }
            "agent_settled" => {
                self.running = false;
                if let Some(turn) = self.turn.take() {
                    step.event(if message["aborted"] == true {
                        EventKind::TurnInterrupted { turn }
                    } else {
                        EventKind::TurnEnded {
                            turn,
                            usage: self.usage.take(),
                        }
                    });
                }
            }
            "message_start" => {
                self.messages += 1;
                let id = format!("message-{}", self.messages);
                self.message = Some(id.clone());
                let role = match message["message"]["role"].as_str() {
                    Some("user") => Role::User,
                    _ => Role::Assistant,
                };
                step.event(EventKind::MessageStarted {
                    message: id.clone(),
                    role,
                });
                if role == Role::User {
                    for text in texts(&message["message"]["content"]) {
                        step.event(EventKind::MessageDelta {
                            message: id.clone(),
                            content: Content::Text { text },
                        });
                    }
                }
            }
            "message_update" => {
                if let Some(usage) = usage(&message["usage"]) {
                    self.usage = Some(usage);
                }
                let update = &message["assistantMessageEvent"];
                let content = match update["type"].as_str() {
                    Some("text_delta") => Content::Text {
                        text: update["delta"].as_str().unwrap_or_default().into(),
                    },
                    Some("thinking_delta") => Content::Thinking {
                        text: update["delta"].as_str().unwrap_or_default().into(),
                    },
                    Some("error") => {
                        step.event(EventKind::Other {
                            agent: AGENT.into(),
                            raw: message.clone(),
                        });
                        return;
                    }
                    _ => return,
                };
                if let Some(id) = &self.message {
                    step.event(EventKind::MessageDelta {
                        message: id.clone(),
                        content,
                    });
                }
            }
            "message_end" => {
                if let Some(id) = self.message.take() {
                    step.event(EventKind::MessageEnded { message: id });
                }
            }
            "tool_execution_start" => step.event(EventKind::ToolCalled {
                tool: message["toolCallId"].as_str().unwrap_or_default().into(),
                parent: None,
                name: message["toolName"].as_str().unwrap_or_default().into(),
                input: message["args"].clone(),
            }),
            "tool_execution_end" => step.event(EventKind::ToolFinished {
                tool: message["toolCallId"].as_str().unwrap_or_default().into(),
                output: texts(&message["result"]["content"]).join("\n"),
                failed: message["isError"] == true,
                diffs: Vec::new(),
            }),
            "extension_ui_request" => self.dialog(step, message),
            "agent_end"
            | "turn_start"
            | "turn_end"
            | "tool_execution_update"
            | "queue_update"
            | "entry_appended" => {}
            _ => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message.clone(),
            }),
        }
    }

    fn dialog(&mut self, step: &mut Step, message: &Value) {
        let Some(ask) = message["id"].as_str().map(str::to_string) else {
            return;
        };
        let title = message["title"].as_str().unwrap_or_default().to_string();
        let (dialog, question) = match message["method"].as_str() {
            Some("confirm") => (
                Dialog::Confirm,
                Question::Permission {
                    tool: title,
                    summary: message["message"].as_str().unwrap_or_default().into(),
                },
            ),
            Some("select") => {
                let options: Vec<String> = message["options"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|option| option.as_str().map(str::to_string))
                    .collect();
                (
                    Dialog::Select(options.clone()),
                    Question::Choice {
                        prompt: title,
                        options,
                        multiple: false,
                    },
                )
            }
            Some("input" | "editor") => (Dialog::Input, Question::Input { prompt: title }),
            // What tells and asks nothing is shown as it came.
            _ => {
                step.event(EventKind::Other {
                    agent: AGENT.into(),
                    raw: message.clone(),
                });
                return;
            }
        };
        self.dialogs.insert(ask.clone(), dialog);
        step.event(EventKind::Asked { ask, question });
    }
}

/// The text parts of a message's content: a string, or text blocks.
fn texts(content: &Value) -> Vec<String> {
    match content {
        Value::String(text) => vec![text.clone()],
        Value::Array(parts) => parts
            .iter()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

fn usage(usage: &Value) -> Option<Usage> {
    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
    usage.is_object().then(|| Usage {
        input_tokens: count("input"),
        output_tokens: count("output"),
        cache_read_tokens: count("cacheRead"),
        cache_write_tokens: count("cacheWrite"),
        cost_usd: usage["cost"]["total"].as_f64(),
        context_tokens: usage["totalTokens"].as_u64(),
        context_limit: None,
    })
}

impl Driver for Pi {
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
        match message["type"].as_str() {
            Some("response") => self.response(&mut step, &message),
            Some(kind) => {
                let kind = kind.to_string();
                self.event(&mut step, &kind, &message);
            }
            None => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message,
            }),
        }
        self.answers.settle(&step);
        step
    }
}

#[cfg(test)]
mod tests;
