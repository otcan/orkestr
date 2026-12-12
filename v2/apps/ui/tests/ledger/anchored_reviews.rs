use super::*;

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
