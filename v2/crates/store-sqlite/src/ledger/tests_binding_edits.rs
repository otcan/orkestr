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
            lab.case.adapter(),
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
async fn a_browser_edit_cannot_bind_by_claiming_to_be_a_whatsapp_edit() {
    let lab = Lab::new().await;
    let target = lab.open("appr", approval("send", None, 'a')).await;
    let original = lab
        .message("genuine", "draft", Some(InputAuthor::Owner))
        .await;
    for (key, source, answer) in [
        ("web", MessageRevisionSource::Web, "R-1 approve"),
        ("whatsapp", MessageRevisionSource::Whatsapp, "R-1 yes"),
    ] {
        let receipt = lab
            .store()
            .revise_owner_message(
                lab.case.browser(),
                lab.case.owner(),
                &lab.c,
                &MessageId(original),
                &MessageRevisionRequest {
                    request_key: key.into(),
                    kind: MessageRevisionKind::Edit,
                    text: Some(answer.into()),
                    source,
                    expected_revision: None,
                    part: false,
                },
            )
            .await
            .unwrap();
        assert_eq!(pass(lab.store()).await, u32::from(key == "web"));
        assert_eq!(link(lab.store(), receipt.notice_message_id.0).await, None);
    }
    assert_eq!(state(&lab, target.id).await, "open");
    lab.finish().await;
}

#[tokio::test]
async fn editing_an_ineligible_input_or_editing_into_a_note_does_not_bind() {
    let lab = Lab::new().await;
    let target = lab.open("appr", approval("send", None, 'a')).await;
    let owner = Some(InputAuthor::Owner);
    let note = lab
        .message("note", "[Peer note pn-example]\n\nR-1 yes", owner)
        .await;
    let note_edit = revise(&lab, note, "note-edit", Some("R-1 approve")).await;
    let unknown = lab
        .case
        .message(&lab.c, "unknown", "initial draft", owner, false)
        .await;
    let unknown_edit = revise(&lab, unknown, "unknown-edit", Some("R-1 approve")).await;
    let genuine = lab.message("genuine", "initial draft", owner).await;
    let note_replacement = revise(
        &lab,
        genuine,
        "replace-with-note",
        Some("[Note from thread Example]\n\nR-1 approve"),
    )
    .await;
    assert_eq!(
        pass(lab.store()).await,
        1,
        "only the replaced genuine input gets a none link"
    );
    for candidate in [note, note_edit, unknown, unknown_edit, note_replacement] {
        assert_eq!(link(lab.store(), candidate).await, None);
        assert_eq!(responses(&lab, candidate).await, 0);
    }
    assert_eq!(state(&lab, target.id).await, "open");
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

async fn cursor(lab: &Lab) -> Option<i64> {
    sqlx::query_scalar("SELECT sequence FROM ledger_binding_cursors WHERE conversation_id=?")
        .bind(lab.c.to_string())
        .fetch_optional(&lab.store().pool)
        .await
        .unwrap()
}

async fn sequence(lab: &Lab, message: Uuid) -> i64 {
    sqlx::query_scalar("SELECT sequence FROM messages WHERE id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn the_read_position_moves_in_sequence_and_ignores_other_links() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.open("ask-1", ask("address", Some(task))).await;
    let owner = Some(InputAuthor::Owner);
    let first = lab.message("m1", "R-1: Main street 1", owner).await;
    let linked = lab.message("m2", "R-1: Main street 2", owner).await;
    let member = lab.message("m3", "hello", Some(InputAuthor::Member)).await;
    // Another path (a web answer) linked a later message first.
    sqlx::query("INSERT INTO ledger_message_links(owner_id,message_id,conversation_id,binding,considered_ms) VALUES(?,?,?,'none',1)")
        .bind(lab.case.owner().to_string()).bind(linked.to_string()).bind(lab.c.to_string())
        .execute(&lab.store().pool).await.unwrap();
    assert_eq!(pass(lab.store()).await, 1);
    assert_eq!(
        responses(&lab, first).await,
        1,
        "the earlier one is not skipped"
    );
    assert_eq!(
        responses(&lab, linked).await,
        0,
        "the linked one is left alone"
    );
    assert_eq!(cursor(&lab).await, Some(sequence(&lab, member).await));
    assert_eq!(pass(lab.store()).await, 0, "nothing is read twice");
    // Messages behind the read position are never read again.
    let late = lab.message("m4", "R-1: Main street 3", owner).await;
    sqlx::query("UPDATE ledger_binding_cursors SET sequence=? WHERE conversation_id=?")
        .bind(sequence(&lab, late).await)
        .bind(lab.c.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(pass(lab.store()).await, 0);
    assert_eq!(link(lab.store(), late).await, None);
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
