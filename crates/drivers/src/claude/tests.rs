use super::*;

fn events(step: &Step) -> Vec<EventKind> {
    step.out
        .iter()
        .filter_map(|out| match out {
            Said::Event(event) => Some(event.clone()),
            _ => None,
        })
        .collect()
}

fn prompt(id: &str, text: &str) -> SessionRequest {
    SessionRequest::Prompt {
        id: id.into(),
        text: text.into(),
        delivery: None,
        images: Vec::new(),
    }
}

#[test]
fn a_prompt_is_written_as_a_user_message_and_starts_a_turn() {
    let mut claude = Claude::new();
    let step = claude.request(prompt("r1", "fix it"));
    assert_eq!(
        step.to_agent,
        [json!({
            "type": "user",
            "message": { "role": "user", "content": [{ "type": "text", "text": "fix it" }] },
            "parent_tool_use_id": null,
        })]
    );
    assert!(matches!(&events(&step)[0], EventKind::TurnStarted { .. }));
    assert!(step.out.contains(&Said::Done { id: "r1".into() }));
}

#[test]
fn what_claude_code_says_becomes_the_session_s_events() {
    let mut claude = Claude::new();
    claude.request(prompt("r1", "hi"));
    let mut got = Vec::new();
    for message in [
        json!({ "type": "system", "subtype": "init", "session_id": "s-1", "model": "claude-opus-5-5", "permissionMode": "default", "slash_commands": ["review"] }),
        json!({ "type": "stream_event", "event": { "type": "message_start", "message": { "id": "msg-1" } } }),
        json!({ "type": "stream_event", "event": { "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": "hm" } } }),
        json!({ "type": "stream_event", "event": { "type": "content_block_delta", "delta": { "type": "text_delta", "text": "Hello" } } }),
        json!({ "type": "stream_event", "event": { "type": "message_stop" } }),
        json!({ "type": "assistant", "message": { "content": [{ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "ls" } }] }, "parent_tool_use_id": null }),
        json!({ "type": "user", "message": { "content": [{ "type": "tool_result", "tool_use_id": "t1", "content": [{ "type": "text", "text": "a.rs" }], "is_error": false }] } }),
        json!({ "type": "result", "subtype": "success", "is_error": false, "session_id": "s-1", "total_cost_usd": 0.02,
                "usage": { "input_tokens": 12, "output_tokens": 4, "cache_read_input_tokens": 3, "cache_creation_input_tokens": 1 } }),
    ] {
        got.extend(events(&claude.message(message)));
    }
    assert_eq!(claude.session.as_deref(), Some("s-1"));
    assert!(
        matches!(&got[0], EventKind::Meta { model: Some(m), commands: Some(c), .. } if m == "claude-opus-5-5" && c == &["review"])
    );
    assert!(got.contains(&EventKind::MessageDelta {
        message: "msg-1".into(),
        content: Content::Text {
            text: "Hello".into()
        }
    }));
    assert!(got.contains(&EventKind::MessageDelta {
        message: "msg-1".into(),
        content: Content::Thinking { text: "hm".into() }
    }));
    assert!(got.iter().any(|event| matches!(event, EventKind::ToolCalled { tool, name, .. } if tool == "t1" && name == "Bash")));
    assert!(got.iter().any(|event| matches!(event, EventKind::ToolFinished { tool, output, .. } if tool == "t1" && output == "a.rs")));
    assert!(
        matches!(got.last(), Some(EventKind::TurnEnded { usage: Some(u), .. }) if u.input_tokens == 12 && u.cost_usd == Some(0.02))
    );
}

#[test]
fn a_prompt_while_a_turn_runs_is_queued_and_its_turn_follows() {
    let mut claude = Claude::new();
    claude.request(prompt("a", "first"));
    let second = claude.request(prompt("b", "second"));
    assert_eq!(second.to_agent.len(), 1, "Claude Code queues it itself");
    assert!(matches!(&events(&second)[0], EventKind::Queued { id, .. } if id == "b"));
    let ended = claude
        .message(json!({ "type": "result", "subtype": "success", "is_error": false, "usage": {} }));
    let ended = events(&ended);
    assert!(matches!(&ended[0], EventKind::TurnEnded { .. }));
    assert_eq!(ended[1], EventKind::Dequeued { id: "b".into() });
    assert!(matches!(&ended[2], EventKind::TurnStarted { .. }));
}

#[test]
fn an_approval_is_an_ask_and_its_answer_goes_back_to_the_tool() {
    let mut claude = Claude::new();
    let asked = claude.message(json!({ "adroit": "approval", "id": "approval-1", "tool_name": "Bash", "input": { "command": "rm -rf target" } }));
    assert_eq!(
        events(&asked),
        [EventKind::Asked {
            ask: "approval-1".into(),
            question: Question::Permission {
                tool: "Bash".into(),
                summary: "rm -rf target".into()
            }
        }]
    );
    let answered = claude.request(SessionRequest::Answer {
        id: "r".into(),
        ask: "approval-1".into(),
        reply: Reply::Deny {
            reason: Some("not now".into()),
        },
    });
    assert_eq!(
        answered.to_agent,
        [json!({ "adroit": "answer", "id": "approval-1", "allow": false, "message": "not now" })]
    );
}

#[test]
fn an_interrupt_signals_claude_code_and_its_end_resends_what_was_queued() {
    let mut claude = Claude::new();
    let idle = claude.request(SessionRequest::Interrupt { id: "i0".into() });
    assert!(matches!(idle.out[0], Said::Failed { .. }));
    claude.request(prompt("a", "first"));
    claude.request(prompt("b", "second"));
    let interrupt = claude.request(SessionRequest::Interrupt { id: "i".into() });
    assert_eq!(interrupt.to_agent, [json!({ "adroit": "interrupt" })]);
    let exited = claude.message(json!({ "adroit": "exited" }));
    let got = events(&exited);
    assert!(matches!(&got[0], EventKind::TurnInterrupted { .. }));
    assert!(got.contains(&EventKind::Dequeued { id: "b".into() }));
    assert_eq!(
        exited.to_agent[0]["message"]["content"][0]["text"],
        "second"
    );
}

#[test]
fn claude_code_s_session_is_told_as_the_conversation() {
    let mut claude = Claude::resuming(Some("s-old".into()));
    assert_eq!(claude.session.as_deref(), Some("s-old"));
    let told = claude.message(
        json!({ "type": "system", "subtype": "init", "session_id": "s-old", "model": "m" }),
    );
    assert!(
        matches!(&events(&told)[0], EventKind::Meta { conversation: Some(c), .. } if c == "s-old")
    );
}

#[test]
fn claude_code_s_progress_notices_are_not_logged() {
    let mut claude = Claude::new();
    for notice in [
        json!({ "type": "system", "subtype": "status", "status": "compacting", "session_id": "s-1" }),
        json!({ "type": "system", "subtype": "status", "status": null, "permissionMode": "default" }),
        json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed" } }),
        json!({ "type": "system", "subtype": "hook_started", "hook_name": "SessionStart" }),
        json!({ "type": "system", "subtype": "hook_progress", "hook_name": "SessionStart" }),
        json!({ "type": "system", "subtype": "hook_response", "hook_name": "SessionStart" }),
        json!({ "type": "tool_progress", "tool_use_id": "t1", "elapsed_time_seconds": 3 }),
        json!({ "type": "auth_status", "isAuthenticating": false }),
        json!({ "type": "prompt_suggestion", "suggestion": "run the tests" }),
        json!({ "type": "tool_use_summary", "summary": "read 3 files" }),
        json!({ "type": "system", "subtype": "files_persisted", "files": [] }),
        json!({ "type": "system", "subtype": "task_progress", "task_id": "a" }),
        json!({ "type": "keep_alive" }),
    ] {
        let step = claude.message(notice.clone());
        assert!(step.out.is_empty(), "{notice} came out as {:?}", step.out);
    }
}

#[test]
fn a_compaction_and_what_claude_code_newly_says_are_told_as_they_came() {
    let mut claude = Claude::new();
    for told in [
        json!({ "type": "system", "subtype": "compact_boundary", "compact_metadata": { "trigger": "auto" } }),
        json!({ "type": "something_new" }),
    ] {
        let step = claude.message(told.clone());
        assert_eq!(
            events(&step),
            [EventKind::Other {
                agent: AGENT.into(),
                raw: told
            }]
        );
    }
}

fn picture() -> adroit_protocol::PromptImage {
    adroit_protocol::PromptImage {
        mime: "image/png".into(),
        data: "iVBORw0K".into(),
    }
}

#[test]
fn a_prompt_s_images_go_to_claude_code_as_image_blocks_and_are_logged_with_it() {
    let mut claude = Claude::new();
    let step = claude.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "what is this".into(),
        delivery: None,
        images: vec![picture()],
    });
    let content = &step.to_agent[0]["message"]["content"];
    assert_eq!(
        content[0],
        json!({ "type": "text", "text": "what is this" })
    );
    assert_eq!(
        content[1],
        json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": "iVBORw0K" } })
    );
    assert!(events(&step).contains(&EventKind::MessageDelta {
        message: "prompt-1".into(),
        content: Content::Image {
            media_type: "image/png".into(),
            data: "iVBORw0K".into()
        },
    }));
}

#[test]
fn a_queued_prompt_s_images_are_sent_again_to_the_claude_code_resumed_after_an_interrupt() {
    let mut claude = Claude::new();
    claude.request(prompt("r1", "first"));
    claude.request(SessionRequest::Prompt {
        id: "r2".into(),
        text: "second".into(),
        delivery: None,
        images: vec![picture()],
    });
    let again = claude.message(json!({ "adroit": "exited" }));
    assert_eq!(
        again.to_agent[0]["message"]["content"][1]["source"]["data"],
        "iVBORw0K"
    );
}
