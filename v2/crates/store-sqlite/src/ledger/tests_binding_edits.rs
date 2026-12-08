//! Reply binding (ORK-888) against edits, removals, an agent binding the
//! same message, quoted old cards and clipped quotes.
use super::binding_text::{after_leading_ref, owner_words, unclipped_quote};
use super::tests_binding::{link, pass, quoting, quoting_sent, responses};
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::{
    InputAuthor, MessageId, MessageRevisionKind, MessageRevisionRequest, MessageRevisionSource,
    ReplyTo,
};

/// The owner edits (`Some(text)`) or deletes (`None`) a message in WhatsApp.
async fn revise(lab: &Lab, message: Uuid, key: &str, text: Option<&str>) -> Uuid {
    let request = MessageRevisionRequest {
        request_key: key.into(),
        kind: if text.is_some() {
            MessageRevisionKind::Edit
        } else {
            MessageRevisionKind::Delete
        },
        text: text.map(str::to_owned),
        source: MessageRevisionSource::Whatsapp,
        expected_revision: None,
        part: false,
    };
    let receipt = lab
        .store()
        .revise_owner_message(
            lab.case.token(),
            lab.case.owner(),
            &lab.c,
            &MessageId(message),
            &request,
        )
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    receipt.notice_message_id.0
}

async fn state(lab: &Lab, request: LedgerRequestId) -> String {
    sqlx::query_scalar("SELECT state FROM ledger_requests WHERE id=?")
        .bind(request.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_edit_before_the_pass_answers_with_the_corrected_words_and_a_removal_with_none() {
    let lab = Lab::new().await;
    let edited = lab.open("appr-1", approval("send", None, 'a')).await;
    let removed = lab.open("appr-2", approval("publish", None, 'b')).await;
    let owner = Some(InputAuthor::Owner);
    let first = lab.message("m1", "R-1 approve", owner).await;
    let notice = revise(&lab, first, "edit-1", Some("R-1 decline")).await;
    let second = lab.message("m2", "R-2 approve", owner).await;
    let gone = revise(&lab, second, "delete-2", None).await;
    assert_eq!(pass(lab.store()).await, 4);
    for message in [first, second, gone] {
        assert_eq!(
            link(lab.store(), message).await,
            Some(("none".into(), None, None))
        );
        assert_eq!(responses(&lab, message).await, 0);
    }
    assert_eq!(state(&lab, edited.id).await, "declined");
    assert_eq!(
        link(lab.store(), notice).await.map(|(binding, ..)| binding),
        Some("explicit_ref".into())
    );
    assert_eq!(state(&lab, removed.id).await, "open");
    lab.finish().await;
}

#[tokio::test]
async fn a_correction_after_binding_is_kept_as_a_visible_conflict() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.open("ask-1", ask("address", Some(task))).await;
    let owner = Some(InputAuthor::Owner);
    let said = lab.message("m1", "R-1: Main street 1", owner).await;
    assert_eq!(pass(lab.store()).await, 1);
    let notice = revise(&lab, said, "edit-1", Some("R-1: Main street 2")).await;
    assert_eq!(pass(lab.store()).await, 1);
    let detail = lab.detail(task).await;
    assert_eq!(detail.responses.len(), 2);
    let correction = &detail.responses[1];
    assert_eq!(
        (
            correction.validation,
            correction.note.as_deref(),
            correction.source_message_id
        ),
        (
            ResponseValidation::Conflict,
            Some("request_already_answered"),
            Some(notice)
        )
    );
    assert_eq!(correction.value, text("Main street 2"));
    let applied = detail.requests[0].answer.as_ref().unwrap();
    assert_eq!(applied.value, text("Main street 1"));
    lab.finish().await;
}

#[tokio::test]
async fn the_pass_then_the_agent_binding_the_same_message_is_one_answer() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let said = lab
        .message("m1", "R-1: Main street 1", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    assert_eq!(pass(lab.store()).await, 1);
    let (_, _, response) = link(lab.store(), said).await.unwrap();
    let again = lab
        .agent("b1", bind(r.id, 1, text("Main street 1"), said))
        .await
        .unwrap();
    assert!(again.duplicate && !again.applied);
    assert_eq!(again.note.as_deref(), Some("already_bound"));
    let answer = again.response.unwrap();
    assert_eq!(Some(answer.id.to_string()), response);
    assert_eq!(answer.validation, ResponseValidation::Accepted);
    assert_eq!(responses(&lab, said).await, 1, "no second response");
    assert_eq!(lab.detail(task).await.continuations.len(), 1);
    lab.finish().await;
}

#[tokio::test]
async fn an_answer_to_an_old_card_is_stale_and_a_clipped_reference_names_nothing() {
    let lab = Lab::new().await;
    let task = lab.task("cover").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let sent: String = sqlx::query_scalar("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let changed = RequestOpen {
        question: "Which legal address goes on the cover?".into(),
        ..ask("address", Some(task))
    };
    assert_eq!(lab.open("ask-2", changed).await.revision, 2);
    let card = "Cover · R-1 · Information needed";
    let old = quoting_sent(&lab, "old", "Main street 1", card, true, Some(sent)).await;
    assert_eq!(pass(lab.store()).await, 1);
    let stale = &lab.detail(task).await.responses[0];
    assert_eq!(
        (
            stale.validation,
            stale.note.as_deref(),
            stale.request_revision
        ),
        (ResponseValidation::Stale, Some("request_revised"), 1)
    );
    assert_eq!(stale.source_message_id, Some(old));
    // The relay clips a long quote: a reference at the clip edge is unsafe.
    let clipped = format!("{} R-1", "x".repeat(ReplyTo::TEXT_MAX - 4));
    let cut = quoting(&lab, "cut", "Main street 2", &clipped, true).await;
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(
        link(lab.store(), cut).await,
        Some(("none".into(), None, None))
    );
    assert_eq!(state(&lab, r.id).await, "open");
    lab.finish().await;
}

#[test]
fn a_leading_reference_loses_one_separator_and_never_a_sign() {
    assert_eq!(after_leading_ref("R-1 -5", 1), "-5");
    assert_eq!(after_leading_ref("R-1: -20% discount", 1), "-20% discount");
    assert_eq!(after_leading_ref("R-1 .5 litres", 1), ".5 litres");
    assert_eq!(after_leading_ref("R-1:: x", 1), ": x");
    assert_eq!(after_leading_ref("[R-1] Main", 1), "Main");
    assert_eq!(after_leading_ref("#R-1 - Main", 1), "Main");
}

#[test]
fn owner_words_and_quotes_are_read_conservatively() {
    let wa = "[WhatsApp: Group]\n\nR-3: Main street 1 ";
    assert_eq!(owner_words(wa, Some(3)), Some("Main street 1".into()));
    assert_eq!(owner_words(wa, None), Some("R-3: Main street 1".into()));
    assert_eq!(owner_words("[Replying to x]\n\nR-3", Some(3)), None);
    let full = format!("{}R-12", "y ".repeat(250));
    assert_eq!(unclipped_quote(&full), "y ".repeat(250).trim_end());
    assert_eq!(unclipped_quote("Should I start R-1…"), "Should I start");
    assert_eq!(unclipped_quote("R-1 · Information"), "R-1 · Information");
}
