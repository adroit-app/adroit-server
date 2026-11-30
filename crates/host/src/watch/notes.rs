//! What the driven session the details show sent and was sent, and which
//! sessions may ask it for work, read from its delegation record.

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
            let read = crate::delegation::app::with_store(&root, move |store| {
                if store.session(record)?.is_none() {
                    return Ok(None);
                }
                let notes = crate::delegation::app::notes(
                    record,
                    &store.sessions()?,
                    &store.messages_of(record)?,
                );
                Ok(Some((notes, store.requesters(record)?)))
            })
            .await;
            if let Ok(Some((notes, requesters))) = read {
                watched.record([DetailsChange::Notes {
                    session,
                    notes,
                    requesters,
                }]);
            }
        }
        watched.wait(Duration::from_secs(1), wanted).await;
    }
}

/// The sessions open details show, by the ids of their streams, which their
/// delegation records go by.
fn wanted(seen: &[Seen]) -> BTreeSet<String> {
    seen.iter()
        .filter(|s| s.sight.details)
        .filter_map(|s| s.sight.session.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use adroit_protocol::Sight;

    use super::*;

    fn seen(details: bool, session: Option<&str>) -> Seen {
        Seen {
            sight: Sight {
                details,
                session: session.map(Into::into),
                timelines: ["listed".to_string()].into(),
                ..Sight::default()
            },
        }
    }

    #[test]
    fn the_notes_read_are_those_of_the_sessions_open_details_show() {
        let seen = [
            seen(true, Some("a")),
            seen(false, Some("b")),
            seen(true, None),
        ];
        assert_eq!(wanted(&seen), BTreeSet::from(["a".into()]));
    }
}
