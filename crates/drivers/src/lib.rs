//! The agents' drivers. A driver runs as a child of the keeper: it reads a
//! session's requests from stdin, one JSON object per line, drives its agent
//! through the agent's own protocol, and writes what happens to stdout as
//! [`DriverOutput`] lines. The server numbers the events and keeps them as the
//! session's log.

pub mod codex;
mod output;
pub mod run;

pub use output::*;
