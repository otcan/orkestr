use super::*;
use std::collections::BTreeMap;

const THREAD: &str = "00000000-0000-4000-8000-000000000001";

fn request() -> LedgerRequest {
    serde_json::from_value(serde_json::json!({
        "id": "00000000-0000-4000-8000-000000000002", "short_ref": "R-1",
        "conversation_id": THREAD, "request_key": "synthetic-question",
        "kind": "information", "question": "Which synthetic title should we use?",
        "after_answer": "Continue preparing the sample.", "blocking": true,
        "state": "open", "revision": 1, "delivery": "web_only",
        "created_ms": 1, "updated_ms": 1,
    }))
    .unwrap()
}

#[test]
fn answer_intent_is_fenced_to_the_visible_thread_and_owner_session() {
    let mut scope = SessionScope::default();
    scope.activate(THREAD, &mut BTreeMap::new());
    let answer = ThreadAnswer::new(request(), scope.generation(), None);
    assert!(answer.belongs_to(THREAD, &scope));
    assert!(!answer.belongs_to("00000000-0000-4000-8000-000000000003", &scope));
    scope.invalidate();
    assert!(!answer.belongs_to(THREAD, &scope));
    scope.activate(THREAD, &mut BTreeMap::new());
    assert!(
        !answer.belongs_to(THREAD, &scope),
        "reauthentication cannot restore old answer intent"
    );
}

#[test]
fn a_live_revision_requires_an_explicit_read_acknowledgement() {
    let mut answer = ThreadAnswer::new(request(), 1, None);
    assert_eq!(answer.blocked(10), None);
    answer.request.revision = 2;
    answer.request.question = "Which revised sample should we use?".into();
    assert!(answer.blocked(10).unwrap().contains("changed"));
    assert_eq!(answer.seen_revision, 1);
    answer.seen_revision = answer.request.revision;
    assert_eq!(answer.blocked(10), None);
}

#[test]
fn explicit_text_answer_carries_the_exact_accepted_question_anchor() {
    let source = QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(
            "00000000-0000-4000-8000-000000000003".parse().unwrap(),
        ),
        acceptance_sequence: 27,
    };
    let answer = ThreadAnswer::new(request(), 1, Some(source.clone()));
    let command = crate::ledger::respond_command(
        &answer.request,
        crate::ledger::text_response("Synthetic title").unwrap(),
        answer.source.clone(),
    );
    let body = crate::ledger::command_value(&command);
    assert_eq!(body["source"], serde_json::to_value(source).unwrap());
    assert_eq!(body["expected_request_revision"], 1);
    let changed =
        crate::ledger::failure_text("R-1", 409, "ledger_request_response_source_unverified");
    assert!(changed.contains("No answer was recorded") && changed.contains("draft is kept"));
}

#[test]
fn refresh_never_downgrades_or_retargets_an_anchored_answer() {
    let source = QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(
            "00000000-0000-4000-8000-000000000003".parse().unwrap(),
        ),
        acceptance_sequence: 27,
    };
    for next in [
        None,
        Some(QuestionAnchor {
            acceptance_sequence: 28,
            ..source.clone()
        }),
    ] {
        let mut answer = ThreadAnswer::new(request(), 1, Some(source.clone()));
        answer.refresh(request(), next, true);
        assert_eq!(answer.source, Some(source.clone()));
        assert!(answer.blocked(10).unwrap().contains("unavailable"));
        // Acknowledging a new revision alone cannot clear a source mismatch.
        answer.seen_revision = answer.request.revision;
        assert!(answer.blocked(10).is_some());
    }
}

#[test]
fn canonical_posts_and_updates_need_retained_text_but_no_result_anchor() {
    let mut value: RequestThreadContext = serde_json::from_value(serde_json::json!({
        "item": {"request": request()}, "source": null, "source_text": null,
    }))
    .unwrap();
    value.item.request.delivery = RequestDelivery::InReply;
    assert!(
        !source_available(&value),
        "an unlinked legacy reply cannot lose its anchor silently"
    );
    for kind in ["post", "update", "result"] {
        value.source = Some(
            serde_json::from_value(serde_json::json!({
                "reference": {"kind":kind,"id":"00000000-0000-4000-8000-000000000003"},
                "request_revision":1,"text_sha256":"a".repeat(64),
            }))
            .unwrap(),
        );
        value.source_text = Some("Synthetic retained question".into());
        assert_eq!(source_available(&value), kind != "result");
        value.source_text = None;
        assert!(!source_available(&value));
    }
}

#[test]
fn a_retained_information_question_requires_its_exact_anchor_in_answer_mode() {
    let anchor = QuestionAnchor {
        completion_event_id: orkestr_v2_contracts::EventId(
            "00000000-0000-4000-8000-000000000003".parse().unwrap(),
        ),
        acceptance_sequence: 27,
    };
    let mut request = request();
    request.request_key = anchor.historical_request_key();
    let answer = ThreadAnswer::new(request.clone(), 1, None);
    assert!(answer.blocked(10).unwrap().contains("unavailable"));
    let mut context: RequestThreadContext = serde_json::from_value(serde_json::json!({
        "item": {"request": request}, "source": null, "source_text": null,
    }))
    .unwrap();
    assert!(!source_available(&context));
    context.item.question_anchor = Some(anchor.clone());
    assert!(source_available(&context));
    let answer = ThreadAnswer::new(context.item.request, 1, Some(anchor));
    assert_eq!(answer.blocked(10), None);
}

#[test]
fn text_mode_cannot_approve_choose_answer_closed_or_unavailable_requests() {
    let mut answer = ThreadAnswer::new(request(), 1, None);
    for kind in [RequestKind::Approval, RequestKind::Choice] {
        answer.request.kind = kind;
        assert!(answer
            .blocked(10)
            .unwrap()
            .contains("explicit decision controls"));
    }
    answer.request.kind = RequestKind::Information;
    answer.request.state = RequestState::Satisfied;
    assert!(answer.blocked(10).unwrap().contains("no longer waiting"));
    answer.request.state = RequestState::Open;
    answer.request.expires_ms = Some(10);
    assert!(answer.blocked(10).unwrap().contains("expired"));
    answer.request.expires_ms = None;
    answer.source_available = false;
    assert!(answer.blocked(10).unwrap().contains("unavailable"));
}
