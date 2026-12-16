//! Review rules of system continuations (ORK-896): no recurring timers from
//! a system turn, a revoked grant, the chain counted across follow-up turns
//! and waits, the owner's direction and limits, both orders of a wait and a
//! satisfied dependency, and item-local refusals backed off.
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::{AgentTimerCreate, AgentTimerSchedule, InputAuthor};

const HOUR: i64 = 3_600_000;

async fn supervisor(lab: &Lab) -> Store {
    lab.store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap()
}

async fn due_now(store: &Store) {
    sqlx::query(
        "UPDATE ledger_system_continuations SET due_ms=1,retry_ms=NULL WHERE state='scheduled'",
    )
    .execute(&store.pool)
    .await
    .unwrap();
}

async fn row(store: &Store, id: LedgerContinuationId) -> LedgerSystemContinuation {
    let row = sqlx::query("SELECT * FROM ledger_system_continuations WHERE id=?")
        .bind(id.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    super::rows::system_continuation(&row).unwrap()
}

async fn scheduled_wait(lab: &Lab, key: &str, task: LedgerTaskId) -> LedgerContinuationId {
    let receipt = lab.agent(key, wait(task, lab_now() + HOUR)).await.unwrap();
    receipt.system_continuation.unwrap().id
}

#[tokio::test]
async fn a_system_turn_never_sets_a_recurring_timer() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    scheduled_wait(&lab, "w1", task).await;
    due_now(lab.store()).await;
    assert_eq!(
        supervisor(&lab)
            .await
            .advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        1
    );
    lab.next_turn("system-turn").await;
    let hourly = AgentTimerCreate {
        request_key: "hourly".into(),
        label: "Hourly check".into(),
        schedule: AgentTimerSchedule::Calendar {
            timezone: "Europe/Berlin".into(),
            weekdays: vec![],
            start_minute: 540,
            end_minute: 540,
            every_hours: 1,
            minutes: vec![0],
        },
        text: "Check again.".into(),
    };
    assert_eq!(
        lab.store()
            .create_agent_timer(&lab.grant, &lab.c, &hourly)
            .await,
        Err(ResourceError::Conflict("agent_timer_timer_turn"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_revoked_agent_grant_holds_admission() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let id = scheduled_wait(&lab, "w1", task).await;
    lab.store()
        .revoke_agent_timer_grant(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    due_now(lab.store()).await;
    let tick = supervisor(&lab)
        .await
        .advance_ledger_system(true, &[])
        .await
        .unwrap();
    assert_eq!((tick.admitted, tick.deferred), (0, 1));
    assert_eq!(
        row(lab.store(), id).await.deferral,
        Some(SystemDeferral::ConversationUnavailable)
    );
    lab.finish().await;
}

/// Three automatic continuations admitted (and run, with a member's
/// follow-up between them), then two more waits come due at the limit.
async fn at_the_limit(lab: &mut Lab) -> (Store, Vec<LedgerTaskId>, [LedgerContinuationId; 2]) {
    let mut tasks = Vec::new();
    for name in ["a", "b", "c", "d", "e"] {
        tasks.push(lab.task(name).await);
    }
    for (n, task) in tasks.iter().take(3).enumerate() {
        scheduled_wait(lab, &format!("w{n}"), *task).await;
    }
    due_now(lab.store()).await;
    let sup = supervisor(lab).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        3
    );
    // Follow-up turns that are not the owner's never reset the chain.
    lab.next_turn("system-a").await;
    lab.message("member-1", "a member's note", Some(InputAuthor::Member))
        .await;
    lab.next_turn("system-b").await;
    let fourth = scheduled_wait(lab, "w3", tasks[3]).await;
    let fifth = scheduled_wait(lab, "w4", tasks[4]).await;
    due_now(lab.store()).await;
    // Neither continues by itself, a wait neither: both are closed as
    // replaced by one direction request for the conversation.
    let tick = sup.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.closed), (0, 2));
    for id in [fourth, fifth] {
        let k = row(lab.store(), id).await;
        assert_eq!(
            (k.state, k.closed),
            (
                SystemContinuationState::Superseded,
                Some(SystemClosed::Replaced)
            )
        );
    }
    let directions = lab
        .count("SELECT count(*) FROM ledger_requests WHERE kind='direction' AND state='open'")
        .await;
    assert_eq!(directions, 1, "one direction request per conversation");
    let replaced = lab
        .count("SELECT count(*) FROM ledger_events WHERE event='continuation.system_replaced_by_direction'")
        .await;
    assert_eq!(replaced, 2);
    (sup, tasks, [fourth, fifth])
}

async fn system_inputs(lab: &Lab) -> i64 {
    lab.count("SELECT count(*) FROM messages WHERE substr(request_key,1,14)='ledger-system:'")
        .await
}

async fn direction(lab: &Lab) -> LedgerRequest {
    let id: String = sqlx::query_scalar("SELECT id FROM ledger_requests WHERE kind='direction'")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let row = sqlx::query("SELECT * FROM ledger_requests WHERE id=?")
        .bind(id)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    super::rows::request(&row).unwrap()
}

/// The owner answers the direction request: his answer is recorded as his
/// own and continues (if at all) through his own input (M1 `ledger:` key);
/// nothing replaced comes back as a system turn.
async fn answered(text_of_answer: &str) {
    let mut lab = Lab::new().await;
    let (sup, _, replaced) = at_the_limit(&mut lab).await;
    let asked = direction(&lab).await;
    let answer = lab
        .owner("dir-1", respond(asked.id, 1, text(text_of_answer)))
        .await
        .unwrap();
    assert_eq!(
        answer.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    let k = answer.continuation.expect("the answer's own continuation");
    if let Some(message) = k.message_id {
        let (key, author): (String, String) = sqlx::query_as("SELECT m.request_key,a.author FROM messages m JOIN message_authors a ON a.message_id=m.id WHERE m.id=?")
            .bind(message.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
        assert!(key.starts_with("ledger:") && author == "owner", "{key}");
    }
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[]).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    for id in replaced {
        assert_eq!(
            row(lab.store(), id).await.state,
            SystemContinuationState::Superseded
        );
    }
    assert_eq!(system_inputs(&lab).await, 3, "no system input after it");
    lab.finish().await;
}

#[tokio::test]
async fn a_continue_answer_goes_through_the_owners_own_input() {
    answered("Yes, continue with it").await;
}

#[tokio::test]
async fn a_stop_answer_admits_nothing_system_originated() {
    answered("No, stop here").await;
}

#[tokio::test]
async fn cancelling_the_direction_request_admits_nothing() {
    let mut lab = Lab::new().await;
    let (sup, _, _) = at_the_limit(&mut lab).await;
    let asked = direction(&lab).await;
    lab.owner(
        "cancel-1",
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: asked.id,
            reason: None,
            expected_request_revision: None,
        }),
    )
    .await
    .unwrap();
    // Even the owner's next message (which resets the chain) brings back
    // nothing that was replaced.
    lab.message("owner-later", "hello", Some(InputAuthor::Owner))
        .await;
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[]).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    assert_eq!(system_inputs(&lab).await, 3);
    lab.finish().await;
}

#[tokio::test]
async fn only_the_owner_overrides_the_limits_and_zero_disables() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let id = scheduled_wait(&lab, "w1", task).await;
    let off = LedgerSystemLimits {
        max_hops: 0,
        ..LedgerSystemLimits::DEFAULT
    };
    // The adapter's machine session reads, never writes.
    assert_eq!(
        lab.store()
            .set_ledger_system_limits(lab.case.token(), lab.case.owner(), &lab.c, Some(&off))
            .await,
        Err(ResourceError::Unauthorized)
    );
    let view = lab
        .store()
        .set_ledger_system_limits(lab.case.browser(), lab.case.owner(), &lab.c, Some(&off))
        .await
        .unwrap();
    assert!(view.overridden && view.limits.disabled());
    due_now(lab.store()).await;
    let sup = supervisor(&lab).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .deferred,
        1
    );
    assert_eq!(
        row(lab.store(), id).await.deferral,
        Some(SystemDeferral::Disabled)
    );
    // Off: a new wait is refused plainly; a met dependency is recorded and
    // schedules nothing. The held one runs only if the owner turns it on.
    let off_task = lab.task("off").await;
    assert_eq!(
        lab.agent("w-off", wait(off_task, lab_now() + HOUR)).await,
        Err(ResourceError::Conflict("ledger_system_continuations_off"))
    );
    lab.agent("d-off", record(off_task, "fact", None))
        .await
        .unwrap();
    let met = lab.agent("s-off", satisfy(off_task, "fact")).await.unwrap();
    assert_eq!(
        (met.applied, met.note.as_deref()),
        (true, Some("system_continuations_off"))
    );
    assert!(met.system_continuation.is_none());
    due_now(lab.store()).await;
    assert_eq!(
        sup.advance_ledger_system(false, &[])
            .await
            .unwrap()
            .admitted,
        0
    );
    // One per hour: the first is admitted, the next waits for the hour.
    let one = LedgerSystemLimits {
        per_hour: 1,
        ..LedgerSystemLimits::DEFAULT
    };
    lab.store()
        .set_ledger_system_limits(lab.case.browser(), lab.case.owner(), &lab.c, Some(&one))
        .await
        .unwrap();
    let other = lab.task("other").await;
    let second = scheduled_wait(&lab, "w2", other).await;
    due_now(lab.store()).await;
    let tick = sup.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.deferred), (1, 1));
    let (first, later) = (row(lab.store(), id).await, row(lab.store(), second).await);
    let held = if first.state == SystemContinuationState::Admitted {
        later
    } else {
        first
    };
    assert_eq!(held.deferral, Some(SystemDeferral::HourlyLimit));
    let view = lab
        .store()
        .ledger_system_limits(lab.case.token(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert_eq!((view.limits, view.overridden), (one, true));
    lab.finish().await;
}

#[tokio::test]
async fn a_wait_and_a_satisfied_dependency_never_replace_each_other() {
    let lab = Lab::new().await;
    // Wait, then satisfy.
    let first = lab.task("first").await;
    let waiting = scheduled_wait(&lab, "w1", first).await;
    lab.agent("d1", record(first, "fact", None)).await.unwrap();
    let met = lab.agent("s1", satisfy(first, "fact")).await.unwrap();
    assert!(met.system_continuation.is_some());
    assert_eq!(
        row(lab.store(), waiting).await.state,
        SystemContinuationState::Scheduled
    );
    // Satisfy, then wait.
    let second = lab.task("second").await;
    lab.agent("d2", record(second, "fact", None)).await.unwrap();
    let met = lab.agent("s2", satisfy(second, "fact")).await.unwrap();
    let now_due = met.system_continuation.unwrap().id;
    scheduled_wait(&lab, "w2", second).await;
    assert_eq!(
        row(lab.store(), now_due).await.state,
        SystemContinuationState::Scheduled
    );
    for task in [first, second] {
        let detail = lab.detail(task).await;
        let open = detail
            .system_continuations
            .iter()
            .filter(|k| k.state == SystemContinuationState::Scheduled)
            .count();
        assert_eq!(open, 2, "both causes stay scheduled");
    }
    lab.finish().await;
}

#[tokio::test]
async fn an_identical_wait_whose_continuation_is_gone_is_rescheduled() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let until = lab_now() + HOUR;
    let first = lab.agent("w1", wait(task, until)).await.unwrap();
    let id = first.system_continuation.unwrap().id;
    sqlx::query(
        "UPDATE ledger_system_continuations SET state='superseded',closed='replaced' WHERE id=?",
    )
    .bind(id.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let again = lab.agent("w2", wait(task, until)).await.unwrap();
    assert!(again.applied);
    let fresh = again.system_continuation.unwrap();
    assert_ne!(fresh.id, id);
    assert_eq!(fresh.state, SystemContinuationState::Scheduled);
    lab.finish().await;
}

#[tokio::test]
async fn an_item_local_refusal_is_backed_off_not_retried_every_pass() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let id = scheduled_wait(&lab, "w1", task).await;
    // Another input already holds the continuation's request key.
    lab.message(&format!("ledger-system:{id}"), "a different text", None)
        .await;
    due_now(lab.store()).await;
    let sup = supervisor(&lab).await;
    let tick = sup.advance_ledger_system(false, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.skipped), (0, 1));
    assert!(row(lab.store(), id).await.retry_ms.unwrap() > lab_now() + 30_000);
    assert_eq!(
        sup.advance_ledger_system(false, &[]).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    lab.finish().await;
}
