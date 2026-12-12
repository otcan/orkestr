//! Task Ledger page logic (ORK-889): receipts, counts and command bodies.
use orkestr_v2_contracts::ledger::{
    ApprovalDecision, LedgerReceipt, LedgerRequest, LedgerTask, NeedsYouItem, NeedsYouRequest,
    NeedsYouSnapshot, QuestionAnchor, RequestDelivery, RequestState, TaskControlOp,
};
use orkestr_v2_ui::ledger::*;
use serde_json::{json, Value};

const T1: &str = "11111111-1111-4111-8111-111111111111";
const T2: &str = "22222222-2222-4222-8222-222222222222";
const R1: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
const C1: &str = "cccccccc-cccc-4ccc-8ccc-cccccccccccc";
const DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn request(task: Option<&str>, kind: &str) -> LedgerRequest {
    let mut v = json!({
        "id": R1, "short_ref": "R-7", "conversation_id": C1, "request_key": "k",
        "kind": kind, "question": "Which one?", "after_answer": "I continue",
        "blocking": true, "state": "open", "revision": 3, "delivery": "web_only",
        "created_ms": 1, "updated_ms": 2
    });
    if let Some(t) = task {
        v["task_id"] = json!(t);
    }
    if kind == "approval" {
        v["action"] = json!({"digest": DIGEST, "summary": "Send the invoice"});
    }
    serde_json::from_value(v).expect("request")
}

fn item(task: Option<&str>) -> NeedsYouItem {
    NeedsYouItem {
        request: request(task, "information"),
        task_title: None,
        task_short_ref: None,
        conversation_title: Some("Taxes".into()),
        waiting_ms: 0,
    }
}

fn card(task: Option<&str>) -> NeedsYouRequest {
    let item = item(task);
    NeedsYouRequest {
        request: item.request,
        task_title: item.task_title,
        task_short_ref: item.task_short_ref,
        conversation_title: item.conversation_title,
        goal_review: None,
        question_anchor: None,
    }
}

#[test]
fn anchored_review_requires_an_open_request_and_its_exact_visible_question() {
    let anchor = QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(R1.parse().unwrap()),
        acceptance_sequence: 12,
    };
    let mut approval = card(None);
    approval.request = request(None, "approval");
    approval.request.delivery = RequestDelivery::InReply;
    approval.request.expires_ms = Some(50);
    approval.question_anchor = Some(anchor.clone());
    let snapshot = |item| {
        NeedsYou::from_snapshot(NeedsYouSnapshot {
            items: vec![item],
            by_conversation: [(C1.to_owned(), 1)].into(),
            total: 1,
            optional_goal_reviews: 0,
            truncated: false,
            snapshot_sequence: 3,
        })
    };
    let list = snapshot(approval.clone());
    let visible = "R-7 Which one?\n\nThe invoice is ready.";
    assert_eq!(
        list.anchored_requests(C1, &anchor, visible, 49)
            .collect::<Vec<_>>(),
        [&approval]
    );
    assert_eq!(list.anchored_requests(T1, &anchor, visible, 49).count(), 0);
    assert_eq!(list.anchored_requests(C1, &anchor, visible, 50).count(), 0);
    assert_eq!(
        list.anchored_requests(C1, &anchor, "An old example:\nR-7 Which one?", 49)
            .count(),
        0
    );
    let other_anchor = QuestionAnchor {
        acceptance_sequence: 13,
        ..anchor.clone()
    };
    assert_eq!(
        list.anchored_requests(C1, &other_anchor, visible, 49)
            .count(),
        0
    );
    approval.request.question = "Which other one?".into();
    assert_eq!(
        snapshot(approval.clone())
            .anchored_requests(C1, &anchor, visible, 49)
            .count(),
        0
    );
    approval.request.state = RequestState::ResponseReceived;
    assert_eq!(
        snapshot(approval)
            .anchored_requests(C1, &anchor, "R-7 Which other one?", 49)
            .count(),
        0
    );
}

#[test]
fn adopted_information_controls_only_the_exact_historical_question() {
    let anchor = QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(R1.parse().unwrap()),
        acceptance_sequence: 12,
    };
    let mut adopted = card(Some(T1));
    adopted.question_anchor = Some(anchor.clone());
    adopted.request.request_key = anchor.historical_request_key();
    let snapshot = |item| {
        NeedsYou::from_snapshot(NeedsYouSnapshot {
            items: vec![item],
            by_conversation: [(C1.to_owned(), 1)].into(),
            total: 1,
            optional_goal_reviews: 0,
            truncated: false,
            snapshot_sequence: 4,
        })
    };
    let list = snapshot(adopted.clone());
    assert_eq!(
        list.anchored_requests(C1, &anchor, "Which one?", 49)
            .count(),
        1
    );
    assert_eq!(
        list.anchored_requests(T2, &anchor, "Which one?", 49)
            .count(),
        0
    );
    assert_eq!(
        list.anchored_requests(C1, &anchor, "R-7 Which one?", 49)
            .count(),
        0
    );
    assert_eq!(
        list.anchored_requests(C1, &anchor, "> Which one?", 49)
            .count(),
        0
    );
    let other = QuestionAnchor {
        acceptance_sequence: 13,
        ..anchor.clone()
    };
    assert_eq!(
        list.anchored_requests(C1, &other, "Which one?", 49).count(),
        0
    );
    adopted.request.request_key = "ordinary-web-information".into();
    assert_eq!(
        snapshot(adopted)
            .anchored_requests(C1, &anchor, "Which one?", 49)
            .count(),
        0
    );
}

fn task(id: &str, conversation: &str) -> LedgerTask {
    serde_json::from_value(json!({
        "id": id, "short_ref": "T-1", "conversation_id": conversation, "task_key": "t",
        "title": "File", "outcome": "o", "acceptance": "a", "lifecycle": "active",
        "control": "enabled", "priority": 1, "revision": 5, "created_by": "agent",
        "created_ms": 1, "updated_ms": 2, "display": "working", "open_requests": 0
    }))
    .expect("task")
}

fn receipt(v: Value) -> LedgerReceipt {
    let mut base = json!({
        "command_id": "web-x", "kind": "request.respond", "applied": true,
        "duplicate": false, "event_sequence": 9
    });
    for (k, val) in v.as_object().expect("object") {
        base[k] = val.clone();
    }
    serde_json::from_value(base).expect("receipt")
}

fn with_response(validation: &str, extra: Value) -> LedgerReceipt {
    let mut v = json!({"response": {"id": R1, "validation": validation}});
    for (k, val) in extra.as_object().expect("object") {
        v[k] = val.clone();
    }
    receipt(v)
}

#[test]
fn receipts_use_the_contract_wording() {
    let queued = json!({"continuation": {"id": R1, "state": "queued"}});
    assert_eq!(
        receipt_text(&with_response("accepted", queued)),
        "Recorded. The next step is queued."
    );
    let pending = json!({"continuation": {"id": R1, "state": "pending"}});
    assert_eq!(
        receipt_text(&with_response("accepted", pending)),
        "Recorded. The next step is queued."
    );
    let blockers = json!({"remaining_blockers": ["R-8", "R-9"]});
    assert_eq!(
        receipt_text(&with_response("accepted", blockers)),
        "Recorded. This still waits for R-8, R-9."
    );
    assert_eq!(
        receipt_text(&with_response(
            "accepted",
            json!({"note": "waiting_for_advisory_check"})
        )),
        "The answer is saved. The task is still waiting for its recorded review date."
    );
    let paused = json!({"continuation": {"id": R1, "state": "held", "hold": "paused"}});
    assert_eq!(
        receipt_text(&with_response("accepted", paused)),
        "The answer is saved. The task is paused."
    );
    let held = json!({"continuation": {"id": R1, "state": "held", "hold": "needs_owner_session"}});
    assert_eq!(
        receipt_text(&with_response("accepted", held)),
        "The answer is saved. Execution is waiting for your session."
    );
    let carried = json!({"continuation": {"id": R1, "state": "carried"}});
    assert_eq!(
        receipt_text(&with_response("accepted", carried)),
        "Recorded with your message."
    );
    assert_eq!(
        receipt_text(&with_response("duplicate", json!({"duplicate": true}))),
        "Already recorded; nothing new was started."
    );
    assert_eq!(
        receipt_text(&with_response(
            "conflict",
            json!({"note": "request_already_answered"})
        )),
        "This request was already answered differently; your answer is kept but not applied."
    );
}

#[test]
fn receipts_never_claim_work_started() {
    let started = json!({"continuation": {"id": R1, "state": "started"}});
    let text = receipt_text(&with_response("accepted", started));
    assert_eq!(text, "Recorded.");
    for case in [
        with_response("accepted", json!({})),
        with_response("stale", json!({"note": "request_revised"})),
        receipt(json!({"kind": "task.control"})),
    ] {
        let text = receipt_text(&case).to_lowercase();
        assert!(!text.contains("started") || text.contains("nothing new was started"));
        assert!(!text.contains("resumed"));
    }
}

#[test]
fn stale_receipts_explain_and_point_to_the_current_request() {
    for (note, part) in [
        ("request_revised", "request changed"),
        ("action_changed", "action to approve changed"),
        ("something_new", "no longer the one"),
    ] {
        let text = receipt_text(&with_response("stale", json!({"note": note})));
        assert!(text.contains(part), "{text}");
        assert!(text.contains("kept but not applied") && text.contains("current request"));
    }
}

#[test]
fn control_receipts_report_the_task_state() {
    let paused = json!({"kind": "task.control", "task": {"id": T1, "short_ref": "T-1",
        "revision": 6, "lifecycle": "active", "control": "paused"}});
    assert_eq!(
        receipt_text(&receipt(paused)),
        "Recorded. The task is paused."
    );
    let resumed = json!({"kind": "task.control", "task": {"id": T1, "short_ref": "T-1",
        "revision": 7, "lifecycle": "active", "control": "enabled"}});
    assert_eq!(
        receipt_text(&receipt(resumed)),
        "Recorded. The task is not paused."
    );
}

#[test]
fn counts_state_their_units() {
    assert_eq!(
        needs_you_summary(&[item(Some(T1))], 1),
        "1 request across 1 task"
    );
    assert_eq!(
        needs_you_summary(&[item(Some(T1)), item(Some(T1)), item(Some(T2))], 3),
        "3 requests across 2 tasks"
    );
    assert_eq!(
        needs_you_summary(&[item(Some(T1)), item(None)], 2),
        "2 requests across 1 task, 1 not tied to a task"
    );
    assert_eq!(
        needs_you_summary(&[item(None)], 1),
        "1 request, none tied to a task"
    );
    assert_eq!(
        needs_you_summary(&[item(Some(T1))], 4),
        "1 request across 1 task (4 open requests in all)"
    );
    assert_eq!(tasks_summary(4, 4, 2), "4 open tasks in 2 conversations");
    assert_eq!(tasks_summary(1, 1, 1), "1 open task in 1 conversation");
    assert_eq!(
        tasks_summary(9, 4, 2),
        "9 open tasks; 4 shown in 2 conversations"
    );
    use orkestr_v2_contracts::ledger::DisplayState as D;
    assert_eq!(
        open_task_total(&[
            (D::Working, 2),
            (D::NeedsYou, 1),
            (D::Completed, 7),
            (D::Cancelled, 1)
        ]),
        3
    );
    assert_eq!(open_requests_text(0), "no open requests");
    assert_eq!(open_requests_text(2), "2 open requests");
    assert_eq!(
        empty_text(3),
        "Nothing needs you right now. 3 conversations are enrolled in the ledger."
    );
    assert!(empty_text(1).contains("1 conversation is enrolled"));
}

#[test]
fn ages_are_short_and_never_negative() {
    assert_eq!(age_label(-5), "just now");
    assert_eq!(age_label(59_999), "just now");
    assert_eq!(age_label(5 * 60_000), "5 min");
    assert_eq!(age_label(3 * 3_600_000), "3 h");
    assert_eq!(age_label(2 * 86_400_000), "2 d");
    assert_eq!(ago(10_000, 10_000), "just now");
    assert_eq!(ago(600_000, 0), "10 min ago");
}

#[test]
fn tasks_group_by_conversation_in_order() {
    let tasks = [
        task(T1, C1),
        task(T2, "dddddddd-dddd-4ddd-8ddd-dddddddddddd"),
        task(R1, C1),
    ];
    let groups = group_by_conversation(&tasks);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[0].0, C1);
    assert_eq!(groups[0].1.len(), 2);
    let mut titled = card(Some(T1));
    titled.request = serde_json::from_value(
        serde_json::to_value(&titled.request)
            .map(|mut v| {
                v["conversation_id"] = json!(C1);
                v
            })
            .expect("value"),
    )
    .expect("request");
    assert_eq!(conversation_label(&[titled], C1), "Taxes");
    assert_eq!(conversation_label(&[], C1), "Conversation cccccccc");
}

#[test]
fn needs_you_groups_only_unresolved_requests_and_orders_by_creation() {
    let c2 = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let closed = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee";
    let request_at = |id, thread, created, state| {
        let mut item = card(None);
        let mut request = serde_json::to_value(item.request).unwrap();
        request["id"] = json!(id);
        request["conversation_id"] = json!(thread);
        request["created_ms"] = json!(created);
        request["state"] = json!(state);
        item.request = serde_json::from_value(request).unwrap();
        item
    };
    let list = NeedsYou::from_snapshot(NeedsYouSnapshot {
        items: vec![
            request_at(T1, C1, 200, "open"),
            request_at(T2, c2, 150, "open"),
            request_at(R1, C1, 100, "response_received"),
            request_at(closed, closed, 0, "satisfied"),
        ],
        by_conversation: [(C1.into(), 2), (c2.into(), 1)].into(),
        total: 3,
        optional_goal_reviews: 0,
        truncated: false,
        snapshot_sequence: 0,
    });
    let groups = list.threads();
    assert_eq!(
        groups.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [C1, c2]
    );
    assert_eq!(
        list.items(C1)
            .iter()
            .map(|item| item.request.id.to_string())
            .collect::<Vec<_>>(),
        [R1, T1]
    );
    assert_eq!(list.items(c2).len(), 1);
    assert!(list.items(closed).is_empty());
    assert_eq!(list.total(), 3);
    assert_eq!(
        list.total(),
        groups
            .iter()
            .map(|(_, rows)| rows.len() as u64)
            .sum::<u64>()
    );
}

#[test]
fn omitted_cards_still_contribute_to_global_and_thread_counts() {
    let c2 = "dddddddd-dddd-4ddd-8ddd-dddddddddddd";
    let list = NeedsYou::from_snapshot(NeedsYouSnapshot {
        items: vec![card(None)],
        by_conversation: [(C1.into(), 2), (c2.into(), 200)].into(),
        total: 202,
        optional_goal_reviews: 0,
        truncated: true,
        snapshot_sequence: 1,
    });
    assert_eq!(list.total(), 202);
    assert_eq!(list.omitted(), 201);
    assert_eq!(list.count(C1), 2);
    assert_eq!(list.items(C1).len(), 1);
    assert_eq!(list.count(c2), 200);
    assert!(list.items(c2).is_empty());
}

#[test]
fn hide_key_falls_back_to_a_generic_viewer_and_stays_thread_scoped() {
    assert_eq!(
        needs_you_hide_key(None, C1),
        format!("orkestr.v2.needsYouHidden.viewer.{C1}")
    );
    assert_ne!(needs_you_hide_key(None, C1), needs_you_hide_key(None, T1));
    assert_ne!(
        needs_you_hide_key(None, C1),
        needs_you_hide_key(Some(T1), C1)
    );
}

#[test]
fn respond_commands_carry_the_seen_revision_and_exact_digest() {
    let r = request(Some(T1), "approval");
    let response = approval_response(&r, ApprovalDecision::Approve, " ok ").expect("action");
    let body = envelope("web-abc", respond_command(&r, response.clone(), None));
    assert_eq!(body["command_id"], "web-abc");
    assert_eq!(body["command"]["kind"], "request.respond");
    assert_eq!(body["command"]["request_id"], R1);
    assert_eq!(body["command"]["expected_request_revision"], 3);
    assert_eq!(body["command"]["response"]["kind"], "approval");
    assert_eq!(body["command"]["response"]["decision"], "approve");
    assert_eq!(body["command"]["response"]["action_digest"], DIGEST);
    assert_eq!(body["command"]["response"]["note"], "ok");
    assert!(body["command"].get("source").is_none());
    let source = QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(R1.parse().unwrap()),
        acceptance_sequence: 22,
    };
    let anchored = command_value(&respond_command(&r, response, Some(source.clone())));
    assert_eq!(anchored["source"], serde_json::to_value(source).unwrap());
    assert_eq!(anchored["response"], body["command"]["response"]);
    let decline = approval_response(&r, ApprovalDecision::Decline, "").expect("action");
    let body = envelope("web-abc", respond_command(&r, decline, None));
    assert_eq!(body["command"]["response"]["decision"], "decline");
    assert!(body["command"]["response"].get("note").is_none());
    assert!(
        approval_response(&request(None, "information"), ApprovalDecision::Approve, "").is_none()
    );
}

#[test]
fn text_and_choice_answers_are_validated() {
    assert!(text_response("   ").is_none());
    assert!(text_response(&"x".repeat(4_001)).is_none());
    let r = request(None, "information");
    let body = envelope(
        "web-1",
        respond_command(&r, text_response(" Yes ").expect("text"), None),
    );
    assert_eq!(
        body["command"]["response"],
        json!({"kind": "text", "text": "Yes"})
    );
    let choice = envelope("web-1", respond_command(&r, choice_response("a", ""), None));
    assert_eq!(
        choice["command"]["response"],
        json!({"kind": "choice", "option": "a"})
    );
    let noted = envelope(
        "web-1",
        respond_command(&r, choice_response("a", " why "), None),
    );
    assert_eq!(noted["command"]["response"]["note"], "why");
}

#[test]
fn control_commands_and_buttons() {
    let t = task(T1, C1);
    let body = envelope("web-2", control_command(&t, TaskControlOp::Pause));
    assert_eq!(body["command"]["kind"], "task.control");
    assert_eq!(body["command"]["operation"], "pause");
    assert_eq!(body["command"]["expected_revision"], 5);
    assert_eq!(
        control_options(&t),
        [
            (TaskControlOp::Pause, "Pause"),
            (TaskControlOp::Cancel, "Cancel task")
        ]
    );
    let mut paused = t.clone();
    paused.control = orkestr_v2_contracts::ledger::TaskControl::Paused;
    assert_eq!(
        control_options(&paused)[0],
        (TaskControlOp::Resume, "Resume")
    );
    let mut done = t;
    done.lifecycle = orkestr_v2_contracts::ledger::TaskLifecycle::Completed;
    assert!(control_options(&done).is_empty());
}

#[test]
fn a_retry_keeps_its_command_id_and_a_new_command_gets_a_new_one() {
    let r = request(None, "information");
    let first = command_value(&respond_command(
        &r,
        text_response("a").expect("text"),
        None,
    ));
    let other = command_value(&respond_command(
        &r,
        text_response("b").expect("text"),
        None,
    ));
    let id = reuse_or_new(None, &first, "uuid-1");
    assert_eq!(id, "web-uuid-1");
    let kept = (first.clone(), id.clone());
    assert_eq!(reuse_or_new(Some(&kept), &first, "uuid-2"), id);
    assert_eq!(reuse_or_new(Some(&kept), &other, "uuid-2"), "web-uuid-2");
    assert!(outcome_unknown(0) && outcome_unknown(503));
    assert!(!outcome_unknown(409) && !outcome_unknown(400));
}

#[test]
fn pending_validation_reads_as_received() {
    let pending = json!({"continuation": {"id": R1, "state": "queued"}});
    assert_eq!(
        receipt_text(&with_response("pending", pending)),
        "Received. I am checking it."
    );
}

#[test]
fn cancelled_stale_receipts_do_not_point_to_a_current_request() {
    for note in ["task_cancelled", "request_cancelled"] {
        let text = receipt_text(&with_response("stale", json!({"note": note})));
        assert!(text.contains("kept but not applied"), "{text}");
        assert!(!text.contains("current request"), "{text}");
    }
}

#[test]
fn waiting_never_reads_just_now_and_failures_explain_retry_safety() {
    assert_eq!(waiting_text(0), "waiting less than a minute");
    assert_eq!(waiting_text(5 * 60_000), "waiting 5 min");
    let lost = failure_text("R-7", 0, "Connection interrupted.");
    assert!(lost.starts_with("R-7: Connection interrupted."));
    assert!(lost.contains("exactly the same answer again is safe"));
    assert!(lost.contains("different answer is a new submission"));
    let conflict = failure_text("R-7", 409, "The request changed.");
    assert!(conflict.contains("current state") && !conflict.contains("safe"));
    assert_eq!(failure_text("T-1", 400, "Invalid."), "T-1: Invalid.");
}
