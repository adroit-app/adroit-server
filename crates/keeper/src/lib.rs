//! The keeper: a small, long-lived process that holds the children the
//! server starts — the agents' drivers — so that replacing the server ends
//! none of them.
//!
//! It spawns a child, keeps its stdin open, and keeps what it writes to
//! stdout numbered by offset from 0. A client attaches from an offset and
//! is sent what the child wrote from there on, then everything it writes
//! after; a client that comes back attaches from where it left off. The
//! keeper knows nothing of what its children are.
//!
//! The keeper speaks newline-delimited JSON on a Unix socket readable by its
//! user alone: one request per connection, and an attach turns its
//! connection into the stream of the child's output.

mod buffer;
mod client;
mod protocol;
mod server;

pub use buffer::*;
pub use client::*;
pub use protocol::*;
pub use server::*;
