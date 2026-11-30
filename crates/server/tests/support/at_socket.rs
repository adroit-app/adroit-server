//! The asking side of the work host's conversation, reached at its socket
//! by path, as the tests reach the hosts they start.
// Each test binary uses part of it.
#![allow(dead_code)]

use std::path::Path;

use adroit_protocol::conversation;

pub struct Connection;

impl Connection {
    pub async fn open(socket: &Path) -> std::io::Result<conversation::Connection> {
        conversation::Connection::open(adroit_sys::local::connect(socket).await?).await
    }

    pub async fn open_in(
        socket: &Path,
        environment: Option<&str>,
    ) -> std::io::Result<conversation::Connection> {
        conversation::Connection::open_in(adroit_sys::local::connect(socket).await?, environment)
            .await
    }

    pub async fn open_unscoped(socket: &Path) -> std::io::Result<conversation::Connection> {
        conversation::Connection::open_unscoped(adroit_sys::local::connect(socket).await?).await
    }
}

pub async fn environments(
    socket: &Path,
) -> std::io::Result<Vec<adroit_protocol::ServedEnvironment>> {
    conversation::environments(adroit_sys::local::connect(socket).await?).await
}

pub async fn forget_environment(socket: &Path, id: &str) -> std::io::Result<()> {
    conversation::forget_environment(adroit_sys::local::connect(socket).await?, id).await
}
