//! Where this instance's keeper is, and starting it when none answers.

use std::path::PathBuf;

pub use adroit_sys::fs::private_dir;

/// The keeper's socket, in the instance's private state folder.
pub fn socket() -> PathBuf {
    adroit_model::paths::instance_state()
        .join("keeper")
        .join("keeper.sock")
}

/// This instance's keeper, started when none answers.
pub async fn ensure() -> std::io::Result<adroit_keeper::Client> {
    let socket = socket();
    if let Some(dir) = socket.parent() {
        private_dir(dir)?;
    }
    let client = adroit_keeper::Client::new(&socket);
    let program = crate::work_host::adroit_program();
    client
        .ensure(
            &program,
            &["keeper".into(), socket.to_string_lossy().into_owned()],
        )
        .await?;
    Ok(client)
}
