//! Answers: replay and compatible duplicates, conflicts, stale revisions,
//! approval digests, several blockers, and agent-bound owner messages.
use super::tests_fixture::*;
use super::*;

#[path = "tests_respond_sources.rs"]
mod sources;
use orkestr_v2_contracts::InputAuthor;

fn approve(digest: char, decision: ApprovalDecision) -> ResponseValue {
    ResponseValue::Approval {
        decision,
        action_digest: digest.to_string().repeat(64),
        note: None,
    }
}

#[tokio::test]
async fn anchored_response_refuses_a_source_removed_after_focus() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-answer-at-source").await;
    let draft = approval("synthetic-source-approval", Some(task), 'a');
    let opened = lab.open("open-source-approval", draft.clone()).await;
    let text = format!("{} {}", opened.short_ref, draft.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "publish-question", &[&text])
        .await;
    let owner = lab.case.owner();
    let browser = lab.case.browser();
    let snapshot = lab.store().ledger_needs_you(browser, owner).await.unwrap();
    let focus = snapshot.items[0].question_anchor.as_ref().unwrap();
    let accepted = lab
        .store()
        .accepted_results_authenticated(browser, &lab.c, 0, 20)
        .await
        .unwrap();
    let reply = accepted.results.last().unwrap();
    assert_eq!(focus.completion_event_id, reply.completion_event_id);
    assert_eq!(focus.acceptance_sequence, reply.acceptance_sequence);
    let value = approve('a', ApprovalDecision::Approve);
    let anchored = |source| {
        LedgerCommand::RequestRespond(RequestRespond {
            request_id: opened.id,
            expected_request_revision: opened.revision,
            response: value.clone(),
            source: Some(source),
        })
    };
    assert_eq!(
        lab.owner(
            "wrong-source",
            anchored(QuestionAnchor {
                acceptance_sequence: focus.acceptance_sequence + 1,
                ..focus.clone()
            })
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_request_response_source_unverified"
        ))
    );

    lab.store()
        .remove_provider_payload(owner, &lab.c, reply.payload_id.as_ref().unwrap())
        .await
        .unwrap();
    let snapshot = lab.store().ledger_needs_you(browser, owner).await.unwrap();
    assert!(snapshot.items[0].question_anchor.is_none());
    assert_eq!(
        lab.owner("answer-from-old-focus", anchored(focus.clone()))
            .await,
        Err(ResourceError::Conflict(
            "ledger_request_response_source_unverified"
        ))
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Open);
    assert_eq!(detail.requests[0].revision, opened.revision);
    assert!(detail.responses.is_empty());
    assert!(detail.continuations.is_empty());

    let normal = lab
        .owner(
            "answer-from-needs-you",
            respond(opened.id, opened.revision, value),
        )
        .await
        .unwrap();
    assert_eq!(
        normal.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    assert_eq!(
        lab.detail(task).await.requests[0].state,
        RequestState::Satisfied
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_replayed_or_compatible_answer_creates_no_second_continuation() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = || respond(r.id, 1, text("Main street 1"));
    let first = lab.owner("web-1", answer()).await.unwrap();
    assert!(first.applied && !first.duplicate);
    assert_eq!(
        first.response.as_ref().unwrap().validation,
        ResponseValidation::Accepted
    );
    assert_eq!(
        first.request.as_ref().unwrap().state,
        RequestState::Satisfied
    );
    let replay = lab.owner("web-1", answer()).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(
        LedgerReceipt {
            duplicate: false,
            ..replay
        },
        first
    );
    // The same answer as the owner's WhatsApp reply (another command id).
    let message = lab
        .message("wa-1", "R-1: Main street 1", Some(InputAuthor::Owner))
        .await;
    let whatsapp = lab.whatsapp("wa-cmd-1", answer(), message).await.unwrap();
    assert!(!whatsapp.applied && !whatsapp.duplicate);
    assert_eq!(
        whatsapp.response.as_ref().unwrap().validation,
        ResponseValidation::Duplicate
    );
    assert_eq!(whatsapp.note.as_deref(), Some("already_applied"));
    assert_eq!(whatsapp.continuation, first.continuation);
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.responses.len(), 2);
    let wa = &detail.responses[1];
    assert_eq!(
        (wa.channel, wa.source_message_id, wa.binding),
        (
            LedgerChannel::Whatsapp,
            Some(message),
            Some(MessageBinding::ReplyQuote)
        )
    );
    // That message's command replays within its own scope.
    let again = lab.whatsapp("wa-cmd-1", answer(), message).await.unwrap();
    assert!(again.duplicate);
    let scope =
        format!("SELECT count(*) FROM ledger_command_receipts WHERE scope='message:{message}'");
    assert_eq!(lab.count(&scope).await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_conflicting_answer_is_kept_and_the_applied_one_stays() {
    let lab = Lab::new().await;
    let task = lab.task("study").await;
    let choice = RequestOpen {
        request_kind: RequestKind::Choice,
        options: vec![
            RequestOption {
                key: "a".into(),
                label: "Benchmark".into(),
            },
            RequestOption {
                key: "b".into(),
                label: "Robustness".into(),
            },
        ],
        ..ask("focus", Some(task))
    };
    let r = lab.open("ask-1", choice).await;
    let pick = |option: &str| ResponseValue::Choice {
        option: option.into(),
        note: None,
    };
    assert!(
        lab.owner("c1", respond(r.id, 1, pick("a")))
            .await
            .unwrap()
            .applied
    );
    let other = lab.owner("c2", respond(r.id, 1, pick("b"))).await.unwrap();
    assert!(!other.applied);
    assert_eq!(
        other.response.unwrap().validation,
        ResponseValidation::Conflict
    );
    assert_eq!(other.note.as_deref(), Some("request_already_answered"));
    // Unknown options and values of another kind are refused, not kept.
    assert_eq!(
        lab.owner("c3", respond(r.id, 1, pick("z"))).await,
        Err(ResourceError::Invalid)
    );
    assert_eq!(
        lab.owner("c4", respond(r.id, 1, text("b"))).await,
        Err(ResourceError::Invalid)
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].answer.as_ref().unwrap().value, pick("a"));
    let validations: Vec<_> = detail.responses.iter().map(|r| r.validation).collect();
    assert_eq!(
        validations,
        [ResponseValidation::Accepted, ResponseValidation::Conflict]
    );
    assert_eq!(detail.continuations.len(), 1);
    lab.finish().await;
}

#[tokio::test]
async fn an_answer_to_an_old_revision_is_stale_and_the_new_one_applies() {
    let lab = Lab::new().await;
    let task = lab.task("cover").await;
    let other = lab.task("other").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let changed = RequestOpen {
        question: "Which legal address goes on the cover?".into(),
        ..ask("address", Some(task))
    };
    let revised = lab.open("ask-2", changed.clone()).await;
    assert_eq!((revised.id, revised.revision), (r.id, 2));
    let same = lab
        .agent("ask-3", LedgerCommand::RequestOpen(changed.clone()))
        .await
        .unwrap();
    assert_eq!(
        (same.applied, same.note.as_deref()),
        (false, Some("unchanged"))
    );
    assert_eq!(
        lab.agent(
            "ask-4",
            LedgerCommand::RequestOpen(RequestOpen {
                task_id: Some(other),
                ..changed
            })
        )
        .await,
        Err(ResourceError::Conflict("ledger_request_task_changed"))
    );
    let stale = lab
        .owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(!stale.applied);
    assert_eq!(
        stale.response.unwrap().validation,
        ResponseValidation::Stale
    );
    assert_eq!(stale.note.as_deref(), Some("request_revised"));
    assert!(stale.continuation.is_none());
    let accepted = lab
        .owner("w2", respond(r.id, 2, text("Main street 2")))
        .await
        .unwrap();
    assert!(accepted.applied && accepted.continuation.is_some());
    // A genuinely changed requirement opens the answered request again.
    let third = RequestOpen {
        question: "Which address, with postcode?".into(),
        ..ask("address", Some(task))
    };
    let reopened = lab.open("ask-5", third).await;
    assert_eq!((reopened.revision, reopened.state), (3, RequestState::Open));
    let detail = lab.detail(task).await;
    assert!(detail.requests[0].answer.is_none());
    assert_eq!(detail.responses.len(), 2);
    lab.finish().await;
}

#[tokio::test]
async fn an_approval_binds_to_its_exact_action_digest() {
    let lab = Lab::new().await;
    let task = lab.task("send").await;
    let r = lab
        .open("appr-1", approval("send-v3", Some(task), 'a'))
        .await;
    let revised = lab
        .open("appr-2", approval("send-v3", Some(task), 'b'))
        .await;
    assert_eq!(revised.revision, 2);
    let old = lab
        .owner(
            "a1",
            respond(r.id, 2, approve('a', ApprovalDecision::Approve)),
        )
        .await
        .unwrap();
    assert_eq!(
        (old.applied, old.note.as_deref()),
        (false, Some("action_changed"))
    );
    let current = lab
        .owner(
            "a2",
            respond(r.id, 2, approve('b', ApprovalDecision::Approve)),
        )
        .await
        .unwrap();
    assert!(current.applied);
    assert_eq!(current.request.unwrap().state, RequestState::Satisfied);
    assert_eq!(
        current.continuation.unwrap().state,
        ContinuationState::Queued
    );
    // A thread-scoped approval declined: declined, and the thread replans.
    let t = lab.open("appr-3", approval("publish", None, 'c')).await;
    let declined = lab
        .owner(
            "a3",
            respond(t.id, 1, approve('c', ApprovalDecision::Decline)),
        )
        .await
        .unwrap();
    assert!(declined.applied);
    assert_eq!(declined.request.unwrap().state, RequestState::Declined);
    assert!(declined.continuation.is_some());
    let replan = format!("SELECT count(*) FROM ledger_continuations WHERE purpose='replan_thread' AND task_id IS NULL AND dedupe_key='request:{}:rev:1'", t.id);
    assert_eq!(lab.count(&replan).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn closing_an_already_answered_question_checks_the_revision_and_does_not_continue() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let question = RequestOpen {
        blocking: false,
        ..ask("address", Some(task))
    };
    let original = lab.open("ask-original", question.clone()).await;
    let revised = lab
        .open(
            "ask-revised",
            RequestOpen {
                question: "Which office address goes on the report?".into(),
                ..question
            },
        )
        .await;
    let close = |expected| {
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: original.id,
            reason: Some("Owner already answered in chat.".into()),
            expected_request_revision: Some(expected),
        })
    };
    assert!(matches!(
        lab.owner("close-stale", close(original.revision)).await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    ));
    let cleared = lab
        .owner("close-current", close(revised.revision))
        .await
        .unwrap();
    assert!(cleared.applied);
    assert_eq!(cleared.request.unwrap().state, RequestState::Cancelled);
    assert!(cleared.response.is_none());
    assert!(cleared.continuation.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn cancelling_an_already_cancelled_request_ignores_a_stale_revision() {
    let lab = Lab::new().await;
    let question = ask("address", None);
    let original = lab.open("cancel-original", question.clone()).await;
    let revised = lab
        .open(
            "cancel-revised",
            RequestOpen {
                question: "Which office address goes on the report?".into(),
                ..question
            },
        )
        .await;
    assert!(revised.revision > original.revision);
    let cancel = |revision| {
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: original.id,
            reason: None,
            expected_request_revision: Some(revision),
        })
    };
    let first = lab
        .owner("cancel-current", cancel(revised.revision))
        .await
        .unwrap();
    assert!(first.applied);
    let retry = lab
        .owner("cancel-retry", cancel(original.revision))
        .await
        .unwrap();
    assert!(!retry.applied);
    assert_eq!(retry.note.as_deref(), Some("request_cancelled"));
    let request = retry.request.unwrap();
    assert_eq!(request.state, RequestState::Cancelled);
    assert_eq!(request.revision, revised.revision);
    assert!(retry.response.is_none());
    assert!(retry.continuation.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events WHERE event='request.cancelled'")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn two_blockers_give_exactly_one_continuation() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r1 = lab.open("ask-1", ask("address", Some(task))).await;
    let r2 = lab.open("ask-2", ask("vat", Some(task))).await;
    let r3 = lab
        .open(
            "ask-3",
            RequestOpen {
                blocking: false,
                ..ask("colour", Some(task))
            },
        )
        .await;
    let first = lab
        .owner("w1", respond(r1.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(first.applied && first.continuation.is_none());
    assert_eq!(first.remaining_blockers, ["R-2"]);
    let side = lab
        .owner("w2", respond(r3.id, 1, text("Blue")))
        .await
        .unwrap();
    assert_eq!(
        (
            side.continuation.is_none(),
            side.remaining_blockers.as_slice()
        ),
        (true, ["R-2".to_string()].as_slice())
    );
    let last = lab
        .owner("w3", respond(r2.id, 1, text("DE000000000")))
        .await
        .unwrap();
    assert!(last.remaining_blockers.is_empty());
    assert_eq!(last.continuation.unwrap().state, ContinuationState::Queued);
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(
        detail.continuations[0].dedupe_key,
        format!("task:{task}:epoch:1")
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_handed_off_continuation_is_never_reused() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r1 = lab.open("ask-1", ask("address", Some(task))).await;
    let side = |key: &str| RequestOpen {
        blocking: false,
        ..ask(key, Some(task))
    };
    let r2 = lab.open("ask-2", side("colour")).await;
    let r3 = lab.open("ask-3", side("font")).await;
    // The web answer hands its continuation to the scheduler at once.
    let queued = lab
        .owner("w1", respond(r1.id, 1, text("Main street 1")))
        .await
        .unwrap()
        .continuation
        .unwrap();
    assert_eq!(queued.state, ContinuationState::Queued);
    // The owner's WhatsApp answer to another request: his own message
    // carries the next epoch; the queued one is left alone.
    let message = lab
        .message("wa-1", "R-2: blue", Some(InputAuthor::Owner))
        .await;
    let carried = lab
        .whatsapp("wa-cmd-1", respond(r2.id, 1, text("Blue")), message)
        .await
        .unwrap()
        .continuation
        .unwrap();
    assert_ne!(carried.id, queued.id);
    assert_eq!(
        (carried.state, carried.message_id),
        (ContinuationState::Carried, Some(message))
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations WHERE state='pending'")
            .await,
        0
    );
    // A carried continuation is in the runtime's hands too.
    let next = lab
        .owner("w2", respond(r3.id, 1, text("Serif")))
        .await
        .unwrap()
        .continuation
        .unwrap();
    assert!(next.id != queued.id && next.id != carried.id);
    assert_eq!(next.state, ContinuationState::Queued);
    let detail = lab.detail(task).await;
    let keys: Vec<_> = detail
        .continuations
        .iter()
        .map(|k| k.dedupe_key.clone())
        .collect();
    assert_eq!(
        keys,
        [
            format!("task:{task}:epoch:1"),
            format!("task:{task}:epoch:2"),
            format!("task:{task}:epoch:3")
        ]
    );
    lab.finish().await;
}
