use super::*;
use adroit_model::config::OpenCodeOptions;
use adroit_model::profile::{AgentOptions, LoginStanding};

fn with(options: OpenCodeOptions) -> AgentContext {
    AgentContext {
        options: AgentOptions::OpenCode(options),
        ..AgentContext::builtin(Agent::OpenCode)
    }
}

/// What OpenCode is started with for `args`: its arguments, and the
/// configuration it is handed for the run, if any.
fn launched(context: &AgentContext, args: Vec<String>) -> (Vec<String>, Option<Value>) {
    let (_, args, env) = OpenCode.launch(context, args, Vec::new());
    let config = env
        .iter()
        .find(|(name, _)| name == CONFIG)
        .map(|(_, value)| serde_json::from_str(value).unwrap());
    (args, config)
}

#[test]
fn a_conversation_resumes_by_its_id_run_as_a_new_session_would_be() {
    let context = with(OpenCodeOptions {
        model: "fake/slow".into(),
        ..OpenCodeOptions::default()
    });
    let (args, config) = launched(&context, OpenCode.resume_args(&context, "ses_old").unwrap());
    assert_eq!(args, ["--standalone", "--session", "ses_old"]);
    assert_eq!(config, Some(json!({"model": "fake/slow"})));
}

#[test]
fn every_fragment_of_configuration_is_merged_into_one_and_the_launch_s_own_kept_under_it() {
    let mut context = AgentContext::builtin(Agent::OpenCode);
    context.launch.env.insert(
        CONFIG.into(),
        r#"{"providers":{"ollama":{"settings":{"baseURL":"http://h/v1"}}},"permissions":[{"action":"*","resource":"*","effect":"ask"}],"model":"mine/m"}"#.into(),
    );
    let args = [
        config_args(json!({"plugins": ["/p"], "model": "ours/m"})),
        vec!["--standalone".into()],
        config_args(json!({"plugins": ["/q"], "permissions": [{"action":"adroit_*","resource":"*","effect":"allow"}]})),
        vec![FRAGMENT.into(), "not json".into()],
    ]
    .concat();
    let (args, config) = launched(&context, args);
    assert_eq!(args, ["--standalone"]);
    let rules = json!([
        {"action":"*","resource":"*","effect":"ask"},
        {"action":"adroit_*","resource":"*","effect":"allow"}
    ]);
    assert_eq!(
        config,
        Some(json!({
            "providers": {"ollama": {"settings": {"baseURL": "http://h/v1"}}},
            "permissions": rules,
            "agents": {"build": {"permissions": rules}},
            "model": "ours/m",
            "plugins": ["/p", "/q"],
        }))
    );
}

#[test]
fn opencode_is_logged_in_once_it_lists_any_connection() {
    let standing = |code, out: &str| OpenCode.standing(Some(code), out);
    assert_eq!(standing(0, "[]\n"), LoginStanding::LoggedOut);
    assert_eq!(
        standing(
            0,
            r#"[{"id":"anthropic","name":"Anthropic","connections":[{"type":"credential","id":"cred_1","label":"me","method":"oauth"}]}]"#
        ),
        LoginStanding::LoggedIn
    );
    assert_eq!(
        standing(
            0,
            r#"[{"id":"openai","name":"OpenAI","connections":[{"type":"env","name":"OPENAI_API_KEY"}]}]"#
        ),
        LoginStanding::LoggedIn
    );
    assert_eq!(standing(1, ""), LoginStanding::Unknown);
    assert_eq!(
        standing(0, "No authenticated integrations"),
        LoginStanding::Unknown
    );
    assert_eq!(standing(127, ""), LoginStanding::Missing);
}

#[test]
#[cfg_attr(windows, ignore = "written with Unix paths")]
fn a_login_of_its_own_keeps_every_root_of_opencode_s_in_its_home() {
    let set = OpenCode.own_login_variables(Path::new("/w/oc"));
    assert_eq!(
        set,
        [
            ("XDG_CONFIG_HOME", "/w/oc/config"),
            ("XDG_DATA_HOME", "/w/oc/data"),
            ("XDG_STATE_HOME", "/w/oc/state"),
            ("XDG_CACHE_HOME", "/w/oc/cache"),
            ("TMPDIR", "/w/oc/tmp"),
            ("OPENCODE_DISABLE_CLAUDE_CODE", "1"),
        ]
        .map(|(n, v)| (n.to_string(), v.to_string()))
    );
    assert_eq!(OpenCode.kept_outside(), ROOT_NAMES);
}

#[test]
fn a_login_of_its_own_lets_through_only_what_locates_the_user_and_adroit_s_own() {
    for name in [
        "PATH",
        "HOME",
        "TERM",
        "LANG",
        "LC_ALL",
        "TERMINFO_DIRS",
        "VISUAL",
        "SSH_AUTH_SOCK",
        "HTTPS_PROXY",
        "ADROIT_DELEGATION_TOKEN",
        "ADROIT_USER_EDITOR",
        "XDG_RUNTIME_DIR",
    ] {
        assert!(!OpenCode.removes(name), "{name}");
    }
    for name in [
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "AWS_PROFILE",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "OLLAMA_API_KEY",
        "SOMEONE_NEW_API_KEY",
        "OPENCODE_CONFIG_CONTENT",
        "OPENCODE_AUTH_CONTENT",
        "OPENCODE_DB",
        "OPENCODE_PASSWORD",
    ] {
        assert!(OpenCode.removes(name), "{name}");
    }
    for name in [
        "OPENCODE_AUTH_CONTENT",
        "OPENCODE_CONFIG",
        "OPENCODE_CONFIG_DIR",
        "OPENCODE_DB",
        "OPENCODE_PERMISSION",
        "OPENCODE_PASSWORD",
        "OPENCODE_SERVER_PASSWORD",
        "OPENCODE_SERVER_USERNAME",
    ] {
        assert!(OpenCode.denies(name), "{name}");
    }
    // What a profile's launch may set for its sessions, the login's own
    // configuration added to adroit's among them.
    for name in ["OPENCODE_CONFIG_CONTENT", "OLLAMA_API_KEY", "JAVA_HOME"] {
        assert!(!OpenCode.denies(name), "{name}");
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "fakes the agent with a shell script")]
async fn the_models_are_those_opencode_lists_as_provider_and_model() {
    let (dir, opencode) = crate::testing::program(
        "opencode",
        "[ \"$*\" = 'models --standalone' ] || exit 1\nprintf 'opencode/big-pickle\\nollama/qwen3:8b\\n\\nnot-a-model\\n'",
    );
    let mut context = AgentContext::builtin(Agent::OpenCode);
    context.launch.command = vec![opencode.display().to_string()];
    let models = OpenCode
        .models_within(
            context,
            dir.path().into(),
            std::time::Duration::from_secs(10),
        )
        .await
        .unwrap();
    assert_eq!(
        models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        ["opencode/big-pickle", "ollama/qwen3:8b"]
    );
}

#[test]
fn an_opencode_started_apart_from_a_launch_is_handed_its_fragments_in_its_configuration_variable() {
    let args = [
        config_args(json!({"mcp": {"servers": {"adroit": {"type": "local"}}}})),
        config_args(json!({"instructions": ["/told.md"]})),
    ]
    .concat();
    let (name, value) = config_variable(args).unwrap();
    assert_eq!(name, CONFIG);
    let config: Value = serde_json::from_str(&value).unwrap();
    assert_eq!(config["mcp"]["servers"]["adroit"]["type"], "local");
    assert_eq!(config["instructions"], json!(["/told.md"]));
    assert_eq!(config_variable(Vec::new()), None);
}
