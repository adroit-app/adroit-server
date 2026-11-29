use adroit_protocol::SessionEvent;
use serde::{Deserialize, Serialize};

/// What a driver writes on stdout, one per line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "out", rename_all = "snake_case")]
pub enum DriverOutput {
    /// Something that happened in the session, numbered by the driver, which
    /// outlives the servers that read it, so the numbers never change.
    Event { event: SessionEvent },
    /// The request `id` was carried out.
    Done { id: String },
    /// The request `id` could not be.
    Failed { id: String, error: String },
}
