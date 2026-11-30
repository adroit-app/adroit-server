//! How a driven session takes part in delegation: the record delegation
//! keeps of it, what its agent is given to reach other sessions, and the
//! messages other sessions send it, which its driver is handed as prompts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use adroit_model::{Agent, AgentPermissions, MessageId, SessionCode, SessionId};
use serde::{Deserialize, Serialize};

use crate::delegation::app::with_store;
use crate::delegation::launch::{self, Delegation};
use crate::delegation::store::NewSession;
use crate::delegation::{Readiness, service};
use crate::environment::Environment;
use crate::settings::Settings;

/// A driven session's record in delegation, kept beside the session, so that
/// a work host that starts again records it no second time, and a driver
/// started again keeps its code.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kept {
    pub id: SessionId,
    pub code: SessionCode,
    /// The record of the session that opened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<SessionId>,
    /// The code of the session that opened it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_code: Option<SessionCode>,
    /// The profile of the user's settings it runs under.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The permissions it was started with; none for its profile's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<AgentPermissions>,
    /// Claude Code's own permission mode it was started in, over them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
}

/// Where this work host keeps delegation, the adroit its driven sessions
/// reach it through, and the environment they run in.
pub struct Delegating {
    pub root: PathBuf,
    pub program: PathBuf,
    pub environment: Option<Arc<Environment>>,
}

/// What a driven session is recorded with.
pub struct Recording<'a> {
    /// The id its client chose, which delegation knows it by.
    pub id: SessionId,
    pub agent: Agent,
    pub dir: &'a Path,
    pub name: String,
    /// Whether a person gave its name, which its agent then never changes.
    pub name_given: bool,
    pub model: Option<String>,
    pub parent: Option<SessionId>,
    /// The profile of the user's settings it runs under; the agent's
    /// default when none is named.
    pub profile: Option<adroit_model::profile::ProfileId>,
    /// What its agent may do; the profile's own when none is named, and
    /// the plain default for the default, whatever the profile says.
    pub permissions: Option<AgentPermissions>,
    /// Claude Code's own permission mode, over `permissions`.
    pub permission_mode: Option<String>,
    /// The agent's program the work host is told to start, for a profile
    /// whose launch names none.
    pub program: Option<PathBuf>,
}

/// What a driver is started with for its session to take part.
pub struct Launch {
    pub kept: Kept,
    /// The driver's own options.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// What the work host's own environment hands on to a driven session's
/// agent, for the adroit it runs to find this instance as the work host does.
const FORWARDED: [&str; 5] = [
    "ADROIT_INSTANCE",
    "ADROIT_WORK_INSTANCE",
    "XDG_STATE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
];

impl Delegating {
    /// The settings in force, in the environment the sessions run in.
    async fn settings(&self) -> Result<Settings, String> {
        self.within(crate::settings::try_load)
            .await
            .map(Settings::sane)
    }

    /// What `f` gives in the environment the sessions run in.
    async fn within<T>(&self, f: impl FnOnce() -> T) -> T {
        crate::environment::run(self.environment.clone(), async { f() }).await
    }

    /// Records the session `recording` names, ready for messages from the
    /// start, and says how its driver starts for it to take part.
    pub async fn record(&self, recording: Recording<'_>) -> Result<Launch, String> {
        let settings = self.settings().await?;
        let context = resolved(&settings, &recording)?;
        // Refused before anything is recorded.
        adroit_agents::adapter(recording.agent).driven_args(&context)?;
        let profile = context.profile.as_str().to_string();
        let new = NewSession {
            parent: recording.parent,
            agent: recording.agent,
            profile: context.profile.clone(),
            home: context.home.clone(),
            name: recording.name.clone(),
            cwd: recording.dir.to_path_buf(),
            launch: settings.clone(),
            model: recording.model.clone(),
            permissions: recording.permissions.clone().unwrap_or_default(),
            started_ms: crate::delegation::now_ms(),
            name_given: recording.name_given,
            code: None,
        };
        let id = recording.id;
        let (token, code, parent, parent_code) = with_store(&self.root, move |store| {
            // One recorded already is its driver started again: it keeps its
            // code and its opener.
            let token = store.register_as(id, new)?;
            // A driven agent takes a prompt at any time, as a follow-up.
            store.set_readiness(id, Readiness::Ready)?;
            let recorded = store.known(id)?;
            let parent_code = match recorded.parent {
                Some(parent) => store.session(parent)?.map(|parent| parent.code),
                None => None,
            };
            Ok((token, recorded.code, recorded.parent, parent_code))
        })
        .await
        .map_err(|error| error.to_string())?;
        let delegation = Delegation::new(id, parent, self.root.clone(), token);
        let told = instructions(&settings, &self.program, &recording);
        let (args, mut env) = given(
            &context,
            &self.program,
            &delegation,
            &told,
            &self.within(crate::paths::instance_state).await,
        )?;
        env.extend(delegation.environment());
        env.extend(FORWARDED.iter().filter_map(|name| {
            std::env::var(name)
                .ok()
                .map(|value| (name.to_string(), value))
        }));
        let own = self.environment.as_ref().map(|context| context.id.clone());
        if let Some(own) = own.or_else(|| std::env::var(crate::environment::ENV).ok()) {
            env.push((crate::environment::ENV.into(), own));
        }
        Ok(Launch {
            kept: Kept {
                id,
                code,
                parent,
                parent_code,
                profile: Some(profile),
                permissions: recording.permissions.clone(),
                permission_mode: recording.permission_mode.clone(),
            },
            args,
            env,
        })
    }

    /// The command, run in a terminal in its folder `dir`, that resumes the
    /// session `kept`'s `conversation` in its `agent`'s TUI as it was started:
    /// under its profile, with its permissions, `program` standing in for a
    /// launch that names none.
    pub async fn tui(
        &self,
        kept: &Kept,
        agent: Agent,
        dir: &Path,
        conversation: &str,
        program: Option<PathBuf>,
    ) -> Result<Vec<String>, String> {
        let settings = self.settings().await?;
        let profile = kept
            .profile
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(|error| format!("the profile is no profile id: {error}"))?;
        let recording = Recording {
            id: kept.id,
            agent,
            dir,
            name: String::new(),
            name_given: true,
            model: None,
            parent: kept.parent,
            profile,
            permissions: kept.permissions.clone(),
            permission_mode: kept.permission_mode.clone(),
            program,
        };
        let context = resolved(&settings, &recording)?;
        tui_command(&context, conversation)
    }

    /// The folder of its own the scratch session `id` runs in, under the
    /// scratch folder the user's settings name.
    pub async fn scratch(&self, id: &str) -> Result<PathBuf, String> {
        let settings = self.settings().await?;
        let root = self
            .within(|| crate::settings::scratch_folder(&settings, &crate::paths::home()))
            .await;
        crate::scratch::own_dir(&root, id).map_err(|error| {
            format!(
                "cannot make the scratch folder {}: {error}",
                root.join(id).display()
            )
        })
    }

    /// Records that the session `id` ended, if it was recorded at all.
    pub async fn end(&self, id: SessionId) {
        let ended = with_store(&self.root, move |store| match store.session(id)? {
            Some(_) => store.end(id),
            None => Ok(()),
        });
        if let Err(error) = ended.await {
            tracing::warn!(%id, %error, "cannot record a driven session as ended");
        }
    }

    /// What delegation holds of the session `id` while it has not ended.
    pub async fn kept(&self, id: SessionId) -> Option<Kept> {
        with_store(&self.root, move |store| {
            let Some(session) = store.session(id)?.filter(|session| !session.ended) else {
                return Ok(None);
            };
            let parent_code = match session.parent {
                Some(parent) => store.session(parent)?.map(|parent| parent.code),
                None => None,
            };
            Ok(Some(Kept {
                id,
                code: session.code,
                parent: session.parent,
                parent_code,
                profile: Some(session.profile.as_str().to_string()),
                // Recorded so, none and the default are one.
                permissions: (session.permissions != AgentPermissions::Default)
                    .then(|| session.permissions.clone()),
                permission_mode: None,
            }))
        })
        .await
        .ok()
        .flatten()
    }

    /// Records the conversation the agent of the session `id` holds, which
    /// tells its own conversation from its subagents'.
    pub async fn learn(&self, id: SessionId, conversation: String) {
        let learned = with_store(&self.root, move |store| {
            store.learn_conversation(id, &conversation)
        });
        if let Err(error) = learned.await {
            tracing::warn!(%id, %error, "cannot record a driven session's conversation");
        }
    }

    /// Names the session `id` anew, as `given` by a person or as its agent
    /// asks.
    pub async fn rename(
        &self,
        id: SessionId,
        name: String,
        given: bool,
    ) -> crate::delegation::Result<()> {
        with_store(&self.root, move |store| store.rename(id, &name, given)).await
    }

    /// The oldest message waiting for `id` but those `handed` to it already,
    /// as its agent reads it.
    pub async fn next(
        &self,
        id: SessionId,
        handed: Vec<MessageId>,
    ) -> crate::delegation::Result<Option<(MessageId, String)>> {
        let requests = self
            .settings()
            .await
            .is_ok_and(|settings| settings.delegation.requests);
        with_store(&self.root, move |store| {
            Ok(
                service::next_message_but(store, id, requests, &handed)?.map(
                    |(message, sender)| (message.id, service::envelope(&message, sender.as_ref())),
                ),
            )
        })
        .await
    }

    /// Records that the user wrote to the session `id` now.
    pub async fn wrote(&self, id: SessionId) {
        let now = crate::delegation::now_ms();
        if let Err(error) = with_store(&self.root, move |store| store.wrote(id, now)).await {
            tracing::warn!(%id, %error, "cannot record that the user wrote to a session");
        }
    }

    /// Records that `message` reached its recipient's agent.
    pub async fn delivered(&self, message: MessageId) -> crate::delegation::Result<()> {
        with_store(&self.root, move |store| store.delivered(message)).await
    }
}

/// Whether the session's agent is handed its messages by the driver's
/// prompts: Pi's are handed to it by the extension that gives it Adroit's
/// tools, which hears them itself.
pub fn delivered_by_prompts(agent: &str) -> bool {
    agent != Agent::Pi.key()
}

/// What every session is told, and, while its agent may name it, of its name.
fn instructions(settings: &Settings, program: &Path, recording: &Recording<'_>) -> String {
    let scratch = crate::scratch::holds(
        &crate::settings::scratch_folder(settings, &crate::paths::home()),
        recording.dir,
    );
    let told = launch::instructions(program, scratch);
    if settings.rename_sessions && !recording.name_given {
        format!("{told}\n\n{}", launch::naming(&recording.name))
    } else {
        told
    }
}

/// How the agent of `recording` runs: under its profile, as the user's
/// `settings` have it, with the permissions, the permission mode and the
/// model the start names over the profile's own options.
fn resolved(
    settings: &Settings,
    recording: &Recording<'_>,
) -> Result<adroit_agents::AgentContext, String> {
    let mut context =
        crate::programs::starting(settings, Some(recording.agent), recording.profile.as_ref())?;
    match &recording.permissions {
        None => {}
        Some(AgentPermissions::Default) => plain(&mut context),
        Some(permissions) => crate::execution::permit(&mut context, permissions, recording.dir)?,
    }
    if let (Some(mode), Some(options)) = (&recording.permission_mode, context.claude_mut()) {
        options.permission_mode = mode.clone();
    }
    if let Some(model) = &recording.model {
        if model.trim().is_empty() {
            return Err("the model is empty".into());
        }
        *context.options.model_mut() = model.trim().to_string();
    }
    if let Some(options) = context.pi_mut()
        && options.tools.iter().any(|tool| !tool.trim().is_empty())
    {
        // Pi leaves an MCP tool its list does not name inactive, so a session
        // given its tools would lose those it reaches other sessions with.
        options.tools.push(launch::TOOLS.into());
    }
    if let Some(program) = &recording.program
        && context.launch.command.is_empty()
    {
        context.launch.command = vec![program.display().to_string()];
    }
    Ok(context)
}

/// `context`'s options with no permissions of the profile's own: what its
/// agent may do is the agent's own default.
fn plain(context: &mut adroit_agents::AgentContext) {
    if let Some(options) = context.claude_mut() {
        options.permission_mode.clear();
        options.disallowed_tools.clear();
        options.read_only = None;
    }
    if let Some(options) = context.codex_mut() {
        options.approval_policy.clear();
        options.sandbox_mode.clear();
    }
    if let Some(options) = context.pi_mut() {
        options.tools.clear();
    }
    if let Some(options) = context.opencode_mut() {
        options.agent.clear();
        options.permissions.clear();
        options.auto = false;
    }
}

/// Variables, as a process is given them.
type Variables = Vec<(String, String)>;

/// The command, run in a terminal, that resumes `conversation` in the TUI of
/// the agent of `context` as its profile launches it and its options say:
/// its variables set by `env` ahead of it, as a command alone cannot carry
/// them.
fn tui_command(
    context: &adroit_agents::AgentContext,
    conversation: &str,
) -> Result<Vec<String>, String> {
    let agent = context.agent();
    let args = adroit_agents::adapter(agent)
        .resume_args(context, conversation)
        .ok_or_else(|| format!("{} cannot resume a conversation", agent.label()))?;
    let (program, args, env) = adroit_agents::launch_in(context, args, Vec::new());
    let mut command = Vec::new();
    if !env.is_empty() {
        command.push("env".to_string());
        command.extend(
            env.into_iter()
                .map(|(name, value)| format!("{name}={value}")),
        );
    }
    command.push(program);
    command.extend(args);
    Ok(command)
}

/// The driver's options and environment that run the agent of `context` as
/// its profile launches it, give it Adroit's MCP server, run as
/// `program mcp` for `delegation`, and `instructions`, with `state` the
/// instance's state, where Pi's extension is written.
fn given(
    context: &adroit_agents::AgentContext,
    program: &Path,
    delegation: &Delegation,
    instructions: &str,
    state: &Path,
) -> Result<(Vec<String>, Variables), String> {
    let agent = context.agent();
    let adapter = adroit_agents::adapter(agent);
    let mut args = adapter.driven_args(context)?;
    let mut options = Vec::new();
    match agent {
        // The driver writes Claude Code's MCP configuration itself; the
        // messages come as prompts, so the server is no channel.
        Agent::Claude => {
            args.extend(["--allowedTools".to_string(), launch::TOOLS.to_string()]);
            args.extend(adapter.instruction_args(instructions));
            options.extend(["--mcp".to_string(), program.display().to_string()]);
        }
        // Codex's own developer instructions are read from the app server the
        // driver runs, so the driver puts these after them.
        Agent::Codex => {
            args.extend(delegation.args(agent, program));
            options.extend(["--instructions".to_string(), instructions.to_string()]);
        }
        Agent::Pi => {
            args.extend(adapter.integration_args(program, state));
            args.extend(adapter.instruction_args(instructions));
        }
        // OpenCode's launch takes its configuration fragments into the one
        // variable its server reads them from.
        Agent::OpenCode => {
            args.extend(delegation.args(agent, program));
            args.extend(adapter.instruction_args(instructions));
        }
    }
    let (started, mut args, env) = adroit_agents::launch_in(context, args, Vec::new());
    if agent == Agent::OpenCode {
        // The driver sets it for its own client alone; a login of its own
        // would take it away, leaving the server open to anyone.
        adroit_agents::own_login::handing(&mut args, adroit_agents::opencode::SERVER_PASSWORD);
    }
    options.extend(["--program".to_string(), started]);
    options.extend(args.into_iter().flat_map(|arg| ["--arg".to_string(), arg]));
    Ok((options, env))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delegation() -> Delegation {
        Delegation::new(SessionId::new(), None, "/state".into(), "secret".into())
    }

    /// The values `options` hands the agent with `--arg`, in order.
    fn handed(options: &[String]) -> Vec<String> {
        options
            .windows(2)
            .filter(|pair| pair[0] == "--arg")
            .map(|pair| pair[1].clone())
            .collect()
    }

    /// The value `options` gives `flag`.
    fn option<'a>(options: &'a [String], flag: &str) -> &'a str {
        let at = options.iter().position(|o| o == flag).unwrap();
        &options[at + 1]
    }

    fn given_to(
        context: &adroit_agents::AgentContext,
        state: &Path,
    ) -> (Vec<String>, Vec<(String, String)>) {
        given(
            context,
            Path::new("/bin/adroit"),
            &delegation(),
            "told",
            state,
        )
        .unwrap()
    }

    fn builtin(agent: Agent) -> adroit_agents::AgentContext {
        adroit_agents::AgentContext::builtin(agent)
    }

    #[test]
    fn claude_code_is_given_adroit_s_server_its_tools_and_the_instructions_but_no_channel() {
        let (options, _) = given_to(&builtin(Agent::Claude), Path::new("/unused"));
        assert_eq!(option(&options, "--mcp"), "/bin/adroit");
        assert_eq!(option(&options, "--program"), "claude");
        assert_eq!(
            handed(&options),
            [
                "--allowedTools",
                launch::TOOLS,
                "--append-system-prompt",
                "told"
            ]
        );
        assert!(!options.join(" ").contains("--channel"), "{options:?}");
    }

    #[test]
    fn codex_is_given_adroit_s_server_as_configuration_and_the_instructions_to_its_thread() {
        let (options, _) = given_to(&builtin(Agent::Codex), Path::new("/unused"));
        let args = handed(&options);
        assert!(
            args.iter()
                .any(|arg| arg == "mcp_servers.adroit.command=\"/bin/adroit\""),
            "{args:?}"
        );
        assert_eq!(option(&options, "--instructions"), "told");
    }

    #[test]
    fn the_credential_is_in_no_driver_s_options() {
        let state = tempfile::tempdir().unwrap();
        for agent in [Agent::Claude, Agent::Codex, Agent::Pi] {
            let (options, env) = given_to(&builtin(agent), state.path());
            assert!(!options.join(" ").contains("secret"), "{options:?}");
            assert!(!format!("{env:?}").contains("secret"), "{env:?}");
        }
    }

    #[test]
    fn a_profile_s_launch_runs_the_agent_with_its_variables_and_its_wrapper() {
        let mut context = builtin(Agent::Codex);
        context.launch.command = vec!["/opt/wrap".into(), "--quiet".into()];
        context
            .launch
            .env
            .insert("CODEX_HOME".into(), "/work/codex".into());
        let (options, env) = given_to(&context, Path::new("/unused"));
        assert_eq!(option(&options, "--program"), "/opt/wrap");
        assert_eq!(handed(&options)[0], "--quiet");
        assert!(
            env.contains(&("CODEX_HOME".into(), "/work/codex".into())),
            "{env:?}"
        );
    }

    #[test]
    fn a_profile_through_the_shell_runs_the_agent_through_it() {
        let mut context = builtin(Agent::Codex);
        context.launch.via_shell = true;
        context.shell = "/bin/zsh".into();
        let (options, _) = given_to(&context, Path::new("/unused"));
        assert_eq!(option(&options, "--program"), "/bin/zsh");
        let args = handed(&options);
        assert_eq!(&args[..3], ["-l", "-i", "-c"]);
        assert!(args.contains(&"codex".to_string()), "{args:?}");
    }

    #[test]
    fn a_session_s_tui_resumes_its_conversation_under_its_profile_and_permissions() {
        let mut context = builtin(Agent::Codex);
        context
            .launch
            .env
            .insert("CODEX_HOME".into(), "/work/codex".into());
        context.codex_mut().unwrap().sandbox_mode = "read-only".into();
        let command = tui_command(&context, "th").unwrap();
        assert_eq!(
            &command[..5],
            ["env", "CODEX_HOME=/work/codex", "codex", "resume", "th"]
        );
        let joined = command.join(" ");
        assert!(joined.contains("--sandbox read-only"), "{joined}");
    }

    #[test]
    fn a_session_s_tui_in_a_login_of_its_own_runs_there() {
        let home = tempfile::tempdir().unwrap();
        let mut context = builtin(Agent::Claude);
        context.home = Some(home.path().join("work"));
        context.adroit = "/bin/adroit".into();
        let command = tui_command(&context, "c-1").unwrap();
        let at = command
            .iter()
            .position(|word| word == "/bin/adroit")
            .unwrap();
        assert!(
            command[..at].iter().skip(1).all(|word| word.contains('=')),
            "{command:?}"
        );
        assert_eq!(command[at + 1], adroit_agents::own_login::SUBCOMMAND);
        assert!(
            command.ends_with(&["--resume".into(), "c-1".into()]),
            "{command:?}"
        );
    }

    #[test]
    fn a_driven_opencode_in_a_login_of_its_own_is_handed_the_password_of_its_server() {
        let home = tempfile::tempdir().unwrap();
        let mut context = builtin(Agent::OpenCode);
        context.home = Some(home.path().join("work"));
        context.adroit = "/bin/adroit".into();
        let state = tempfile::tempdir().unwrap();
        let (options, _) = given_to(&context, state.path());
        let args = handed(&options);
        let at = args.iter().position(|arg| arg == "--hand").expect("handed");
        assert_eq!(args[at + 1], adroit_agents::opencode::SERVER_PASSWORD);
        let login = args
            .iter()
            .position(|arg| arg == adroit_agents::own_login::SUBCOMMAND)
            .unwrap();
        assert!(at > login, "{args:?}");
    }

    #[test]
    fn a_profile_with_a_login_of_its_own_runs_the_agent_in_it() {
        let home = tempfile::tempdir().unwrap();
        let mut context = builtin(Agent::Claude);
        context.home = Some(home.path().join("work"));
        context.adroit = "/bin/adroit".into();
        let (options, _) = given_to(&context, Path::new("/unused"));
        assert_eq!(option(&options, "--program"), "/bin/adroit");
        let args = handed(&options);
        assert_eq!(args[0], adroit_agents::own_login::SUBCOMMAND);
        assert!(
            args.contains(&home.path().join("work").display().to_string()),
            "{args:?}"
        );
    }

    fn settings() -> Settings {
        Settings::parse(
            "[[profiles]]\nid = \"claude\"\nagent = \"claude\"\n\n[[profiles]]\nid = \"careful\"\nagent = \"claude\"\n[profiles.claude]\npermission_mode = \"plan\"\ndisallowed_tools = [\"Bash\"]\n",
        )
        .unwrap()
    }

    fn recording(
        profile: Option<&str>,
        permissions: Option<AgentPermissions>,
    ) -> Recording<'static> {
        Recording {
            id: SessionId::new(),
            agent: Agent::Claude,
            dir: Path::new("/repo"),
            name: "fix".into(),
            name_given: false,
            model: None,
            parent: None,
            profile: profile.map(|profile| profile.parse().unwrap()),
            permissions,
            permission_mode: None,
            program: None,
        }
    }

    #[test]
    fn no_profile_is_the_agent_s_default_and_one_named_is_that_profile() {
        let settings = settings();
        let default = resolved(&settings, &recording(None, None)).unwrap();
        assert_eq!(
            default.profile,
            adroit_model::profile::ProfileId::builtin(Agent::Claude)
        );
        let named = resolved(&settings, &recording(Some("careful"), None)).unwrap();
        assert_eq!(named.profile.as_str(), "careful");
        let missing = resolved(&settings, &recording(Some("gone"), None)).unwrap_err();
        assert!(missing.contains("gone"), "{missing}");
    }

    #[test]
    fn no_permissions_keep_the_profile_s_and_the_default_ones_are_the_plain_default() {
        let settings = settings();
        let own = resolved(&settings, &recording(Some("careful"), None)).unwrap();
        assert_eq!(
            (
                own.claude().permission_mode.as_str(),
                own.claude().disallowed_tools.clone()
            ),
            ("plan", vec!["Bash".to_string()])
        );
        let plain = resolved(
            &settings,
            &recording(Some("careful"), Some(AgentPermissions::Default)),
        )
        .unwrap();
        assert_eq!(
            (
                plain.claude().permission_mode.as_str(),
                plain.claude().disallowed_tools.len()
            ),
            ("", 0)
        );
        let read_only = resolved(
            &settings,
            &recording(None, Some(AgentPermissions::ReadOnly)),
        )
        .unwrap();
        assert!(read_only.claude().read_only.is_some());
    }

    /// What the driver of `agent`'s session asked `permissions` is started
    /// with: its options, and its environment.
    fn driven_with(
        agent: Agent,
        permissions: AgentPermissions,
    ) -> (Vec<String>, Vec<(String, String)>) {
        let mut asked = recording(None, Some(permissions));
        asked.agent = agent;
        let context = resolved(&Settings::default(), &asked).unwrap();
        let state = tempfile::tempdir().unwrap();
        given_to(&context, state.path())
    }

    #[test]
    fn a_read_only_claude_code_is_denied_its_editing_tools_and_writes_to_its_folder() {
        let (options, _) = driven_with(Agent::Claude, AgentPermissions::ReadOnly);
        let args = handed(&options);
        let denied = &args[args.iter().position(|a| a == "--disallowedTools").unwrap() + 1];
        assert!(
            denied.contains("Edit") && denied.contains("Write"),
            "{denied}"
        );
        assert!(args.iter().any(|a| a == "--settings"), "{args:?}");
    }

    #[test]
    fn a_read_only_pi_is_given_the_tools_that_read_and_adroit_s() {
        let (options, _) = driven_with(Agent::Pi, AgentPermissions::ReadOnly);
        let args = handed(&options);
        let tools = &args[args.iter().position(|a| a == "--tools").unwrap() + 1];
        assert_eq!(
            tools,
            &format!(
                "{},{}",
                adroit_agents::pi::READ_ONLY_TOOLS.join(","),
                launch::TOOLS
            )
        );
    }

    #[test]
    fn custom_permissions_of_another_agent_are_refused() {
        let codex = adroit_model::CustomPermissions::Codex {
            approval_policy: "never".into(),
            sandbox_mode: "read-only".into(),
        };
        let asked = recording(None, Some(AgentPermissions::Custom(Box::new(codex))));
        assert!(resolved(&Settings::default(), &asked).is_err());
    }

    #[test]
    fn a_permission_mode_named_wins_over_the_permissions() {
        let mut asked = recording(Some("careful"), Some(AgentPermissions::ReadOnly));
        asked.permission_mode = Some("acceptEdits".into());
        let context = resolved(&settings(), &asked).unwrap();
        assert_eq!(context.claude().permission_mode, "acceptEdits");
    }

    #[test]
    fn the_program_the_work_host_is_told_of_stands_in_for_a_launch_naming_none() {
        let mut asked = recording(None, None);
        asked.program = Some("/fake/claude".into());
        let context = resolved(&settings(), &asked).unwrap();
        assert_eq!(context.launch.command, ["/fake/claude"]);
    }

    #[test]
    fn only_pi_hears_its_messages_through_its_own_extension() {
        for agent in Agent::ALL {
            assert_eq!(delivered_by_prompts(agent.key()), agent != Agent::Pi);
        }
    }
}
