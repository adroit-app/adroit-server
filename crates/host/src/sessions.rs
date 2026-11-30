//! The sessions adroit runs in its daemon, as the window knows them: what
//! each one's tags say it is.

use std::path::PathBuf;

use adroit_model::{State, TerminalProgram, TerminalSession};
use adroit_term::tags;

use crate::delegation::launch::{PARENT_TAG, SHOW_TAG};

pub(crate) const KIND: &str = "adroit.kind";
pub const NAME: &str = "adroit.name";
/// The directory a session was started in, which the daemon does not list
/// (felis-terminal/felis#7).
pub(crate) const CWD: &str = "adroit.cwd";
/// The file a Neovim was started on.
const FILE: &str = "adroit.file";
/// The resource a terminal stands for.
const RESOURCE: &str = "adroit.resource";
/// What a terminal runs.
const PROGRAM: &str = "adroit.program";
const COMMAND: &str = "adroit.command";
/// How a command terminal's program ended, its exit status, set by the
/// adroit that keeps the terminal once it has.
pub(crate) const EXIT: &str = "adroit.exit";
/// The daemon id of the interrupted session or terminal this one was
/// brought back for.
const RESTORED: &str = "adroit.restored";

/// A session the daemon holds, as what it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kept {
    Terminal(TerminalSession),
}

pub use adroit_model::daemon::{hex, id_of};

/// What `session` is, by its tags; `None` for one adroit did not start, and
/// for one whose program has exited, which is gone but for a moment.
pub fn read(session: &adroit_term::Session) -> Option<Kept> {
    if !crate::environment::owns(&session.tags) {
        return None;
    }
    read_any_environment(session)
}

/// All environments are considered when protecting a login from deletion.
pub fn read_any_environment(session: &adroit_term::Session) -> Option<Kept> {
    if session.exited {
        return None;
    }
    let t = &session.tags;
    let name = tags::value(t, NAME).unwrap_or_default();
    let cwd = PathBuf::from(tags::value(t, CWD)?);
    let kind = tags::value(t, KIND)?;
    match kind.as_str() {
        "terminal" => Some(Kept::Terminal(TerminalSession {
            id: session.id,
            resource_id: tags::value(t, RESOURCE)?.parse().ok()?,
            name,
            cwd,
            program: program_of(&tags::value(t, PROGRAM)?)?,
            file: tags::value(t, FILE).map(PathBuf::from),
            command: match tags::value(t, COMMAND) {
                Some(raw) => serde_json::from_str(&raw).ok()?,
                None => Vec::new(),
            },
            state: session
                .status
                .as_ref()
                .map(|s| State::reported(&s.state, s.kind.as_deref())),
            opener: tags::value(t, PARENT_TAG).and_then(|id| id.parse().ok()),
            show: tags::value(t, SHOW_TAG).is_some(),
            exit: tags::value(t, EXIT).and_then(|code| code.parse().ok()),
            restored_from: tags::value(t, RESTORED),
        })),
        _ => None,
    }
}

/// The tag saying a session was brought back for the interrupted session
/// the daemon knew as `old`.
pub fn restored_tags(old: &str) -> Vec<String> {
    tags::tagged(RESTORED, old)
}

/// The tags a terminal adroit starts carries, saying what it runs.
pub fn terminal_tags(terminal: &TerminalSession) -> Vec<String> {
    let mut out = tags::tagged(KIND, "terminal");
    out.extend(tags::tagged(NAME, &terminal.name));
    out.extend(tags::tagged(CWD, &terminal.cwd.to_string_lossy()));
    out.extend(tags::tagged(RESOURCE, &terminal.resource_id.to_string()));
    out.extend(tags::tagged(PROGRAM, program_key(terminal.program)));
    if let Some(file) = &terminal.file {
        out.extend(tags::tagged(FILE, &file.to_string_lossy()));
    }
    if let Some(old) = &terminal.restored_from {
        out.extend(tags::tagged(RESTORED, old));
    }
    if !terminal.command.is_empty() {
        out.extend(tags::tagged(
            COMMAND,
            &serde_json::to_string(&terminal.command).expect("serializable command"),
        ));
    }
    if let Some(opener) = terminal.opener {
        out.extend(tags::tagged(PARENT_TAG, &opener.to_string()));
    }
    if terminal.show {
        out.extend(tags::tagged(SHOW_TAG, "1"));
    }
    out
}

/// How `program` is spelled in a terminal's tag.
fn program_key(program: TerminalProgram) -> &'static str {
    match program {
        TerminalProgram::Shell => "shell",
        TerminalProgram::Neovim => "neovim",
        TerminalProgram::Command => "command",
    }
}

/// The program a terminal's tag spells as `key`.
fn program_of(key: &str) -> Option<TerminalProgram> {
    [
        TerminalProgram::Shell,
        TerminalProgram::Neovim,
        TerminalProgram::Command,
    ]
    .into_iter()
    .find(|program| program_key(*program) == key)
}

#[cfg(test)]
mod tests {

    use adroit_model::testing::shell;
    use adroit_term::Status;

    use super::*;

    fn kept(id: u128, tags: Vec<String>) -> adroit_term::Session {
        adroit_term::Session {
            id,
            tags,
            title: None,
            exited: false,
            status: None,
            sequence: 1,
        }
    }

    #[test]
    fn every_terminal_program_is_read_back_from_its_tag_as_itself() {
        for program in [
            TerminalProgram::Shell,
            TerminalProgram::Neovim,
            TerminalProgram::Command,
        ] {
            assert_eq!(program_of(program_key(program)), Some(program));
        }
        assert_eq!(program_of("emacs"), None);
    }

    #[test]
    fn the_tags_a_terminal_is_started_with_keep_their_spelling() {
        let resource = adroit_model::TerminalResourceId::default();
        assert_eq!(
            terminal_tags(&TerminalSession {
                resource_id: resource,
                name: "shell".into(),
                cwd: "/api".into(),
                program: TerminalProgram::Neovim,
                file: Some("/api/a.rs".into()),
                ..TerminalSession::default()
            }),
            [
                "adroit.kind=terminal".to_string(),
                "adroit.name=shell".into(),
                "adroit.cwd=/api".into(),
                format!("adroit.resource={resource}"),
                "adroit.program=neovim".into(),
                "adroit.file=/api/a.rs".into(),
            ]
        );
    }

    #[test]
    fn a_terminal_keeps_its_resource_id_and_program() {
        for (program, command) in [
            (TerminalProgram::Shell, vec![]),
            (TerminalProgram::Neovim, vec![]),
            (
                TerminalProgram::Command,
                vec!["claude".into(), "--model".into(), "it's opus".into()],
            ),
        ] {
            let terminal = TerminalSession {
                id: 9,
                resource_id: adroit_model::TerminalResourceId::new(),
                name: "tool".into(),
                cwd: "/api".into(),
                program,
                file: None,
                command,
                ..TerminalSession::default()
            };
            let s = kept(9, terminal_tags(&terminal));
            assert_eq!(read(&s), Some(Kept::Terminal(terminal)));
        }
    }

    #[test]
    fn a_terminal_stands_as_its_program_reports_and_unmarked_when_it_reports_nothing() {
        let terminal = adroit_model::testing::shell(9, "/api");
        let mut s = kept(9, terminal_tags(&terminal));
        let state = |s: &adroit_term::Session| match read(s) {
            Some(Kept::Terminal(t)) => t.state,
            other => panic!("not a terminal: {other:?}"),
        };
        assert_eq!(state(&s), None);
        s.status = Some(Status {
            state: "done".into(),
            kind: None,
            msg: None,
        });
        assert_eq!(state(&s), Some(State::Done));
    }

    #[test]
    fn a_terminal_keeps_the_session_that_started_it_and_whether_to_show_it() {
        let terminal = TerminalSession {
            id: 9,
            resource_id: adroit_model::TerminalResourceId::new(),
            name: "sudo".into(),
            cwd: "/api".into(),
            program: TerminalProgram::Command,
            command: vec!["sudo".into(), "true".into()],
            opener: Some(adroit_model::SessionId::new()),
            show: true,
            ..TerminalSession::default()
        };
        let s = kept(9, terminal_tags(&terminal));
        assert_eq!(read(&s), Some(Kept::Terminal(terminal)));
    }

    #[test]
    fn a_command_terminal_whose_program_ended_says_how() {
        let terminal = TerminalSession {
            id: 9,
            resource_id: adroit_model::TerminalResourceId::new(),
            name: "make".into(),
            cwd: "/api".into(),
            program: TerminalProgram::Command,
            command: vec!["make".into()],
            ..TerminalSession::default()
        };
        let mut tags = terminal_tags(&terminal);
        tags.extend(tags::tagged(EXIT, "3"));
        let Some(Kept::Terminal(read)) = read(&kept(9, tags)) else {
            panic!("a terminal")
        };
        assert_eq!(read.exit, Some(3));
    }

    #[test]
    #[cfg_attr(windows, ignore = "starts a Unix shell as a login shell")]
    fn a_command_runs_through_the_shell_with_what_a_shell_terminal_gets() {
        use crate::execution::{TerminalStartRequest, resolve_terminal};
        let mut settings = crate::settings::Settings::default();
        settings.shell.env.insert("FROM_SHELL".into(), "1".into());
        let launch = resolve_terminal(
            &settings,
            TerminalStartRequest {
                name: "claude".into(),
                cwd: "/api".into(),
                program: TerminalProgram::Command,
                command: vec!["claude".into(), "--debug".into()],
                ..Default::default()
            },
            "/bin/zsh",
        );
        // Started by adroit, which keeps the terminal once the program ends.
        assert_eq!(
            launch.spawn.program,
            crate::work_host::adroit_program().to_string_lossy()
        );
        assert_eq!(launch.spawn.args[..2], [crate::kept::KEEP, "/bin/zsh"]);
        assert_eq!(
            launch.spawn.args[launch.spawn.args.len() - 2..],
            ["claude".to_string(), "--debug".to_string()]
        );
        for var in [("SHELL", "/bin/zsh"), ("FROM_SHELL", "1")] {
            assert!(
                launch
                    .spawn
                    .env
                    .contains(&(var.0.to_string(), var.1.to_string())),
                "{var:?}"
            );
        }
        assert_eq!(launch.terminal.command, ["claude", "--debug"]);
    }

    #[test]
    fn neovim_started_on_a_file_is_handed_the_file_and_keeps_it() {
        use crate::execution::{TerminalStartRequest, resolve_terminal};
        let launch = resolve_terminal(
            &crate::settings::Settings::default(),
            TerminalStartRequest {
                name: "main.rs".into(),
                cwd: "/api".into(),
                program: TerminalProgram::Neovim,
                file: Some("/api/src/main.rs".into()),
                ..Default::default()
            },
            "/bin/sh",
        );
        assert_eq!(
            launch.spawn.args.last().map(String::as_str),
            Some("/api/src/main.rs")
        );
        let Some(Kept::Terminal(read)) = read(&kept(9, launch.spawn.tags)) else {
            panic!("a terminal")
        };
        assert_eq!(read.file, Some("/api/src/main.rs".into()));
        assert_eq!(
            read,
            TerminalSession {
                id: 9,
                ..launch.terminal
            }
        );
    }

    #[test]
    fn a_session_adroit_did_not_start_or_one_that_exited_is_not_adroit_s() {
        assert_eq!(read(&kept(1, vec!["other=1".into()])), None);
        let mut s = kept(9, terminal_tags(&shell(1, "/api")));
        s.exited = true;
        assert_eq!(read(&s), None);
    }
}
