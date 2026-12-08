//! The explicit WhatsApp approval form (ORK-888): `R-<n> approve` and
//! `R-<n> decline` bind to the request's current action digest, only for the
//! revision the owner saw; any other wording is ambiguous, never a guess.
use super::binding_text::approval_decision;
use super::tests_binding::{link, pass, quoting, responses};
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::InputAuthor;

fn approved(digest: char) -> ResponseValue {
    ResponseValue::Approval {
        decision: ApprovalDecision::Approve,
        action_digest: digest.to_string().repeat(64),
        note: None,
    }
}

#[tokio::test]
async fn the_explicit_form_approves_or_declines_the_current_action() {
    let lab = Lab::new().await;
    let task = lab.task("send").await;
    let send = lab
        .open("appr-1", approval("send-v3", Some(task), 'a'))
        .await;
    let publish = lab.open("appr-2", approval("publish", None, 'b')).await;
    let owner = Some(InputAuthor::Owner);
    let vague = lab.message("vague", "R-1 yes, but tomorrow", owner).await;
    let both = lab.message("both", "R-1 yes no", owner).await;
    let ok = lab.message("ok", "r-1: Approved!", owner).await;
    let card = "Publish · R-2 · Approval needed";
    let marker = "[Replying to Orkestr message: \"Publish · R-2\"]";
    // A quote never supplies the reference of a decision.
    let bare = quoting(&lab, "bare", &format!("{marker}\n\nNein."), card, true).await;
    let asked = lab.message("asked", "R-2 approve?", owner).await;
    assert_eq!(pass(lab.store()).await, 5);
    for message in [bare, asked] {
        assert_eq!(
            link(lab.store(), message).await,
            Some(("ambiguous".into(), Some(publish.id.to_string()), None))
        );
    }
    let no = quoting(&lab, "no", &format!("{marker}\n\nR-2: Nein."), card, true).await;
    assert_eq!(pass(lab.store()).await, 1);
    for message in [vague, both] {
        assert_eq!(
            link(lab.store(), message).await,
            Some(("ambiguous".into(), Some(send.id.to_string()), None))
        );
        assert_eq!(responses(&lab, message).await, 0);
    }
    let detail = lab.detail(task).await;
    let request = &detail.requests[0];
    assert_eq!(request.state, RequestState::Satisfied);
    let answer = request.answer.as_ref().unwrap();
    assert_eq!(answer.value, approved('a'));
    assert_eq!(
        (answer.binding, answer.source_message_id, answer.channel),
        (
            Some(MessageBinding::ExplicitRef),
            Some(ok),
            LedgerChannel::Whatsapp
        )
    );
    let carried = &detail.continuations[0];
    assert_eq!(
        (carried.state, carried.message_id),
        (ContinuationState::Carried, Some(ok))
    );
    // Declined in the owner's words, quoting its card: the thread replans,
    // carried by that message.
    let declined = format!(
        "SELECT count(*) FROM ledger_requests WHERE id='{}' AND state='declined'",
        publish.id
    );
    assert_eq!(lab.count(&declined).await, 1);
    let replan = format!("SELECT count(*) FROM ledger_continuations WHERE request_id='{}' AND state='carried' AND message_id='{no}'", publish.id);
    assert_eq!(lab.count(&replan).await, 1);
    assert_eq!(
        link(lab.store(), no).await.map(|(binding, ..)| binding),
        Some("reply_quote".into())
    );
    lab.finish().await;
}

#[tokio::test]
async fn an_approval_written_for_an_older_action_is_stale() {
    let lab = Lab::new().await;
    let task = lab.task("send").await;
    let r = lab
        .open("appr-1", approval("send-v3", Some(task), 'a'))
        .await;
    let owner = Some(InputAuthor::Owner);
    let old = lab.message("ok-1", "R-1 approve", owner).await;
    let revised = lab
        .open("appr-2", approval("send-v3", Some(task), 'b'))
        .await;
    assert_eq!((revised.id, revised.revision), (r.id, 2));
    assert_eq!(pass(lab.store()).await, 1);
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Open);
    let stale = &detail.responses[0];
    assert_eq!(
        (
            stale.validation,
            stale.note.as_deref(),
            stale.request_revision
        ),
        (ResponseValidation::Stale, Some("request_revised"), 1)
    );
    assert_eq!(stale.source_message_id, Some(old));
    assert!(detail.continuations.is_empty());
    // A fresh approval binds to the action shown now.
    lab.message("ok-2", "R-1 approve", owner).await;
    assert_eq!(pass(lab.store()).await, 1);
    let answer = lab.detail(task).await.requests.remove(0).answer.unwrap();
    assert_eq!(answer.value, approved('b'));
    lab.finish().await;
}

#[test]
fn the_approval_form_is_exact() {
    use ApprovalDecision::{Approve, Decline};
    for (text, decision) in [
        ("R-4 approve", Approve),
        ("r-4: Approved!", Approve),
        ("R-4 - ok.", Approve),
        ("R-4 ja", Approve),
        ("R-4 Onaylıyorum", Approve),
        ("R-4 ONAYLIYORUM", Approve),
        ("evet R-4", Approve),
        ("approve", Approve),
        ("R-4 decline", Decline),
        ("R-4 hayır", Decline),
        ("R-4: HAYIR", Decline),
        ("R-4 nein.", Decline),
        ("R-4 abgelehnt", Decline),
        ("ret", Decline),
    ] {
        assert_eq!(approval_decision(text, 4), Some(decision), "{text}");
    }
    for text in [
        "R-4",
        "R-4 yes no",
        "R-4 approve but only v2",
        "R-4 approve \u{1F44D}",
        "R-5 approve",
        "R-4 approve R-5",
        "approve the send",
        "R-4 approve 2",
        "R-4 approve?",
        "\u{bf}R-4 ok",
        "",
    ] {
        assert_eq!(approval_decision(text, 4), None, "{text}");
    }
}
