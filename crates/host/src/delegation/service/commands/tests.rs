use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::delegation::protocol::Command;
use crate::delegation::service::fixtures::conversation_watch;
use crate::settings::Settings;
use crate::testing::record;

#[test]
fn a_codex_subagent_cannot_close_its_session() {
    assert!(Command::Close.acts());
}

fn renaming(name: &str) -> protocol::Rename {
    protocol::Rename { name: name.into() }
}

#[tokio::test]
async fn a_session_is_not_renamed_by_its_agent_while_renaming_is_switched_off() {
    let (_dir, mut context, caller, _) = conversation_watch("review");
    context.settings = Arc::new(|| Ok(Settings::parse("rename_sessions = false\n").unwrap()));

    let refused = rename(&context, &caller, renaming("レビュー"))
        .await
        .unwrap_err();

    assert_eq!(refused.code, Code::Refused);
    assert!(refused.message.contains("keep"), "{}", refused.message);
}

#[tokio::test]
async fn a_name_a_person_gave_is_not_changed_by_the_session_s_agent() {
    let (_dir, context, mut caller, _) = conversation_watch("review");
    caller.name_given = true;

    let refused = rename(&context, &caller, renaming("レビュー"))
        .await
        .unwrap_err();

    assert_eq!(refused.code, Code::Refused);
    assert!(refused.message.contains("review"), "{}", refused.message);
}

#[tokio::test]
async fn a_name_without_letters_or_digits_is_refused() {
    let (_dir, context, caller, _) = conversation_watch("review");

    let refused = rename(&context, &caller, renaming(" ！？ "))
        .await
        .unwrap_err();

    assert_eq!(refused.code, Code::Invalid);
}

fn tasks(ops: Value) -> protocol::TimelineTasks {
    serde_json::from_value(serde_json::json!({ "ops": ops })).unwrap()
}

#[tokio::test]
async fn a_timeline_call_is_journaled_and_answered_with_the_trees() {
    let (_dir, context, caller, _) = conversation_watch("review");

    let answer = record_timeline(
        &context,
        &caller,
        tasks(json!([
            {"op": "add", "id": "goal", "title": "Review"},
            {"op": "add", "id": "a", "parent": "goal", "title": "Read", "status": "completed"},
            {"op": "add", "id": "b", "parent": "goal", "title": "Write"},
        ])),
    )
    .await
    .unwrap();

    let text = answer.as_str().unwrap();
    assert!(text.contains("50.00% completed"), "{text}");
    let kept = context
        .store
        .lock()
        .unwrap()
        .timeline_of(&caller.code)
        .unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].ops.len(), 3);
}

#[tokio::test]
async fn a_timeline_call_says_which_changes_it_could_not_make() {
    let (_dir, context, caller, _) = conversation_watch("review");

    let answer = record_timeline(
        &context,
        &caller,
        tasks(json!([
            {"op": "add", "id": "goal", "title": "Review"},
            {"op": "update", "id": "ghost", "status": "completed"},
        ])),
    )
    .await
    .unwrap();

    let text = answer.as_str().unwrap();
    assert!(text.contains("Not made:\nghost: no such task"), "{text}");
}

#[tokio::test]
async fn a_timeline_call_that_makes_no_change_is_refused_and_not_journaled() {
    let (_dir, context, caller, _) = conversation_watch("review");

    let refused = record_timeline(
        &context,
        &caller,
        tasks(json!([{"op": "remove", "id": "ghost"}])),
    )
    .await
    .unwrap_err();

    assert_eq!(refused.code, Code::Invalid);
    assert!(refused.message.contains("ghost"), "{}", refused.message);
    let kept = context
        .store
        .lock()
        .unwrap()
        .timeline_of(&caller.code)
        .unwrap();
    assert!(kept.is_empty());
}

#[tokio::test]
async fn a_start_while_sessions_opening_sessions_is_switched_off_is_refused_and_leaves_nothing() {
    let (dir, mut context, caller, _) = conversation_watch("review");
    let worktrees = dir.path().join("repo");
    std::fs::create_dir(&worktrees).unwrap();
    context.settings = Arc::new(|| Ok(Settings::parse("[delegation]\nenabled = false\n").unwrap()));
    let request = serde_json::from_value(serde_json::json!({
        "prompt": "review the change",
        "dir": worktrees,
        "worktree": true,
    }))
    .unwrap();

    let refused = start(&context, &caller, request).await.unwrap_err();

    assert_eq!(refused.code, Code::Refused);
    assert!(
        refused.message.contains("carry on yourself"),
        "{}",
        refused.message
    );
    assert!(
        refused.message.contains("ask the user"),
        "{}",
        refused.message
    );
    let sessions = context.call(|store| store.sessions()).await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(std::fs::read_dir(&worktrees).unwrap().count(), 0);
}

#[tokio::test]
async fn sessions_are_listed_with_their_codes_and_the_code_of_the_one_that_opened_them() {
    let opener = record("opener").build();
    let opened = record("opened").parent(opener.id).build();
    let listed = listed(
        vec![opener.clone(), opened.clone()],
        &protocol::Sessions::default(),
    )
    .await
    .unwrap();

    assert_eq!(listed[0]["code"], opener.code.as_str());
    assert_eq!(listed[1]["code"], opened.code.as_str());
    assert_eq!(listed[1]["opened_by"]["code"], opener.code.as_str());
}
