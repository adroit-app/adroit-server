//! The agents' drivers. A driver runs as a child of the keeper: it reads a
//! session's requests from stdin, one JSON object per line, drives its agent
//! through the agent's own protocol, and writes what happens to stdout as
//! [`DriverOutput`] lines, numbering the events itself, since it outlives the
//! servers that read it. The server keeps them as the session's log.

pub mod approvals;
pub mod claude;
pub mod codex;
mod http;
pub mod opencode;
mod output;
pub mod pi;
pub mod run;
mod step;

pub use output::*;
pub use step::*;
