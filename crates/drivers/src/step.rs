//! What every driver's translation says, and what all of them share.

use std::collections::{HashMap, HashSet, VecDeque};

use adroit_protocol::{EventKind, SessionRequest};
use serde_json::Value;

/// What one step of a driver says, before the driver numbers its events.
#[derive(Clone, Debug, PartialEq)]
pub enum Said {
    Event(EventKind),
    Done { id: String },
    Failed { id: String, error: String },
}

/// What one step says to do.
#[derive(Debug, Default, PartialEq)]
pub struct Step {
    /// The messages to send the agent, in order.
    pub to_agent: Vec<Value>,
    /// What the driver writes out.
    pub out: Vec<Said>,
}

impl Step {
    pub(crate) fn event(&mut self, event: EventKind) {
        self.out.push(Said::Event(event));
    }
}

/// An agent's protocol, translated: told each request and each message of the
/// agent, it says what to send the agent and what the session's events are.
pub trait Driver {
    fn request(&mut self, request: SessionRequest) -> Step;
    fn message(&mut self, message: Value) -> Step;
}

/// How many answered requests a driver remembers.
const REMEMBERED: usize = 1024;

/// The requests a driver answered, so that a request sent again under its id
/// is answered the same and carried out once.
#[derive(Debug, Default)]
pub struct Answers {
    answered: HashMap<String, Said>,
    order: VecDeque<String>,
    pending: HashSet<String>,
}

impl Answers {
    /// The id `request` is sent under, when it has one.
    pub fn id(request: &SessionRequest) -> Option<String> {
        match request {
            SessionRequest::Prompt { id, .. }
            | SessionRequest::Interrupt { id }
            | SessionRequest::Answer { id, .. }
            | SessionRequest::Start { id, .. }
            | SessionRequest::Rename { id, .. }
            | SessionRequest::Forget { id }
            | SessionRequest::Stop { id }
            | SessionRequest::Tui { id } => Some(id.clone()),
            SessionRequest::Subscribe { .. } => None,
        }
    }

    /// What a request sent again under `id` comes to: its answer, nothing
    /// while it is in flight, or `None` for one not seen before.
    pub fn again(&self, id: &str) -> Option<Step> {
        if let Some(said) = self.answered.get(id) {
            return Some(Step {
                to_agent: Vec::new(),
                out: vec![said.clone()],
            });
        }
        self.pending.contains(id).then(Step::default)
    }

    pub fn sent(&mut self, id: String) {
        self.pending.insert(id);
    }

    /// Remembers what the requests `step` answered came to.
    pub fn settle(&mut self, step: &Step) {
        for said in &step.out {
            if let Said::Done { id } | Said::Failed { id, .. } = said {
                self.pending.remove(id);
                if self.answered.insert(id.clone(), said.clone()).is_none() {
                    self.order.push_back(id.clone());
                }
                while self.order.len() > REMEMBERED {
                    if let Some(old) = self.order.pop_front() {
                        self.answered.remove(&old);
                    }
                }
            }
        }
    }
}
