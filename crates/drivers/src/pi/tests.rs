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

fn prompt(id: &str, text: &str, delivery: Option<Delivery>) -> SessionRequest {
    SessionRequest::Prompt {
        id: id.into(),
        text: text.into(),
        delivery,
        images: Vec::new(),
    }
}

#[test]
fn a_session_asks_pi_its_state_and_tells_its_model() {
    let (mut pi, first) = Pi::new();
    assert_eq!(first.to_agent[0]["type"], "get_state");
    let step = pi.message(json!({
        "id": "adroit-state", "type": "response", "command": "get_state", "success": true,
        "data": { "model": { "provider": "anthropic", "id": "claude-opus" } },
    }));
    assert!(
        matches!(&events(&step)[0], EventKind::Meta { model: Some(model), .. } if model == "anthropic/claude-opus")
    );
}

#[test]
fn a_prompt_runs_pi_and_its_run_messages_and_tools_become_events() {
    let (mut pi, _) = Pi::new();
    let sent = pi.request(prompt("r1", "fix it", None));
    assert_eq!(sent.to_agent[0]["type"], "prompt");
    assert_eq!(sent.to_agent[0]["message"], "fix it");
    let done = pi.message(json!({ "id": sent.to_agent[0]["id"], "type": "response", "command": "prompt", "success": true, "data": { "disposition": "started" } }));
    assert_eq!(done.out, [Said::Done { id: "r1".into() }]);
    let mut got = Vec::new();
    for message in [
        json!({ "type": "agent_start" }),
        json!({ "type": "message_start", "message": { "role": "user", "content": [{ "type": "text", "text": "fix it" }] } }),
        json!({ "type": "message_end", "message": {} }),
        json!({ "type": "message_start", "message": { "role": "assistant", "content": [] } }),
        json!({ "type": "message_update", "usage": { "input": 10, "output": 3, "cacheRead": 0, "cacheWrite": 0, "totalTokens": 13, "cost": { "total": 0.01 } },
                "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "Done." } }),
        json!({ "type": "message_end", "message": {} }),
        json!({ "type": "tool_execution_start", "toolCallId": "c1", "toolName": "bash", "args": { "command": "ls" } }),
        json!({ "type": "tool_execution_end", "toolCallId": "c1", "toolName": "bash", "result": { "content": [{ "type": "text", "text": "a.rs" }] }, "isError": false }),
        json!({ "type": "agent_end", "messages": [], "willRetry": false }),
        json!({ "type": "agent_settled", "aborted": false }),
    ] {
        got.extend(events(&pi.message(message)));
    }
    assert_eq!(
        got[0],
        EventKind::TurnStarted {
            turn: "turn-1".into()
        }
    );
    assert_eq!(
        got[2],
        EventKind::MessageDelta {
            message: "message-1".into(),
            content: Content::Text {
                text: "fix it".into()
            }
        }
    );
    assert!(got.contains(&EventKind::MessageDelta {
        message: "message-2".into(),
        content: Content::Text {
            text: "Done.".into()
        }
    }));
    assert!(got.iter().any(|event| matches!(event, EventKind::ToolFinished { output, failed: false, .. } if output == "a.rs")));
    assert!(
        matches!(got.last(), Some(EventKind::TurnEnded { usage: Some(usage), .. }) if usage.input_tokens == 10 && usage.cost_usd == Some(0.01))
    );
}

#[test]
fn while_pi_runs_a_steer_and_a_follow_up_go_in_as_their_own_commands() {
    let (mut pi, _) = Pi::new();
    pi.message(json!({ "type": "agent_start" }));
    let steer = pi.request(prompt("s", "and docs", Some(Delivery::Steer)));
    assert_eq!(steer.to_agent[0]["type"], "steer");
    let later = pi.request(prompt("f", "then push", None));
    assert_eq!(later.to_agent[0]["type"], "follow_up");
    let abort = pi.request(SessionRequest::Interrupt { id: "i".into() });
    assert_eq!(abort.to_agent[0]["type"], "abort");
    let ended = pi.message(json!({ "type": "agent_settled", "aborted": true }));
    assert!(matches!(
        &events(&ended)[0],
        EventKind::TurnInterrupted { .. }
    ));
}

#[test]
fn an_extension_s_confirm_is_an_ask_answered_with_confirmed() {
    let (mut pi, _) = Pi::new();
    let asked = pi.message(json!({ "type": "extension_ui_request", "id": "u1", "method": "confirm", "title": "bash", "message": "rm -rf target" }));
    assert_eq!(
        events(&asked),
        [EventKind::Asked {
            ask: "u1".into(),
            question: Question::Permission {
                tool: "bash".into(),
                summary: "rm -rf target".into()
            }
        }]
    );
    let answered = pi.request(SessionRequest::Answer {
        id: "r".into(),
        ask: "u1".into(),
        reply: Reply::Allow { always: false },
    });
    assert_eq!(
        answered.to_agent,
        [json!({ "type": "extension_ui_response", "id": "u1", "confirmed": true })]
    );
    assert!(answered.out.contains(&Said::Done { id: "r".into() }));
}

#[test]
fn an_extension_s_select_is_answered_with_the_option_chosen() {
    let (mut pi, _) = Pi::new();
    pi.message(json!({ "type": "extension_ui_request", "id": "u2", "method": "select", "title": "Which?", "options": ["a", "b"] }));
    let answered = pi.request(SessionRequest::Answer {
        id: "r".into(),
        ask: "u2".into(),
        reply: Reply::Chosen { indices: vec![1] },
    });
    assert_eq!(answered.to_agent[0]["value"], "b");
}

#[test]
fn a_refused_prompt_fails_and_leaves_pi_idle() {
    let (mut pi, _) = Pi::new();
    let sent = pi.request(prompt("r", "x", None));
    let refused = pi.message(json!({ "id": sent.to_agent[0]["id"], "type": "response", "command": "prompt", "success": false, "error": "no model" }));
    assert_eq!(
        refused.out,
        [Said::Failed {
            id: "r".into(),
            error: "no model".into()
        }]
    );
    let again = pi.request(prompt("r2", "y", None));
    assert_eq!(again.to_agent[0]["type"], "prompt");
}

#[test]
fn a_notification_from_an_extension_is_shown_as_it_came() {
    let (mut pi, _) = Pi::new();
    let told = pi.message(
        json!({ "type": "extension_ui_request", "id": "n", "method": "notify", "message": "hi" }),
    );
    assert!(matches!(&events(&told)[0], EventKind::Other { agent, .. } if agent == AGENT));
}

#[test]
fn a_prompt_s_images_go_to_pi_with_its_text_however_it_is_delivered() {
    let (mut pi, _) = Pi::new();
    let image = adroit_protocol::PromptImage {
        mime: "image/png".into(),
        data: "iVBORw0K".into(),
    };
    let with = |id: &str, delivery| SessionRequest::Prompt {
        id: id.into(),
        text: "look".into(),
        delivery,
        images: vec![image.clone()],
    };
    let first = pi.request(with("r1", None));
    let follow = pi.request(with("r2", None));
    let steer = pi.request(with("r3", Some(Delivery::Steer)));
    for (sent, kind) in [(first, "prompt"), (follow, "follow_up"), (steer, "steer")] {
        assert_eq!(sent.to_agent[0]["type"], kind);
        assert_eq!(
            sent.to_agent[0]["images"],
            json!([{ "type": "image", "data": "iVBORw0K", "mimeType": "image/png" }])
        );
    }
}
