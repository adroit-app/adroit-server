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

fn response(call: &Value, status: u16, body: Value) -> Value {
    json!({ "adroit": "response", "call": call["http"]["call"], "status": status, "body": body })
}

/// A session the server made, as `ses_1`.
fn started() -> OpenCode {
    let (mut opencode, first) = OpenCode::new(Some("anthropic/claude-opus-5-5"));
    opencode.message(response(&first.to_agent[0], 200, json!({ "id": "ses_1" })));
    opencode
}

fn event(kind: &str, properties: Value) -> Value {
    json!({ "id": "evt_1", "type": kind, "properties": properties })
}

#[test]
fn a_session_is_made_first_and_a_prompt_asked_before_is_sent_once_it_is() {
    let (mut opencode, first) = OpenCode::new(Some("anthropic/claude-opus-5-5"));
    assert_eq!(first.to_agent[0]["http"]["method"], "POST");
    assert_eq!(first.to_agent[0]["http"]["path"], "/session");
    let early = opencode.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "hi".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(early.to_agent.is_empty());
    let made = opencode.message(response(&first.to_agent[0], 200, json!({ "id": "ses_1" })));
    let sent = &made.to_agent[0]["http"];
    assert_eq!(sent["path"], "/session/ses_1/prompt_async");
    assert_eq!(sent["body"]["parts"][0]["text"], "hi");
    assert_eq!(
        sent["body"]["model"],
        json!({ "providerID": "anthropic", "modelID": "claude-opus-5-5" })
    );
}

#[test]
fn a_turn_s_messages_tools_and_usage_become_events_and_other_sessions_are_left_out() {
    let mut opencode = started();
    let sent = opencode.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "ls".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert_eq!(
        opencode
            .message(response(&sent.to_agent[0], 204, Value::Null))
            .out,
        [Said::Done { id: "r1".into() }]
    );
    let mut got = Vec::new();
    for message in [
        event("catalog.updated", json!({})),
        event(
            "message.updated",
            json!({ "sessionID": "ses_other", "info": { "id": "msg_x", "role": "assistant", "sessionID": "ses_other" } }),
        ),
        event(
            "message.updated",
            json!({ "sessionID": "ses_1", "info": { "id": "msg_1", "role": "assistant", "sessionID": "ses_1", "time": { "created": 1 } } }),
        ),
        event(
            "message.part.updated",
            json!({ "sessionID": "ses_1", "part": { "id": "prt_r", "sessionID": "ses_1", "type": "reasoning", "text": "" } }),
        ),
        event(
            "message.part.delta",
            json!({ "sessionID": "ses_1", "messageID": "msg_1", "partID": "prt_r", "field": "text", "delta": "think" }),
        ),
        event(
            "message.part.updated",
            json!({ "sessionID": "ses_1", "part": { "id": "prt_t", "sessionID": "ses_1", "type": "text", "text": "" } }),
        ),
        event(
            "message.part.delta",
            json!({ "sessionID": "ses_1", "messageID": "msg_1", "partID": "prt_t", "field": "text", "delta": "Done" }),
        ),
        event(
            "message.part.updated",
            json!({ "sessionID": "ses_1", "part": { "id": "prt_b", "sessionID": "ses_1", "type": "tool", "callID": "c1", "tool": "bash", "state": { "status": "pending", "input": {} } } }),
        ),
        event(
            "message.part.updated",
            json!({ "sessionID": "ses_1", "part": { "id": "prt_b", "sessionID": "ses_1", "type": "tool", "callID": "c1", "tool": "bash", "state": { "status": "running", "input": { "command": "ls" } } } }),
        ),
        event(
            "message.part.updated",
            json!({ "sessionID": "ses_1", "part": { "id": "prt_b", "sessionID": "ses_1", "type": "tool", "callID": "c1", "tool": "bash", "state": { "status": "completed", "input": { "command": "ls" }, "output": "a.rs" } } }),
        ),
        event(
            "message.updated",
            json!({ "sessionID": "ses_1", "info": { "id": "msg_1", "role": "assistant", "sessionID": "ses_1", "time": { "created": 1, "completed": 2 }, "cost": 0.01,
            "tokens": { "total": 50, "input": 30, "output": 20, "reasoning": 0, "cache": { "read": 5, "write": 1 } } } }),
        ),
        event(
            "message.updated",
            json!({ "sessionID": "ses_1", "info": { "id": "msg_1", "role": "assistant", "sessionID": "ses_1", "time": { "created": 1, "completed": 2 } } }),
        ),
        event("session.idle", json!({ "sessionID": "ses_1" })),
    ] {
        got.extend(events(&opencode.message(message)));
    }
    assert!(
        got.iter()
            .all(|event| !matches!(event, EventKind::Other { .. })),
        "{got:?}"
    );
    assert!(got.contains(&EventKind::MessageDelta {
        message: "msg_1".into(),
        content: Content::Thinking {
            text: "think".into()
        }
    }));
    assert!(got.contains(&EventKind::MessageDelta {
        message: "msg_1".into(),
        content: Content::Text {
            text: "Done".into()
        }
    }));
    assert!(got.contains(&EventKind::ToolCalled {
        tool: "c1".into(),
        parent: None,
        name: "bash".into(),
        input: json!({ "command": "ls" })
    }));
    assert!(
        got.iter().any(
            |event| matches!(event, EventKind::ToolFinished { output, .. } if output == "a.rs")
        )
    );
    assert_eq!(
        got.iter()
            .filter(
                |event| matches!(event, EventKind::MessageEnded { message } if message == "msg_1")
            )
            .count(),
        1
    );
    assert!(
        matches!(got.last(), Some(EventKind::TurnEnded { usage: Some(u), .. }) if u.input_tokens == 30 && u.cache_read_tokens == 5 && u.cost_usd == Some(0.01))
    );
}

#[test]
fn a_permission_is_an_ask_answered_through_the_reply_endpoint() {
    let mut opencode = started();
    let asked = opencode.message(event("permission.asked", json!({ "id": "per_1", "sessionID": "ses_1", "permission": "bash", "patterns": ["rm -rf target"], "metadata": {}, "always": [] })));
    assert_eq!(
        events(&asked),
        [EventKind::Asked {
            ask: "per_1".into(),
            question: Question::Permission {
                tool: "bash".into(),
                summary: "rm -rf target".into()
            }
        }]
    );
    let answered = opencode.request(SessionRequest::Answer {
        id: "r".into(),
        ask: "per_1".into(),
        reply: Reply::Allow { always: true },
    });
    assert_eq!(
        answered.to_agent[0]["http"]["path"],
        "/permission/per_1/reply"
    );
    assert_eq!(
        answered.to_agent[0]["http"]["body"],
        json!({ "reply": "always" })
    );
    let done = opencode.message(response(&answered.to_agent[0], 200, json!(true)));
    assert_eq!(done.out, [Said::Done { id: "r".into() }]);
}

#[test]
fn a_follow_up_waits_for_idle_and_an_abort_ends_the_turn_as_interrupted() {
    let mut opencode = started();
    opencode.request(SessionRequest::Prompt {
        id: "a".into(),
        text: "first".into(),
        delivery: None,
        images: Vec::new(),
    });
    let later = opencode.request(SessionRequest::Prompt {
        id: "b".into(),
        text: "second".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(later.to_agent.is_empty());
    let abort = opencode.request(SessionRequest::Interrupt { id: "i".into() });
    assert_eq!(abort.to_agent[0]["http"]["path"], "/session/ses_1/abort");
    let aborted = opencode.message(event(
        "session.error",
        json!({ "sessionID": "ses_1", "error": { "name": "MessageAbortedError", "data": {} } }),
    ));
    assert!(matches!(
        &events(&aborted)[0],
        EventKind::TurnInterrupted { .. }
    ));
    let idle = opencode.message(event("session.idle", json!({ "sessionID": "ses_1" })));
    assert_eq!(events(&idle)[0], EventKind::Dequeued { id: "b".into() });
    assert_eq!(
        idle.to_agent[0]["http"]["body"]["parts"][0]["text"],
        "second"
    );
}

#[test]
fn a_session_the_server_would_not_make_fails_the_prompts_waiting() {
    let (mut opencode, first) = OpenCode::new(None);
    opencode.request(SessionRequest::Prompt {
        id: "r".into(),
        text: "x".into(),
        delivery: None,
        images: Vec::new(),
    });
    let failed = opencode.message(response(
        &first.to_agent[0],
        500,
        json!({ "message": "no provider" }),
    ));
    assert!(failed.out.iter().any(|said| matches!(said, Said::Failed { id, error } if id == "r" && error.contains("no provider"))));
}

#[test]
fn a_session_resuming_an_opencode_session_makes_none_and_tells_it() {
    let (mut opencode, first) = OpenCode::resuming(None, Some("ses_old".into()));
    assert!(first.to_agent.is_empty());
    assert!(
        matches!(&events(&first)[0], EventKind::Meta { conversation: Some(c), .. } if c == "ses_old")
    );
    let sent = opencode.request(SessionRequest::Prompt {
        id: "r".into(),
        text: "again".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert_eq!(
        sent.to_agent[0]["http"]["path"],
        "/session/ses_old/prompt_async"
    );
}

#[test]
fn a_prompt_s_images_go_to_opencode_as_file_parts_even_when_asked_before_its_session() {
    let (mut opencode, first) = OpenCode::new(None);
    opencode.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "look".into(),
        delivery: None,
        images: vec![adroit_protocol::PromptImage {
            mime: "image/png".into(),
            data: "iVBORw0K".into(),
        }],
    });
    let made = opencode.message(response(&first.to_agent[0], 200, json!({ "id": "ses_1" })));
    let parts = &made.to_agent[0]["http"]["body"]["parts"];
    assert_eq!(parts[0]["text"], "look");
    assert_eq!(
        parts[1],
        json!({ "type": "file", "mime": "image/png", "url": "data:image/png;base64,iVBORw0K" })
    );
}
