use crate::*;
use adroit_model::config::SessionOptions;

pub struct Claude;

impl AgentAdapter for Claude {
    fn agent(&self) -> Agent {
        Agent::Claude
    }

    fn instruction_args(&self, instructions: &str) -> Vec<String> {
        vec!["--append-system-prompt".into(), instructions.into()]
    }

    fn driven_args(&self, context: &AgentContext) -> Result<Vec<String>, String> {
        Ok(options(&context.claude()).args())
    }

    // Named with `@` in a prompt typed in, an image is a file for the model
    // to read; pasted, Claude Code attaches it.

    fn program(&self) -> String {
        super::claude_program()
    }
    fn state_variable(&self) -> &'static str {
        "CLAUDE_CONFIG_DIR"
    }
    fn denies(&self, name: &str) -> bool {
        super::denies(name)
    }
    fn login_args(&self) -> Vec<String> {
        vec!["auth".into(), "login".into()]
    }
    // Not `claude doctor`, which makes keychain items of its own as it looks.
    fn status_args(&self, _context: &AgentContext) -> Vec<String> {
        vec!["auth".into(), "status".into(), "--json".into()]
    }
    fn standing(&self, code: Option<i32>, out: &str) -> adroit_model::profile::LoginStanding {
        use adroit_model::profile::LoginStanding;
        let said = crate::login::first_json(out)
            .and_then(|v| v.get("loggedIn").and_then(serde_json::Value::as_bool));
        match (code, said) {
            (Some(0), Some(true)) => LoginStanding::LoggedIn,
            (Some(0 | 1), Some(false)) => LoginStanding::LoggedOut,
            (code, _) if crate::login::missing(code) => LoginStanding::Missing,
            _ => LoginStanding::Unknown,
        }
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            command_probe: true,
            usage_limits: true,
            shell_bang: true,
        }
    }
    fn usage_url(&self) -> Option<&'static str> {
        Some("https://claude.ai/settings/usage")
    }
    fn commands(&self, context: AgentContext, dir: PathBuf) -> Probe<super::commands::Command> {
        Box::pin(async move {
            super::commands::probe(
                |args| asked(&context, args),
                &dir,
                super::commands::PROBE_TIMEOUT,
            )
            .await
        })
    }
    fn models_within(
        &self,
        context: AgentContext,
        dir: PathBuf,
        timeout: std::time::Duration,
    ) -> Probe<adroit_model::ProviderModel> {
        Box::pin(async move {
            super::models::probe(|args| launch_in(&context, args, Vec::new()), &dir, timeout).await
        })
    }
    fn usage(&self, context: AgentContext, home: PathBuf) -> Probe<super::usage::Limit> {
        Box::pin(async move {
            super::usage::probe(
                |args| asked(&context, args),
                &home,
                super::usage::PROBE_TIMEOUT,
            )
            .await
        })
    }
    fn resume_args(&self, context: &AgentContext, conversation: &str) -> Option<Vec<String>> {
        Some(super::resume_args(
            conversation,
            &options(&context.claude()),
        ))
    }
    fn past(
        &self,
        context: &AgentContext,
        home: &Path,
        dir: Option<&Path>,
    ) -> Vec<adroit_model::Past> {
        crate::kept_in(
            context,
            super::past::read(&super::places::projects(context, home), dir),
        )
    }
    fn environment(&self) -> Vec<(String, String)> {
        super::ENV
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }
    fn history(&self, context: &AgentContext, home: &Path, project: &Path) -> Vec<String> {
        super::history::read(context, home, project)
    }
}

/// Claude Code's options for a session as `sessions` says, each word trimmed
/// and empty tools dropped.
fn options(sessions: &SessionOptions) -> super::Options {
    super::Options {
        model: sessions.model.trim().to_string(),
        permission_mode: sessions.permission_mode.trim().to_string(),
        disallowed_tools: sessions
            .disallowed_tools
            .iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        read_only: sessions.read_only.as_ref().map(super::ReadOnly::protecting),
    }
}

/// What starts Claude Code with `args` to ask it something outside a console,
/// as `context` starts a session: the program, its arguments, and the
/// variables its launch adds.
fn asked(context: &AgentContext, args: Vec<String>) -> Started {
    crate::own_login::started(&Claude, context, args, Vec::new())
}
