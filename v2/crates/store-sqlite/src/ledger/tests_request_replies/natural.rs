//! These cases use the real authenticated intake, without a background pass
//! before asserting the answer. All names, addresses and actions are synthetic.
use super::*;
use orkestr_v2_contracts::ReplyTo;

mod negatives;
mod reminders;
mod whatsapp;

fn quote_request(key: &str, words: &str, source: Uuid) -> MessageRequest {
    MessageRequest {
        client_message_id: key.into(),
        text: words.into(),
        reply_to: Some(ReplyTo {
            message_id: Some(source.to_string()),
            // Core replaces every caller-supplied quote field from the source.
            author: Some("Untrusted label".into()),
            text: "Untrusted quotation".into(),
            sent_at: None,
            is_own_reply: false,
            unavailable: false,
        }),
        author: Some(InputAuthor::Owner),
        owner_input_source: Some(OwnerInputSource::WebComposer),
        expected_provider_generation: None,
        continuation_source_run_id: None,
        retry_of: None,
        whatsapp_ledger_reply: None,
    }
}

async fn admit(lab: &Lab, credential: &str, request: MessageRequest) -> (Uuid, bool) {
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let receipt = lab
        .store()
        .admit_message_request(credential, lab.case.owner(), &lab.c, request, None)
        .await
        .unwrap();
    (receipt.receipt.message_id.0, receipt.duplicate)
}

async fn clarifications(lab: &Lab) -> i64 {
    lab.count("SELECT count(*) FROM conversation_posts WHERE request_key LIKE 'ledger-reply-clarification:%'")
        .await
}

#[tokio::test]
async fn natural_web_answers_commit_once_before_ack_and_survive_restart() {
    for kind in [
        RequestKind::Information,
        RequestKind::Choice,
        RequestKind::Approval,
    ] {
        let lab = Lab::new().await;
        let task = lab.task("synthetic-report").await;
        let (draft, words, expected) = match kind {
            RequestKind::Choice => (
                super::super::tests_binding::choice("format", Some(task)),
                "Robustness",
                ResponseValue::Choice {
                    option: "b".into(),
                    note: None,
                },
            ),
            RequestKind::Approval => (
                approval("send", Some(task), 'a'),
                "Yes",
                ResponseValue::Approval {
                    decision: ApprovalDecision::Approve,
                    action_digest: "a".repeat(64),
                    note: None,
                },
            ),
            _ => (
                ask("address", Some(task)),
                "Example street 1",
                text("Example street 1"),
            ),
        };
        let request = lab
            .agent("publish", publish(draft))
            .await
            .unwrap()
            .request
            .unwrap();
        let source = context(&lab, request.id).await.source.unwrap().reference.id;
        let input = quote_request(&Uuid::new_v4().to_string(), words, source);
        let inputs = lab.count("SELECT count(*) FROM messages").await;
        let (message, duplicate) = admit(&lab, lab.case.browser(), input.clone()).await;
        assert!(!duplicate);
        assert_eq!(
            responses(&lab, message).await,
            1,
            "the ACK follows the recorded answer"
        );
        let detail = lab.detail(task).await;
        assert_eq!(detail.requests[0].state, RequestState::Satisfied);
        assert_eq!(detail.responses[0].value, expected);
        assert_eq!(detail.responses[0].actor, LedgerActor::Owner);
        assert_eq!(detail.responses[0].channel, LedgerChannel::Web);
        assert_eq!(detail.responses[0].source_message_id, Some(message));
        assert_eq!(
            detail.responses[0].binding,
            Some(MessageBinding::ReplyQuote)
        );
        assert_eq!(detail.continuations.len(), 1);
        assert_eq!(detail.continuations[0].state, ContinuationState::Carried);
        assert_eq!(detail.continuations[0].message_id, Some(message));
        assert_eq!(lab.count("SELECT count(*) FROM messages").await, inputs + 1);
        assert_eq!(clarifications(&lab).await, 0);
        assert_eq!(pass(lab.store()).await, 0);
        let reopened = Store::open(&lab.case.database()).await.unwrap();
        let replay = reopened
            .admit_message_request(lab.case.browser(), lab.case.owner(), &lab.c, input, None)
            .await
            .unwrap();
        assert!(replay.duplicate);
        assert_eq!(replay.receipt.message_id.0, message);
        reopened.close().await;
        assert_eq!(responses(&lab, message).await, 1);
        assert_eq!(lab.detail(task).await.continuations.len(), 1);
        assert_eq!(lab.count("SELECT count(*) FROM messages").await, inputs + 1);
        lab.finish().await;
    }
}

#[tokio::test]
async fn stale_or_conditional_quoted_approval_stays_unapproved_with_one_clarification() {
    let lab = Lab::new().await;
    let request = lab
        .agent("publish", publish(approval("send", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let old = context(&lab, request.id).await.source.unwrap().reference.id;
    let mut revised = approval("send", None, 'b');
    revised.action.as_mut().unwrap().summary = "Send version 4 to the synthetic buyer".into();
    lab.agent("revise", publish(revised)).await.unwrap();
    let latest = context(&lab, request.id).await.source.unwrap().reference.id;
    assert_ne!(old, latest);
    let input = quote_request(&Uuid::new_v4().to_string(), "yes", old);
    let (message, _) = admit(&lab, lab.case.browser(), input.clone()).await;
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(
        context(&lab, request.id).await.item.request.state,
        RequestState::Open
    );
    assert_eq!(clarifications(&lab).await, 1);
    assert!(admit(&lab, lab.case.browser(), input).await.1);
    assert_eq!(clarifications(&lab).await, 1);
    let conditional = quote_request(
        &Uuid::new_v4().to_string(),
        "Yes, only if the price is lower",
        latest,
    );
    let (message, _) = admit(&lab, lab.case.browser(), conditional).await;
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(clarifications(&lab).await, 2);
    let asked = quote_request(&Uuid::new_v4().to_string(), "Why?", latest);
    let (message, _) = admit(&lab, lab.case.browser(), asked).await;
    assert_eq!(responses(&lab, message).await, 0);
    assert_eq!(
        clarifications(&lab).await,
        2,
        "discussion is ordinary input"
    );
    let accepted = quote_request(&Uuid::new_v4().to_string(), "Approve", latest);
    let (message, _) = admit(&lab, lab.case.browser(), accepted).await;
    assert_eq!(responses(&lab, message).await, 1);
    let current = context(&lab, request.id).await.item.request;
    assert_eq!(current.state, RequestState::Satisfied);
    assert!(matches!(current.answer.unwrap().value,
        ResponseValue::Approval { action_digest, .. } if action_digest == "b".repeat(64)));
    assert_eq!(clarifications(&lab).await, 2);
    lab.finish().await;
}

#[tokio::test]
async fn natural_answer_failure_rolls_back_input_response_and_continuation_before_ack() {
    let lab = Lab::new().await;
    let request = lab
        .agent("publish", publish(approval("send", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let source = context(&lab, request.id).await.source.unwrap().reference.id;
    let input = quote_request(&Uuid::new_v4().to_string(), "yes", source);
    let messages = lab.count("SELECT count(*) FROM messages").await;
    sqlx::raw_sql("CREATE TRIGGER synthetic_reply_failure BEFORE INSERT ON ledger_responses BEGIN SELECT RAISE(ABORT,'synthetic reply failure'); END;")
        .execute(&lab.store().pool).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    assert!(lab
        .store()
        .admit_message_request(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            input.clone(),
            None,
        )
        .await
        .is_err());
    assert_eq!(lab.count("SELECT count(*) FROM messages").await, messages);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    assert_eq!(clarifications(&lab).await, 0);
    assert_eq!(
        context(&lab, request.id).await.item.request.state,
        RequestState::Open
    );
    sqlx::query("DROP TRIGGER synthetic_reply_failure")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let (message, duplicate) = admit(&lab, lab.case.browser(), input).await;
    assert!(!duplicate);
    assert_eq!(responses(&lab, message).await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn legacy_explicit_answer_is_not_marked_ignored_before_its_binding_pass() {
    for (whatsapp, unrelated_quote) in [(false, false), (false, true), (true, false)] {
        let lab = Lab::new().await;
        let mut draft = ask("optional-address", None);
        draft.blocking = false;
        let request = lab
            .agent("publish", publish(draft))
            .await
            .unwrap()
            .request
            .unwrap();
        let source = context(&lab, request.id).await.source.unwrap().reference.id;
        let words = if whatsapp {
            "R-1 Answer: Example street 1"
        } else {
            "R-1@1 answer: Example street 1"
        };
        let mut input = quote_request(&Uuid::new_v4().to_string(), words, source);
        if unrelated_quote {
            let post = super::super::tests_request_sources::post(
                &lab,
                "ordinary-context",
                "A separate progress note.",
            )
            .await;
            input.reply_to.as_mut().unwrap().message_id = Some(post.id.to_string());
        } else {
            input.reply_to = None;
        }
        if whatsapp {
            input.owner_input_source = None;
        }
        let credential = if whatsapp {
            lab.case.adapter()
        } else {
            lab.case.browser()
        };
        let (message, _) = admit(&lab, credential, input.clone()).await;
        assert_eq!(
            responses(&lab, message).await,
            0,
            "legacy timing is unchanged"
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_events WHERE event='request.dormant'")
                .await,
            0
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_work_attention WHERE dormant_ms IS NOT NULL")
                .await,
            0
        );
        assert_eq!(admit(&lab, credential, input).await, (message, true));
        assert_eq!(pass(lab.store()).await, 1);
        assert_eq!(responses(&lab, message).await, 1);
        assert_eq!(
            context(&lab, request.id).await.item.request.state,
            RequestState::Satisfied
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_events WHERE event='request.dormant'")
                .await,
            0
        );
        lab.finish().await;
    }
}
