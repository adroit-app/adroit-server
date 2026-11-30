//! The terminals there are and the folders driven sessions run in, placed by
//! what git says of each, listed every two seconds or as soon as a window
//! asks.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use adroit_model::{Session, TerminalSession, Tree, Worktree, build};
use adroit_protocol::{Listed, TreeChange};
use adroit_term::Daemon;

use super::Watched;
use crate::sessions::{self, Kept};
use crate::work::Seen;

/// How long what git said about a worktree is trusted before asking again.
const WORKTREE_TTL: Duration = Duration::from_secs(15);

/// How long git is waited for, on a directory or a repository.
const GIT: Duration = Duration::from_secs(10);

/// How long reading the terminals is waited for.
const READING: Duration = Duration::from_secs(60);

pub(super) async fn watch(mut watched: Watched) {
    let daemon = crate::daemon::daemon();
    // What git said of each directory a session runs in, and of each
    // repository's worktrees, with when it said it.
    let mut cache: Said<Option<Worktree>> = HashMap::new();
    let mut lists: Said<Vec<Worktree>> = HashMap::new();
    let mut ran = Ran::default();
    loop {
        let read = {
            let daemon = daemon.clone();
            within(READING, async move {
                let read = read_terminals(&daemon).await?;
                // Listed all the same when the store cannot be read: what
                // waits is only offered.
                let interrupted = crate::restore::waiting(&daemon).await.unwrap_or_default();
                let relays = crate::delegation::app::relays_at(&crate::delegation::app::root())
                    .await
                    .unwrap_or_default();
                Ok((read, interrupted, relays))
            })
        };
        match read.await {
            Ok((read, interrupted, relays)) => {
                let terminals = read;
                // Agents run as driven sessions, which the terminal host
                // holds none of.
                let sessions: Vec<Session> = Vec::new();
                let mut kept = kept_workspaces();
                let driven = crate::structured::running_dirs(&crate::delegation::app::root());
                let mut asked: Vec<PathBuf> = kept.iter().chain(&driven).cloned().collect();
                let found = inspect(&sessions, &terminals, &asked, &mut cache).await;
                let (repos, worktrees_driven) = driven_rows(&driven, &found);
                // The repositories of the worktrees found are asked of too.
                asked.extend(repos.iter().cloned());
                let found = inspect(&sessions, &terminals, &asked, &mut cache).await;
                kept.extend(repos);
                let scratch = crate::paths::scratch();
                let tree = |listed: &[Worktree]| {
                    let listed: Vec<Worktree> =
                        listed.iter().chain(&worktrees_driven).cloned().collect();
                    build(
                        &sessions,
                        &terminals,
                        &found,
                        &listed,
                        &kept,
                        Some(&scratch),
                    )
                };
                let started = ran.started(&tree(&[]), &sessions, &terminals);
                if !started.is_empty()
                    && let Err(error) =
                        crate::workspaces::keep(&crate::paths::instance_state(), started)
                {
                    tracing::warn!(%error, "cannot keep the workspaces sessions started in");
                }
                let listing = |listed: &[Worktree]| TreeChange::Listed {
                    listed: Box::new(Listed {
                        tree: tree(listed),
                        sessions: sessions.clone(),
                        terminals: terminals.clone(),
                        interrupted: interrupted.clone(),
                        relays: relays.clone(),
                    }),
                };
                watched.record([TreeChange::Failing { error: None }]);
                // Each window lists every worktree git knows, or only those
                // where something runs, as it asks.
                watched.record_to([listing(&[])], |s| !s.tree.every_worktree);
                if every_worktree(&watched.seen()) {
                    let listed = worktrees(&found, &mut lists).await;
                    watched.record_to([listing(&listed)], |s| s.tree.every_worktree);
                }
            }
            Err(error) => watched.record([TreeChange::Failing { error: Some(error) }]),
        }
        let asked = watched
            .wait_listing(Duration::from_secs(2), every_worktree)
            .await;
        // Asked for by hand: look at every worktree again too.
        if asked {
            cache.clear();
            lists.clear();
        }
    }
}

/// The terminals the terminal host runs for this environment.
async fn read_terminals(daemon: &Daemon) -> Result<Vec<TerminalSession>, String> {
    let kept = daemon.sessions().await.map_err(|e| e.to_string())?;
    Ok(kept
        .iter()
        .filter(|s| crate::environment::owns(&s.tags))
        .filter_map(|s| match sessions::read(s) {
            Some(Kept::Terminal(terminal)) => Some(terminal),
            _ => None,
        })
        .collect())
}

/// What `reading` reads, or why not: it panicked or took longer than
/// `limit`. Waited for without end, one answer that never came would leave
/// the last list standing for as long as the host runs.
async fn within<T: Send + 'static>(
    limit: Duration,
    reading: impl Future<Output = Result<T, String>> + Send + 'static,
) -> Result<T, String> {
    let mut reading = crate::environment::spawn(reading);
    match tokio::time::timeout(limit, &mut reading).await {
        Ok(Ok(read)) => read,
        Ok(Err(error)) => Err(format!("cannot list the sessions: {error}")),
        Err(_) => {
            reading.abort();
            Err(format!(
                "cannot list the sessions: no answer in {} seconds",
                limit.as_secs()
            ))
        }
    }
}

/// What was last said of a key, with when it was said.
type Said<T> = HashMap<PathBuf, (Instant, T)>;

/// Asks anew of each of `keys` `said` holds nothing recent of, all at once:
/// one by one, every key would hold the list back by its calls. One not
/// answered within `limit` keeps what was said of it before, if anything,
/// and is asked again as late as one answered.
async fn refresh<T, F>(
    said: &mut Said<T>,
    keys: impl IntoIterator<Item = PathBuf>,
    limit: Duration,
    ask: impl Fn(PathBuf) -> F,
) where
    T: Default + Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    let unread: BTreeSet<PathBuf> = keys
        .into_iter()
        .filter(|k| {
            said.get(k)
                .is_none_or(|(at, _)| at.elapsed() > WORKTREE_TTL)
        })
        .collect();
    let mut asking = tokio::task::JoinSet::new();
    for key in unread {
        let answer = ask(key.clone());
        asking.spawn(async move { (key, tokio::time::timeout(limit, answer).await.ok()) });
    }
    while let Some(asked) = asking.join_next().await {
        let Ok((key, answer)) = asked else { continue };
        let held = said
            .entry(key)
            .or_insert_with(|| (Instant::now(), T::default()));
        held.0 = Instant::now();
        if let Some(answer) = answer {
            held.1 = answer;
        }
    }
}

/// Whether a window lists every worktree git knows.
fn every_worktree(seen: &[Seen]) -> bool {
    seen.iter().any(|s| s.sight.tree.every_worktree)
}

/// The workspaces the tree keeps that are still on disk; none while they
/// cannot be read.
fn kept_workspaces() -> Vec<PathBuf> {
    match crate::workspaces::load(&crate::paths::instance_state()) {
        Ok(kept) => kept.into_iter().filter(|dir| dir.is_dir()).collect(),
        Err(error) => {
            tracing::warn!(%error, "cannot read the workspaces the tree keeps");
            Vec::new()
        }
    }
}

/// What the work tree lists for the folders `driven` sessions run in, as
/// git `found` them: the workspace of each, to keep, and the worktree each
/// lies in when that is not its repository's main checkout, to list, as one
/// a session in a terminal runs in is.
fn driven_rows(
    driven: &[PathBuf],
    found: &HashMap<PathBuf, Option<Worktree>>,
) -> (Vec<PathBuf>, Vec<Worktree>) {
    let (mut kept, mut listed) = (Vec::new(), Vec::new());
    for dir in driven {
        match found.get(dir).cloned().flatten() {
            Some(worktree) if !worktree.is_main() => {
                kept.push(worktree.repo.clone());
                listed.push(worktree);
            }
            _ => kept.push(dir.clone()),
        }
    }
    (kept, listed)
}

/// The sessions and terminals already seen running, by their ids.
#[derive(Debug, Default)]
struct Ran {
    sessions: HashSet<String>,
    terminals: HashSet<u128>,
}

impl Ran {
    /// The workspaces in `tree` that a session or terminal not seen running
    /// before runs in, to be kept once it ends. One seen before is passed
    /// over, so a workspace taken out of the tree while it ran stays out.
    fn started(
        &mut self,
        tree: &Tree,
        sessions: &[Session],
        terminals: &[TerminalSession],
    ) -> Vec<PathBuf> {
        let mut roots: Vec<PathBuf> = sessions
            .iter()
            .filter(|s| !self.sessions.contains(&s.id))
            .filter_map(|s| tree.find(&s.id).map(|(ws, _, _)| ws.root.clone()))
            .chain(
                terminals
                    .iter()
                    .filter(|t| !self.terminals.contains(&t.id))
                    .filter_map(|t| tree.terminal(t.id).map(|(ws, _, _)| ws.root.clone())),
            )
            .collect();
        roots.sort();
        roots.dedup();
        self.sessions = sessions.iter().map(|s| s.id.clone()).collect();
        self.terminals = terminals.iter().map(|t| t.id).collect();
        roots
    }
}

/// What git says of each directory a session or a terminal runs in, and of
/// each workspace kept, asked again of those it said nothing of lately.
async fn inspect(
    sessions: &[Session],
    terminals: &[TerminalSession],
    kept: &[PathBuf],
    cache: &mut Said<Option<Worktree>>,
) -> HashMap<PathBuf, Option<Worktree>> {
    let dirs = || {
        sessions
            .iter()
            .map(|s| &s.cwd)
            .chain(terminals.iter().map(|s| &s.cwd))
            .chain(kept)
    };
    refresh(cache, dirs().cloned(), GIT, |dir| async move {
        adroit_vcs::inspect(&dir).await
    })
    .await;
    dirs()
        .filter_map(|d| cache.get(d).map(|(_, w)| (d.clone(), w.clone())))
        .collect()
}

/// Every worktree git knows of each repository `found` names, those where
/// nothing runs too.
async fn worktrees(
    found: &HashMap<PathBuf, Option<Worktree>>,
    lists: &mut Said<Vec<Worktree>>,
) -> Vec<Worktree> {
    let mut repos: Vec<PathBuf> = found.values().flatten().map(|w| w.repo.clone()).collect();
    repos.sort();
    repos.dedup();
    refresh(lists, repos.iter().cloned(), GIT, |repo| async move {
        adroit_vcs::git::worktrees(&repo).await.unwrap_or_default()
    })
    .await;
    repos
        .iter()
        .filter_map(|repo| lists.get(repo))
        .flat_map(|(_, ws)| ws.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests {

    use adroit_model::testing::{session, shell, tree};

    use super::*;

    const SOON: Duration = Duration::from_millis(20);

    #[tokio::test]
    async fn sessions_never_read_are_given_up_so_they_are_read_again() {
        let stuck = within(SOON, std::future::pending::<Result<(), String>>()).await;
        assert!(stuck.unwrap_err().contains("no answer"));
        assert_eq!(within(SOON, async { Ok(1) }).await, Ok(1));
    }

    #[tokio::test]
    async fn a_read_of_the_sessions_that_panics_is_told_as_one_that_failed() {
        let failed: Result<(), String> = within(SOON, async { panic!("broken") }).await;
        assert!(failed.unwrap_err().contains("cannot list the sessions"));
    }

    #[tokio::test]
    async fn what_git_never_answers_of_keeps_what_it_said_before_and_holds_up_nothing_else() {
        let (stuck, fine) = (PathBuf::from("/stuck"), PathBuf::from("/fine"));
        let old = Instant::now().checked_sub(2 * WORKTREE_TTL).unwrap();
        let mut said: Said<u32> = HashMap::from([(stuck.clone(), (old, 1))]);
        let keys = [stuck.clone(), fine.clone()];
        refresh(&mut said, keys, SOON, |key| async move {
            if key.ends_with("stuck") {
                std::future::pending::<()>().await;
            }
            2
        })
        .await;
        assert_eq!((said[&stuck].1, said[&fine].1), (1, 2));
        assert!(said[&stuck].0 > old);
    }

    #[test]
    fn the_workspace_of_what_starts_running_is_kept_once_and_only_then() {
        let sessions = [session("a").cwd("/api").build()];
        let terminals = [shell(7, "/notes")];
        let t = tree()
            .sessions(sessions.clone())
            .terminal(terminals[0].clone())
            .checkout("/api", "/api", "main")
            .found("/notes", None)
            .build();
        let mut ran = Ran::default();

        assert_eq!(
            ran.started(&t, &sessions, &terminals),
            [PathBuf::from("/api"), "/notes".into()]
        );
        assert!(ran.started(&t, &sessions, &terminals).is_empty());
        assert!(ran.started(&t, &[], &[]).is_empty());
        assert_eq!(
            ran.started(&t, &sessions, &[]),
            [PathBuf::from("/api")],
            "one that ended and runs again starts anew"
        );
    }

    #[test]
    fn the_worktree_a_driven_session_runs_in_is_listed_under_its_repository() {
        let worktree = Worktree {
            path: "/api-feature".into(),
            repo: "/api".into(),
            branch: Some("feature".into()),
        };
        let main = Worktree {
            path: "/api".into(),
            repo: "/api".into(),
            branch: Some("main".into()),
        };
        let found = HashMap::from([
            (PathBuf::from("/api-feature"), Some(worktree.clone())),
            (PathBuf::from("/api"), Some(main)),
            (PathBuf::from("/notes"), None),
        ]);
        let (kept, listed) = driven_rows(&["/api-feature".into(), "/notes".into()], &found);
        let t = build(&[], &[], &found, &listed, &kept, None);
        let api = t
            .workspaces
            .iter()
            .find(|ws| ws.root == std::path::Path::new("/api"))
            .unwrap();
        assert!(
            api.worktrees.iter().any(|node| node.worktree == worktree),
            "{t:?}"
        );
        assert!(
            t.workspaces
                .iter()
                .any(|ws| ws.root == std::path::Path::new("/notes")),
            "{t:?}"
        );
    }
}
