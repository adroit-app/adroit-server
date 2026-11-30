//! The window's and the command line's side of delegation: recording the
//! sessions the user starts, which the work host then serves like any other.
use std::path::{Path, PathBuf};

use adroit_model::{RequestOutcome, Requester, SessionId};

use super::{Kind, Message, Result, Sender, store::Store};
use crate::settings::Settings;

/// Where the work host keeps delegation state and listens for sessions.
pub fn root() -> PathBuf {
    crate::paths::instance_state().join("delegation")
}

/// Where each environment the host whose state is `state` serves keeps its
/// delegation state, its own first.
pub fn roots(state: &Path) -> Vec<PathBuf> {
    crate::environment::served(state, &Default::default())
        .into_iter()
        .map(|served| match served.id {
            None => state.join("delegation"),
            Some(id) => state.join("environments").join(id).join("state/delegation"),
        })
        .collect()
}

/// The sessions every environment the host whose state is `state` serves
/// records as running, as a login another environment's profile uses may be
/// the one a session runs in. An environment that never kept a record is
/// left without one.
pub async fn running_everywhere(state: &Path) -> Result<Vec<super::Session>> {
    let mut running = Vec::new();
    for root in roots(state) {
        if !database(&root).exists() {
            continue;
        }
        running.extend(sessions(&root).await?.into_iter().filter(|s| !s.ended));
    }
    Ok(running)
}

pub fn database(root: &Path) -> PathBuf {
    root.join("state.sqlite3")
}

pub(crate) async fn with_store<T: Send + 'static>(
    root: &Path,
    operation: impl FnOnce(&mut Store) -> Result<T> + Send + 'static,
) -> Result<T> {
    let path = database(root);
    crate::environment::spawn_blocking(move || {
        Store::open(&path).and_then(|mut store| operation(&mut store))
    })
    .await
    .map_err(super::Error::storage)?
}

/// Records that the user ended `id`.
pub async fn ended(root: &Path, id: SessionId) -> Result<()> {
    with_store(root, move |store| store.end(id)).await
}

/// The settings `id` was started with, as Adroit recorded them.
pub async fn launch_of(root: &Path, id: SessionId) -> Result<Option<Settings>> {
    with_store(root, move |store| store.launch(id)).await
}

/// The folder of its own the session `id` was recorded as running in, none
/// for its agent's own environment; none at all for a session not recorded.
pub async fn home_of(root: &Path, id: SessionId) -> Result<Option<Option<PathBuf>>> {
    with_store(root, move |store| {
        store.session(id).map(|s| s.map(|s| s.home))
    })
    .await
}

/// Every session Adroit keeps a record of, ended ones included.
pub async fn sessions(root: &Path) -> Result<Vec<super::Session>> {
    with_store(root, |store| store.sessions()).await
}

/// The sessions `record` messaged or heard from, the most recent first, by
/// the names they go by in `sessions`.
pub fn peers(
    record: SessionId,
    sessions: &[super::Session],
    messages: &[Message],
) -> Vec<adroit_agents::claude::links::Peer> {
    let mut out: Vec<adroit_agents::claude::links::Peer> = Vec::new();
    for message in messages {
        let (other, sent) = match message.sender.session() {
            Some(sender) if sender == record => (message.recipient, true),
            Some(sender) => (sender, false),
            None => continue,
        };
        let Some(name) = sessions
            .iter()
            .find(|s| s.id == other)
            .map(|s| s.name.clone())
        else {
            continue;
        };
        let at = match out.iter().position(|p| p.name == name) {
            Some(at) => at,
            None => {
                out.push(adroit_agents::claude::links::Peer {
                    name,
                    sent: false,
                    received: false,
                });
                out.len() - 1
            }
        };
        if sent {
            out[at].sent = true;
        } else {
            out[at].received = true;
        }
    }
    out
}

/// [`peers`] read from the record at `root`.
pub async fn peers_at(root: &Path, record: SessionId) -> Vec<adroit_agents::claude::links::Peer> {
    with_store(root, move |store| {
        Ok(peers(
            record,
            &store.sessions()?,
            &store.messages_of(record)?,
        ))
    })
    .await
    .unwrap_or_default()
}

/// What `record` sent and received, newest first, as the overview lists it.
pub fn notes(
    record: SessionId,
    sessions: &[super::Session],
    messages: &[Message],
) -> Vec<adroit_model::Note> {
    let name = |id: SessionId| {
        sessions
            .iter()
            .find(|s| s.id == id)
            .map_or_else(|| id.to_string(), |s| s.name.clone())
    };
    messages
        .iter()
        .map(|message| {
            let outgoing = message.sender.session() == Some(record);
            adroit_model::Note {
                id: message.id.to_string(),
                outgoing,
                other: if outgoing {
                    name(message.recipient)
                } else {
                    match &message.sender {
                        Sender::Session(id) => name(*id),
                        Sender::Outside(name) => format!("{name} (outside Adroit)"),
                    }
                },
                body: message.body.clone(),
                relayed: message.kind == Kind::Relayed,
                asked: match (message.kind, message.delivered) {
                    (Kind::Message | Kind::Relayed, _) => None,
                    (_, false) => Some(RequestOutcome::Waiting),
                    (Kind::Request, true) => Some(RequestOutcome::TakenUp),
                    (Kind::Declined, true) => Some(RequestOutcome::Told),
                },
                sent_ms: message.sent_ms,
            }
        })
        .collect()
}

/// The sessions that may ask `record` for work or have asked it.
pub async fn requesters_at(root: &Path, record: SessionId) -> Vec<Requester> {
    with_store(root, move |store| store.requesters(record))
        .await
        .unwrap_or_default()
}

/// What sessions propose to pass on as the user's words, oldest first.
pub async fn relays_at(root: &Path) -> Result<Vec<adroit_model::Relay>> {
    with_store(root, |store| store.relays_waiting()).await
}

/// [`notes`] read from the record at `root`.
pub async fn notes_at(root: &Path, record: SessionId) -> Vec<adroit_model::Note> {
    with_store(root, move |store| {
        Ok(notes(
            record,
            &store.sessions()?,
            &store.messages_of(record)?,
        ))
    })
    .await
    .unwrap_or_default()
}

/// The journal of the session with `code`, oldest call first.
pub async fn timeline_at(
    root: &Path,
    code: adroit_model::SessionCode,
) -> Result<Vec<adroit_model::timeline::Entry>> {
    with_store(root, move |store| store.timeline_of(&code)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::record as recorded;

    /// Adroit's record of a session called `name` that has ended.
    fn session(name: &str) -> super::super::Session {
        recorded(name).ended().build()
    }

    /// A message delivered from `from` to `to`.
    fn message(from: SessionId, to: SessionId) -> Message {
        crate::testing::message(from, to).delivered().build()
    }

    #[test]
    fn the_sessions_a_session_talked_with_are_named_once_each_newest_first_ended_ones_too() {
        let (shown, api, web) = (session("fix"), session("api"), session("web"));
        let all = [shown.clone(), api.clone(), web.clone()];
        let newest_first = [
            message(web.id, shown.id),
            message(shown.id, api.id),
            message(api.id, shown.id),
        ];
        let got = peers(shown.id, &all, &newest_first);
        let got: Vec<_> = got
            .iter()
            .map(|p| (p.name.as_str(), p.sent, p.received))
            .collect();
        assert_eq!(got, [("web", false, true), ("api", true, true)]);
    }

    #[test]
    fn a_message_is_listed_with_the_session_on_the_other_end() {
        let (shown, api) = (session("fix"), session("api"));
        let all = [shown.clone(), api.clone()];
        let listed = notes(
            shown.id,
            &all,
            &[message(shown.id, api.id), message(api.id, shown.id)],
        );
        let listed: Vec<_> = listed
            .iter()
            .map(|n| (n.outgoing, n.other.as_str()))
            .collect();
        assert_eq!(listed, [(true, "api"), (false, "api")]);
    }

    #[test]
    fn a_request_is_listed_with_what_became_of_it() {
        let (shown, api) = (session("fix"), session("api"));
        let all = [shown.clone(), api.clone()];
        let from_api = || crate::testing::message(api.id, shown.id);
        let listed = notes(
            shown.id,
            &all,
            &[
                from_api().delivered().build(),
                from_api().kind(Kind::Request).build(),
                from_api().kind(Kind::Request).delivered().build(),
                from_api().kind(Kind::Declined).delivered().build(),
            ],
        );
        let asked: Vec<_> = listed.iter().map(|n| n.asked).collect();
        assert_eq!(
            asked,
            [
                None,
                Some(RequestOutcome::Waiting),
                Some(RequestOutcome::TakenUp),
                Some(RequestOutcome::Told)
            ]
        );
    }

    #[test]
    fn the_user_s_words_are_listed_as_theirs_on_both_ends() {
        let (shown, api) = (session("fix"), session("api"));
        let words = crate::testing::message(shown.id, api.id)
            .kind(Kind::Relayed)
            .build();
        let all = [shown.clone(), api.clone()];
        for (record, outgoing, other) in [(shown.id, true, "api"), (api.id, false, "fix")] {
            let listed = notes(record, &all, std::slice::from_ref(&words));
            assert_eq!(
                (
                    listed[0].relayed,
                    listed[0].outgoing,
                    listed[0].other.as_str()
                ),
                (true, outgoing, other)
            );
            assert_eq!(listed[0].asked, None);
        }
    }

    #[test]
    fn a_request_from_outside_is_listed_by_the_program_s_name_and_names_no_session_as_a_peer() {
        let shown = session("fix");
        let mut request = message(shown.id, shown.id);
        request.sender = Sender::Outside("Famulen".into());
        let all = [shown.clone()];
        let listed = notes(shown.id, &all, std::slice::from_ref(&request));
        assert_eq!(
            (listed[0].outgoing, listed[0].other.as_str()),
            (false, "Famulen (outside Adroit)")
        );
        assert!(peers(shown.id, &all, &[request]).is_empty());
    }
    /// Records a session called `name` running in the login `home` at the
    /// delegation root `root`.
    fn running(root: &Path, name: &str, home: &str) {
        std::fs::create_dir_all(root).unwrap();
        let mut store = Store::open(&database(root)).unwrap();
        store
            .register(super::super::store::NewSession {
                parent: None,
                agent: adroit_model::Agent::Claude,
                profile: adroit_model::profile::ProfileId::builtin(adroit_model::Agent::Claude),
                home: Some(home.into()),
                name: name.into(),
                cwd: "/repo".into(),
                launch: Settings::default(),
                model: None,
                permissions: Default::default(),
                started_ms: 1,
                name_given: false,
                code: None,
            })
            .unwrap();
    }

    #[tokio::test]
    async fn the_sessions_running_are_read_from_every_environment_s_records() {
        let state = tempfile::tempdir().unwrap();
        let state = state.path();
        running(&state.join("delegation"), "mine", "/logins/a");
        running(
            &state.join("environments/work/state/delegation"),
            "work's",
            "/logins/a",
        );
        std::fs::create_dir_all(state.join("environments/fresh")).unwrap();
        let names: Vec<String> = running_everywhere(state)
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.name)
            .collect();
        assert_eq!(names, ["mine", "work's"]);
        assert!(!database(&state.join("environments/fresh/state/delegation")).exists());
    }
}
