//! `adroit-server keeper <socket>`: the keeper, serving at `socket` until it
//! is asked to shut down, with its children's stderr beside it in `logs/`.
//! One keeper runs per socket: a second finds the lock beside the socket held
//! and leaves the first serving.

pub fn run(args: &[String]) -> i32 {
    let [socket] = args else {
        eprintln!("usage: adroit-server keeper <socket>");
        return 2;
    };
    let socket = std::path::PathBuf::from(socket);
    let dir = socket
        .parent()
        .map(std::path::Path::to_path_buf)
        .unwrap_or_default();
    if let Err(error) = adroit_host::keeping::private_dir(&dir) {
        eprintln!("adroit-server: {error}");
        return 1;
    }
    // Held for as long as this process runs.
    let _lock = match lock(&dir.join("keeper.lock")) {
        Ok(Some(lock)) => lock,
        Ok(None) => return 0,
        Err(error) => {
            eprintln!("adroit-server: {error}");
            return 1;
        }
    };
    let runtime = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("adroit-server: {error}");
            return 1;
        }
    };
    let served = runtime.block_on(async {
        // With the lock held, a socket left here is a keeper's that ended.
        let _ = std::fs::remove_file(&socket);
        let listener = tokio::net::UnixListener::bind(&socket)?;
        adroit_keeper::Keeper::new(Some(dir.join("logs")))
            .serve(listener)
            .await
    });
    match served {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("adroit-server: {error}");
            1
        }
    }
}

/// The lock at `path`, or `None` when another process holds it.
fn lock(path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    // SAFETY: flock takes the descriptor of a file this function opened.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(Some(file));
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
        Ok(None)
    } else {
        Err(error)
    }
}
