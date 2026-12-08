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
            .advance_ledger_system(false)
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
        .advance_ledger_system(true)
        .await
        .unwrap();
    assert_eq!((tick.admitted, tick.deferred), (0, 1));
    assert_eq!(
        row(lab.store(), id).await.deferral,
        Some(SystemDeferral::ConversationUnavailable)
    );
    lab.finish().await;
}

#[tokio::test]
async fn the_chain_survives_follow_up_turns_and_waits_until_the_owner_directs() {
    let mut lab = Lab::new().await;
    let mut tasks = Vec::new();
    for name in ["a", "b", "c", "d"] {
        tasks.push(lab.task(name).await);
    }
    for (n, task) in tasks.iter().take(3).enumerate() {
        scheduled_wait(&lab, &format!("w{n}"), *task).await;
    }
    due_now(lab.store()).await;
    let sup = supervisor(&lab).await;
    assert_eq!(sup.advance_ledger_system(false).await.unwrap().admitted, 3);
    // Follow-up turns that are not the owner's never reset the chain.
    lab.next_turn("system-a").await;
    lab.message("member-1", "a member's note", Some(InputAuthor::Member))
        .await;
    lab.next_turn("system-b").await;
    // A fourth automatic continuation, by a wait as well, needs direction.
    let fourth = scheduled_wait(&lab, "w3", tasks[3]).await;
    due_now(lab.store()).await;
    let tick = sup.advance_ledger_system(false).await.unwrap();
    assert_eq!((tick.admitted, tick.deferred), (0, 1));
    assert_eq!(
        row(lab.store(), fourth).await.deferral,
        Some(SystemDeferral::NeedsDirection)
    );
    // While the direction request is open the continuation keeps waiting;
    // the request is opened once.
    due_now(lab.store()).await;
    assert_eq!(sup.advance_ledger_system(false).await.unwrap().deferred, 1);
    let detail = lab.detail(tasks[3]).await;
    let asked: Vec<_> = detail
        .requests
        .iter()
        .filter(|r| r.kind == RequestKind::Direction)
        .collect();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].blocking && asked[0].state == RequestState::Open);
    // The owner's answer ends the chain: no longer held for direction.
    lab.owner("dir-1", respond(asked[0].id, 1, text("Go on with it")))
        .await
        .unwrap();
    due_now(lab.store()).await;
    sup.advance_ledger_system(false).await.unwrap();
    let after = row(lab.store(), fourth).await;
    assert!(
        after.state == SystemContinuationState::Admitted
            || after.deferral != Some(SystemDeferral::NeedsDirection),
        "{after:?}"
    );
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
    assert_eq!(sup.advance_ledger_system(false).await.unwrap().deferred, 1);
    assert_eq!(
        row(lab.store(), id).await.deferral,
        Some(SystemDeferral::Disabled)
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
    let tick = sup.advance_ledger_system(false).await.unwrap();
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
    let tick = sup.advance_ledger_system(false).await.unwrap();
    assert_eq!((tick.admitted, tick.skipped), (0, 1));
    assert!(row(lab.store(), id).await.retry_ms.unwrap() > lab_now() + 30_000);
    assert_eq!(
        sup.advance_ledger_system(false).await.unwrap(),
        crate::LedgerSystemTick::default()
    );
    lab.finish().await;
}
