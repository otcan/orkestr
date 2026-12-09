//! WhatsApp reply binding (ORK-888): quote replies and explicit references
//! bind once, the owner's message carries its own turn, duplicates and old
//! replies stay visible, and a restart mid-backlog binds each message once.
use super::binding::{consider, Candidate};
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::{InputAuthor, MessageRequest, OwnerInputSource, ReplyTo};
use std::time::Duration;

/// One pass of the background binder.
pub(super) async fn pass(store: &Store) -> u32 {
    store.ledger_bind_owner_messages(50).await.unwrap()
}

/// An owner WhatsApp message quoting an earlier message.
pub(super) async fn quoting(lab: &Lab, key: &str, text: &str, quote: &str, own: bool) -> Uuid {
    quoting_sent(lab, key, text, quote, own, None).await
}

/// The same, for a quoted message the relay says was sent at `sent_at`.
pub(super) async fn quoting_sent(
    lab: &Lab,
    key: &str,
    text: &str,
    quote: &str,
    own: bool,
    sent_at: Option<String>,
) -> Uuid {
    let reply = ReplyTo {
        message_id: Some(format!("provider-{key}")),
        author: Some(if own { "Orkestr" } else { "Member" }.into()),
        sent_at,
        text: quote.into(),
        is_own_reply: own,
        unavailable: false,
    };
    let input = MessageRequest {
        client_message_id: key.into(),
        text: text.into(),
        reply_to: Some(reply),
        expected_provider_generation: None,
        continuation_source_run_id: None,
        author: Some(InputAuthor::Owner),
        retry_of: None,
        whatsapp_ledger_reply: None,
        owner_input_source: Some(OwnerInputSource::WhatsappAdapter),
    };
    tokio::time::sleep(Duration::from_millis(5)).await;
    let admission = lab
        .store()
        .admit_message_request(lab.case.adapter(), lab.case.owner(), &lab.c, input, None)
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;
    admission.receipt.message_id.0
}

/// The message's link row: (binding, request, response).
pub(super) async fn link(
    store: &Store,
    message: Uuid,
) -> Option<(String, Option<String>, Option<String>)> {
    sqlx::query_as(
        "SELECT binding,request_id,response_id FROM ledger_message_links WHERE message_id=?",
    )
    .bind(message.to_string())
    .fetch_optional(&store.pool)
    .await
    .unwrap()
}

/// The responses recorded from this message.
pub(super) async fn responses(lab: &Lab, message: Uuid) -> i64 {
    lab.count(&format!(
        "SELECT count(*) FROM ledger_responses WHERE source_message_id='{message}'"
    ))
    .await
}

/// Owner inputs and queued work: binding must never add to them.
async fn inputs(lab: &Lab) -> (i64, i64, i64) {
    (
        lab.count("SELECT count(*) FROM messages").await,
        lab.count("SELECT count(*) FROM reasoning_inbox").await,
        lab.count("SELECT count(*) FROM execution_window_queue")
            .await,
    )
}

fn pick(option: &str) -> ResponseValue {
    ResponseValue::Choice {
        option: option.into(),
        note: None,
    }
}

pub(super) fn choice(key: &str, task: Option<LedgerTaskId>) -> RequestOpen {
    RequestOpen {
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
        ..ask(key, task)
    }
}

#[tokio::test]
async fn a_quote_reply_binds_and_the_owners_message_carries_the_turn() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let card = "Report · R-1 · Information needed\nWhich value for address?";
    let said = "[WhatsApp: Group]\n\n[Replying to Orkestr message: \"Report · R-1 · Information needed\"]\n\nMain street 1";
    let message = quoting(&lab, "wa-1", said, card, true).await;
    let before = inputs(&lab).await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(inputs(&lab).await, before, "no extra owner input or queue");
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Satisfied);
    let response = &detail.responses[0];
    assert_eq!(
        (
            response.actor,
            response.channel,
            response.binding,
            response.source_message_id
        ),
        (
            LedgerActor::Owner,
            LedgerChannel::Whatsapp,
            Some(MessageBinding::ReplyQuote),
            Some(message)
        )
    );
    assert_eq!(
        (&response.value, response.validation),
        (&text("Main street 1"), ResponseValidation::Accepted)
    );
    assert_eq!(detail.continuations.len(), 1);
    let carried = &detail.continuations[0];
    assert_eq!(
        (carried.state, carried.message_id),
        (ContinuationState::Carried, Some(message))
    );
    assert_eq!(
        link(lab.store(), message).await,
        Some((
            "reply_quote".into(),
            Some(r.id.to_string()),
            Some(response.id.to_string())
        ))
    );
    // The receipt lives in the message's own scope.
    let scope = format!(
        "SELECT count(*) FROM ledger_command_receipts WHERE scope='message:{message}' AND command_id='bind:{}'",
        r.id
    );
    assert_eq!(lab.count(&scope).await, 1);
    assert_eq!(pass(lab.store()).await, 0, "a second pass is a no-op");
    assert_eq!(responses(&lab, message).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn explicit_references_bind_text_and_exact_choices_only() {
    let lab = Lab::new().await;
    let (t1, t2, t3) = (
        lab.task("a").await,
        lab.task("b").await,
        lab.task("c").await,
    );
    let info = lab.open("ask-1", ask("address", Some(t1))).await;
    let exact = lab.open("ask-2", choice("focus", Some(t2))).await;
    let fuzzy = lab.open("ask-3", choice("scope", Some(t3))).await;
    let sign = lab.open("ask-4", approval("send", None, 'a')).await;
    let owner = Some(InputAuthor::Owner);
    let m1 = lab
        .message("m1", "r-1: Main street 1, 2nd floor", owner)
        .await;
    let m2 = lab.message("m2", "R-2 option B", owner).await;
    let m3 = lab.message("m3", "R-3: robustness I think", owner).await;
    let m4 = lab.message("m4", "R-4 approved, go ahead", owner).await;
    let m5 = lab.message("m5", "Thanks, all good", owner).await;
    assert_eq!(pass(lab.store()).await, 5);
    let address = lab.detail(t1).await.requests.remove(0);
    assert_eq!(address.state, RequestState::Satisfied);
    let applied = address.answer.unwrap();
    assert_eq!(applied.value, text("Main street 1, 2nd floor"));
    assert_eq!(applied.binding, Some(MessageBinding::ExplicitRef));
    let focus = lab.detail(t2).await.requests.remove(0);
    assert_eq!(focus.answer.unwrap().value, pick("b"));
    // Fuzzy choice text: linked ambiguous for the agent, nothing recorded.
    assert_eq!(lab.detail(t3).await.requests[0].state, RequestState::Open);
    assert_eq!(
        link(lab.store(), m3).await,
        Some(("ambiguous".into(), Some(fuzzy.id.to_string()), None))
    );
    // An approval binds only in its exact form; more words are ambiguous.
    assert_eq!(
        link(lab.store(), m4).await,
        Some(("ambiguous".into(), Some(sign.id.to_string()), None))
    );
    let open = format!(
        "SELECT count(*) FROM ledger_requests WHERE id='{}' AND state='open'",
        sign.id
    );
    assert_eq!(lab.count(&open).await, 1);
    // Ordinary conversation is considered once and binds nothing.
    assert_eq!(
        link(lab.store(), m5).await,
        Some(("none".into(), None, None))
    );
    for (message, expected) in [(m1, 1), (m2, 1), (m3, 0), (m4, 0), (m5, 0)] {
        assert_eq!(responses(&lab, message).await, expected);
    }
    assert_eq!(
        (info.short_ref.as_str(), exact.short_ref.as_str()),
        ("R-1", "R-2")
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_duplicate_delivery_binds_once_and_a_later_web_answer_is_a_duplicate() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let owner = Some(InputAuthor::Owner);
    let first = lab.message("wa-7", "R-1 Main street 1", owner).await;
    let again = lab.message("wa-7", "R-1 Main street 1", owner).await;
    assert_eq!(first, again, "the same request key admits once");
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(pass(lab.store()).await, 0);
    assert_eq!(responses(&lab, first).await, 1);
    let web = lab
        .owner("web-1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert_eq!(
        (web.applied, web.response.unwrap().validation),
        (false, ResponseValidation::Duplicate)
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1, "no new continuation");
    assert_eq!(web.continuation.unwrap().id, detail.continuations[0].id);
    assert_eq!(detail.continuations[0].message_id, Some(first));
    lab.finish().await;
}

#[tokio::test]
async fn a_reply_after_cancellation_is_kept_stale_and_the_task_stays_cancelled() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    lab.owner("cancel", control(task, TaskControlOp::Cancel, None))
        .await
        .unwrap();
    let late = lab
        .message("late", "R-1: Main street 1", Some(InputAuthor::Owner))
        .await;
    assert_eq!(pass(lab.store()).await, 1);
    let detail = lab.detail(task).await;
    assert_eq!(detail.task.lifecycle, TaskLifecycle::Cancelled);
    assert_eq!(detail.requests[0].state, RequestState::Cancelled);
    let kept = &detail.responses[0];
    assert_eq!(
        (
            kept.validation,
            kept.note.as_deref(),
            kept.source_message_id
        ),
        (
            ResponseValidation::Stale,
            Some("request_cancelled"),
            Some(late)
        )
    );
    assert!(detail.continuations.is_empty());
    let (binding, request, response) = link(lab.store(), late).await.unwrap();
    assert_eq!(
        (binding.as_str(), request),
        ("explicit_ref", Some(r.id.to_string()))
    );
    assert_eq!(response, Some(kept.id.to_string()));
    lab.finish().await;
}

#[tokio::test]
async fn a_restart_mid_backlog_binds_every_message_exactly_once() {
    let lab = Lab::new().await;
    let owner = Some(InputAuthor::Owner);
    let mut asked = Vec::new();
    for key in ["a", "b", "c"] {
        let task = lab.task(key).await;
        let r = lab.open(&format!("ask-{key}"), ask(key, Some(task))).await;
        asked.push((task, r));
    }
    let mut sent = Vec::new();
    for (i, (_, r)) in asked.iter().enumerate() {
        let said = format!("{}: value {i}", r.short_ref);
        sent.push(lab.message(&format!("wa-{i}"), &said, owner).await);
    }
    lab.message("member", "R-1: not mine", Some(InputAuthor::Member))
        .await;
    // A crash before commit leaves the message for the next pass.
    let candidate = Candidate {
        message: sent[0],
        owner: lab.case.owner().to_string(),
        conversation: lab.c.to_string(),
    };
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    assert!(consider(&mut tx, &candidate).await.unwrap());
    drop(tx);
    assert_eq!(link(lab.store(), sent[0]).await, None);
    assert_eq!(responses(&lab, sent[0]).await, 0);
    assert_eq!(lab.store().ledger_bind_owner_messages(1).await, Ok(1));
    lab.store().close().await;
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    assert_eq!(pass(&reopened).await, 2);
    assert_eq!(pass(&reopened).await, 0);
    for (i, (task, _)) in asked.iter().enumerate() {
        let detail = reopened
            .ledger_task_detail(lab.case.token(), lab.case.owner(), task)
            .await
            .unwrap();
        assert_eq!(detail.responses.len(), 1);
        assert_eq!(detail.responses[0].source_message_id, Some(sent[i]));
        assert_eq!(detail.responses[0].value, text(&format!("value {i}")));
        assert_eq!(
            (
                detail.continuations[0].state,
                detail.continuations[0].message_id
            ),
            (ContinuationState::Carried, Some(sent[i]))
        );
        assert!(link(&reopened, sent[i]).await.is_some());
    }
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_message_links")
        .fetch_one(&reopened.pool)
        .await
        .unwrap();
    assert_eq!(links, 3, "the member's message is never considered");
    reopened.close().await;
    lab.finish().await;
}
