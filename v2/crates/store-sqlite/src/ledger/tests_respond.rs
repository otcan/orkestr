//! Answers: replay and compatible duplicates, conflicts, stale revisions,
//! approval digests, several blockers, and agent-bound owner messages.
use super::respond::names_request;
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::InputAuthor;

fn approve(digest: char, decision: ApprovalDecision) -> ResponseValue {
    ResponseValue::Approval {
        decision,
        action_digest: digest.to_string().repeat(64),
        note: None,
    }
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
        ContinuationState::Pending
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
    assert_eq!(last.continuation.unwrap().state, ContinuationState::Pending);
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(
        detail.continuations[0].dedupe_key,
        format!("task:{task}:epoch:1")
    );
    lab.finish().await;
}

#[tokio::test]
async fn an_agent_binds_only_a_fresh_verified_owner_message() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let early = lab
        .message("early", "Main street 1", Some(InputAuthor::Owner))
        .await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = |message| bind(r.id, 1, text("Main street 1"), message);
    assert_eq!(
        lab.agent("b0", answer(early)).await,
        Err(ResourceError::Conflict("ledger_source_too_old"))
    );
    for (key, author) in [
        ("m1", Some(InputAuthor::Member)),
        ("m2", Some(InputAuthor::V1Agent)),
        ("m3", Some(InputAuthor::V1Owner)),
        ("m4", None),
    ] {
        let message = lab.message(key, "Main street 1", author).await;
        assert_eq!(
            lab.agent(&format!("b-{key}"), answer(message)).await,
            Err(ResourceError::Conflict("ledger_source_not_owner")),
            "{key}"
        );
    }
    let said = lab
        .message("o1", "It is Main street 1", Some(InputAuthor::Owner))
        .await;
    let bound = lab.agent("b1", answer(said)).await.unwrap();
    assert!(bound.applied);
    let continuation = bound.continuation.unwrap();
    assert_eq!(
        (continuation.state, continuation.message_id),
        (ContinuationState::Carried, Some(said))
    );
    let response = &lab.detail(task).await.responses[0];
    assert_eq!(
        (response.actor, response.channel),
        (LedgerActor::Owner, LedgerChannel::Whatsapp)
    );
    assert_eq!(
        (response.binding, response.source_message_id),
        (Some(MessageBinding::AgentProposed), Some(said))
    );
    // Approvals: with two unresolved, only a message naming the request binds.
    let a1 = lab.open("appr-1", approval("send", Some(task), 'a')).await;
    let a2 = lab.open("appr-2", approval("publish", None, 'b')).await;
    let vague = lab
        .message("o2", "yes, go ahead", Some(InputAuthor::Owner))
        .await;
    let go = |request: LedgerRequestId, digest, message| {
        bind(
            request,
            1,
            approve(digest, ApprovalDecision::Approve),
            message,
        )
    };
    assert_eq!(
        lab.agent("b2", go(a1.id, 'a', vague)).await,
        Err(ResourceError::Conflict("ledger_binding_ambiguous"))
    );
    let named = lab
        .message("o3", "r-2 approved.", Some(InputAuthor::Owner))
        .await;
    assert!(
        lab.agent("b3", go(a1.id, 'a', named))
            .await
            .unwrap()
            .applied
    );
    // Now the only unresolved request: the plain "yes" binds to it.
    assert_eq!(a2.short_ref, "R-3");
    assert!(
        lab.agent("b4", go(a2.id, 'b', vague))
            .await
            .unwrap()
            .applied
    );
    lab.finish().await;
}

#[test]
fn request_references_match_whole_words_only() {
    assert!(names_request("R-12 approved", "R-12"));
    assert!(names_request("ok (r-12).", "R-12"));
    assert!(!names_request("R-123 approved", "R-12"));
    assert!(!names_request("xR-12 approved", "R-12"));
    assert!(!names_request("R-1-2", "R-12"));
    assert!(!names_request("approved", "R-12"));
}
