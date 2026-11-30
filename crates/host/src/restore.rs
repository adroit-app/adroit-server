//! Bringing back the terminals a terminal host took with it: telling them
//! from those that ended, and what bringing a chosen few back opens or
//! refuses.

use std::path::Path;

use adroit_model::{BroughtBack, Interrupted, InterruptedKind};

use crate::delegation::app::with_store;
use crate::delegation::store::KeptTerminal;

/// How a terminal Adroit keeps a record of stands, by what the
/// terminal host lists now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    /// The terminal host holds it still.
    Runs,
    /// Its program exited, or it was let go, in the terminal host it ran in.
    Ended,
    /// The terminal host it ran in is gone, and took it along.
    Interrupted,
    /// Which terminal host runs now cannot be told, so neither can its fate.
    Unknown,
}

/// The fate of what ran in the terminal host `ran_in` names, listed as
/// `listed` says (whether its program exited, none when it is not listed),
/// while the terminal host `now` names runs. One recorded before terminal
/// hosts were told apart ran in none, and ended when it is gone.
pub fn fate(listed: Option<bool>, ran_in: Option<&str>, now: Option<&str>) -> Fate {
    match (listed, ran_in, now) {
        (Some(false), ..) => Fate::Runs,
        (Some(true), ..) | (None, None, _) => Fate::Ended,
        (None, Some(_), None) => Fate::Unknown,
        (None, Some(ran_in), Some(now)) if ran_in == now => Fate::Ended,
        (None, Some(_), Some(_)) => Fate::Interrupted,
    }
}

/// `told`, given whether the terminal host now running drains toward its
/// stop, none when that cannot be told. What ends while it drains, it takes
/// down itself, so that waits for the terminal host after it to be told
/// interrupted rather than ended.
pub fn settled(told: Fate, draining: Option<bool>) -> Fate {
    match (told, draining) {
        (Fate::Ended, Some(false)) => Fate::Ended,
        (Fate::Ended, _) => Fate::Unknown,
        (told, _) => told,
    }
}

/// What the window lists of what waits to be brought back.
pub fn listed(terminals: &[KeptTerminal]) -> Vec<Interrupted> {
    terminals
        .iter()
        .map(|kept| Interrupted {
            id: crate::sessions::hex(kept.terminal.id),
            name: kept.terminal.name.clone(),
            cwd: kept.terminal.cwd.clone(),
            started_ms: kept.started_ms,
            what: InterruptedKind::Terminal {
                program: kept.terminal.program,
                file: kept.terminal.file.clone(),
            },
        })
        .collect()
}

/// What waits to be brought back as `daemon` lists its sessions now: what
/// was recorded as interrupted, and what is about to be, so a window never
/// takes what the terminal host took for what ended in the moment between.
pub async fn waiting(daemon: &adroit_term::Daemon) -> Result<Vec<Interrupted>, String> {
    let native = daemon.sessions().await.map_err(|e| e.to_string())?;
    let now = daemon.generation();
    let root = crate::delegation::app::root();
    let (terminals, running) = with_store(&root, |store| {
        Ok((store.interrupted_terminals()?, store.terminals()?))
    })
    .await
    .map_err(|e| e.to_string())?;
    let taken = |terminal: u128, ran_in: Option<&str>| {
        let listed = native.iter().find(|n| n.id == terminal).map(|n| n.exited);
        fate(listed, ran_in, now.as_deref()) == Fate::Interrupted
    };
    let terminals: Vec<KeptTerminal> = terminals
        .into_iter()
        .chain(
            running
                .into_iter()
                .filter(|k| taken(k.terminal.id, k.generation.as_deref())),
        )
        .collect();
    Ok(listed(&terminals))
}

/// One thing bringing back the chosen does.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Open a terminal again as `kept` was.
    Reopen(KeptTerminal),
    /// Bring back nothing for the interrupted `id`, for `why`.
    Refuse {
        id: String,
        name: String,
        why: String,
    },
}

/// What bringing back `chosen`, by the daemon ids they ran as, does, of the
/// interrupted `terminals`; `exists` says whether a directory is there
/// still.
pub fn plan(
    chosen: &[String],
    terminals: &[KeptTerminal],
    exists: impl Fn(&Path) -> bool,
) -> Vec<Step> {
    let mut steps = Vec::new();
    for kept in terminals {
        let id = crate::sessions::hex(kept.terminal.id);
        if !chosen.contains(&id) {
            continue;
        }
        if exists(&kept.terminal.cwd) {
            steps.push(Step::Reopen(kept.clone()));
        } else {
            steps.push(Step::Refuse {
                id,
                name: kept.terminal.name.clone(),
                why: format!("{} is not there any more", kept.terminal.cwd.display()),
            });
        }
    }
    steps
}

/// How long bringing back waits between one start and the next, so the
/// programs do not all start at once.
const STAGGER: std::time::Duration = std::time::Duration::from_millis(200);

/// Held while terminals are brought back: one being brought back is still
/// recorded as it was until it has opened, so a second run beside it would
/// open it again.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Bring back `chosen`, by the daemon ids they ran as, as [`plan`] says,
/// recording what stands for each; what is refused waits no more.
pub async fn bring_back(chosen: Vec<String>) -> Result<Vec<BroughtBack>, String> {
    let _turn = ONE_AT_A_TIME.lock().await;
    let root = crate::delegation::app::root();
    let settings = crate::settings::current();
    let daemon = crate::daemon::daemon();
    let terminals = with_store(&root, |store| store.interrupted_terminals())
        .await
        .map_err(|e| e.to_string())?;
    let steps = plan(&chosen, &terminals, Path::is_dir);
    let mut out = Vec::new();
    let mut started = false;
    for step in steps {
        out.push(match step {
            Step::Reopen(kept) => {
                if std::mem::replace(&mut started, true) {
                    tokio::time::sleep(STAGGER).await;
                }
                reopen(&root, &settings, &daemon, kept).await
            }
            Step::Refuse { id, name, why } => {
                refuse(&root, &terminals, &id).await;
                BroughtBack {
                    id,
                    name,
                    by: None,
                    refused: Some(why),
                }
            }
        });
    }
    Ok(out)
}

/// Let go of `chosen`, by the daemon ids they ran as.
pub async fn let_go(chosen: Vec<String>) -> Result<(), String> {
    let root = crate::delegation::app::root();
    with_store(&root, move |store| {
        for kept in store.interrupted_terminals()? {
            if chosen.contains(&crate::sessions::hex(kept.terminal.id)) {
                store.reopened_terminal(kept.terminal.id)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())
}

async fn reopen(
    root: &Path,
    settings: &crate::settings::Settings,
    daemon: &adroit_term::Daemon,
    kept: KeptTerminal,
) -> BroughtBack {
    let old = kept.terminal.id;
    let request = crate::execution::TerminalStartRequest {
        name: kept.terminal.name.clone(),
        cwd: kept.terminal.cwd.clone(),
        program: kept.terminal.program,
        env: crate::daemon::terminal_env(),
        file: kept.terminal.file.clone(),
        command: kept.terminal.command.clone(),
        restored_from: Some(crate::sessions::hex(old)),
        opener: None,
        show: false,
    };
    let outcome = match crate::terminals::start(daemon, settings, request).await {
        Ok(terminal) => {
            let generation = daemon.generation();
            let now = crate::delegation::now_ms();
            let id = crate::sessions::hex(terminal.id);
            with_store(root, move |store| {
                store.open_terminal(&terminal, generation, now)?;
                store.reopened_terminal(old)
            })
            .await
            .map(|()| id)
            .map_err(|e| e.to_string())
        }
        Err(e) => Err(e),
    };
    BroughtBack {
        id: crate::sessions::hex(old),
        name: kept.terminal.name,
        by: outcome.as_ref().ok().cloned(),
        refused: outcome.err(),
    }
}

async fn refuse(root: &Path, terminals: &[KeptTerminal], id: &str) {
    let terminal = terminals
        .iter()
        .find(|k| crate::sessions::hex(k.terminal.id) == id)
        .map(|k| k.terminal.id);
    if let Some(terminal) = terminal {
        let _ = with_store(root, move |store| store.reopened_terminal(terminal)).await;
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use adroit_model::{TerminalProgram, TerminalSession};

    use super::*;

    #[test]
    fn what_ran_is_told_by_the_terminal_host_it_ran_in() {
        let cases = [
            (Some(false), Some("a"), Some("a"), Fate::Runs),
            (Some(false), Some("a"), Some("b"), Fate::Runs),
            (Some(true), Some("a"), Some("a"), Fate::Ended),
            (None, Some("a"), Some("a"), Fate::Ended),
            (None, Some("a"), Some("b"), Fate::Interrupted),
            (None, Some("a"), None, Fate::Unknown),
            (None, None, Some("b"), Fate::Ended),
            (None, None, None, Fate::Ended),
        ];
        for (listed, ran_in, now, expected) in cases {
            assert_eq!(
                fate(listed, ran_in, now),
                expected,
                "listed {listed:?}, ran in {ran_in:?}, now {now:?}"
            );
        }
    }

    #[test]
    fn what_ends_while_its_terminal_host_drains_toward_its_stop_waits_for_the_next_one() {
        let cases = [
            (Fate::Ended, Some(false), Fate::Ended),
            (Fate::Ended, Some(true), Fate::Unknown),
            (Fate::Ended, None, Fate::Unknown),
            (Fate::Runs, Some(true), Fate::Runs),
            (Fate::Interrupted, Some(true), Fate::Interrupted),
            (Fate::Unknown, Some(false), Fate::Unknown),
        ];
        for (told, draining, expected) in cases {
            assert_eq!(
                settled(told, draining),
                expected,
                "told {told:?}, draining {draining:?}"
            );
        }
    }

    fn shell(id: u128, cwd: &str) -> KeptTerminal {
        KeptTerminal {
            terminal: TerminalSession {
                id,
                name: "shell".into(),
                cwd: cwd.into(),
                program: TerminalProgram::Shell,
                ..Default::default()
            },
            generation: Some("a".into()),
            started_ms: 1,
        }
    }

    fn chosen(ids: &[u128]) -> Vec<String> {
        ids.iter().map(|id| crate::sessions::hex(*id)).collect()
    }

    fn outcomes(steps: &[Step]) -> Vec<String> {
        steps
            .iter()
            .map(|step| match step {
                Step::Reopen(kept) => format!("reopen {}", kept.terminal.id),
                Step::Refuse { name, why, .. } => format!("refuse {name}: {why}"),
            })
            .collect()
    }

    #[test]
    fn only_what_was_chosen_comes_back_and_what_ran_in_a_directory_gone_is_refused() {
        let terminals = [shell(3, "/repo"), shell(4, "/repo"), shell(5, "/gone")];

        let steps = plan(&chosen(&[4, 5]), &terminals, |p| p != Path::new("/gone"));

        assert_eq!(
            outcomes(&steps),
            ["reopen 4", "refuse shell: /gone is not there any more"]
        );
    }

    #[test]
    fn what_waits_is_listed_by_the_daemon_id_it_ran_as() {
        let listed = listed(&[shell(3, "/repo")]);

        assert_eq!(listed[0].id, crate::sessions::hex(3));
        assert!(!listed[0].is_session());
        assert_eq!(listed[0].cwd, PathBuf::from("/repo"));
    }
}
