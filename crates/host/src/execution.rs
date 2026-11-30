//! Launch preparation shared by the window, commands and control service.

use std::path::{Path, PathBuf};

use adroit_model::{
    Agent, AgentPermissions, CustomPermissions, TerminalProgram, TerminalResourceId,
    TerminalSession,
};
use adroit_term::{Daemon, Palette, Pane, Size, Spawn};

use crate::{sessions, settings::Settings};

/// The size a program starts at, until a window shows it at its own.
pub(crate) const COLS: u16 = 120;
pub(crate) const ROWS: u16 = 40;

pub(crate) fn spawn_may_have_happened(error: &adroit_term::Error) -> bool {
    !matches!(
        error,
        adroit_term::Error::NotFound(_)
            | adroit_term::Error::OpenFolder(_)
            | adroit_term::Error::Forwarded(_)
            | adroit_term::Error::InputDisabled
    )
}

pub(crate) fn spawn_failure(error: &adroit_term::Error) -> String {
    if crate::remote::active() && spawn_may_have_happened(error) {
        format!(
            "terminal startup outcome is unknown; inspect the work before starting again: {error}"
        )
    } else {
        error.to_string()
    }
}

#[derive(Debug, Clone, Default)]
pub struct TerminalStartRequest {
    pub name: String,
    pub cwd: PathBuf,
    pub program: TerminalProgram,
    pub env: Vec<(String, String)>,
    /// The file to start Neovim on; a shell is started on none.
    pub file: Option<PathBuf>,
    /// The program and its arguments a command terminal runs.
    pub command: Vec<String>,
    /// The session that starts it, by Adroit's record of that session.
    pub opener: Option<adroit_model::SessionId>,
    /// Whether that session asks that it be shown to the user.
    pub show: bool,
    /// The daemon id of the interrupted terminal it is opened again for.
    pub restored_from: Option<String>,
}

pub struct ResolvedTerminalLaunch {
    pub terminal: TerminalSession,
    pub spawn: Spawn,
}

pub fn resolve_terminal(
    settings: &Settings,
    request: TerminalStartRequest,
    login_shell: &str,
) -> ResolvedTerminalLaunch {
    let shell = settings.shell.program(login_shell);
    let (program, args, env) = match request.program {
        TerminalProgram::Shell => {
            let (program, args) = settings.shell.command_line(login_shell);
            let env = [("SHELL".into(), program.clone())]
                .into_iter()
                .chain(settings.shell.env.clone())
                .collect::<Vec<_>>();
            (program, args, env)
        }
        TerminalProgram::Command => {
            // Through the shell, so the program finds what the user's startup
            // files set, as it would typed into a shell terminal.
            let launch = adroit_model::config::Launch {
                command: request.command.clone(),
                via_shell: true,
                env: settings.shell.env.clone(),
            };
            let (program, args) = launch.command_line("", &[], &shell);
            let (program, args) = crate::kept::kept(program, args);
            let env = [("SHELL".into(), shell.clone())]
                .into_iter()
                .chain(launch.env)
                .collect::<Vec<_>>();
            (program, args, env)
        }
        TerminalProgram::Neovim => {
            let file: Vec<String> = request
                .file
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect();
            let (program, args) = settings.neovim.command_line("nvim", &file, &shell);
            (
                program,
                args,
                settings.neovim.env.clone().into_iter().collect(),
            )
        }
    };
    let file = request
        .file
        .filter(|_| request.program == TerminalProgram::Neovim);
    let command = if request.program == TerminalProgram::Command {
        request.command
    } else {
        Vec::new()
    };
    let terminal = TerminalSession {
        resource_id: TerminalResourceId::new(),
        id: 0,
        name: request.name,
        cwd: request.cwd.clone(),
        program: request.program,
        file,
        command,
        state: None,
        opener: request.opener,
        show: request.show,
        exit: None,
        restored_from: request.restored_from,
    };
    let mut tags = sessions::terminal_tags(&terminal);
    tags.extend(crate::environment::tags());
    ResolvedTerminalLaunch {
        terminal,
        spawn: Spawn {
            program,
            args,
            cwd: request.cwd,
            env: request.env.into_iter().chain(env).collect(),
            tags,
            ..Spawn::default()
        },
    }
}

pub async fn spawn_headless(
    daemon: &Daemon,
    spawn: Spawn,
    palette: &Palette,
) -> Result<u128, String> {
    spawn_headless_prepared(daemon, spawn, palette, |_| async { Ok(()) })
        .await
        .map_err(|error| spawn_failure(&error))
}

pub async fn spawn_headless_prepared<F>(
    daemon: &Daemon,
    spawn: Spawn,
    palette: &Palette,
    prepare: impl FnOnce(u128) -> F,
) -> adroit_term::Result<u128>
where
    F: std::future::Future<Output = adroit_term::Result<()>>,
{
    let size = Size::new(
        if spawn.cols == 0 { 120 } else { spawn.cols },
        if spawn.rows == 0 { 40 } else { spawn.rows },
    );
    let presence = Pane::start_unshown(daemon, spawn, size, palette, prepare).await?;
    let id = presence.id();
    crate::presences::keep(presence).await;
    Ok(id)
}

/// `context`'s options made as `permissions` say for a session in `cwd`;
/// the default ones leave the profile's as they are.
pub(crate) fn permit(
    context: &mut adroit_agents::AgentContext,
    permissions: &AgentPermissions,
    cwd: &Path,
) -> Result<(), String> {
    let agent = context.agent();
    match (permissions, agent) {
        (AgentPermissions::Default, _) => {}
        (AgentPermissions::ReadOnly, Agent::Codex) => {
            if let Some(options) = context.codex_mut() {
                options.sandbox_mode = "read-only".into();
            }
        }
        (AgentPermissions::ReadOnly, Agent::Pi) => {
            if let Some(options) = context.pi_mut() {
                options.tools = adroit_agents::pi::READ_ONLY_TOOLS
                    .map(String::from)
                    .to_vec();
            }
        }
        (AgentPermissions::ReadOnly, Agent::OpenCode) => {
            adroit_agents::opencode::read_only(context);
        }
        (AgentPermissions::ReadOnly, Agent::Claude) => {
            if let Some(options) = context.claude_mut() {
                options.read_only = Some(
                    adroit_agents::claude::ReadOnly::for_dir(cwd)
                        .protected()
                        .to_vec(),
                );
            }
        }
        (AgentPermissions::Custom(profile), agent) => match (profile.as_ref(), agent) {
            (
                CustomPermissions::Claude {
                    permission_mode,
                    disallowed_tools,
                },
                Agent::Claude,
            ) => {
                if let Some(options) = context.claude_mut() {
                    options.permission_mode = permission_mode.clone();
                    options.disallowed_tools = disallowed_tools.clone();
                }
            }
            (
                CustomPermissions::Codex {
                    approval_policy,
                    sandbox_mode,
                },
                Agent::Codex,
            ) => {
                if let Some(options) = context.codex_mut() {
                    options.approval_policy = approval_policy.clone();
                    options.sandbox_mode = sandbox_mode.clone();
                }
            }
            (CustomPermissions::Pi { tools }, Agent::Pi) => {
                if let Some(options) = context.pi_mut() {
                    options.tools = tools.clone();
                }
            }
            (
                CustomPermissions::OpenCode {
                    primary,
                    permissions,
                    auto,
                },
                Agent::OpenCode,
            ) => {
                if let Some(options) = context.opencode_mut() {
                    options.agent = primary.clone();
                    options.permissions = permissions.clone();
                    options.auto = *auto;
                }
            }
            _ => return Err("custom permissions belong to another agent".into()),
        },
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_a_failed_start_does_not_prove_its_expired_gate_never_ran_the_program() {
        use adroit_term::Error;
        assert!(!spawn_may_have_happened(&Error::NotFound("missing".into())));
        assert!(!spawn_may_have_happened(&Error::InputDisabled));
        assert!(spawn_may_have_happened(&Error::Io(std::io::Error::other(
            "lost reply"
        ))));
        assert!(spawn_may_have_happened(&Error::PreparationAborted {
            session: 7,
            reason: "recording failed after the gate expired".into()
        }));
    }
}
