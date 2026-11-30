//! The agents adroit drives, each behind one adapter: how it is started, in
//! its profile's login and as its options say, and asked things beside its
//! sessions.

mod child;
pub mod claude;
mod codex;
pub mod commands;
mod integration;
pub mod links;
pub mod login;
pub mod opencode;
pub mod own_login;
pub mod pi;
#[cfg(test)]
mod testing;
mod time;
pub mod usage;
pub use own_login::conflict;

use adroit_model::Agent;
use adroit_model::config::{CodexOptions, Launch, OpenCodeOptions, PiOptions, SessionOptions};
use adroit_model::profile::{AgentOptions, AgentProfile, ProfileId};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A command that starts an agent: the program, its arguments and the
/// variables set for it. What asks an agent something takes a way to make
/// one from the arguments it needs, so it starts as the user has sessions
/// start.
pub type Started = (String, Vec<String>, Vec<(String, String)>);

/// What the command `started` runs in `dir`, its input closed, printed and
/// how it ended; `None` when it had not ended within `timeout` or could not
/// be waited for, and is killed.
pub(crate) async fn output(
    (program, args, env): Started,
    dir: &Path,
    timeout: Duration,
) -> std::io::Result<Option<std::process::Output>> {
    use std::process::Stdio;
    let child = tokio::process::Command::new(program)
        .args(args)
        .envs(env)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    Ok(tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .ok()
        .and_then(Result::ok))
}

/// `pasts` as the conversations kept in `context`'s login, which a
/// resume starts from its profile.
pub(crate) fn kept_in(
    context: &AgentContext,
    pasts: Vec<adroit_model::Past>,
) -> Vec<adroit_model::Past> {
    pasts
        .into_iter()
        .map(|past| adroit_model::Past {
            home: context.home.clone(),
            profile: context.profile.clone(),
            profile_name: context.profile_name.clone(),
            ..past
        })
        .collect()
}

/// `program` as a shell reads it back as one word, for what tells an agent
/// the command to run.
pub fn shell_word(program: impl AsRef<Path>) -> String {
    let word = program.as_ref().to_string_lossy();
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
    {
        word.into_owned()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// What an adapter is handed to start its agent, or ask it something, rather
/// than reading the context itself: one profile, with the login it runs in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentContext {
    pub profile: ProfileId,
    /// What the profile is called.
    pub profile_name: String,
    /// The state directory of the profile's own login, exactly as the
    /// settings write it; none in the agent's own environment.
    pub home: Option<PathBuf>,
    /// The shell a program started through the shell runs in.
    pub shell: String,
    /// The adroit program a login of its own starts the agent's program
    /// through, as the last step before it: the one running, unless
    /// told otherwise.
    pub adroit: PathBuf,
    pub launch: Launch,
    pub options: AgentOptions,
}

impl AgentContext {
    /// `profile` run in its login, through `shell`.
    pub fn new(profile: &AgentProfile, shell: impl Into<String>) -> Self {
        Self {
            profile: profile.id.clone(),
            profile_name: profile.label().to_string(),
            home: profile.home.clone(),
            shell: shell.into(),
            adroit: std::env::current_exe().unwrap_or_else(|_| "adroit".into()),
            launch: profile.launch.clone(),
            options: profile.options.clone(),
        }
    }

    /// The profile adroit comes with for `agent`, in its own environment.
    pub fn builtin(agent: Agent) -> Self {
        Self::new(&AgentProfile::builtin(agent), "")
    }

    pub fn agent(&self) -> Agent {
        self.options.agent()
    }

    /// The path the variable `name` holds as the agent is started: as the
    /// launch sets it, else as adroit's own environment does.
    pub(crate) fn variable(&self, name: &str) -> Option<PathBuf> {
        self.launch
            .env
            .get(name)
            .map(PathBuf::from)
            .or_else(|| std::env::var_os(name).map(PathBuf::from))
    }

    /// Claude Code's options; nothing chosen for a profile of another agent.
    pub fn claude(&self) -> SessionOptions {
        self.options.claude().cloned().unwrap_or_default()
    }

    pub fn claude_mut(&mut self) -> Option<&mut SessionOptions> {
        self.options.claude_mut()
    }

    /// Codex's options; nothing chosen for a profile of another agent.
    pub fn codex(&self) -> CodexOptions {
        self.options.codex().cloned().unwrap_or_default()
    }

    pub fn codex_mut(&mut self) -> Option<&mut CodexOptions> {
        self.options.codex_mut()
    }

    /// Pi's options; nothing chosen for a profile of another agent.
    pub fn pi(&self) -> PiOptions {
        self.options.pi().cloned().unwrap_or_default()
    }

    pub fn pi_mut(&mut self) -> Option<&mut PiOptions> {
        self.options.pi_mut()
    }

    /// OpenCode's options; nothing chosen for a profile of another agent.
    pub fn opencode(&self) -> OpenCodeOptions {
        self.options.opencode().cloned().unwrap_or_default()
    }

    pub fn opencode_mut(&mut self) -> Option<&mut OpenCodeOptions> {
        self.options.opencode_mut()
    }
}

/// What a session learned from its agent's listing, kept on the session so a
/// window opened later knows it too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Learned {
    /// The conversation the session's process moved to.
    Conversation(String),
    /// The process that holds the session's conversation.
    Pid(u32),
}

/// Optional integrations beyond the shared terminal and prompt.
pub struct Capabilities {
    pub command_probe: bool,
    pub usage_limits: bool,
    pub shell_bang: bool,
}

type Probe<T> = std::pin::Pin<Box<dyn std::future::Future<Output = Option<Vec<T>>> + Send>>;

/// A terminal agent owns its arguments, environment and optional integrations.
pub trait AgentAdapter: Sync {
    /// The agent this adapter starts, asks and reads.
    fn agent(&self) -> Agent;

    /// Arguments that add Adroit's `instructions` to the agent's own.
    fn instruction_args(&self, instructions: &str) -> Vec<String>;

    /// The arguments that run the agent as `context`'s options say when a
    /// driver drives it through its own protocol, put ahead of the driver's
    /// own; refused for an option a driven agent cannot take.
    fn driven_args(&self, context: &AgentContext) -> Result<Vec<String>, String>;

    fn program(&self) -> String;
    /// The variable naming the directory the agent's program keeps its
    /// state in, which a login of its own sets.
    fn state_variable(&self) -> &'static str;
    /// Whether a login of its own removes `name`, a variable known to
    /// carry a login or to move the agent's state, or one of their families,
    /// even when a shell's startup files set it again.
    fn denies(&self, name: &str) -> bool;
    /// What a login of its own in `home` sets last, which the profile's
    /// launch cannot set: the state variable naming `home`, unless the agent
    /// keeps its state in more than one place.
    fn own_login_variables(&self, home: &Path) -> Vec<(String, String)> {
        vec![(self.state_variable().into(), home.display().to_string())]
    }
    /// Whether a login of its own removes `name` from what the agent
    /// inherits, unless the profile's launch sets it: those it
    /// [denies](AgentAdapter::denies), unless the agent reads credentials
    /// from more variables than a list of them could keep up with, and only
    /// those known to be harmless are left.
    fn removes(&self, name: &str) -> bool {
        self.denies(name)
    }
    /// The variables a login of its own sets whose values from outside
    /// it are kept as well, under [`login::OUTSIDE`], for what the agent
    /// runs to be given back.
    fn kept_outside(&self) -> &'static [&'static str] {
        &[]
    }
    /// What starts the CLI's own login, which the user goes through in a
    /// terminal.
    fn login_args(&self) -> Vec<String>;
    /// What asks the CLI whether `context`'s login is logged in, without
    /// logging in or out.
    fn status_args(&self, context: &AgentContext) -> Vec<String>;
    /// Whether the CLI is logged in, as it answered [`AgentAdapter::status_args`]
    /// with the exit status `code` and `out` on its output.
    fn standing(&self, code: Option<i32>, _out: &str) -> adroit_model::profile::LoginStanding {
        login::by_status(code)
    }
    /// What a login of its own starts the program with, ahead of
    /// adroit's arguments.
    fn own_login_args(&self) -> Vec<String> {
        Vec::new()
    }
    /// What starts the agent with `args` as `context` says: the program,
    /// its arguments, and `env` with the agent's own variables and then the
    /// launch's, in the state directory of `context`'s login.
    fn launch(
        &self,
        context: &AgentContext,
        args: Vec<String>,
        env: Vec<(String, String)>,
    ) -> crate::Started {
        let env = env.into_iter().chain(self.environment()).collect();
        own_login::started(self, context, args, env)
    }
    fn capabilities(&self) -> Capabilities;
    fn usage_url(&self) -> Option<&'static str> {
        None
    }
    fn builtin_commands(&self) -> Vec<crate::commands::Command> {
        Vec::new()
    }
    fn commands(&self, _context: AgentContext, _dir: PathBuf) -> Probe<crate::commands::Command> {
        Box::pin(async { None })
    }
    /// The models the provider accepts, asked of it in `dir` as `context` starts it.
    fn models(&self, context: AgentContext, dir: PathBuf) -> Probe<adroit_model::ProviderModel> {
        self.models_within(context, dir, crate::commands::PROBE_TIMEOUT)
    }
    /// [`AgentAdapter::models`], given up after `timeout`.
    fn models_within(
        &self,
        _context: AgentContext,
        _dir: PathBuf,
        _timeout: std::time::Duration,
    ) -> Probe<adroit_model::ProviderModel> {
        Box::pin(async { None })
    }
    fn usage(&self, _context: AgentContext, _home: PathBuf) -> Probe<crate::usage::Limit> {
        Box::pin(async { None })
    }
    /// The arguments that continue the conversation `conversation` in a new
    /// session, run as `context` says; none for an agent that cannot.
    fn resume_args(&self, _context: &AgentContext, _conversation: &str) -> Option<Vec<String>> {
        None
    }
    /// The conversations the agent kept that ran in `dir`, or in any
    /// directory when none is given, `home` being the user's home.
    fn past(
        &self,
        _context: &AgentContext,
        _home: &Path,
        _dir: Option<&Path>,
    ) -> Vec<adroit_model::Past> {
        Vec::new()
    }
    /// Arguments that tie the agent to adroit, `program` being adroit's own
    /// command and `state` the folder this instance keeps its state in, where
    /// what the agent loads may be written.
    fn integration_args(&self, _program: &Path, _state: &Path) -> Vec<String> {
        Vec::new()
    }
    fn environment(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The prompts sent in `project` that the agent keeps to recall, as
    /// `context`'s login keeps them, `home` being the user's home.
    fn history(&self, _context: &AgentContext, _home: &Path, _project: &Path) -> Vec<String> {
        Vec::new()
    }
}

pub fn adapter(agent: Agent) -> &'static dyn AgentAdapter {
    match agent {
        Agent::Claude => &claude::Claude,
        Agent::Codex => &codex::Codex,
        Agent::Pi => &pi::Pi,
        Agent::OpenCode => &opencode::OpenCode,
    }
}

/// What starts the agent of `context` with `args`, as `context` says.
pub fn launch_in(
    context: &AgentContext,
    args: Vec<String>,
    env: Vec<(String, String)>,
) -> crate::Started {
    adapter(context.agent()).launch(context, args, env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{program, started};
    use adroit_model::Agent;

    #[test]
    fn each_agent_s_adapter_names_its_agent() {
        for agent in [Agent::Claude, Agent::Codex, Agent::Pi, Agent::OpenCode] {
            assert_eq!(adapter(agent).agent(), agent);
        }
    }

    #[test]
    fn a_variable_is_the_launch_s_before_adroit_s_own() {
        let mut context = AgentContext::builtin(Agent::Codex);
        assert_eq!(
            context.variable("HOME"),
            std::env::var_os("HOME").map(PathBuf::from)
        );
        assert_eq!(context.variable("ADROIT_TEST_NEVER_SET"), None);
        context
            .launch
            .env
            .insert("HOME".into(), "/launch/home".into());
        assert_eq!(context.variable("HOME"), Some("/launch/home".into()));
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "fakes the agent with a shell script")]
    async fn a_command_run_to_its_end_gives_its_status_and_what_it_printed() {
        let (dir, p) = program("cli", "pwd\necho oops >&2\nexit 3");
        let out = output(started(&p, &[]), dir.path(), Duration::from_secs(5))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out.status.code(), Some(3));
        let printed = String::from_utf8_lossy(&out.stdout).into_owned();
        assert_eq!(
            Path::new(printed.trim()).canonicalize().unwrap(),
            dir.path().canonicalize().unwrap()
        );
    }

    #[tokio::test]
    #[cfg_attr(windows, ignore = "fakes the agent with a shell script")]
    async fn a_command_that_does_not_end_in_time_gives_nothing() {
        let (dir, p) = program("cli", "exec sleep 30");
        let out = output(started(&p, &[]), dir.path(), Duration::from_millis(200)).await;
        assert!(matches!(out, Ok(None)));
    }

    #[tokio::test]
    async fn a_command_that_cannot_start_says_why() {
        let missing = started(Path::new("/nonexistent/adroit-test-cli"), &[]);
        let out = output(missing, Path::new("/"), Duration::from_secs(5)).await;
        assert!(matches!(out, Err(e) if e.kind() == std::io::ErrorKind::NotFound));
    }

    #[test]
    fn each_agent_starts_as_its_own_launch_says_its_variables_under_the_launch_s() {
        let context = AgentContext {
            launch: Launch {
                command: vec!["/opt/codex".into()],
                env: [("CODEX_HOME".to_string(), "/c".to_string())].into(),
                ..Launch::default()
            },
            ..AgentContext::builtin(Agent::Codex)
        };
        let (program, args, env) = launch_in(&context, vec!["exec".into()], Vec::new());
        assert_eq!(
            (program.as_str(), args),
            ("/opt/codex", vec!["exec".to_string()])
        );
        assert_eq!(env, [("CODEX_HOME".to_string(), "/c".to_string())]);
        let (program, _, env) = adapter(Agent::Claude).launch(
            &AgentContext {
                shell: "/bin/zsh".into(),
                ..AgentContext::builtin(Agent::Claude)
            },
            Vec::new(),
            vec![("A".into(), "1".into())],
        );
        assert_eq!(program, crate::claude::claude_program());
        assert_eq!(env.first(), Some(&("A".to_string(), "1".to_string())));
        assert_eq!(env.len(), 1 + crate::claude::ENV.len());
    }

    #[test]
    fn usage_settings_open_the_account_page_for_each_agent() {
        assert_eq!(
            adapter(Agent::Claude).usage_url(),
            Some("https://claude.ai/settings/usage")
        );
        assert_eq!(
            adapter(Agent::Codex).usage_url(),
            Some("https://chatgpt.com/settings/usage")
        );
    }

    #[test]
    fn a_driven_claude_code_takes_its_profile_s_options_as_its_interface_does() {
        let mut context = AgentContext::builtin(Agent::Claude);
        let options = context.claude_mut().unwrap();
        options.permission_mode = "acceptEdits".into();
        options.disallowed_tools = vec!["Bash".into(), "WebFetch".into()];
        let args = adapter(Agent::Claude).driven_args(&context).unwrap();
        assert_eq!(
            args,
            [
                "--permission-mode",
                "acceptEdits",
                "--disallowedTools",
                "Bash,WebFetch"
            ]
        );
    }

    #[test]
    fn a_driven_codex_takes_its_profile_s_options_as_overrides_of_its_app_server() {
        let mut context = AgentContext::builtin(Agent::Codex);
        let options = context.codex_mut().unwrap();
        options.model = "gpt-6".into();
        options.approval_policy = "never".into();
        options.sandbox_mode = "read-only".into();
        let args = adapter(Agent::Codex).driven_args(&context).unwrap();
        assert_eq!(
            args,
            [
                "-c",
                "model=\"gpt-6\"",
                "-c",
                "approval_policy=\"never\"",
                "-c",
                "sandbox_mode=\"read-only\""
            ]
        );
    }

    #[test]
    fn a_driven_pi_takes_its_profile_s_options_but_no_interface_to_draw() {
        let mut context = AgentContext::builtin(Agent::Pi);
        context.pi_mut().unwrap().tools = vec!["read".into(), "grep".into()];
        let args = adapter(Agent::Pi).driven_args(&context).unwrap();
        assert_eq!(args, ["--tools", "read,grep"]);
    }

    #[test]
    fn a_driven_opencode_takes_its_profile_s_options_as_configuration_and_cannot_approve_alone() {
        let mut context = AgentContext::builtin(Agent::OpenCode);
        context.opencode_mut().unwrap().agent = "plan".into();
        let args = adapter(Agent::OpenCode).driven_args(&context).unwrap();
        let (_, config) = crate::opencode::config_variable(args).unwrap();
        assert!(config.contains("\"default_agent\":\"plan\""), "{config}");
        context.opencode_mut().unwrap().auto = true;
        let refused = adapter(Agent::OpenCode).driven_args(&context).unwrap_err();
        assert!(refused.contains("auto"), "{refused}");
    }
}
