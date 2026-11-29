//! The server's files, as clients reach them on the link's `file` stream:
//! stat, read, a write that names the version it was read at, watching, and
//! search as rg finds lines.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use adroit_link::{Stream, StreamSender};
use adroit_protocol::{
    FileKind, FileReply, FileRequest, FileStat, FileVersion, SearchMatch, may_write,
};
use base64::Engine as _;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The longest file read or written whole: in base64, with the rest of its
/// reply, it fits one stream message.
pub const MAX_FILE: u64 = 8 << 20;

/// How often watched paths are looked at.
const WATCH_EVERY: Duration = Duration::from_millis(500);

/// Writes go one at a time, so that two clients writing one file both see
/// the version the other left.
static WRITING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Answers `stream` until the client ends it.
pub async fn serve(stream: Stream) {
    let (sender, mut receiver) = stream.split();
    let watched: Arc<Mutex<HashMap<PathBuf, Option<FileVersion>>>> = Arc::default();
    let watcher = tokio::spawn(watch(watched.clone(), sender.clone()));
    while let Ok(Some(message)) = receiver.recv().await {
        let reply = match serde_json::from_slice::<FileRequest>(&message) {
            Ok(request) => answer(request, &watched).await,
            Err(error) => FileReply::Failed {
                id: String::new(),
                error: error.to_string(),
            },
        };
        if send(&sender, &reply).await.is_err() {
            break;
        }
    }
    watcher.abort();
}

async fn answer(
    request: FileRequest,
    watched: &Mutex<HashMap<PathBuf, Option<FileVersion>>>,
) -> FileReply {
    let failed = |id: String, error: String| FileReply::Failed { id, error };
    match request {
        FileRequest::Stat { id, path } => match absolute(&path) {
            Ok(path) => match std::fs::symlink_metadata(&path) {
                Ok(metadata) => FileReply::Stat {
                    id,
                    stat: Some(FileStat {
                        kind: if metadata.file_type().is_symlink() {
                            FileKind::Symlink
                        } else if metadata.is_dir() {
                            FileKind::Directory
                        } else {
                            FileKind::File
                        },
                        size: metadata.len(),
                        modified: modified(&metadata),
                    }),
                },
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    FileReply::Stat { id, stat: None }
                }
                Err(error) => failed(id, error.to_string()),
            },
            Err(error) => failed(id, error),
        },
        FileRequest::Read { id, path } => match absolute(&path).and_then(|path| read(&path)) {
            Ok(Some((bytes, version))) => FileReply::Read {
                id,
                contents: B64.encode(bytes),
                version,
            },
            Ok(None) => failed(id, format!("no file {path}")),
            Err(error) => failed(id, error),
        },
        FileRequest::Write {
            id,
            path,
            contents,
            expected,
        } => {
            let Ok(bytes) = B64.decode(contents) else {
                return failed(id, "the contents are not base64".into());
            };
            if bytes.len() as u64 > MAX_FILE {
                return failed(id, "the file is too long to write whole".into());
            }
            let path = match absolute(&path) {
                Ok(path) => path,
                Err(error) => return failed(id, error),
            };
            let _turn = WRITING.lock().await;
            let current = match read(&path) {
                Ok(current) => current.map(|(_, version)| version),
                Err(error) => return failed(id, error),
            };
            if !may_write(current.as_ref(), expected.as_ref()) {
                return FileReply::Conflict { id, current };
            }
            match replace(&path, &bytes) {
                Ok(version) => {
                    if let Some(seen) = watched.lock().unwrap().get_mut(&path) {
                        // The client that wrote is not told of its own write.
                        *seen = Some(version.clone());
                    }
                    FileReply::Written { id, version }
                }
                Err(error) => failed(id, error.to_string()),
            }
        }
        FileRequest::Watch { id, paths } => {
            let mut watching = Vec::new();
            for path in &paths {
                match absolute(path) {
                    Ok(path) => {
                        let version = read(&path).ok().flatten().map(|(_, version)| version);
                        watching.push((path, version));
                    }
                    Err(error) => return failed(id, error),
                }
            }
            watched.lock().unwrap().extend(watching);
            FileReply::Done { id }
        }
        FileRequest::Unwatch { id, paths } => {
            let mut watched = watched.lock().unwrap();
            for path in paths {
                watched.remove(Path::new(&path));
            }
            FileReply::Done { id }
        }
        FileRequest::Search {
            id,
            root,
            pattern,
            glob,
            limit,
        } => match absolute(&root) {
            Ok(root) => match search(&root, &pattern, glob.as_deref(), limit).await {
                Ok((matches, truncated)) => FileReply::Matches {
                    id,
                    matches,
                    truncated,
                },
                Err(error) => failed(id, error),
            },
            Err(error) => failed(id, error),
        },
    }
}

fn absolute(path: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err(format!("{} is not an absolute path", path.display()))
    }
}

fn modified(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

/// The file at `path` and its version; none where there is no file.
fn read(path: &Path) -> Result<Option<(Vec<u8>, FileVersion)>, String> {
    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.to_string()),
    };
    if metadata.is_dir() {
        return Err(format!("{} is a folder", path.display()));
    }
    if metadata.len() > MAX_FILE {
        return Err(format!("{} is too long to read whole", path.display()));
    }
    let bytes = std::fs::read(path).map_err(|error| error.to_string())?;
    let version = FileVersion::of(&bytes, modified(&metadata));
    Ok(Some((bytes, version)))
}

/// Writes `bytes` to `path` whole, keeping its mode, and says its version.
fn replace(path: &Path, bytes: &[u8]) -> std::io::Result<FileVersion> {
    let dir = path.parent().unwrap_or(Path::new("/"));
    let mut staged = tempfile::Builder::new()
        .prefix(".adroit-write.")
        .tempfile_in(dir)?;
    std::io::Write::write_all(&mut staged, bytes)?;
    staged.as_file().sync_all()?;
    if let Ok(metadata) = std::fs::metadata(path) {
        staged.as_file().set_permissions(metadata.permissions())?;
    }
    staged.persist(path).map_err(|error| error.error)?;
    let metadata = std::fs::metadata(path)?;
    Ok(FileVersion::of(bytes, modified(&metadata)))
}

/// Tells `sender` whenever a watched path's contents change or it goes.
async fn watch(watched: Arc<Mutex<HashMap<PathBuf, Option<FileVersion>>>>, sender: StreamSender) {
    loop {
        tokio::time::sleep(WATCH_EVERY).await;
        let paths: Vec<PathBuf> = watched.lock().unwrap().keys().cloned().collect();
        for path in paths {
            let now = read(&path).ok().flatten().map(|(_, version)| version);
            let changed = {
                let mut watched = watched.lock().unwrap();
                match watched.get_mut(&path) {
                    Some(seen)
                        if seen.as_ref().map(|v| &v.sha256) != now.as_ref().map(|v| &v.sha256) =>
                    {
                        *seen = now.clone();
                        true
                    }
                    _ => false,
                }
            };
            if changed {
                let reply = FileReply::Changed {
                    path: path.to_string_lossy().into_owned(),
                    version: now,
                };
                if send(&sender, &reply).await.is_err() {
                    return;
                }
            }
        }
    }
}

/// The lines under `root` that match `pattern`, as rg finds them, and
/// whether more matched than `limit`.
async fn search(
    root: &Path,
    pattern: &str,
    glob: Option<&str>,
    limit: usize,
) -> Result<(Vec<SearchMatch>, bool), String> {
    let mut command = tokio::process::Command::new("rg");
    command
        // The path ends at a NUL, so a path holding `:` reads back whole.
        .args([
            "--line-number",
            "--no-heading",
            "--color",
            "never",
            "--with-filename",
            "--null",
        ])
        .arg("--max-columns")
        .arg("500");
    if let Some(glob) = glob {
        command.arg("--glob").arg(glob);
    }
    command.arg("-e").arg(pattern).arg("--").arg(root);
    let output = command
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|error| format!("cannot run rg: {error}"))?;
    if !output.status.success() && output.status.code() != Some(1) {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    let mut matches = Vec::new();
    let mut truncated = false;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let Some((path, rest)) = line.split_once('\0') else {
            continue;
        };
        let Some((number, text)) = rest.split_once(':') else {
            continue;
        };
        let Ok(number) = number.parse() else {
            continue;
        };
        if matches.len() == limit {
            truncated = true;
            break;
        }
        matches.push(SearchMatch {
            path: path.into(),
            line: number,
            text: text.into(),
        });
    }
    Ok((matches, truncated))
}

async fn send(sender: &StreamSender, reply: &FileReply) -> Result<(), adroit_link::Error> {
    sender
        .send(serde_json::to_vec(reply).expect("a reply serializes"))
        .await
}

#[cfg(test)]
mod tests;
