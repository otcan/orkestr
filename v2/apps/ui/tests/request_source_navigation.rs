use orkestr_v2_contracts::ledger::{
    NeedsYouRequest, NeedsYouSnapshot, QuestionAnchor, RequestSourceKind, RequestState,
};
use orkestr_v2_ui::ledger::NeedsYou;
use serde_json::json;

const THREAD: &str = "00000000-0000-4000-8000-000000000001";
const REQUEST: &str = "00000000-0000-4000-8000-000000000002";
const SOURCE: &str = "00000000-0000-4000-8000-000000000003";

fn item() -> NeedsYouRequest {
    serde_json::from_value(json!({
        "request": {"id": REQUEST, "short_ref": "R-1", "conversation_id": THREAD,
            "request_key": "sample", "kind": "information", "question": "Which sample format?",
            "after_answer": "Finish the sample.", "blocking": true, "state": "open",
            "revision": 2, "delivery": "in_reply", "created_ms": 1, "updated_ms": 2},
        "question_anchor": {"completion_event_id": SOURCE, "acceptance_sequence": 15},
        "source": {"reference": {"kind": "result", "id": SOURCE},
            "request_revision": 2, "text_sha256": "a".repeat(64)}
    }))
    .unwrap()
}

fn list(item: NeedsYouRequest) -> NeedsYou {
    NeedsYou::from_snapshot(NeedsYouSnapshot {
        items: vec![item],
        by_conversation: [(THREAD.into(), 1)].into(),
        total: 1,
        optional_goal_reviews: 0,
        truncated: false,
        snapshot_sequence: 4,
    })
}

#[test]
fn original_source_links_require_the_current_request_and_exact_source_scope() {
    let original = item();
    let anchor = original.question_anchor.clone().unwrap();
    let current = list(original.clone());
    assert_eq!(current.requests_at_source(THREAD, &anchor).count(), 1);
    assert_eq!(current.requests_at_source(REQUEST, &anchor).count(), 0);
    let wrong = QuestionAnchor {
        acceptance_sequence: 16,
        ..anchor.clone()
    };
    assert_eq!(current.requests_at_source(THREAD, &wrong).count(), 0);
    let mut stale = original.clone();
    stale.source.as_mut().unwrap().request_revision = 1;
    assert_eq!(list(stale).requests_at_source(THREAD, &anchor).count(), 0);
    let mut foreign = original.clone();
    foreign.source.as_mut().unwrap().reference.id = REQUEST.parse().unwrap();
    assert_eq!(list(foreign).requests_at_source(THREAD, &anchor).count(), 0);
    let mut post = original;
    post.source.as_mut().unwrap().reference.kind = RequestSourceKind::Post;
    assert_eq!(list(post).requests_at_source(THREAD, &anchor).count(), 0);
}

#[test]
fn legacy_and_received_requests_can_open_details_but_closed_requests_leave_the_links() {
    let mut request = item();
    let anchor = request.question_anchor.clone().unwrap();
    request.source = None;
    assert_eq!(
        list(request.clone())
            .requests_at_source(THREAD, &anchor)
            .count(),
        1
    );
    request.request.state = RequestState::ResponseReceived;
    assert_eq!(
        list(request.clone())
            .requests_at_source(THREAD, &anchor)
            .count(),
        1
    );
    request.request.state = RequestState::Satisfied;
    assert_eq!(list(request).requests_at_source(THREAD, &anchor).count(), 0);
}
