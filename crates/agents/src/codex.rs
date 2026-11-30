use super::*;

mod commands;
mod models;
mod past;
mod rpc;
mod usage;

pub struct Codex;

/// What starts Codex's app server as `context` runs sessions, to ask it something.
fn app_server(context: &AgentContext) -> crate::Started {
    launch_in(context, vec!["app-server".into()], Vec::new())
}

impl AgentAdapter for Codex {
    fn agent(&self) -> Agent {
        Agent::Codex
    }

    fn instruction_args(&self, instructions: &str) -> Vec<String> {
        vec![
            "-c".into(),
            format!(
                "developer_instructions={}",
                serde_json::to_string(instructions).expect("serializable instructions")
            ),
        ]
    }

    // The app server takes its configuration as the interface does, as
    // overrides of its own, which every thread it starts or resumes runs in.
    fn driven_args(&self, context: &AgentContext) -> Result<Vec<String>, String> {
        let options = context.codex();
        let mut args = Vec::new();
        for (key, value) in [
            ("model", &options.model),
            ("model_reasoning_effort", &options.reasoning_effort),
            ("approval_policy", &options.approval_policy),
            ("sandbox_mode", &options.sandbox_mode),
        ] {
            if !value.trim().is_empty() {
                let value = serde_json::to_string(value.trim()).expect("a string serializes");
                args.extend(["-c".into(), format!("{key}={value}")]);
            }
        }
        Ok(args)
    }

    fn program(&self) -> String {
        "codex".into()
    }
    fn state_variable(&self) -> &'static str {
        "CODEX_HOME"
    }
    // Codex reads every `OPENAI_*` and `CODEX_*` it knows ahead of, or
    // beside, the login in its home; the home itself is set apart.
    fn denies(&self, name: &str) -> bool {
        name.starts_with("OPENAI_") || (name.starts_with("CODEX_") && name != "CODEX_HOME")
    }
    fn login_args(&self) -> Vec<String> {
        vec!["login".into()]
    }
    fn status_args(&self, _context: &AgentContext) -> Vec<String> {
        vec!["login".into(), "status".into()]
    }
    // Codex keys its MCP servers' OAuth tokens in the keychain by server
    // alone, so every home would share them; in a file they stay in the home.
    fn own_login_args(&self) -> Vec<String> {
        vec!["-c".into(), "mcp_oauth_credentials_store=\"file\"".into()]
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            command_probe: true,
            usage_limits: true,
            shell_bang: false,
        }
    }
    fn usage_url(&self) -> Option<&'static str> {
        Some("https://chatgpt.com/settings/usage")
    }
    fn commands(&self, context: AgentContext, dir: PathBuf) -> Probe<crate::commands::Command> {
        Box::pin(async move {
            commands::probe(app_server(&context), &dir, crate::commands::PROBE_TIMEOUT).await
        })
    }
    fn builtin_commands(&self) -> Vec<crate::commands::Command> {
        commands::builtins()
    }
    fn models_within(
        &self,
        context: AgentContext,
        dir: PathBuf,
        timeout: std::time::Duration,
    ) -> Probe<adroit_model::ProviderModel> {
        Box::pin(async move { models::probe(app_server(&context), &dir, timeout).await })
    }
    fn usage(&self, context: AgentContext, home: PathBuf) -> Probe<crate::usage::Limit> {
        Box::pin(async move {
            usage::probe(app_server(&context), &home, crate::usage::PROBE_TIMEOUT).await
        })
    }
    fn past(
        &self,
        context: &AgentContext,
        home: &Path,
        dir: Option<&Path>,
    ) -> Vec<adroit_model::Past> {
        crate::kept_in(context, past::read(&root(context, home), dir))
    }
    fn resume_args(&self, context: &AgentContext, conversation: &str) -> Option<Vec<String>> {
        let mut args = vec!["resume".into(), conversation.into()];
        args.extend(options(context));
        Some(args)
    }
}

/// Where Codex, started as `context` says, keeps its state: the login's
/// directory, else `CODEX_HOME` as the launch or adroit's own environment
/// sets it, else `.codex` in `home`.
fn root(context: &AgentContext, home: &Path) -> PathBuf {
    context
        .home
        .clone()
        .or_else(|| context.variable("CODEX_HOME"))
        .unwrap_or_else(|| home.join(".codex"))
}

/// How a session runs, as `context` says: what Codex is given ahead of a
/// prompt, whether it starts a conversation or resumes one.
fn options(context: &AgentContext) -> Vec<String> {
    let mut args = vec!["--no-alt-screen".into()];
    let options = context.codex();
    let model = options.model.trim();
    if !model.is_empty() {
        args.extend(["--model".into(), model.into()]);
    }
    let effort = options.reasoning_effort.trim();
    if !effort.is_empty() {
        args.extend([
            "-c".into(),
            format!(
                "model_reasoning_effort={}",
                serde_json::to_string(effort).unwrap()
            ),
        ]);
    }
    for (flag, value) in [
        ("--ask-for-approval", &options.approval_policy),
        ("--sandbox", &options.sandbox_mode),
    ] {
        if !value.trim().is_empty() {
            args.extend([flag.into(), value.trim().into()]);
        }
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversation_resumes_by_its_id_run_as_a_new_session_would_be() {
        let mut context = AgentContext::builtin(Agent::Codex);
        context.codex_mut().unwrap().model = "codex-model".into();
        context.codex_mut().unwrap().sandbox_mode = "read-only".into();
        assert_eq!(
            Codex.resume_args(&context, ID),
            Some(
                [
                    "resume",
                    ID,
                    "--no-alt-screen",
                    "--model",
                    "codex-model",
                    "--sandbox",
                    "read-only"
                ]
                .map(String::from)
                .to_vec()
            )
        );
    }

    const ID: &str = "019f7a4b-fee9-74d3-9977-5bc9bb134d11";

    #[test]
    fn codex_account_limits_are_available_to_the_overview() {
        assert!(Codex.capabilities().usage_limits);
    }

    #[test]
    fn codex_slash_completion_is_enabled() {
        assert!(Codex.capabilities().command_probe);
    }
}
