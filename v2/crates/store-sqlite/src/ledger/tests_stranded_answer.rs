use super::tests_fixture::*;
use super::tests_rebind::{answered, held, release_key, runs_of, withdraw};
use super::tests_rebind_hold::{held_by, release};
use super::tests_system_cut::{pass_over, RELEASE};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use orkestr_v2_contracts::InputAuthor;

const BEFORE_GRACE: i64 = 9 * 60 * 1000 + 45 * 1000;
const AFTER_GRACE: i64 = 10 * 60 * 1000 + 100;

async fn age_hold(lab: &Lab, message: Uuid, age_ms: i64) {
    let rows = sqlx::query("UPDATE ledger_continuations SET updated_ms=? WHERE message_id=? AND state='held' AND hold='source_superseded'")
        .bind(lab_now() - age_ms)
        .bind(message.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap()
        .rows_affected();
    assert_eq!(rows, 1);
}

async fn notices(lab: &Lab) -> Vec<LedgerRequest> {
    sqlx::query("SELECT * FROM ledger_requests WHERE request_key GLOB 'answer-*' ORDER BY number")
        .fetch_all(&lab.store().pool)
        .await
        .unwrap()
        .iter()
        .map(|r| super::rows::request(r).unwrap())
        .collect()
}

async fn held_notice(lab: &Lab, message: Uuid) -> LedgerRequest {
    let id: String = sqlx::query_scalar("SELECT id FROM ledger_continuations WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let mut found = notices(lab).await;
    assert_eq!(found.len(), 1);
    let notice = found.pop().unwrap();
    assert_eq!(notice.request_key, format!("answer-held:{id}"));
    assert_eq!(
        (notice.kind, notice.blocking, notice.state),
        (RequestKind::Direction, false, RequestState::Open)
    );
    notice
}

async fn strand(lab: &Lab, r: &RequestRef) -> Uuid {
    let message = answered(lab, r.id).await;
    // The dispatcher withdrew the intent with input_unavailable. No Stop
    // or cut hold is involved, and the original input is still queued.
    withdraw(lab, message).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    message
}

async fn observe_aged(lab: &Lab, message: Uuid) {
    age_hold(lab, message, AFTER_GRACE).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
}

#[tokio::test]
async fn a_stranded_answer_appears_once_in_needs_you_after_grace() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let message = strand(&lab, &r).await;
    held(&lab, task, message).await;
    assert_eq!(lab.store().ledger_rebind(50).await, Ok(0));

    age_hold(&lab, message, BEFORE_GRACE).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    assert!(notices(&lab).await.is_empty());

    observe_aged(&lab, message).await;
    let notice = held_notice(&lab, message).await;
    assert_eq!(notice.task_id, Some(task));
    assert_eq!(
        notice.question,
        format!(
            "Your answer to {} could not run (its turn ended before it was picked up); Resume it or answer again.",
            r.short_ref
        )
    );
    let overview = lab
        .store()
        .ledger_overview(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert!(overview.needs_you.iter().any(|n| n.request.id == notice.id));
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    assert_eq!(held_notice(&lab, message).await.id, notice.id);
    lab.finish().await;
}

#[tokio::test]
async fn an_answer_refused_at_admission_also_gets_a_notice() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    lab.message("later", "Something else", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    sqlx::query(
        "UPDATE production_runs SET native_session_id='synthetic-handoff-native' WHERE id=?",
    )
    .bind(lab.run.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let k = lab
        .owner("web-1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap()
        .continuation
        .unwrap();
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (
            ContinuationState::Held,
            Some(ContinuationHold::SourceSuperseded),
            None
        )
    );
    sqlx::query("UPDATE ledger_continuations SET updated_ms=? WHERE id=?")
        .bind(lab_now() - AFTER_GRACE)
        .bind(k.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    let found = notices(&lab).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].request_key, format!("answer-held:{}", k.id));
    lab.finish().await;
}

#[tokio::test]
async fn an_existing_cut_notice_excludes_a_stranded_notice() {
    let (lab, _, message, _) = held_by(RELEASE, true).await;
    pass_over(&lab, message).await;
    let cut = notices(&lab).await.pop().unwrap();
    assert!(cut.request_key.starts_with("answer-cut:"));
    observe_aged(&lab, message).await;
    let found = notices(&lab).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, cut.id);
    lab.finish().await;
}

#[tokio::test]
async fn a_late_cut_pass_keeps_the_existing_stranded_notice() {
    let (lab, _, message, _) = held_by(RELEASE, true).await;
    observe_aged(&lab, message).await;
    let notice = held_notice(&lab, message).await;
    pass_over(&lab, message).await;
    assert_eq!(held_notice(&lab, message).await.id, notice.id);
    lab.finish().await;
}

#[tokio::test]
async fn owner_resume_closes_the_stranded_notice_and_runs_the_answer_once() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let original = strand(&lab, &r).await;
    observe_aged(&lab, original).await;
    held_notice(&lab, original).await;

    lab.case.finish_turn(&lab.c, "turn-1").await;
    let receipt = lab
        .owner("resume", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert_eq!(receipt.note.as_deref(), Some("retried"));
    let fresh = receipt.continuation.unwrap().message_id.unwrap();
    assert_eq!(notices(&lab).await[0].state, RequestState::Cancelled);
    assert_runs_once(&lab, original, fresh).await;
    lab.finish().await;
}

#[tokio::test]
async fn a_resume_carried_by_an_owner_message_closes_the_stranded_notice() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let first = lab.open("ask-1", ask("address", Some(task))).await;
    let original = strand(&lab, &first).await;
    observe_aged(&lab, original).await;
    held_notice(&lab, original).await;

    let instruction = lab
        .message("resume", "Please resume", Some(InputAuthor::Owner))
        .await;
    let receipt = lab
        .whatsapp(
            "resume",
            control(task, TaskControlOp::Resume, None),
            instruction,
        )
        .await
        .unwrap();
    assert!(receipt.applied);
    let detail = lab.detail(task).await;
    let k = &detail.continuations[0];
    assert_eq!(
        (k.state, k.message_id),
        (ContinuationState::Carried, Some(instruction))
    );
    assert_eq!(notices(&lab).await[0].state, RequestState::Cancelled);
    lab.finish().await;
}

#[tokio::test]
async fn a_newer_answer_closes_the_stranded_notice_and_only_it_runs() {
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
    held_notice(&lab, original).await;

    lab.case.finish_turn(&lab.c, "turn-1").await;
    let receipt = lab
        .owner("web-2", respond(later.id, 1, text("12345")))
        .await
        .unwrap();
    let fresh = receipt.continuation.unwrap().message_id.unwrap();
    assert_eq!(notices(&lab).await[0].state, RequestState::Cancelled);
    assert_runs_once(&lab, original, fresh).await;
    lab.finish().await;
}

async fn assert_runs_once(lab: &Lab, original: Uuid, fresh: Uuid) {
    assert_ne!(original, fresh);
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, fresh);
    lab.case.finish_turn(&lab.c, "turn-2").await;
    assert_eq!(
        (runs_of(lab, original).await, runs_of(lab, fresh).await),
        (0, 1)
    );
}

#[tokio::test]
async fn an_answer_without_a_task_is_only_asked_to_be_answered_again() {
    let lab = Lab::new().await;
    let r = lab.open("ask-1", ask("address", None)).await;
    let message = strand(&lab, &r).await;
    observe_aged(&lab, message).await;
    let notice = held_notice(&lab, message).await;
    assert_eq!(notice.task_id, None);
    assert_eq!(
        notice.question,
        format!(
            "Your answer to {} could not run (its turn ended before it was picked up); answer again.",
            r.short_ref
        )
    );
    lab.finish().await;
}

#[tokio::test]
async fn cut_release_prevents_or_closes_the_stranded_notice() {
    for after_grace in [false, true] {
        let (lab, _, message, _) = held_by(RELEASE, true).await;
        if after_grace {
            observe_aged(&lab, message).await;
            held_notice(&lab, message).await;
        }

        assert_eq!(release(&lab).await, 1);
        assert_requeued(&lab, after_grace).await;
        lab.finish().await;
    }
}

#[tokio::test]
async fn system_rebind_prevents_or_closes_the_stranded_notice() {
    for after_grace in [false, true] {
        let lab = Lab::new().await;
        let task = lab.task("report").await;
        let r = lab.open("ask-1", ask("address", Some(task))).await;
        let message = answered(&lab, r.id).await;
        lab.case
            .stop_turn(&lab.c, &release_key(lab.run), Cut::ReleaseTrain)
            .await;
        withdraw(&lab, message).await;
        assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
        if after_grace {
            observe_aged(&lab, message).await;
            held_notice(&lab, message).await;
        }

        assert_eq!(lab.store().ledger_rebind(50).await, Ok(1));
        assert_requeued(&lab, after_grace).await;
        lab.finish().await;
    }
}

async fn assert_requeued(lab: &Lab, had_notice: bool) {
    // Let any queued continuation appear old enough for the notice check.
    sqlx::query("UPDATE ledger_continuations SET updated_ms=? WHERE state='queued'")
        .bind(lab_now() - AFTER_GRACE)
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(lab.store().ledger_observe(50).await, Ok(0));
    let found = notices(lab).await;
    assert_eq!(found.len(), usize::from(had_notice));
    if had_notice {
        assert_eq!(found[0].state, RequestState::Cancelled);
    }
}

#[tokio::test]
async fn a_notice_event_failure_rolls_back_only_the_notice() {
    let lab = Lab::new().await;
    let first = lab.open("ask-1", ask("address", None)).await;
    let message = strand(&lab, &first).await;
    age_hold(&lab, message, AFTER_GRACE).await;
    let task = lab.task("report").await;
    let second = lab.open("ask-2", ask("phone", Some(task))).await;
    let second_message = lab
        .owner("web-2", respond(second.id, 1, text("12345")))
        .await
        .unwrap()
        .continuation
        .unwrap()
        .message_id
        .unwrap();
    withdraw(&lab, second_message).await;

    let store = lab.store();
    sqlx::query(
        "CREATE TRIGGER fail_notice_event BEFORE INSERT ON ledger_events
      WHEN NEW.event='request.opened' AND EXISTS(
        SELECT 1 FROM ledger_requests WHERE id=NEW.entity_id AND request_key GLOB 'answer-held:*'
      ) BEGIN SELECT RAISE(ABORT,'synthetic notice failure'); END",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    assert_eq!(store.ledger_observe(50).await, Ok(1));
    held(&lab, task, second_message).await;
    assert!(notices(&lab).await.is_empty());

    sqlx::query("DROP TRIGGER fail_notice_event")
        .execute(&store.pool)
        .await
        .unwrap();
    assert_eq!(store.ledger_observe(50).await, Ok(0));
    held_notice(&lab, message).await;
    lab.finish().await;
}
