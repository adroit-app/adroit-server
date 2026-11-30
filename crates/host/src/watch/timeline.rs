//! What the agent of each driven session the details show recorded of its
//! work, and of each other session whose timeline they list, read by the code
//! its delegation record keeps.

use std::collections::BTreeSet;
use std::time::Duration;

use adroit_model::SessionId;
use adroit_protocol::DetailsChange;

use super::Watched;
use crate::work::Seen;

pub(super) async fn watch(mut watched: Watched) {
    loop {
        let root = crate::delegation::app::root();
        for session in wanted(&watched.seen()) {
            let Ok(record) = session.parse::<SessionId>() else {
                continue;
            };
            let entries = crate::delegation::app::with_store(&root, move |store| {
                match store.session(record)? {
                    Some(recorded) => store.timeline_of(&recorded.code).map(Some),
                    None => Ok(None),
                }
            })
            .await;
            if let Ok(Some(entries)) = entries {
                watched.record([DetailsChange::Timeline { session, entries }]);
            }
        }
        watched.wait(Duration::from_secs(1), wanted).await;
    }
}

/// The sessions whose timelines the open details show or list, by the ids
/// of their streams, which their delegation records go by.
fn wanted(seen: &[Seen]) -> BTreeSet<String> {
    seen.iter()
        .filter(|s| s.sight.details)
        .flat_map(|s| s.sight.session.iter().chain(&s.sight.timelines).cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use adroit_protocol::Sight;

    use super::*;

    fn seen(details: bool, session: Option<&str>, timelines: &[&str]) -> Seen {
        Seen {
            sight: Sight {
                details,
                session: session.map(Into::into),
                timelines: timelines.iter().map(|id| id.to_string()).collect(),
                ..Sight::default()
            },
        }
    }

    #[test]
    fn the_timelines_read_are_those_of_the_session_open_details_show_and_list() {
        let seen = [
            seen(true, Some("a"), &["b", "a"]),
            seen(false, Some("c"), &["d"]),
        ];
        assert_eq!(wanted(&seen), BTreeSet::from(["a".into(), "b".into()]));
    }
}
