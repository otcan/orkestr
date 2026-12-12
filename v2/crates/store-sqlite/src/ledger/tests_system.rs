//! Admission of system continuations by the timer supervisor (ORK-896):
//! one labelled system input plus its Core-owned window intent, admitted
//! once across restarts; caps, owner Stop, pause, cancel and enrollment
//! rechecked at admission; the hop limit; and no owner authority for it.
use super::tests_fixture::*;
use super::*;

const HOUR: i64 = 3_600_000;

async fn supervisor(store: &Store, token: &str) -> Store {
    store.authorize_timer_supervisor(token).await.unwrap()
}

/// Make every scheduled continuation due (and retryable) now.
async fn due_now(store: &Store) {
    sqlx::query(
        "UPDATE ledger_system_continuations SET due_ms=1,retry_ms=NULL WHERE state='scheduled'",
    )
    .execute(&store.pool)
    .await
    .unwrap();
}

async fn system_row(store: &Store, id: LedgerContinuationId) -> LedgerSystemContinuation {
    let row = sqlx::query("SELECT * FROM ledger_system_continuations WHERE id=?")
        .bind(id.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    super::rows::system_continuation(&row).unwrap()
}

/// `n` earlier admissions of `task` at `at_ms` (rate history only).
async fn admitted_before(lab: &Lab, task: LedgerTaskId, n: usize, at_ms: i64) {
    for i in 0..n {
        let dependency = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,kind,description,state,created_ms,updated_ms) VALUES(?,?,?,?,?,'fact','history','cancelled',?,?)")
            .bind(&dependency).bind(lab.case.owner().to_string()).bind(lab.c.to_string()).bind(task.to_string())
            .bind(format!("history-{dependency}")).bind(at_ms).bind(at_ms)
            .execute(&lab.store().pool).await.unwrap();
        let epoch: i64 = sqlx::query_scalar("UPDATE ledger_tasks SET eligibility_epoch=eligibility_epoch+1 WHERE id=? RETURNING eligibility_epoch")
            .bind(task.to_string()).fetch_one(&lab.store().pool).await.unwrap();
        sqlx::query("INSERT INTO ledger_system_continuations(id,owner_id,conversation_id,task_id,task_epoch,cause,dependency_id,hop,stop_cut,due_ms,state,message_id,admitted_ms,created_by,created_ms,updated_ms) VALUES(?,?,?,?,?,'dependency_satisfied',?,0,0,?,'admitted',?,?,'agent',?,?)")
            .bind(Uuid::new_v4().to_string()).bind(lab.case.owner().to_string()).bind(lab.c.to_string())
            .bind(task.to_string()).bind(epoch).bind(&dependency).bind(at_ms)
            .bind(Uuid::new_v4().to_string()).bind(at_ms + i as i64).bind(at_ms).bind(at_ms)
            .execute(&lab.store().pool).await.unwrap();
    }
}

#[tokio::test]
async fn a_due_wait_is_admitted_once_as_a_labelled_system_input() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let wait = lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    let id = wait.system_continuation.unwrap().id;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    // Not due yet: nothing happens.
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
        0
    );
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
        1
    );
    let row = system_row(lab.store(), id).await;
    assert_eq!(row.state, SystemContinuationState::Admitted);
    let message = row.message_id.unwrap();
    let (key, body, authors): (String, String, i64) = sqlx::query_as("SELECT m.request_key,m.text,(SELECT count(*) FROM message_authors a WHERE a.message_id=m.id) FROM messages m WHERE m.id=?")
        .bind(message.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(key, format!("ledger-system:{id}"));
    assert_eq!(crate::intake::message_origin(&key), "ledger");
    assert_eq!(authors, 0, "never an owner-authored input");
    assert!(body.starts_with("[Automatic continuation by the system, not an owner message] T-1"));
    assert!(body.contains("Reassess the recorded condition before taking any action."));
    assert!(body.contains("Do not replay an earlier attempt because this check fired."));
    assert!(body.contains("record who can resolve it"));
    assert!(
        body.contains("approves nothing")
            && body.contains(
                "Chain: 0 automatic continuations since the owner's last input; at 3 the owner"
            )
    );
    assert!(body.contains("Europe/Berlin"), "{body}");
    // Its window intent is Core-owned and queued with it.
    let (queue_key, state): (String, String) = sqlx::query_as(
        "SELECT q.request_key,q.state FROM execution_window_queue q WHERE q.message_id=?",
    )
    .bind(message.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert!(queue_key.starts_with("ledger-window:"));
    assert_eq!(state, "queued");
    let detail = lab.detail(task).await;
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.continuations[0].id, id);
    assert_eq!(
        (
            detail.continuations[0].state,
            detail.continuations[0].message_id
        ),
        (ContinuationState::Queued, Some(message))
    );
    assert_eq!(
        (
            detail.dependencies[0].state,
            detail.dependencies[0].satisfied_by,
            detail.dependencies[0].satisfied_system_id
        ),
        (
            DependencyState::Satisfied,
            Some(LedgerActor::System),
            Some(id)
        )
    );
    assert!(detail
        .events
        .iter()
        .any(|e| e.event == "continuation.system_admitted"
            && e.actor == LedgerActor::System
            && e.command_id.is_none()));
    // Admitted once: a later pass, and a pass after a restart, add nothing.
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
        0
    );
    sup.retire_timer_supervisor().await.unwrap();
    lab.store().close().await;
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    let again = supervisor(&reopened, lab.case.token()).await;
    assert_eq!(
        again
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    let inputs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages WHERE substr(request_key,1,14)='ledger-system:'",
    )
    .fetch_one(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(inputs, 1);
    reopened.close().await;
    lab.finish().await;
}

#[tokio::test]
async fn a_scheduled_continuation_survives_a_restart_and_is_admitted_once() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    lab.store().close().await;
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    due_now(&reopened).await;
    let sup = supervisor(&reopened, lab.case.token()).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    // Without a window dispatcher the input is admitted without an intent,
    // like a timer occurrence.
    let intents: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM execution_window_queue WHERE substr(request_key,1,14)='ledger-window:'",
    )
    .fetch_one(&reopened.pool)
    .await
    .unwrap();
    assert_eq!(intents, 0);
    reopened.close().await;
    lab.finish().await;
}

#[tokio::test]
async fn only_the_timer_supervisor_runs_the_pass() {
    let lab = Lab::new().await;
    assert!(lab.store().advance_ledger_system(true, &[]).await.is_err());
    assert_eq!(
        lab.case
            .provider_supervisor()
            .advance_ledger_system(true, &[])
            .await,
        Err(orkestr_v2_application::runtime::RuntimeStoreError::Unauthorized)
    );
    let sup = supervisor(lab.store(), lab.case.token()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    // A revoked machine session ends the supervisor's authority.
    lab.store().revoke_session(lab.case.token()).await.unwrap();
    assert!(sup.advance_ledger_system(true, &[]).await.is_err());
    lab.finish().await;
}

#[tokio::test]
async fn caps_defer_with_a_retry_time_instead_of_admitting() {
    let lab = Lab::new().await;
    let history = lab.task("history").await;
    let task = lab.task("report").await;
    let wait = lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    let id = wait.system_continuation.unwrap().id;
    let now = lab_now();
    admitted_before(
        &lab,
        history,
        LEDGER_SYSTEM_HOURLY_MAX as usize,
        now - 10 * 60_000,
    )
    .await;
    due_now(lab.store()).await;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    let tick = sup.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.deferred), (0, 1));
    let row = system_row(lab.store(), id).await;
    assert_eq!(
        (row.state, row.deferral),
        (
            SystemContinuationState::Scheduled,
            Some(SystemDeferral::HourlyLimit)
        )
    );
    assert_eq!(row.retry_ms, Some(now - 10 * 60_000 + HOUR + 1));
    // Not retried before its time.
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().deferred,
        0
    );
    // The day: 24 admissions in the last 24 hours, none in the last hour.
    sqlx::query("UPDATE ledger_system_continuations SET admitted_ms=admitted_ms-2*3600000 WHERE state='admitted'")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    admitted_before(
        &lab,
        history,
        (LEDGER_SYSTEM_DAILY_MAX - LEDGER_SYSTEM_HOURLY_MAX) as usize,
        now - 3 * HOUR,
    )
    .await;
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().deferred,
        1
    );
    assert_eq!(
        system_row(lab.store(), id).await.deferral,
        Some(SystemDeferral::DailyLimit)
    );
    // One event per new reason, not per pass.
    let deferred = lab
        .count("SELECT count(*) FROM ledger_events WHERE event='continuation.system_deferred'")
        .await;
    assert_eq!(deferred, 2);
    lab.finish().await;
}

#[tokio::test]
async fn pause_unenrollment_and_cancel_are_rechecked_at_admission() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let wait = lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    let id = wait.system_continuation.unwrap().id;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    lab.owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().deferred,
        1
    );
    assert_eq!(
        system_row(lab.store(), id).await.deferral,
        Some(SystemDeferral::Paused)
    );
    lab.owner("r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().deferred,
        1
    );
    assert_eq!(
        system_row(lab.store(), id).await.deferral,
        Some(SystemDeferral::NotEnrolled)
    );
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    lab.owner("x1", control(task, TaskControlOp::Cancel, None))
        .await
        .unwrap();
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    let row = system_row(lab.store(), id).await;
    assert_eq!(
        (row.state, row.closed),
        (
            SystemContinuationState::Cancelled,
            Some(SystemClosed::TaskClosed)
        )
    );
    let inputs = lab
        .count("SELECT count(*) FROM messages WHERE substr(request_key,1,14)='ledger-system:'")
        .await;
    assert_eq!(inputs, 0);
    lab.finish().await;
}

#[tokio::test]
async fn an_owner_stop_after_scheduling_cancels_it() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let wait = lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    let id = wait.system_continuation.unwrap().id;
    lab.case.owner_stop(&lab.c).await;
    due_now(lab.store()).await;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    let tick = sup.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.closed), (0, 1));
    let row = system_row(lab.store(), id).await;
    assert_eq!(
        (row.state, row.closed),
        (
            SystemContinuationState::Cancelled,
            Some(SystemClosed::OwnerStop)
        )
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.dependencies[0].state, DependencyState::Cancelled);
    assert!(detail
        .events
        .iter()
        .any(|e| e.event == "continuation.system_stopped"));
    lab.finish().await;
}

#[tokio::test]
async fn a_system_turn_has_no_owner_authority() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    due_now(lab.store()).await;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
    lab.next_turn("system-turn").await;
    let system: String = sqlx::query_scalar("SELECT request_key FROM messages WHERE id=?")
        .bind(lab.input.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert!(system.starts_with("ledger-system:"), "{system}");
    // Not an answer to the owner's request, not an owner instruction.
    assert_eq!(
        lab.agent("b1", bind(r.id, 1, text("Main street 1"), lab.input))
            .await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    );
    lab.owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert_eq!(
        lab.agent("r1", control(task, TaskControlOp::Resume, Some(lab.input)))
            .await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    );
    assert_eq!(
        lab.agent("r2", control(task, TaskControlOp::Resume, None))
            .await,
        Err(ResourceError::Conflict("ledger_owner_paused"))
    );
    // Never a command for another thread.
    let other = lab.case.conversation("Other").await;
    assert_eq!(
        lab.case.thread_ask(&lab.c, &other).await,
        Err(ResourceError::Conflict("thread_ask_not_owner_commanded"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn continuations_that_unblock_each_other_stop_at_the_hop_limit() {
    let mut lab = Lab::new().await;
    let mut tasks = Vec::new();
    for name in ["a", "b", "c", "d"] {
        tasks.push(lab.task(name).await);
    }
    for (n, task) in tasks.iter().enumerate().skip(1) {
        lab.agent(&format!("d{n}"), record(*task, "ready", None))
            .await
            .unwrap();
    }
    lab.agent("w-a", wait(tasks[0], lab_now() + HOUR))
        .await
        .unwrap();
    due_now(lab.store()).await;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
    lab.next_turn("hop-1").await;
    // Each system-continued turn unblocks the next task: hops 1 and 2 (the
    // count of automatic continuations since the owner's last input).
    for hop in 1..=2u8 {
        let next = tasks[usize::from(hop)];
        let done = lab
            .agent(&format!("s{hop}"), satisfy(next, "ready"))
            .await
            .unwrap();
        let scheduled = done.system_continuation.unwrap();
        assert_eq!(scheduled.hop, hop);
        let row = system_row(lab.store(), scheduled.id).await;
        assert!(row.parent_id.is_some());
        assert_eq!(
            sup.advance_ledger_system(false, &[])
                .await
                .unwrap()
                .admitted,
            1
        );
        lab.next_turn(&format!("hop-{}", hop + 1)).await;
    }
    // After three automatic continuations the owner is asked for direction.
    let last = lab.agent("s3", satisfy(tasks[3], "ready")).await.unwrap();
    assert_eq!(last.note.as_deref(), Some("hop_limit_direction_requested"));
    assert!(last.system_continuation.is_none());
    let request = last.request.unwrap();
    let detail = lab.detail(tasks[3]).await;
    assert!(detail.system_continuations.is_empty());
    let asked = &detail.requests[0];
    assert_eq!(
        (asked.id, asked.kind, asked.blocking, asked.delivery),
        (
            request.id,
            RequestKind::Direction,
            true,
            RequestDelivery::WebOnly
        )
    );
    assert!(detail.events.iter().any(|e| e.event == "request.opened"
        && e.actor == LedgerActor::System
        && e.entity_id == request.id.0));
    let dependency = &detail.dependencies[0];
    assert_eq!(dependency.state, DependencyState::Satisfied);
    assert!(dependency.satisfied_system_id.is_some());
    lab.finish().await;
}

#[tokio::test]
async fn the_adapter_listing_shows_admitted_inputs_like_timer_occurrences() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    due_now(lab.store()).await;
    let sup = supervisor(lab.store(), lab.case.token()).await;
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
        1
    );
    // The adapter's machine session reads it, after a sequence like timers.
    let listed = |after| {
        lab.store()
            .ledger_system_inputs(lab.case.token(), lab.case.owner(), &lab.c, after, 10)
    };
    let rows = listed(0).await.unwrap();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(row.request_key.starts_with("ledger-system:"));
    assert_eq!(
        (row.task_ref.as_str(), row.held, row.window.as_deref()),
        ("T-1", false, Some("queued"))
    );
    assert!(listed(row.sequence).await.unwrap().is_empty());
    assert_eq!(listed(-1).await, Err(ResourceError::Invalid));
    // An owner pause retires the unstarted input and withdraws its intent.
    lab.owner("p1", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    let rows = listed(0).await.unwrap();
    assert_eq!(
        (rows[0].held, rows[0].window.as_deref()),
        (true, Some("withdrawn"))
    );
    let detail = lab.detail(task).await;
    assert_eq!(
        (detail.continuations[0].state, detail.continuations[0].hold),
        (ContinuationState::Held, Some(ContinuationHold::Paused))
    );
    lab.finish().await;
}
