//! Claude Code, driven headless as the user installed it: `claude -p` with
//! stream-json on stdin and stdout.
//!
//! [`Claude`] is the translation alone. Besides Claude Code's own output it
//! is told the approvals its permission prompt tool asks for, as messages
//! whose `adroit` field is `approval`; what it says back to them, and an
//! interrupt, are messages whose `adroit` field names them, which the
//! driver's process delivers instead of writing them to Claude Code.

use std::collections::{HashMap, HashSet, VecDeque};

use adroit_protocol::{
    Content, Delivery, EventKind, PromptImage, Question, Reply, Role, SessionRequest, Usage,
};
use serde_json::{Value, json};

use crate::step::{Answers, Driver, Said, Step};

/// The agent's name in events that fit no common type.
pub const AGENT: &str = "claude";

/// One headless Claude Code session.
#[derive(Debug, Default)]
pub struct Claude {
    /// Claude Code's own id for the conversation, which `--resume` takes.
    pub session: Option<String>,
    turns: u64,
    turn: Option<String>,
    /// Prompts sent while a turn runs, which Claude Code takes in order
    /// after it.
    queued: VecDeque<(String, String)>,
    /// The images of each prompt queued, by its request.
    images: HashMap<String, Vec<PromptImage>>,
    message: Option<String>,
    asks: HashSet<String>,
    answers: Answers,
}

impl Claude {
    pub fn new() -> Self {
        Self::default()
    }

    /// A session going on with Claude Code's conversation `session`.
    pub fn resuming(session: Option<String>) -> Self {
        Self {
            session,
            ..Self::default()
        }
    }

    fn user_message(text: &str, images: &[PromptImage]) -> Value {
        let mut content = vec![json!({ "type": "text", "text": text })];
        content.extend(images.iter().map(|image| {
            json!({ "type": "image", "source": {
                "type": "base64", "media_type": image.mime, "data": image.data,
            } })
        }));
        json!({
            "type": "user",
            "message": { "role": "user", "content": content },
            "parent_tool_use_id": null,
        })
    }

    fn begin_turn(&mut self, step: &mut Step, text: &str, images: &[PromptImage]) {
        self.turns += 1;
        let turn = format!("turn-{}", self.turns);
        self.turn = Some(turn.clone());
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
        for image in images {
            step.event(EventKind::MessageDelta {
                message: message.clone(),
                content: Content::Image {
                    media_type: image.mime.clone(),
                    data: image.data.clone(),
                },
            });
        }
        step.event(EventKind::MessageEnded { message });
    }

    fn carry_out(&mut self, request: SessionRequest) -> Step {
        let mut step = Step::default();
        match request {
            SessionRequest::Prompt {
                id, text, images, ..
            } => {
                step.to_agent.push(Self::user_message(&text, &images));
                if self.turn.is_some() {
                    step.event(EventKind::Queued {
                        id: id.clone(),
                        delivery: Delivery::FollowUp,
                        text: text.clone(),
                    });
                    self.queued.push_back((id.clone(), text));
                    self.images.insert(id.clone(), images);
                } else {
                    self.begin_turn(&mut step, &text, &images);
                }
                step.out.push(Said::Done { id });
            }
            SessionRequest::Interrupt { id } => {
                if self.turn.is_some() {
                    step.to_agent.push(json!({ "adroit": "interrupt" }));
                    step.out.push(Said::Done { id });
                } else {
                    step.out.push(Said::Failed {
                        id,
                        error: "no turn is in flight".into(),
                    });
                }
            }
            SessionRequest::Answer { id, ask, reply } => {
                if self.asks.remove(&ask) {
                    let allow = matches!(reply, Reply::Allow { .. });
                    let message = match &reply {
                        Reply::Deny {
                            reason: Some(reason),
                        } => reason.clone(),
                        _ => "the user declined".into(),
                    };
                    step.to_agent.push(json!({
                        "adroit": "answer", "id": ask, "allow": allow, "message": message,
                    }));
                    step.event(EventKind::AskClosed {
                        ask,
                        answer: Some(reply),
                    });
                    step.out.push(Said::Done { id });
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

    /// Claude Code ended, as after an interrupt: the turn in flight was
    /// interrupted, the asks it opened are gone, and the prompts it had
    /// queued are sent again to the next Claude Code, resumed.
    fn exited(&mut self, step: &mut Step) {
        if let Some(turn) = self.turn.take() {
            step.event(EventKind::TurnInterrupted { turn });
        }
        for ask in self.asks.drain() {
            step.event(EventKind::AskClosed { ask, answer: None });
        }
        self.message = None;
        let queued: Vec<(String, String)> = self.queued.drain(..).collect();
        for (n, (id, text)) in queued.into_iter().enumerate() {
            let images = self.images.get(&id).cloned().unwrap_or_default();
            step.to_agent.push(Self::user_message(&text, &images));
            if n == 0 {
                self.images.remove(&id);
                step.event(EventKind::Dequeued { id });
                self.begin_turn(step, &text, &images);
            } else {
                self.queued.push_back((id, text));
            }
        }
    }

    fn approval(&mut self, step: &mut Step, message: &Value) {
        let Some(ask) = message["id"].as_str().map(str::to_string) else {
            return;
        };
        let tool = message["tool_name"]
            .as_str()
            .unwrap_or("a tool")
            .to_string();
        let input = &message["input"];
        let summary = input["command"]
            .as_str()
            .or(input["file_path"].as_str())
            .or(input["path"].as_str())
            .map(str::to_string)
            .unwrap_or_else(|| input.to_string());
        self.asks.insert(ask.clone());
        step.event(EventKind::Asked {
            ask,
            question: Question::Permission { tool, summary },
        });
    }

    fn output(&mut self, step: &mut Step, message: &Value) {
        match message["type"].as_str() {
            Some("system") if message["subtype"] == "init" => {
                self.session = message["session_id"].as_str().map(str::to_string);
                step.event(EventKind::Meta {
                    model: message["model"].as_str().map(str::to_string),
                    permission_mode: message["permissionMode"].as_str().map(str::to_string),
                    commands: message["slash_commands"].as_array().map(|commands| {
                        commands
                            .iter()
                            .filter_map(|command| command.as_str().map(str::to_string))
                            .collect()
                    }),
                    conversation: self.session.clone(),
                });
            }
            Some("stream_event") => self.stream(step, &message["event"]),
            Some("assistant") => {
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if block["type"] == "tool_use" {
                        step.event(EventKind::ToolCalled {
                            tool: block["id"].as_str().unwrap_or_default().into(),
                            parent: message["parent_tool_use_id"].as_str().map(str::to_string),
                            name: block["name"].as_str().unwrap_or_default().into(),
                            input: block["input"].clone(),
                        });
                    }
                }
            }
            Some("user") => {
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if block["type"] == "tool_result" {
                        step.event(EventKind::ToolFinished {
                            tool: block["tool_use_id"].as_str().unwrap_or_default().into(),
                            output: text_of(&block["content"]),
                            failed: block["is_error"] == true,
                            diffs: Vec::new(),
                        });
                    }
                }
            }
            Some("result") => {
                if let Some(session) = message["session_id"].as_str() {
                    self.session = Some(session.into());
                }
                let turn = self.turn.take().unwrap_or_default();
                step.event(if message["is_error"] == true {
                    let error = message["errors"]
                        .as_array()
                        .and_then(|errors| errors.first())
                        .and_then(Value::as_str)
                        .or(message["subtype"].as_str())
                        .unwrap_or("the turn failed")
                        .to_string();
                    EventKind::TurnFailed { turn, error }
                } else {
                    let usage = &message["usage"];
                    let count = |key: &str| usage[key].as_u64().unwrap_or(0);
                    EventKind::TurnEnded {
                        turn,
                        usage: Some(Usage {
                            input_tokens: count("input_tokens"),
                            output_tokens: count("output_tokens"),
                            cache_read_tokens: count("cache_read_input_tokens"),
                            cache_write_tokens: count("cache_creation_input_tokens"),
                            cost_usd: message["total_cost_usd"].as_f64(),
                            context_tokens: None,
                            context_limit: None,
                        }),
                    }
                });
                if let Some((id, text)) = self.queued.pop_front() {
                    let images = self.images.remove(&id).unwrap_or_default();
                    step.event(EventKind::Dequeued { id });
                    self.begin_turn(step, &text, &images);
                }
            }
            _ if notice(message) => {}
            _ => step.event(EventKind::Other {
                agent: AGENT.into(),
                raw: message.clone(),
            }),
        }
    }

    fn stream(&mut self, step: &mut Step, event: &Value) {
        match event["type"].as_str() {
            Some("message_start") => {
                let id = event["message"]["id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.message = Some(id.clone());
                step.event(EventKind::MessageStarted {
                    message: id,
                    role: Role::Assistant,
                });
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let content = match delta["type"].as_str() {
                    Some("text_delta") => Content::Text {
                        text: delta["text"].as_str().unwrap_or_default().into(),
                    },
                    Some("thinking_delta") => Content::Thinking {
                        text: delta["thinking"].as_str().unwrap_or_default().into(),
                    },
                    _ => return,
                };
                if let Some(message) = &self.message {
                    step.event(EventKind::MessageDelta {
                        message: message.clone(),
                        content,
                    });
                }
            }
            Some("message_stop") => {
                if let Some(message) = self.message.take() {
                    step.event(EventKind::MessageEnded { message });
                }
            }
            _ => {}
        }
    }
}

/// Whether `message` only tells how Claude Code stands for the moment: its
/// status, rate limits, hooks, a tool's progress and the like, which no
/// client shows in the conversation. A permission mode a status tells is
/// not taken for a meta either, as a meta tells a driver started again and
/// closes the asks open.
fn notice(message: &Value) -> bool {
    match message["type"].as_str() {
        Some("system") => matches!(
            message["subtype"].as_str(),
            Some(
                "status"
                    | "hook_started"
                    | "hook_progress"
                    | "hook_response"
                    | "files_persisted"
                    | "task_started"
                    | "task_progress"
                    | "task_notification"
            )
        ),
        Some(
            "rate_limit_event" | "tool_progress" | "auth_status" | "prompt_suggestion"
            | "tool_use_summary" | "keep_alive",
        ) => true,
        _ => false,
    }
}

/// A tool result's content as text: a string, or its text blocks joined.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|part| part["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

impl Driver for Claude {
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
        if message["adroit"] == "approval" {
            self.approval(&mut step, &message);
        } else if message["adroit"] == "exited" {
            self.exited(&mut step);
        } else {
            self.output(&mut step, &message);
        }
        self.answers.settle(&step);
        step
    }
}

#[cfg(test)]
mod tests;
