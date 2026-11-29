use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The longest request line the keeper reads.
pub const MAX_REQUEST: usize = 4 << 20;

/// What a client asks of the keeper.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// Starts `program` under `id`, which no other child holds.
    Spawn {
        id: String,
        program: PathBuf,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: Vec<(String, String)>,
        dir: PathBuf,
    },
    /// The child's output from `from` on, then as it comes, then its end.
    Attach {
        id: String,
        from: u64,
    },
    /// Writes `data` (base64) to the child's stdin.
    Write {
        id: String,
        data: String,
    },
    /// Closes the child's stdin.
    Close {
        id: String,
    },
    Signal {
        id: String,
        signal: Signal,
    },
    /// The children the keeper holds.
    List,
    /// Lets go of an ended child and what it wrote.
    Forget {
        id: String,
    },
    /// Ends the keeper. Its children's stdin closes with it.
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Interrupt,
    Terminate,
    Kill,
}

/// What the keeper answers a request other than attach with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum Answer {
    Done,
    Children { children: Vec<Child> },
    Failed { error: String },
}

/// A child as the keeper holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Child {
    pub id: String,
    pub pid: Option<u32>,
    /// The offset after the last byte it wrote.
    pub written: u64,
    /// Its exit code, once it ended; `None` while it runs, or when a signal
    /// ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited: Option<Exit>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    pub code: Option<i32>,
}

/// What an attached connection is sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Output {
    /// The keeper no longer holds what the child wrote before `first`.
    Dropped { first: u64 },
    /// What the child wrote, from `offset`, in base64.
    Data { offset: u64, data: String },
    /// The child ended; nothing follows.
    Exited { exit: Exit },
    /// No child is held under that id.
    Unknown,
}
