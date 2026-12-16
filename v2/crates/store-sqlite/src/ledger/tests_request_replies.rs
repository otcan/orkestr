//! Only explicit owner decisions bind a thread-native question. Discussion,
//! forged provenance and stale revisions cannot approve or satisfy it.
use super::tests_binding::{pass, quoting, responses};
use super::tests_fixture::*;
use super::tests_request_sources::{context, publish};
use super::*;
use orkestr_v2_contracts::{InputAuthor, MessageRequest, OwnerInputSource};

mod natural;

async fn web(lab: &Lab, credential: &str, words: &str, marked: bool) -> Uuid {
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    lab.store()
        .admit_message_request(
            credential,
            lab.case.owner(),
            &lab.c,
            MessageRequest {
                client_message_id: Uuid::new_v4().to_string(),
                text: words.into(),
                reply_to: None,
                expected_provider_generation: None,
                continuation_source_run_id: None,
                author: Some(InputAuthor::Owner),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: marked.then_some(OwnerInputSource::WebComposer),
            },
            None,
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

#[tokio::test]
async fn request_source_web_discussion_never_satisfies_but_explicit_answer_binds_once() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let request = lab
        .agent("publish", publish(ask("address", Some(task))))
        .await
        .unwrap()
        .request
        .unwrap();
    let mut skipped = Vec::new();
    for words in [
        "Why?",
        "R-1 Why?",
        "R-1 yes",
        "R-1 looks better",
        "R-1 change the address",
        "R-1@2 answer: stale",
    ] {
        skipped.push(web(&lab, lab.case.browser(), words, true).await);
    }
    skipped.push(
        web(
            &lab,
            lab.case.browser(),
            "R-1@1 answer: unmarked API",
            false,
        )
        .await,
    );
    skipped.push(
        web(
            &lab,
            lab.case.token(),
            "R-1@1 answer: forged provenance",
            true,
        )
        .await,
    );
    pass(lab.store()).await;
    assert_eq!(
        context(&lab, request.id).await.item.request.state,
        RequestState::Open
    );
    for message in skipped {
        assert_eq!(responses(&lab, message).await, 0);
    }
    let answer = web(
        &lab,
        lab.case.browser(),
        "R-1@1 answer: Example street 1",
        true,
    )
    .await;
    let before = (
        lab.count("SELECT count(*) FROM messages").await,
        lab.count("SELECT count(*) FROM execution_window_queue")
            .await,
    );
    assert_eq!(pass(lab.store()).await, 1);
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Satisfied);
    assert_eq!(detail.responses[0].actor, LedgerActor::Owner);
    assert_eq!(detail.responses[0].channel, LedgerChannel::Web);
    assert_eq!(detail.responses[0].source_message_id, Some(answer));
    assert_eq!(detail.responses[0].value, text("Example street 1"));
    assert_eq!(detail.continuations[0].state, ContinuationState::Carried);
    assert_eq!(detail.continuations[0].message_id, Some(answer));
    assert_eq!(
        before,
        (
            lab.count("SELECT count(*) FROM messages").await,
            lab.count("SELECT count(*) FROM execution_window_queue")
                .await
        )
    );
    assert_eq!(pass(lab.store()).await, 0);
    assert_eq!(responses(&lab, answer).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn request_source_approval_requires_current_revision_and_exact_digest() {
    let lab = Lab::new().await;
    let request = lab
        .agent("publish", publish(approval("send", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let mut changed = approval("send", None, 'b');
    changed.action.as_mut().unwrap().summary = "Send version 4 to the synthetic buyer".into();
    let stale = web(
        &lab,
        lab.case.browser(),
        &format!("R-1@1 approve: {}", "a".repeat(64)),
        true,
    )
    .await;
    lab.agent("revise", publish(changed)).await.unwrap();
    for words in ["yes", "R-1 yes", "R-1 approve", "R-1 looks better", "Why?"] {
        web(&lab, lab.case.browser(), words, true).await;
    }
    let digest_only = web(
        &lab,
        lab.case.browser(),
        &format!("R-1@2 approve: {}", "a".repeat(64)),
        true,
    )
    .await;
    pass(lab.store()).await;
    assert_eq!(responses(&lab, stale).await, 0);
    assert_eq!(responses(&lab, digest_only).await, 0);
    assert_eq!(
        context(&lab, request.id).await.item.request.state,
        RequestState::Open
    );
    assert!(matches!(
        lab.agent(
            "agent-approval",
            respond(
                request.id,
                2,
                ResponseValue::Approval {
                    decision: ApprovalDecision::Approve,
                    action_digest: "b".repeat(64),
                    note: None,
                }
            )
        )
        .await,
        Err(ResourceError::Unauthorized)
    ));
    let explicit = web(
        &lab,
        lab.case.browser(),
        &format!("R-1@2 approve: {}", "b".repeat(64)),
        true,
    )
    .await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(responses(&lab, explicit).await, 1);
    let current = context(&lab, request.id).await;
    assert_eq!(current.item.request.state, RequestState::Satisfied);
    assert_eq!(current.source.unwrap().request_revision, 2);
    assert!(current.source_text.unwrap().contains("Send version 4"));
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        2
    );
    lab.finish().await;
}

#[tokio::test]
async fn request_source_whatsapp_discussion_stays_open_and_explicit_channels_work() {
    let lab = Lab::new().await;
    let request = lab
        .agent("publish", publish(ask("address", None)))
        .await
        .unwrap()
        .request
        .unwrap();
    let original = context(&lab, request.id).await.source_text.unwrap();
    for (index, words) in ["Why?", "looks better", "yes", "R-1 why?"]
        .iter()
        .enumerate()
    {
        let message = quoting(&lab, &format!("discussion-{index}"), words, &original, true).await;
        pass(lab.store()).await;
        assert_eq!(responses(&lab, message).await, 0);
    }
    assert_eq!(
        context(&lab, request.id).await.item.request.state,
        RequestState::Open
    );
    let answer = quoting(&lab, "answer", "Answer: Example street 1", &original, true).await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(responses(&lab, answer).await, 1);
    let approval = lab
        .agent("approval", publish(approval("send", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let owner = lab
        .message(
            "explicit-existing-channel",
            "R-2 approve",
            Some(InputAuthor::Owner),
        )
        .await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(responses(&lab, owner).await, 1);
    assert_eq!(
        context(&lab, approval.id).await.item.request.state,
        RequestState::Satisfied
    );
    lab.finish().await;
}
