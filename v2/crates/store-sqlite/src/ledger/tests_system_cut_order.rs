//! System continuations (ORK-896) and the inputs a release cut holds
//! (ORK-902), in queue order. A continuation that comes due while a cut this
//! process accepted still holds inputs of the conversation is deferred,
//! visibly and without spending the caps, until they were released (after
//! the cut turn's resume); admitted at once after the drain, its turn would
//! run ahead of them and count as that resume (the cuts of other
//! conversations defer nothing here; each new reason is marked once). A
//! system input held by the
//! cut runs in its place in the queue: after an owner message held before
//! it, before one held after it.
use super::system_gate::DEFERRED_BY_CUT;
use super::tests_fixture::*;
use super::tests_rebind::events;
use super::tests_system_cut::{
    held_rows, release_all, released, system_input, HOUR, RELEASE, SYSTEM_TEXT,
};
use super::*;
use crate::production_runtime::ledger_fixture::Cut;
use orkestr_v2_contracts::{EventId, ExecutionWindowRequest, InputAuthor, MessageId};

/// An owner message queued behind the running turn, with the window intent
/// the WhatsApp adapter queues for it.
async fn owner_input(lab: &Lab, key: &str) -> Uuid {
    let message = lab
        .message(key, &format!("Says {key}"), Some(InputAuthor::Owner))
        .await;
    let event: String =
        sqlx::query_scalar("SELECT event_id FROM reasoning_inbox WHERE message_id=?")
            .bind(message.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    let request = ExecutionWindowRequest {
        request_key: format!("window:{key}"),
        input_message_id: MessageId(message),
        input_event_id: EventId(Uuid::parse_str(&event).unwrap()),
        input_request_key: key.into(),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    lab.store()
        .enqueue_execution_window_authenticated(lab.case.browser(), &lab.c, &request)
        .await
        .unwrap();
    message
}

/// The release train's Hold-mode Stop of the running turn.
async fn release_cut(lab: &Lab) {
    let key = RELEASE.replace("{run}", &lab.run.to_string());
    lab.case.stop_turn(&lab.c, &key, Cut::Guarded).await;
}

/// The cuts the server accepted: here every candidate.
async fn accepted(lab: &Lab) -> Vec<String> {
    lab.store()
        .cut_release_candidates(None, now_ms() + 60_000, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|cut| cut.boundary_event_id)
        .collect()
}

/// The scheduled continuation is due now, its retry time too.
async fn due_now(lab: &Lab) {
    sqlx::query(
        "UPDATE ledger_system_continuations SET due_ms=1,retry_ms=NULL WHERE state='scheduled'",
    )
    .execute(&lab.store().pool)
    .await
    .unwrap();
}

/// A due wait of a fresh task, scheduled while the turn runs.
async fn due_wait(lab: &Lab) -> LedgerTaskId {
    let task = lab.task("report").await;
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    due_now(lab).await;
    task
}

async fn system_messages(lab: &Lab) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT message_id FROM ledger_system_continuations WHERE message_id IS NOT NULL",
    )
    .fetch_all(&lab.store().pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_due_system_continuation_waits_for_the_cuts_held_inputs_then_runs_after_them() {
    let lab = Lab::new().await;
    let task = due_wait(&lab).await;
    let held = owner_input(&lab, "held").await;
    release_cut(&lab).await;
    assert_eq!(held_rows(&lab, held).await, 1);
    let cuts = accepted(&lab).await;
    assert_eq!(cuts.len(), 1);
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    // Deferred while the resume is awaited (the held input parks): visible,
    // and nothing of the caps spent.
    assert!(released(&release_all(&lab, true).await).is_empty());
    for _ in 0..2 {
        let tick = sup.advance_ledger_system(true, &cuts).await.unwrap();
        assert_eq!((tick.admitted, tick.deferred), (0, 1));
        due_now(&lab).await;
    }
    let (deferral, admitted): (Option<String>, Option<i64>) = sqlx::query_as(
        "SELECT deferral,admitted_ms FROM ledger_system_continuations WHERE task_id=?",
    )
    .bind(task.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(
        (deferral.as_deref(), admitted),
        (Some("conversation_unavailable"), None)
    );
    assert_eq!(events(&lab, DEFERRED_BY_CUT).await, 1);
    assert!(system_messages(&lab).await.is_empty());
    // A newer owner message is answered: that ends the wait for the resume.
    // Until the pass released the held input, the continuation still waits.
    let newer = lab
        .message("newer", "Says newer", Some(InputAuthor::Owner))
        .await;
    lab.case.start_turn(&lab.c, "turn-2").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, newer);
    lab.case.finish_turn(&lab.c, "turn-2").await;
    assert_eq!(
        sup.advance_ledger_system(true, &cuts)
            .await
            .unwrap()
            .deferred,
        1
    );
    due_now(&lab).await;
    let passes = release_all(&lab, true).await;
    assert_eq!(released(&passes), vec![(held.to_string(), false)]);
    // Then it is admitted, behind the released input, and runs after it.
    assert_eq!(
        sup.advance_ledger_system(true, &cuts)
            .await
            .unwrap()
            .admitted,
        1
    );
    sup.retire_timer_supervisor().await.unwrap();
    let system = Uuid::parse_str(&system_messages(&lab).await[0]).unwrap();
    lab.case.start_turn(&lab.c, "turn-3").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, held);
    lab.case.finish_turn(&lab.c, "turn-3").await;
    let text = lab.case.start_turn_text(&lab.c, "turn-4").await;
    assert_eq!(lab.case.running_run(&lab.c).await.1, system);
    assert!(text.contains(SYSTEM_TEXT), "{text}");
    assert!(!text.contains("[Held during an Orkestr update"), "{text}");
    lab.finish().await;
}

#[tokio::test]
async fn a_cut_this_process_did_not_accept_defers_no_system_continuation() {
    let lab = Lab::new().await;
    due_wait(&lab).await;
    let held = owner_input(&lab, "held").await;
    release_cut(&lab).await;
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    // The server accepted no cut (no anchor): its holds stay, as before, and
    // never block this conversation's continuations.
    let tick = sup.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.deferred), (1, 0));
    assert_eq!(system_messages(&lab).await.len(), 1);
    assert_eq!(events(&lab, DEFERRED_BY_CUT).await, 0);
    assert_eq!(held_rows(&lab, held).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_held_system_input_keeps_its_place_between_held_owner_messages() {
    for owner_first in [true, false] {
        let lab = Lab::new().await;
        let (owner, task, system) = if owner_first {
            let owner = owner_input(&lab, "before").await;
            let (task, system) = system_input(&lab).await;
            (owner, task, system)
        } else {
            let (task, system) = system_input(&lab).await;
            (owner_input(&lab, "after").await, task, system)
        };
        release_cut(&lab).await;
        let order = if owner_first {
            [owner, system]
        } else {
            [system, owner]
        };
        for input in order {
            assert_eq!(held_rows(&lab, input).await, 1);
        }
        // Both park while the resume is awaited, then go in queue order.
        let parked = release_all(&lab, true).await;
        assert!(released(&parked).is_empty());
        assert_eq!(parked[0].parked.len(), 2);
        let passes = release_all(&lab, false).await;
        let expected: Vec<(String, bool)> = order.iter().map(|m| (m.to_string(), false)).collect();
        assert_eq!(released(&passes), expected);
        // A system input is never grouped with owner messages: each runs in
        // its own turn, in that order, once.
        lab.case.start_turn(&lab.c, "turn-2").await;
        assert_eq!(lab.case.running_run(&lab.c).await.1, order[0]);
        lab.case.finish_turn(&lab.c, "turn-2").await;
        lab.case.start_turn(&lab.c, "turn-3").await;
        assert_eq!(lab.case.running_run(&lab.c).await.1, order[1]);
        assert!(lab.store().ledger_observe(50).await.unwrap() >= 1);
        let k = super::tests_continue_control::continuation(&lab, task).await;
        assert!(
            matches!(
                k.state,
                ContinuationState::Started | ContinuationState::Finished
            ),
            "{:?}",
            k.state
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn a_cut_of_another_conversation_defers_nothing_here() {
    let lab = Lab::new().await;
    due_wait(&lab).await;
    // The release cuts another conversation's turn, holding its input.
    let other = lab.case.conversation("Other").await;
    lab.case.running_turn(&other, "other-1").await;
    let (run, _) = lab.case.running_run(&other).await;
    let input = lab
        .case
        .message(
            &other,
            "other-held",
            "Says other",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    let key = RELEASE.replace("{run}", &run.to_string());
    lab.case.stop_turn(&other, &key, Cut::Guarded).await;
    assert_eq!(held_rows(&lab, input).await, 1);
    let cuts = accepted(&lab).await;
    assert_eq!(cuts.len(), 1);
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = sup.advance_ledger_system(true, &cuts).await.unwrap();
    assert_eq!((tick.admitted, tick.deferred), (1, 0));
    assert_eq!(events(&lab, DEFERRED_BY_CUT).await, 0);
    lab.finish().await;
}

/// `times` passes that each defer the due continuation.
async fn deferred(lab: &Lab, sup: &Store, cuts: &[String], times: usize) {
    for _ in 0..times {
        let tick = sup.advance_ledger_system(true, cuts).await.unwrap();
        assert_eq!((tick.admitted, tick.deferred), (0, 1));
        due_now(lab).await;
    }
}

#[tokio::test]
async fn a_deferral_marks_each_new_reason_once() {
    let lab = Lab::new().await;
    due_wait(&lab).await;
    owner_input(&lab, "held").await;
    release_cut(&lab).await;
    let cuts = accepted(&lab).await;
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    // Retried every 30 s while the cut holds: marked once.
    deferred(&lab, &sup, &cuts, 3).await;
    assert_eq!(events(&lab, DEFERRED_BY_CUT).await, 1);
    // The same deferral (`conversation_unavailable`) for another cause, a
    // revoked agent grant, is marked once too, and so is the way back.
    lab.store()
        .revoke_agent_timer_grant(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    deferred(&lab, &sup, &cuts, 2).await;
    assert_eq!(events(&lab, "continuation.system_deferred").await, 1);
    lab.case.grant(&lab.c).await;
    deferred(&lab, &sup, &cuts, 2).await;
    assert_eq!(events(&lab, DEFERRED_BY_CUT).await, 2);
    let deferral: Option<String> =
        sqlx::query_scalar("SELECT deferral FROM ledger_system_continuations")
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(deferral.as_deref(), Some("conversation_unavailable"));
    lab.finish().await;
}
