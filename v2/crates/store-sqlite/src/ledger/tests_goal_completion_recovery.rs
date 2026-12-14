use super::*;

#[tokio::test]
async fn missed_completion_recovers_once_after_enrollment_and_restart() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("complete-before-pilot", complete(source))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "complete-before-pilot").await;
    assert!(lab.detail(target).await.system_continuations.is_empty());
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let first = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((first.recovered, first.admitted), (1, 1));
    let detail = lab.detail(target).await;
    assert_eq!(detail.system_continuations.len(), 1);
    assert_eq!(detail.dependencies[0].state, DependencyState::Satisfied);
    let attribution: (String, Option<String>) = sqlx::query_as(
        "SELECT satisfied_by,satisfied_run_id FROM ledger_dependencies WHERE task_id=?",
    )
    .bind(target.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(attribution, ("system".into(), None));
    let input = detail.system_continuations[0].message_id.unwrap();
    let body: String = sqlx::query_scalar("SELECT text FROM messages WHERE id=?")
        .bind(input.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert!(body.contains("satisfied by the system from a recorded ledger fact"));
    assert!(!body.contains("this conversation's agent (run unknown)"));
    supervisor.retire_timer_supervisor().await.unwrap();
    let reopened = crate::Store::open(&lab.case.database())
        .await
        .unwrap()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = reopened
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    for _ in 0..3 {
        let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
        assert_eq!((tick.recovered, tick.admitted), (0, 0));
    }
    assert_eq!(lab.detail(target).await.system_continuations.len(), 1);
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn missed_completion_never_overrides_an_owner_stop() {
    let mut lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("complete-before-stop", complete(source))
        .await
        .unwrap();
    lab.message(
        "later-stop-input",
        "Review another synthetic item",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("later-stop-turn").await;
    lab.case.owner_stop(&lab.c).await;
    // Simulate a wall-clock rollback after completion. Sequence, not time,
    // must keep this later Stop effective.
    sqlx::query("UPDATE events SET occurred_at='2000-01-01T00:00:00.000Z' WHERE id IN (SELECT event_id FROM production_stop_boundaries)")
        .execute(&lab.store().pool).await.unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    for _ in 0..3 {
        let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
        assert_eq!((tick.recovered, tick.admitted), (0, 0));
    }
    let detail = lab.detail(target).await;
    assert!(detail.system_continuations.is_empty());
    assert_eq!(detail.dependencies[0].state, DependencyState::Waiting);
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn disabled_goals_or_another_wait_prevent_recovery() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("second-wait", record(target, "external-result", None))
        .await
        .unwrap();
    lab.agent("complete-with-wait", complete(source))
        .await
        .unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    assert!(lab.detail(target).await.system_continuations.is_empty());
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn recovery_failure_rolls_back_fact_cursor_and_schedule() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("complete-before-failure", complete(source))
        .await
        .unwrap();
    lab.case
        .finish_turn(&lab.c, "complete-before-failure")
        .await;
    sqlx::raw_sql("CREATE TRIGGER synthetic_recovery_failure BEFORE INSERT ON ledger_system_continuations BEGIN SELECT RAISE(ABORT,'synthetic recovery interruption'); END")
        .execute(&lab.store().pool).await.unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .skipped,
        1
    );
    let detail = lab.detail(target).await;
    assert_eq!(detail.dependencies[0].state, DependencyState::Waiting);
    assert!(detail.system_continuations.is_empty());
    let cursors: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_goal_recovery_cursors")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(cursors, 0);
    sqlx::raw_sql("DROP TRIGGER synthetic_recovery_failure")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (1, 1));
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn ordinary_store_cannot_run_recovery_or_admission() {
    let lab = Lab::new().await;
    let (_, source, _) = setup(&lab).await;
    lab.agent("complete-without-supervisor", complete(source))
        .await
        .unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    assert!(pilot.advance_ledger_system(true, &[]).await.is_err());
    let cursors: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_goal_recovery_cursors")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(cursors, 0);
    lab.finish().await;
}

#[tokio::test]
async fn historical_run_input_remains_stopped_without_a_completion_fence() {
    let mut lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.agent("historical-complete", complete(source))
        .await
        .unwrap();
    sqlx::query("DELETE FROM ledger_goal_completion_fences WHERE task_id=?")
        .bind(source.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    lab.message(
        "later-stop-input",
        "Review another synthetic item",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("later-stop-turn").await;
    lab.case.owner_stop(&lab.c).await;
    sqlx::query("UPDATE events SET occurred_at='2000-01-01T00:00:00.000Z' WHERE id IN (SELECT event_id FROM production_stop_boundaries)")
        .execute(&lab.store().pool).await.unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    assert_eq!(
        supervisor
            .advance_ledger_system(true, &[])
            .await
            .unwrap()
            .recovered,
        0
    );
    assert!(lab.detail(target).await.system_continuations.is_empty());
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn owner_completion_requires_a_recorded_completion_fence() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.owner("owner-complete", complete(source)).await.unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (1, 1));
    assert!(lab.detail(target).await.system_continuations[0]
        .created_run_id
        .is_none());
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn historical_owner_completion_without_a_runtime_position_stays_unreconciled() {
    let lab = Lab::new().await;
    let (_, source, target) = setup(&lab).await;
    lab.owner("historical-owner-complete", complete(source))
        .await
        .unwrap();
    sqlx::query("DELETE FROM ledger_goal_completion_fences WHERE task_id=?")
        .bind(source.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let pilot = lab
        .store()
        .clone()
        .with_goal_completion_pilot(lab.c.clone());
    let supervisor = pilot
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.recovered, tick.admitted), (0, 0));
    assert!(lab.detail(target).await.system_continuations.is_empty());
    supervisor.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn recovery_inverse_preserves_canonical_stop_fences() {
    let lab = Lab::new().await;
    let source = lab.task("synthetic-completion").await;
    assert_eq!(lab.count(ROLLBACK_0125_CHECK).await, 0);
    lab.agent("complete-for-inverse", complete(source))
        .await
        .unwrap();
    assert_eq!(lab.count(ROLLBACK_0125_CHECK).await, 1);
    lab.finish().await;
}

#[path = "tests_goal_recovery_cursor.rs"]
mod cursor;
