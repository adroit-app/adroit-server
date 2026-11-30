//! What the host carries out for a window that takes a while: ending a
//! session or a terminal, killing one of its processes, naming a session
//! anew, letting a held program go. Each is
//! carried out on its own, and the window that asked is told how it went.

use std::path::PathBuf;

use adroit_model::{Scratch, Worktree};
use adroit_protocol::{Answer, Event, Request, Told};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::watch::Watched;
use crate::work::WindowId;

/// What a window is told that asks of an agent in a terminal.
const DRIVEN: &str =
    "agents run as driven sessions: ask it of the session on its stream, session/<id>";

/// Carry out each request `jobs` brings, for as long as the host lives.
pub(crate) async fn run(watched: Watched, mut jobs: UnboundedReceiver<(WindowId, Request)>) {
    while let Some((window, job)) = jobs.recv().await {
        let watched = watched.clone();
        crate::environment::spawn(async move {
            let _ = apply(&watched, window, job).await;
        });
    }
}

pub(crate) async fn apply(watched: &Watched, window: WindowId, mut job: Request) -> Answer {
    if let Err(text) = authorize(&mut job).await {
        return Answer::Failed { text };
    }
    let uncertain_error = crate::remote::active() && matches!(&job, Request::EndTerminal { .. });
    let result = match job {
        // What a session in a terminal took, which agents no longer run in.
        Request::Stop { .. }
        | Request::Kill { .. }
        | Request::Rename { .. }
        | Request::HandBackName { .. }
        | Request::Typed { .. } => Err(DRIVEN.into()),
        Request::TakeRequests { id, from, taken_up } => {
            take_requests(watched, id, from, taken_up).await
        }
        Request::ApproveRelay { id, to } => approve_relay(watched, window, id, to).await,
        Request::DeclineRelay { id } => decline_relay(watched, window, id).await,
        Request::Release { id } => {
            crate::held::release(id).await;
            Ok(())
        }
        Request::EndTerminal { id } => end_terminal(watched, id).await,
        Request::KeepWorkspace { dir } => keep_workspace(watched, window, dir).await,
        Request::DropWorkspace { root } => drop_workspace(watched, window, root).await,
        _ => Err("unsupported mutation request".into()),
    };
    match result {
        Ok(()) => Answer::Done,
        Err(text) if uncertain_error => Answer::Unconfirmed { text },
        Err(text) => Answer::Failed { text },
    }
}

async fn authorize(job: &mut Request) -> Result<(), String> {
    let id = match job {
        Request::Release { id } | Request::EndTerminal { id } => *id,
        _ => return Ok(()),
    };
    let listed = crate::daemon::daemon()
        .sessions()
        .await
        .map_err(|e| e.to_string())?;
    let Some(actual) = listed.iter().find(|session| session.id == id) else {
        return Ok(());
    };
    if !crate::environment::owns(&actual.tags) {
        return Err("the session belongs to another working environment".into());
    }
    Ok(())
}

/// Ask each Neovim `quits` brings to quit, for as long as the host lives.
/// One that refuses, holding an unsaved change, runs on; one that quits is
/// listed no more once the sessions are next listed.
pub(crate) async fn quit(mut quits: UnboundedReceiver<u128>) {
    while let Some(id) = quits.recv().await {
        crate::environment::spawn(async move {
            // One that ended already has nothing to lose.
            let _ = crate::terminals::quit_neovim(&crate::daemon::daemon(), id).await;
        });
    }
}

/// End the terminal `id`, and list it no more.
async fn end_terminal(watched: &Watched, id: u128) -> Result<(), String> {
    let daemon = crate::daemon::daemon();
    if let Err(error) = daemon.end(id).await {
        // A terminal confirmed absent is ended already. A lost RPC answer
        // alone cannot confirm that the program stopped.
        let absent = daemon
            .sessions()
            .await
            .is_ok_and(|sessions| sessions.iter().all(|session| session.id != id));
        if !absent {
            return Err(error.to_string());
        }
    }
    watched.terminal_closed(id);
    Ok(())
}

/// Keep the workspace holding `dir` in the tree: its repository's when git
/// holds it, the scratch folder's for one below it, or else the directory.
async fn keep_workspace(watched: &Watched, window: WindowId, dir: PathBuf) -> Result<(), String> {
    if !dir.is_dir() {
        let text = format!("{} is not a directory", dir.display());
        watched.tell(window, failure(text.clone()));
        return Err(text);
    }
    let worktree = adroit_vcs::inspect(&dir).await;
    let root = match kept_root(dir, worktree, &crate::paths::scratch()) {
        Ok(root) => root,
        Err(text) => {
            watched.tell(window, failure(text.clone()));
            return Err(text);
        }
    };
    let state = crate::paths::instance_state();
    let kept =
        crate::environment::spawn_blocking(move || crate::workspaces::keep(&state, [root])).await;
    let result = kept.map_err(|e| e.to_string()).and_then(|kept| kept);
    if let Err(error) = &result {
        watched.tell(window, failure(format!("cannot add to the tree: {error}")));
    }
    watched.relist();
    result.map(|_| ())
}

/// The workspace to keep for `dir`, which git holds in `worktree`, or why
/// there is none.
fn kept_root(
    dir: PathBuf,
    worktree: Option<Worktree>,
    scratch: &Scratch,
) -> Result<PathBuf, String> {
    match worktree {
        _ if scratch.holds(&dir) => Ok(scratch.root.clone()),
        Some(worktree) => Ok(worktree.repo),
        None if scratch.temporary(&dir) => Err(format!(
            "{} is temporary: Scratch lists it while something runs there",
            dir.display()
        )),
        None => Ok(dir),
    }
}

/// Keep the workspace `root` in the tree no more.
async fn drop_workspace(watched: &Watched, window: WindowId, root: PathBuf) -> Result<(), String> {
    let state = crate::paths::instance_state();
    let forgot =
        crate::environment::spawn_blocking(move || crate::workspaces::forget(&state, &root)).await;
    let result = forgot.map_err(|e| e.to_string()).and_then(|forgot| forgot);
    if let Err(error) = &result {
        watched.tell(
            window,
            failure(format!("cannot remove from the tree: {error}")),
        );
    }
    watched.relist();
    result.map(|_| ())
}

/// Let the session `from` ask the driven session `id` for work, or no
/// longer, as the user said in its details.
async fn take_requests(
    watched: &Watched,
    id: String,
    from: adroit_model::SessionCode,
    taken_up: bool,
) -> Result<(), String> {
    let to = id
        .parse::<adroit_model::SessionId>()
        .map_err(|_| "no driven session has that id".to_string())?;
    crate::delegation::app::with_store(&crate::delegation::app::root(), move |store| {
        store.let_ask(&from, to, taken_up)
    })
    .await
    .map_err(|e| e.to_string())?;
    watched.host().ask_again();
    Ok(())
}

/// Pass the words proposed as `id` on to the sessions `to`, as the user
/// approved, telling the window which of them were not reached.
async fn approve_relay(
    watched: &Watched,
    window: WindowId,
    id: adroit_model::MessageId,
    to: Vec<adroit_model::SessionCode>,
) -> Result<(), String> {
    let passed =
        crate::delegation::app::with_store(&crate::delegation::app::root(), move |store| {
            store.approve_relay(id, &to)
        })
        .await
        .map_err(|e| e.to_string());
    // What was proposed may be gone, which the window is to see too.
    watched.relist();
    match passed {
        Ok(passed) => {
            watched.tell(window, notice(passed.said()));
            watched.host().ask_again();
            Ok(())
        }
        Err(text) => {
            watched.tell(window, failure(format!("Passed on nothing: {text}")));
            Err(text)
        }
    }
}

async fn decline_relay(
    watched: &Watched,
    window: WindowId,
    id: adroit_model::MessageId,
) -> Result<(), String> {
    let declined =
        crate::delegation::app::with_store(&crate::delegation::app::root(), move |store| {
            store.decline_relay(id)
        })
        .await
        .map_err(|e| e.to_string());
    watched.relist();
    if let Err(text) = &declined {
        watched.tell(window, failure(text.clone()));
    }
    declined
}

fn notice(text: String) -> Event {
    Event::Told(Told::Notice { text })
}

fn failure(text: String) -> Event {
    Event::Told(Told::Failure { text })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_temporary_directory_outside_git_is_not_kept_and_says_why() {
        let scratch = Scratch {
            root: "/data/scratch".into(),
            temporary: vec!["/tmp".into()],
        };
        let root = |dir: &str, worktree| kept_root(dir.into(), worktree, &scratch);
        assert_eq!(
            root("/tmp/trial", None),
            Err("/tmp/trial is temporary: Scratch lists it while something runs there".into())
        );
        let clone = Worktree::plain("/tmp/felis");
        assert_eq!(root("/tmp/felis/src", Some(clone)), Ok("/tmp/felis".into()));
        assert_eq!(root("/notes", None), Ok("/notes".into()));
        assert_eq!(root("/data/scratch/x", None), Ok("/data/scratch".into()));
    }
}
