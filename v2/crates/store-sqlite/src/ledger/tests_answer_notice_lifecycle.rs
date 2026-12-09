use super::tests_cut_pass::passed_over_answer;
use super::tests_fixture::*;
use super::tests_rebind::{held, runs_of, withdraw};
use super::tests_rebind_hold::held_by;
use super::tests_stranded_answer::{
    age_cut, assert_runs_once, held_notice, notice_key, notices, observe_aged, resume, strand,
};
use super::tests_system_cut::{pass_over, RELEASE};
use super::*;
use crate::CUT_RELEASE_SLACK_MS;
use orkestr_v2_contracts::{InputAuthor, MessageId, OwnerInputRetirementRequest};

#[tokio::test]
async fn an_answered_taskless_stranded_notice_stays_settled() {
    let lab = Lab::new().await;
    let r = lab.open("ask-1", ask("address", None)).await;
    let original = strand(&lab, &r).await;
    observe_aged(&lab, original).await;
    let notice = held_notice(&lab, original).await;

    // The test turn fixture claims directly from the inbox. Retire the
    // withdrawn input so the fixture can run the owner's new reply.
    lab.store()
        .retire_owner_input_for_browser(
            lab.case.browser(),
            &lab.c,
            &MessageId(original),
            &OwnerInputRetirementRequest {
                request_key: "fixture-retire".into(),
                reason: "Withdrawn test input".into(),
            },
        )
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "turn-1").await;
    answer_taskless_notice_once(&lab, original, &notice).await;
    lab.finish().await;
}

#[tokio::test]
async fn an_answered_taskless_cut_notice_covers_its_input_after_cut_expiry() {
    for legacy in [false, true] {
        let lab = Lab::new().await;
        let r = lab.open("ask-1", ask("address", None)).await;
        let (original, mut notice) = passed_over_answer(&lab, &r, false).await;
        if legacy {
            keep_legacy_key(&lab, &mut notice).await;
        }
        age_cut(&lab, original, CUT_RELEASE_SLACK_MS + 100).await;
        // Age the continuation while the cut notice still covers it.
        // Later passes would otherwise offer a second notice for its input.
        observe_aged(&lab, original).await;
        answer_taskless_notice_once(&lab, original, &notice).await;
        lab.finish().await;
    }
}

async fn answer_taskless_notice_once(lab: &Lab, original: Uuid, notice: &LedgerRequest) {
    let reply = text("Continue with the blue version");
    let receipt = lab
        .owner("reply", respond(notice.id, notice.revision, reply.clone()))
        .await
        .unwrap();
    let applied = receipt.response.unwrap().id;
    let fresh = receipt.continuation.unwrap().message_id.unwrap();
    assert_runs_once(lab, original, fresh).await;

    for _ in 0..3 {
        lab.store().ledger_observe(50).await.unwrap();
        let found = notices(lab).await;
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].id, found[0].state),
            (notice.id, RequestState::Satisfied)
        );
        let answer = found[0].answer.as_ref().unwrap();
        assert_eq!((answer.id, &answer.value), (applied, &reply));
    }
    let repeat = lab
        .owner(
            "reply-again",
            respond(notice.id, notice.revision, text("One more run")),
        )
        .await
        .unwrap();
    assert!(!repeat.applied);
    assert_eq!(
        lab.count("SELECT count(*) FROM messages WHERE request_key GLOB 'ledger:*'")
            .await,
        2
    );
    assert_eq!(
        (runs_of(lab, original).await, runs_of(lab, fresh).await),
        (0, 1)
    );
}

#[tokio::test]
async fn a_newer_whatsapp_answer_closes_the_notice_without_it_returning() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let first = lab.open("ask-1", ask("address", Some(task))).await;
    let later = lab
        .open(
            "ask-2",
            RequestOpen {
                blocking: false,
                ..ask("phone", Some(task))
            },
        )
        .await;
    let original = strand(&lab, &first).await;
    observe_aged(&lab, original).await;
    let notice = held_notice(&lab, original).await;

    let message = lab
        .message("reply", "Synthetic phone reply", Some(InputAuthor::Owner))
        .await;
    let receipt = lab
        .whatsapp("owner-reply", respond(later.id, 1, text("12345")), message)
        .await
        .unwrap();
    assert!(receipt.applied);
    held(&lab, task, original).await;
    for _ in 0..3 {
        assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
        let found = notices(&lab).await;
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].id, found[0].state),
            (notice.id, RequestState::Cancelled)
        );
    }
    lab.finish().await;
}

#[tokio::test]
async fn resume_after_another_strand_uses_the_answered_task_notice() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let original = strand(&lab, &r).await;
    observe_aged(&lab, original).await;
    let notice = held_notice(&lab, original).await;

    let reply = text("Continue with the blue version");
    let receipt = lab
        .owner("reply", respond(notice.id, notice.revision, reply.clone()))
        .await
        .unwrap();
    let applied = receipt.response.unwrap().id;
    let replacement = receipt.continuation.unwrap().message_id.unwrap();
    withdraw(&lab, replacement).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    observe_aged(&lab, replacement).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    let found = notices(&lab).await;
    assert_eq!(found.len(), 2);
    assert_eq!(
        (found[0].id, found[0].state),
        (notice.id, RequestState::Satisfied)
    );
    let answer = found[0].answer.as_ref().unwrap();
    assert_eq!((answer.id, &answer.value), (applied, &reply));
    assert_eq!(
        found[1].request_key,
        notice_key(&lab, "held", replacement).await
    );

    let resumed = resume(&lab, task, "resume").await;
    let payload: String = sqlx::query_scalar("SELECT text FROM messages WHERE id=?")
        .bind(resumed.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert!(
        payload.contains("Continue with the blue version"),
        "{payload}"
    );
    assert_eq!(notices(&lab).await[1].state, RequestState::Cancelled);
    lab.finish().await;
}

#[tokio::test]
async fn an_unenrolled_conversation_gets_no_stranded_notice() {
    let lab = Lab::new().await;
    let r = lab.open("ask-1", ask("address", None)).await;
    let original = strand(&lab, &r).await;
    unenroll(&lab).await;
    observe_aged(&lab, original).await;
    assert!(notices(&lab).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn an_unenrolled_conversation_gets_no_cut_notice() {
    let (lab, _, original, _) = held_by(RELEASE, true).await;
    unenroll(&lab).await;
    pass_over(&lab, original).await;
    assert!(notices(&lab).await.is_empty());
    lab.finish().await;
}

async fn unenroll(lab: &Lab) {
    assert_eq!(
        lab.store()
            .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
            .await,
        Ok(true)
    );
}

#[tokio::test]
async fn a_legacy_cut_notice_can_close_and_a_replacement_can_get_its_own_notice() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let (_, mut cut) = passed_over_answer(&lab, &r, false).await;
    keep_legacy_key(&lab, &mut cut).await;

    let fresh = resume(&lab, task, "resume").await;
    assert_eq!(notices(&lab).await[0].state, RequestState::Cancelled);
    withdraw(&lab, fresh).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    observe_aged(&lab, fresh).await;
    let found = notices(&lab).await;
    assert_eq!(found.len(), 2);
    assert_eq!(found[1].request_key, notice_key(&lab, "held", fresh).await);
    assert_eq!(found[1].state, RequestState::Open);
    lab.finish().await;
}

async fn keep_legacy_key(lab: &Lab, notice: &mut LedgerRequest) {
    notice.request_key = notice.request_key.rsplit_once(':').unwrap().0.to_owned();
    sqlx::query("UPDATE ledger_requests SET request_key=? WHERE id=?")
        .bind(&notice.request_key)
        .bind(notice.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
}
