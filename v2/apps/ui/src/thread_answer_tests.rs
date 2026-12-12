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
    let answer = ThreadAnswer::new(request(), scope.generation());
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
    let mut answer = ThreadAnswer::new(request(), 1);
    assert_eq!(answer.blocked(10), None);
    answer.request.revision = 2;
    answer.request.question = "Which revised sample should we use?".into();
    assert!(answer.blocked(10).unwrap().contains("changed"));
    assert_eq!(answer.seen_revision, 1);
    answer.seen_revision = answer.request.revision;
    assert_eq!(answer.blocked(10), None);
}

#[test]
fn text_mode_cannot_approve_choose_answer_closed_or_unavailable_requests() {
    let mut answer = ThreadAnswer::new(request(), 1);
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
