//! Task ledger inputs a release cut passed over (ORK-902, `cut-pass:`),
//! through the real Hold-mode Stop path. An owner's web answer is held
//! `source_superseded` with one non-blocking notice (without a task: answer
//! again), and the owner's Resume or a newer answer runs it once and closes
//! the notice. A system continuation passed over spends no cap and no
//! chain hop, and a later wait of its task joins its direction request.
use super::tests_fixture::*;
use super::tests_rebind::{answered, held, quiet, release_key, runs_of, withdraw};
use super::tests_system_cut::{direction, held_by, held_rows, pass_over, HOUR, RELEASE};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use orkestr_v2_contracts::InputAuthor;

async fn request_by_key(lab: &Lab, key: &str) -> LedgerRequest {
    let row = sqlx::query("SELECT * FROM ledger_requests WHERE request_key=?")
        .bind(key)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    super::rows::request(&row).unwrap()
}

/// The owner's web answer to `r`, held by the release cut and passed over:
/// either the observer held it before the pass (its withdrawn intent), or
/// the pass retired it while its continuation was queued. Held
/// `source_superseded` after it; its notice.
pub(super) async fn passed_over_answer(
    lab: &Lab,
    r: &RequestRef,
    observed_first: bool,
) -> (Uuid, LedgerRequest) {
    let answer = answered(lab, r.id).await;
    lab.case
        .stop_turn(&lab.c, &release_key(lab.run), Cut::Guarded)
        .await;
    assert_eq!(held_rows(lab, answer).await, 1);
    withdraw(lab, answer).await;
    if observed_first {
        assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    }
    pass_over(lab, answer).await;
    let moved = lab.store().ledger_observe(50).await.unwrap();
    assert_eq!(moved, u32::from(!observed_first));
    let (id, state, hold): (String, String, Option<String>) =
        sqlx::query_as("SELECT id,state,hold FROM ledger_continuations WHERE message_id=?")
            .bind(answer.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(
        (state.as_str(), hold.as_deref()),
        ("held", Some("source_superseded"))
    );
    (
        answer,
        request_by_key(lab, &format!("answer-cut:{id}:{answer}")).await,
    )
}

#[tokio::test]
async fn a_web_answer_passed_over_at_the_cut_is_held_noticed_and_resumed_once() {
    for observed_first in [true, false] {
        let mut lab = Lab::new().await;
        let task = lab.task("report").await;
        let r = lab.open("ask-1", ask("address", Some(task))).await;
        let (answer, notice) = passed_over_answer(&lab, &r, observed_first).await;
        held(&lab, task, answer).await;
        // One non-blocking notice, in Needs you; nothing waits on it.
        assert_eq!(
            (notice.kind, notice.blocking, notice.state, notice.task_id),
            (
                RequestKind::Direction,
                false,
                RequestState::Open,
                Some(task)
            )
        );
        assert_eq!(
            notice.question,
            format!(
                "Your answer to {} could not run during an Orkestr update; Resume it or answer again.",
                r.short_ref
            )
        );
        let overview = lab
            .store()
            .ledger_overview(lab.case.browser(), lab.case.owner())
            .await
            .unwrap();
        assert!(overview.needs_you.iter().any(|n| n.request.id == notice.id));
        // Once, across passes and a restart.
        lab.case.restart().await;
        quiet(&lab).await;
        assert_eq!(
            lab.count(
                "SELECT count(*) FROM ledger_requests WHERE substr(request_key,1,11)='answer-cut:'"
            )
            .await,
            1
        );
        // The owner's Resume admits it once more and closes the notice; that
        // input runs, once.
        let retried = lab
            .owner("r1", control(task, TaskControlOp::Resume, None))
            .await
            .unwrap();
        assert_eq!(retried.note.as_deref(), Some("retried"));
        let k = retried.continuation.unwrap();
        assert_eq!(k.state, ContinuationState::Queued);
        let fresh = k.message_id.unwrap();
        assert_ne!(fresh, answer);
        let closed = request_by_key(&lab, &notice.request_key).await;
        assert_eq!(closed.state, RequestState::Cancelled);
        lab.case.start_turn(&lab.c, "turn-2").await;
        assert_eq!(lab.case.running_run(&lab.c).await.1, fresh);
        assert_eq!(
            (runs_of(&lab, answer).await, runs_of(&lab, fresh).await),
            (0, 1)
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn a_newer_answer_closes_the_notice_and_only_it_runs() {
    // On the web (it takes the held continuation over) or in the owner's
    // own WhatsApp message (his message carries it).
    for whatsapp in [false, true] {
        let lab = Lab::new().await;
        let task = lab.task("report").await;
        let r = lab.open("ask-1", ask("address", Some(task))).await;
        let phone = RequestOpen {
            blocking: false,
            ..ask("phone", Some(task))
        };
        let later = lab.open("ask-2", phone).await;
        let (answer, notice) = passed_over_answer(&lab, &r, false).await;
        let newer = if whatsapp {
            let text_of = format!("{}: 12345", later.short_ref);
            let message = lab
                .message("wa-2", &text_of, Some(InputAuthor::Owner))
                .await;
            let receipt = lab
                .whatsapp("wa-cmd-2", respond(later.id, 1, text("12345")), message)
                .await
                .unwrap();
            assert!(receipt.applied);
            message
        } else {
            let receipt = lab
                .owner("w2", respond(later.id, 1, text("12345")))
                .await
                .unwrap();
            let k = receipt.continuation.unwrap();
            assert_eq!(k.state, ContinuationState::Queued);
            k.message_id.unwrap()
        };
        assert_ne!(newer, answer);
        let closed = request_by_key(&lab, &notice.request_key).await;
        assert_eq!(closed.state, RequestState::Cancelled);
        // The newer answer runs once; the one passed over never does.
        lab.case.start_turn(&lab.c, "turn-2").await;
        assert_eq!(lab.case.running_run(&lab.c).await.1, newer);
        lab.case.finish_turn(&lab.c, "turn-2").await;
        assert_eq!(
            (runs_of(&lab, answer).await, runs_of(&lab, newer).await),
            (0, 1)
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn an_answer_without_a_task_is_only_asked_to_be_answered_again() {
    let lab = Lab::new().await;
    let r = lab.open("ask-1", ask("address", None)).await;
    let (_, notice) = passed_over_answer(&lab, &r, false).await;
    assert_eq!((notice.task_id, notice.blocking), (None, false));
    assert_eq!(
        notice.question,
        format!(
            "Your answer to {} could not run during an Orkestr update; answer again.",
            r.short_ref
        )
    );
    assert_eq!(
        notice.context.as_deref(),
        Some("It waited behind the update and could not be put back in line in time, so it did not run, and nothing retries it by itself.")
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_passed_over_continuation_spends_no_cap_and_a_later_wait_joins_its_request() {
    let (lab, task, message) = held_by(RELEASE).await;
    withdraw(&lab, message).await;
    pass_over(&lab, message).await;
    assert_eq!(lab.store().ledger_observe(50).await, Ok(1));
    let asked = direction(&lab).await;
    assert!(asked.request_key.starts_with("system-cut:"));
    // One per hour and day, and the owner's direction after one hop.
    let one = LedgerSystemLimits {
        per_hour: 1,
        per_day: 1,
        max_hops: 1,
    };
    lab.store()
        .set_ledger_system_limits(lab.case.browser(), lab.case.owner(), &lab.c, Some(&one))
        .await
        .unwrap();
    // A member's message runs next: not the owner's, so the chain goes on.
    let member = lab
        .message("member", "a member's note", Some(InputAuthor::Member))
        .await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, member);
    let other = lab.task("other").await;
    lab.agent("w-other", wait(other, lab_now() + HOUR))
        .await
        .unwrap();
    lab.agent("w-again", wait(task, lab_now() + HOUR))
        .await
        .unwrap();
    sqlx::query("UPDATE ledger_system_continuations SET due_ms=1 WHERE state='scheduled'")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    // The other task's wait is admitted: the continuation that never ran
    // counts neither against the caps nor in the chain. The first task's
    // wait joins its open direction request instead of asking again.
    let tick = sup.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.deferred, tick.closed), (1, 0, 1));
    let admitted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_system_continuations WHERE state='admitted' AND task_id=?",
    )
    .bind(other.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(admitted, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_requests WHERE kind='direction'")
            .await,
        1
    );
    assert_eq!(direction(&lab).await.id, asked.id);
    lab.finish().await;
}
