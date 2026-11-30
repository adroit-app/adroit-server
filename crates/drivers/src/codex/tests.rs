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

/// A session whose thread has started, and what it sent for the thread.
fn started() -> Codex {
    let (mut codex, first) = Codex::new("/work", Some("gpt-5.5".into()));
    let id = first.to_agent[0]["id"].clone();
    let step = codex.message(json!({ "id": id, "result": {} }));
    let start = step.to_agent[1].clone();
    codex.message(json!({
        "id": start["id"],
        "result": { "thread": { "id": "th" }, "model": "gpt-5.5", "approvalPolicy": "on-request" },
    }));
    codex
}

#[test]
fn a_session_initializes_the_app_server_then_starts_its_thread_in_its_folder() {
    let (mut codex, first) = Codex::new("/work", Some("gpt-5.5".into()));
    assert_eq!(first.to_agent[0]["method"], "initialize");
    assert_eq!(first.to_agent[0]["params"]["clientInfo"]["name"], "adroit");
    let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    assert_eq!(step.to_agent[0], json!({ "method": "initialized" }));
    assert_eq!(step.to_agent[1]["method"], "thread/start");
    assert_eq!(step.to_agent[1]["params"]["cwd"], "/work");
    assert_eq!(step.to_agent[1]["params"]["model"], "gpt-5.5");
    let step = codex.message(json!({
        "id": step.to_agent[1]["id"],
        "result": { "thread": { "id": "th" }, "model": "gpt-5.5", "approvalPolicy": "on-request" },
    }));
    assert_eq!(
        events(&step),
        [EventKind::Meta {
            model: Some("gpt-5.5".into()),
            permission_mode: Some("on-request".into()),
            commands: None,
            conversation: Some("th".into()),
        }]
    );
}

#[test]
fn a_prompt_asked_before_the_thread_started_is_sent_once_it_has() {
    let (mut codex, first) = Codex::new("/work", None);
    let early = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "hello".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(early.to_agent.is_empty());
    let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    let step = codex
        .message(json!({ "id": step.to_agent[1]["id"], "result": { "thread": { "id": "th" } } }));
    assert_eq!(step.to_agent[0]["method"], "turn/start");
    assert_eq!(step.to_agent[0]["params"]["threadId"], "th");
    assert_eq!(step.to_agent[0]["params"]["input"][0]["text"], "hello");
}

#[test]
fn a_turn_s_messages_and_usage_become_the_session_s_events() {
    let mut codex = started();
    let sent = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "fix it".into(),
        delivery: None,
        images: Vec::new(),
    });
    let done = codex
        .message(json!({ "id": sent.to_agent[0]["id"], "result": { "turn": { "id": "t1" } } }));
    assert_eq!(done.out, [Said::Done { id: "r1".into() }]);
    let mut got = Vec::new();
    for message in [
        json!({ "method": "turn/started", "params": { "threadId": "th", "turn": { "id": "t1", "status": "inProgress" } } }),
        json!({ "method": "item/started", "params": { "item": { "type": "agentMessage", "id": "m1", "text": "" } } }),
        json!({ "method": "item/agentMessage/delta", "params": { "itemId": "m1", "delta": "On it." } }),
        json!({ "method": "item/completed", "params": { "item": { "type": "agentMessage", "id": "m1", "text": "On it." } } }),
        json!({ "method": "thread/tokenUsage/updated", "params": { "tokenUsage": {
            "last": { "totalTokens": 30, "inputTokens": 20, "cachedInputTokens": 5, "cacheWriteInputTokens": 0, "outputTokens": 10, "reasoningOutputTokens": 0 },
            "total": { "totalTokens": 300, "inputTokens": 200, "cachedInputTokens": 50, "cacheWriteInputTokens": 0, "outputTokens": 100, "reasoningOutputTokens": 0 },
            "modelContextWindow": 1000 } } }),
        json!({ "method": "turn/completed", "params": { "turn": { "id": "t1", "status": "completed" } } }),
    ] {
        got.extend(events(&codex.message(message)));
    }
    assert_eq!(
        got,
        [
            EventKind::TurnStarted { turn: "t1".into() },
            EventKind::MessageStarted {
                message: "m1".into(),
                role: Role::Assistant
            },
            EventKind::MessageDelta {
                message: "m1".into(),
                content: Content::Text {
                    text: "On it.".into()
                }
            },
            EventKind::MessageEnded {
                message: "m1".into()
            },
            EventKind::TurnEnded {
                turn: "t1".into(),
                usage: Some(Usage {
                    input_tokens: 20,
                    output_tokens: 10,
                    cache_read_tokens: 5,
                    cache_write_tokens: 0,
                    cost_usd: None,
                    context_tokens: Some(300),
                    context_limit: Some(1000),
                })
            },
        ]
    );
}

#[test]
fn a_command_and_a_file_change_become_tool_calls_with_their_results_and_diffs() {
    let mut codex = started();
    let mut got = Vec::new();
    for message in [
        json!({ "method": "item/started", "params": { "item": { "type": "commandExecution", "id": "c1", "command": "cargo test", "cwd": "/work" } } }),
        json!({ "method": "item/completed", "params": { "item": { "type": "commandExecution", "id": "c1", "status": "completed", "exitCode": 1, "aggregatedOutput": "1 failed" } } }),
        json!({ "method": "item/completed", "params": { "item": { "type": "fileChange", "id": "f1", "status": "completed", "changes": [
            { "path": "/work/a.rs", "kind": { "type": "update", "move_path": null }, "diff": "@@ -1 +1 @@\n-a\n+b\n" },
            { "path": "/work/b.rs", "kind": { "type": "add" }, "diff": "" },
        ] } } }),
    ] {
        got.extend(events(&codex.message(message)));
    }
    assert_eq!(
        got[0],
        EventKind::ToolCalled {
            tool: "c1".into(),
            parent: None,
            name: "command".into(),
            input: json!({ "command": "cargo test", "cwd": "/work" }),
        }
    );
    assert!(
        matches!(&got[1], EventKind::ToolFinished { failed: true, output, .. } if output == "1 failed")
    );
    let EventKind::ToolFinished { diffs, .. } = &got[2] else {
        panic!("{:?}", got[2]);
    };
    assert_eq!(diffs[0].path, "/work/a.rs");
    assert!(!diffs[0].created);
    assert!(diffs[1].created);
}

#[test]
fn an_approval_waits_as_an_ask_until_a_client_answers_it() {
    let mut codex = started();
    let asked = codex.message(json!({
        "id": 7, "method": "item/commandExecution/requestApproval",
        "params": { "threadId": "th", "turnId": "t1", "itemId": "c1", "command": "rm -rf target" },
    }));
    assert_eq!(
        events(&asked),
        [EventKind::Asked {
            ask: "7".into(),
            question: Question::Permission {
                tool: "command".into(),
                summary: "rm -rf target".into()
            },
        }]
    );
    let answered = codex.request(SessionRequest::Answer {
        id: "r9".into(),
        ask: "7".into(),
        reply: Reply::Allow { always: true },
    });
    assert_eq!(
        answered.to_agent,
        [json!({ "id": 7, "result": { "decision": "acceptForSession" } })]
    );
    assert!(answered.out.contains(&Said::Done { id: "r9".into() }));
    assert!(matches!(events(&answered)[0], EventKind::AskClosed { .. }));
    let again = codex.request(SessionRequest::Answer {
        id: "r10".into(),
        ask: "7".into(),
        reply: Reply::Deny { reason: None },
    });
    assert!(matches!(again.out[0], Said::Failed { .. }));
}

#[test]
fn an_ask_another_client_resolved_closes_with_no_answer() {
    let mut codex = started();
    codex.message(json!({ "id": "x", "method": "item/fileChange/requestApproval", "params": { "reason": "write a.rs" } }));
    let resolved = codex.message(json!({ "method": "serverRequest/resolved", "params": { "threadId": "th", "requestId": "x" } }));
    assert_eq!(
        events(&resolved),
        [EventKind::AskClosed {
            ask: "x".into(),
            answer: None
        }]
    );
}

#[test]
fn a_follow_up_waits_for_the_turn_in_flight_and_a_steer_goes_into_it() {
    let mut codex = started();
    codex.message(json!({ "method": "turn/started", "params": { "turn": { "id": "t1" } } }));
    let steer = codex.request(SessionRequest::Prompt {
        id: "s".into(),
        text: "and the docs".into(),
        delivery: Some(Delivery::Steer),
        images: Vec::new(),
    });
    assert_eq!(steer.to_agent[0]["method"], "turn/steer");
    assert_eq!(steer.to_agent[0]["params"]["expectedTurnId"], "t1");
    let later = codex.request(SessionRequest::Prompt {
        id: "f".into(),
        text: "then push".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(later.to_agent.is_empty());
    assert!(matches!(&events(&later)[0], EventKind::Queued { id, .. } if id == "f"));
    let ended = codex.message(json!({ "method": "turn/completed", "params": { "turn": { "id": "t1", "status": "interrupted" } } }));
    assert_eq!(
        events(&ended),
        [
            EventKind::TurnInterrupted { turn: "t1".into() },
            EventKind::Dequeued { id: "f".into() }
        ]
    );
    assert_eq!(ended.to_agent[0]["method"], "turn/start");
    assert_eq!(ended.to_agent[0]["params"]["input"][0]["text"], "then push");
}

#[test]
fn an_interrupt_with_no_turn_in_flight_fails_and_one_in_flight_is_sent() {
    let mut codex = started();
    let idle = codex.request(SessionRequest::Interrupt { id: "i".into() });
    assert!(matches!(idle.out[0], Said::Failed { .. }));
    codex.message(json!({ "method": "turn/started", "params": { "turn": { "id": "t2" } } }));
    let sent = codex.request(SessionRequest::Interrupt { id: "i2".into() });
    assert_eq!(sent.to_agent[0]["method"], "turn/interrupt");
    assert_eq!(sent.to_agent[0]["params"]["turnId"], "t2");
}

#[test]
fn the_app_server_s_progress_and_status_notices_are_not_logged() {
    let mut codex = started();
    for method in [
        "account/rateLimits/updated",
        "account/updated",
        "thread/status/changed",
        "thread/started",
        "thread/settings/updated",
        "thread/name/updated",
        "turn/diff/updated",
        "item/commandExecution/outputDelta",
        "item/fileChange/outputDelta",
        "item/mcpToolCall/progress",
        "item/reasoning/summaryPartAdded",
        "item/plan/delta",
        "mcpServer/startupStatus/updated",
        "skills/changed",
        "hook/started",
        "hook/completed",
        "rawResponseItem/completed",
    ] {
        let step = codex.message(json!({ "method": method, "params": {} }));
        assert!(step.out.is_empty(), "{method} came out as {:?}", step.out);
    }
}

#[test]
fn what_adroit_cannot_answer_is_refused_and_shown_as_it_came() {
    let mut codex = started();
    let step =
        codex.message(json!({ "id": 3, "method": "mcpServer/elicitation/request", "params": {} }));
    assert_eq!(step.to_agent[0]["id"], 3);
    assert!(step.to_agent[0]["error"].is_object());
    assert!(matches!(&events(&step)[0], EventKind::Other { agent, .. } if agent == AGENT));
    let unknown = codex.message(json!({ "method": "thread/compacted", "params": {} }));
    assert!(matches!(&events(&unknown)[0], EventKind::Other { .. }));
}

#[test]
fn a_prompt_sent_again_under_its_id_starts_no_second_turn() {
    let mut codex = started();
    let first = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "once".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert_eq!(first.to_agent.len(), 1);
    let again = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "once".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert_eq!(again, Step::default(), "still in flight");
    codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    let answered = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "once".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(answered.to_agent.is_empty());
    assert_eq!(answered.out, [Said::Done { id: "r1".into() }]);
}

#[test]
fn a_prompt_while_a_turn_is_starting_waits_for_it() {
    let mut codex = started();
    let first = codex.request(SessionRequest::Prompt {
        id: "a".into(),
        text: "first".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert_eq!(first.to_agent.len(), 1);
    let second = codex.request(SessionRequest::Prompt {
        id: "b".into(),
        text: "second".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(second.to_agent.is_empty());
    assert!(matches!(&events(&second)[0], EventKind::Queued { id, .. } if id == "b"));
}

#[test]
fn a_thread_that_does_not_start_fails_the_prompts_waiting_for_it_and_those_after() {
    let (mut codex, first) = Codex::new("/work", None);
    codex.request(SessionRequest::Prompt {
        id: "early".into(),
        text: "x".into(),
        delivery: None,
        images: Vec::new(),
    });
    let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    let failed =
        codex.message(json!({ "id": step.to_agent[1]["id"], "error": { "message": "no login" } }));
    assert!(
        failed
            .out
            .iter()
            .any(|said| matches!(said, Said::Failed { id, .. } if id == "early"))
    );
    let later = codex.request(SessionRequest::Prompt {
        id: "later".into(),
        text: "y".into(),
        delivery: None,
        images: Vec::new(),
    });
    assert!(
        matches!(&later.out[0], Said::Failed { id, error } if id == "later" && error.contains("no login"))
    );
}

#[test]
fn a_turn_that_does_not_start_lets_the_next_prompt_go() {
    let mut codex = started();
    let first = codex.request(SessionRequest::Prompt {
        id: "a".into(),
        text: "first".into(),
        delivery: None,
        images: Vec::new(),
    });
    codex.request(SessionRequest::Prompt {
        id: "b".into(),
        text: "second".into(),
        delivery: None,
        images: Vec::new(),
    });
    let refused =
        codex.message(json!({ "id": first.to_agent[0]["id"], "error": { "message": "busy" } }));
    assert!(refused.out.contains(&Said::Failed {
        id: "a".into(),
        error: "busy".into()
    }));
    assert_eq!(refused.to_agent[0]["method"], "turn/start");
    assert_eq!(refused.to_agent[0]["params"]["input"][0]["text"], "second");
}

#[test]
fn a_session_resuming_a_thread_resumes_it_instead_of_starting_one() {
    let (mut codex, first) = Codex::resuming("/work", None, Some("th-old".into()));
    let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    assert_eq!(step.to_agent[1]["method"], "thread/resume");
    assert_eq!(step.to_agent[1]["params"]["threadId"], "th-old");
    let resumed = codex.message(
        json!({ "id": step.to_agent[1]["id"], "result": { "thread": { "id": "th-old" } } }),
    );
    assert!(
        matches!(&events(&resumed)[0], EventKind::Meta { conversation: Some(c), .. } if c == "th-old")
    );
}

#[test]
fn a_session_given_instructions_starts_its_thread_with_them_after_those_codex_is_configured_with() {
    let (codex, first) = Codex::new("/work", None);
    let mut codex = codex.instructed(Some("Adroit's".into()));
    let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    assert_eq!(step.to_agent[0], json!({ "method": "initialized" }));
    assert_eq!(step.to_agent[1]["method"], "config/read");
    assert_eq!(step.to_agent[1]["params"]["cwd"], "/work");
    let step = codex.message(json!({
        "id": step.to_agent[1]["id"],
        "result": { "config": { "developer_instructions": "the user's" } },
    }));
    assert_eq!(step.to_agent[0]["method"], "thread/start");
    assert_eq!(
        step.to_agent[0]["params"]["developerInstructions"],
        "the user's\n\nAdroit's"
    );
}

#[test]
fn instructions_stand_alone_when_codex_is_configured_with_none_or_its_configuration_cannot_be_read()
{
    for read in [
        json!({ "result": { "config": {} } }),
        json!({ "error": { "message": "no" } }),
    ] {
        let (codex, first) = Codex::resuming("/work", None, Some("th-old".into()));
        let mut codex = codex.instructed(Some("Adroit's".into()));
        let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
        let mut answer = read.clone();
        answer["id"] = step.to_agent[1]["id"].clone();
        let step = codex.message(answer);
        assert_eq!(step.to_agent[0]["method"], "thread/resume");
        assert_eq!(
            step.to_agent[0]["params"]["developerInstructions"],
            "Adroit's"
        );
    }
}

#[test]
fn a_session_given_no_instructions_starts_its_thread_without_reading_codex_s_configuration() {
    let (codex, first) = Codex::new("/work", None);
    let mut codex = codex.instructed(None);
    let step = codex.message(json!({ "id": first.to_agent[0]["id"], "result": {} }));
    assert_eq!(step.to_agent[1]["method"], "thread/start");
    assert!(
        step.to_agent[1]["params"]
            .get("developerInstructions")
            .is_none()
    );
}

#[test]
fn a_prompt_s_images_go_to_codex_as_inline_image_input() {
    let mut codex = started();
    let sent = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "what is this".into(),
        delivery: None,
        images: vec![adroit_protocol::PromptImage {
            mime: "image/png".into(),
            data: "iVBORw0K".into(),
        }],
    });
    let input = &sent.to_agent[0]["params"]["input"];
    assert_eq!(input[0]["text"], "what is this");
    assert_eq!(
        input[1],
        json!({ "type": "image", "url": "data:image/png;base64,iVBORw0K" })
    );
}

#[test]
fn a_follow_up_keeps_its_images_until_its_turn_starts() {
    let mut codex = started();
    let first = codex.request(SessionRequest::Prompt {
        id: "r1".into(),
        text: "one".into(),
        delivery: None,
        images: Vec::new(),
    });
    codex.message(json!({ "id": first.to_agent[0]["id"], "result": { "turn": { "id": "t1" } } }));
    codex.message(json!({ "method": "turn/started", "params": { "turn": { "id": "t1" } } }));
    codex.request(SessionRequest::Prompt {
        id: "r2".into(),
        text: "two".into(),
        delivery: Some(Delivery::FollowUp),
        images: vec![adroit_protocol::PromptImage {
            mime: "image/jpeg".into(),
            data: "/9j/".into(),
        }],
    });
    let next = codex.message(
        json!({ "method": "turn/completed", "params": { "turn": { "id": "t1", "status": "completed" } } }),
    );
    let start = next
        .to_agent
        .iter()
        .find(|message| message["method"] == "turn/start")
        .unwrap();
    assert_eq!(
        start["params"]["input"][1]["url"],
        "data:image/jpeg;base64,/9j/"
    );
}
