//! How a driven session takes part in delegation: the record delegation
//! keeps of it, what its agent is given to reach other sessions, and the
//! messages other sessions send it, which its driver is handed as prompts.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use adroit_model::{Agent, MessageId, SessionCode, SessionId};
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
        let context = crate::programs::starting(
            &settings,
            Some(recording.agent),
            recording.profile.as_ref(),
        )?;
        let profile = context.profile.as_str().to_string();
        let new = NewSession {
            parent: recording.parent,
            agent: recording.agent,
            profile: context.profile,
            home: context.home,
            name: recording.name.clone(),
            cwd: recording.dir.to_path_buf(),
            launch: settings.clone(),
            model: recording.model.clone(),
            permissions: Default::default(),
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
            recording.agent,
            &self.program,
            &delegation,
            &told,
            &self.within(crate::paths::instance_state).await,
        );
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
            },
            args,
            env,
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

/// The driver's options and environment that give `agent` Adroit's MCP
/// server, run as `program mcp` for `delegation`, and `instructions`, with
/// `state` the instance's state, where Pi's extension is written.
fn given(
    agent: Agent,
    program: &Path,
    delegation: &Delegation,
    instructions: &str,
    state: &Path,
) -> (Vec<String>, Vec<(String, String)>) {
    let adapter = adroit_agents::adapter(agent);
    let passed = |args: Vec<String>| -> Vec<String> {
        args.into_iter()
            .flat_map(|arg| ["--arg".to_string(), arg])
            .collect()
    };
    match agent {
        // The driver writes Claude Code's MCP configuration itself; the
        // messages come as prompts, so the server is no channel.
        Agent::Claude => {
            let mut args = vec!["--allowedTools".to_string(), launch::TOOLS.to_string()];
            args.extend(adapter.instruction_args(instructions));
            let mut options = vec!["--mcp".to_string(), program.display().to_string()];
            options.extend(passed(args));
            (options, Vec::new())
        }
        // Codex's own developer instructions are read from the app server the
        // driver runs, so the driver puts these after them.
        Agent::Codex => {
            let mut options = passed(delegation.args(agent, program));
            options.extend(["--instructions".to_string(), instructions.to_string()]);
            (options, Vec::new())
        }
        Agent::Pi => {
            let mut args = adapter.integration_args(program, state);
            args.extend(adapter.instruction_args(instructions));
            (passed(args), Vec::new())
        }
        // OpenCode's server takes them only in its configuration.
        Agent::OpenCode => {
            let mut args = delegation.args(agent, program);
            args.extend(adapter.instruction_args(instructions));
            let env = adroit_agents::opencode::config_variable(args);
            (Vec::new(), env.into_iter().collect())
        }
    }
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

    #[test]
    fn claude_code_is_given_adroit_s_server_its_tools_and_the_instructions_but_no_channel() {
        let (options, env) = given(
            Agent::Claude,
            Path::new("/bin/adroit"),
            &delegation(),
            "told",
            Path::new("/unused"),
        );
        let at = options.iter().position(|o| o == "--mcp").unwrap();
        assert_eq!(options[at + 1], "/bin/adroit");
        let args = handed(&options);
        assert_eq!(
            args,
            [
                "--allowedTools",
                launch::TOOLS,
                "--append-system-prompt",
                "told"
            ]
        );
        assert!(!options.join(" ").contains("--channel"), "{options:?}");
        assert!(env.is_empty());
    }

    #[test]
    fn codex_is_given_adroit_s_server_as_configuration_and_the_instructions_to_its_thread() {
        let (options, _) = given(
            Agent::Codex,
            Path::new("/bin/adroit"),
            &delegation(),
            "told",
            Path::new("/unused"),
        );
        let args = handed(&options);
        assert!(
            args.iter()
                .any(|arg| arg == "mcp_servers.adroit.command=\"/bin/adroit\""),
            "{args:?}"
        );
        let at = options.iter().position(|o| o == "--instructions").unwrap();
        assert_eq!(options[at + 1], "told");
    }

    #[test]
    fn the_credential_is_in_no_driver_s_options() {
        let state = tempfile::tempdir().unwrap();
        for agent in [Agent::Claude, Agent::Codex, Agent::Pi] {
            let (options, env) = given(
                agent,
                Path::new("/bin/adroit"),
                &delegation(),
                "told",
                state.path(),
            );
            assert!(!options.join(" ").contains("secret"), "{options:?}");
            assert!(!format!("{env:?}").contains("secret"), "{env:?}");
        }
    }

    #[test]
    fn only_pi_hears_its_messages_through_its_own_extension() {
        for agent in Agent::ALL {
            assert_eq!(delivered_by_prompts(agent.key()), agent != Agent::Pi);
        }
    }
}
