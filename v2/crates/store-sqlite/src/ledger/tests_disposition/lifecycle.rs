use super::*;

#[path = "action_hold.rs"]
mod action_hold;
use serde_json::json;

async fn make_goal(lab: &Lab, key: &str) -> LedgerGoalId {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    let id = LedgerGoalId(Uuid::new_v4());
    let command = serde_json::from_value(json!({
        "kind":"goal.update", "goal_id": id, "title": key, "status":"active"
    }))
    .unwrap();
    lab.agent(key, command).await.unwrap();
    id
}

async fn link(lab: &Lab, task: LedgerTaskId, goal: LedgerGoalId) {
    sqlx::query("INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms) VALUES(?,?,?,'agent',?)")
        .bind(lab.case.owner().to_string()).bind(task.to_string()).bind(goal.to_string())
        .bind(lab_now()).execute(&lab.store().pool).await.unwrap();
}

#[tokio::test]
async fn goal_only_mutation_cannot_pass_as_no_change() {
    let mut lab = Lab::new().await;
    make_goal(&lab, "synthetic-goal").await;
    let command = record(&lab, vec![]).await;
    assert_eq!(
        lab.agent("no-change", LedgerCommand::TurnDisposition(command.clone()))
            .await,
        Err(ResourceError::Conflict("ledger_turn_changed"))
    );
    let unresolved = TurnDispositionRecord {
        no_change: false,
        unreconciled_reason: Some("Goal updated; next task still requires reconciliation".into()),
        ..command
    };
    lab.agent("unreconciled", LedgerCommand::TurnDisposition(unresolved))
        .await
        .unwrap();
    let old_run = lab.run;
    lab.message(
        "next",
        "Review the synthetic goal",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("next").await;
    let prior = {
        let mut tx = lab.store().pool.begin().await.unwrap();
        disposition::load(&mut tx, &lab.case.owner().to_string(), &old_run.to_string())
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(prior.status, "unreconciled");
    assert!(prior.affected_task_ids.is_empty());
    let mut repair = record(&lab, vec![]).await;
    repair.reconciles.push(TurnReconciliation {
        run_id: old_run,
        expected_revision: prior.revision,
    });
    assert_eq!(
        lab.agent("empty-repair", LedgerCommand::TurnDisposition(repair))
            .await,
        Err(ResourceError::Conflict("ledger_turn_changed"))
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_turn_dispositions WHERE status='reconciled'")
            .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn no_change_repairs_cannot_clear_explicit_substantive_work() {
    for substantive in [false, true] {
        let mut lab = Lab::new().await;
        let mut command = record(&lab, vec![]).await;
        if substantive {
            command.no_change = false;
            command.unreconciled_reason = Some("The synthetic artifact still needs review".into());
        }
        lab.agent("original", LedgerCommand::TurnDisposition(command))
            .await
            .unwrap();
        // A failed read-only turn remains repairable without inventing task progress.
        let old_run = lab.run;
        {
            let mut tx = lab.store().pool.begin().await.unwrap();
            disposition::finish(
                &mut tx,
                &lab.case.owner().to_string(),
                &old_run.to_string(),
                "failed",
                lab_now(),
            )
            .await
            .unwrap();
            tx.commit().await.unwrap();
        }
        lab.message(
            "next",
            "Review the previous synthetic turn",
            Some(orkestr_v2_contracts::InputAuthor::Owner),
        )
        .await;
        lab.next_turn("next").await;
        let revision: i64 =
            sqlx::query_scalar("SELECT revision FROM ledger_turn_dispositions WHERE run_id=?")
                .bind(old_run.to_string())
                .fetch_one(&lab.store().pool)
                .await
                .unwrap();
        let mut repair = record(&lab, vec![]).await;
        repair.reconciles.push(TurnReconciliation {
            run_id: old_run,
            expected_revision: revision,
        });
        let result = lab
            .agent("repair", LedgerCommand::TurnDisposition(repair))
            .await;
        if substantive {
            assert_eq!(
                result,
                Err(ResourceError::Conflict("ledger_turn_repair_incomplete"))
            );
        } else {
            result.unwrap();
        }
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_turn_dispositions WHERE status='reconciled'")
                .await,
            i64::from(!substantive)
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn later_mutation_invalidates_a_record_and_visible_work_state() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let item = checkpoint(&lab, task).await;
    let command = record(&lab, vec![item]).await;
    lab.agent("record", LedgerCommand::TurnDisposition(command))
        .await
        .unwrap();
    lab.agent(
        "changed-again",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: None,
            checkpoint: "An additional section was verified".into(),
            next_step: None,
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "changed").await;
    let current = turn(&lab).await;
    assert_eq!(
        current.reason.as_deref(),
        Some("work_changed_after_disposition")
    );
    let rows = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &orkestr_v2_contracts::task_center::TaskListQuery::default(),
        )
        .await
        .unwrap()
        .rows;
    assert_eq!(
        rows[0].state,
        orkestr_v2_contracts::task_center::TaskCenterState::Idle
    );
    assert_eq!(rows[0].responsible.as_deref(), Some("thread agent"));
    assert!(rows[0].work_disposition.as_ref().unwrap().task.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn next_goal_references_need_current_revisions_and_canonical_links() {
    let lab = Lab::new().await;
    let done = lab.task("first").await;
    let successor = lab.task("second").await;
    let goal = make_goal(&lab, "synthetic-goal").await;
    let unrelated = make_goal(&lab, "unrelated-goal").await;
    link(&lab, done, goal).await;
    link(&lab, successor, goal).await;
    lab.agent("complete", complete(done)).await.unwrap();
    let continuing = checkpoint(&lab, successor).await;
    let done_item = TaskTurnDisposition {
        task_id: done,
        expected_revision: lab.detail(done).await.task.revision,
        state: TaskWorkState::Completed,
        summary: "Acceptance evidence recorded".into(),
        next_action: None,
        responsible: ResponsibleParty::Agent {
            conversation_id: lab.c.clone(),
        },
        request_id: None,
        dependency_key: None,
        continuation_id: None,
        goal_next: Some(GoalAfterTask::RemainingTask {
            goal_id: goal,
            expected_goal_revision: 1,
            task_id: successor,
            expected_task_revision: continuing.expected_revision,
        }),
    };
    let command = record(&lab, vec![done_item, continuing]).await;
    let mut stale = command.clone();
    if let Some(GoalAfterTask::RemainingTask {
        expected_goal_revision,
        ..
    }) = &mut stale.tasks[0].goal_next
    {
        *expected_goal_revision = 99;
    }
    assert_eq!(
        lab.agent("stale", LedgerCommand::TurnDisposition(stale))
            .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
    let mut unlinked = command.clone();
    if let Some(GoalAfterTask::RemainingTask { goal_id, .. }) = &mut unlinked.tasks[0].goal_next {
        *goal_id = unrelated;
    }
    assert_eq!(
        lab.agent("unlinked", LedgerCommand::TurnDisposition(unlinked))
            .await,
        Err(ResourceError::Conflict("ledger_turn_goal_link_missing"))
    );
    let mut not_done = command.clone();
    not_done.tasks[0].goal_next = Some(GoalAfterTask::Completed {
        goal_id: goal,
        expected_goal_revision: 1,
    });
    assert_eq!(
        lab.agent("fake-goal-done", LedgerCommand::TurnDisposition(not_done))
            .await,
        Err(ResourceError::Conflict(
            "ledger_turn_goal_completion_unverified"
        ))
    );
    lab.agent("record", LedgerCommand::TurnDisposition(command))
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "next-goal").await;
    assert_eq!(turn(&lab).await.status, "recorded");
    assert_eq!(
        lab.detail(successor).await.task.lifecycle,
        TaskLifecycle::Active
    );
    lab.finish().await;
}

#[tokio::test]
async fn earlier_turn_repairs_require_affected_tasks_and_current_revision() {
    let mut lab = Lab::new().await;
    let task = lab.task("report").await;
    let old_run = lab.run;
    lab.message(
        "next",
        "Continue the synthetic report",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.next_turn("next").await;
    let prior = {
        let mut tx = lab.store().pool.begin().await.unwrap();
        disposition::load(&mut tx, &lab.case.owner().to_string(), &old_run.to_string())
            .await
            .unwrap()
            .unwrap()
    };
    let mut missing = record(&lab, vec![]).await;
    missing.reconciles.push(TurnReconciliation {
        run_id: old_run,
        expected_revision: prior.revision,
    });
    assert_eq!(
        lab.agent("missing", LedgerCommand::TurnDisposition(missing))
            .await,
        Err(ResourceError::Conflict("ledger_turn_tasks_missing"))
    );
    let item = checkpoint(&lab, task).await;
    let mut fixed = record(&lab, vec![item]).await;
    fixed.reconciles.push(TurnReconciliation {
        run_id: old_run,
        expected_revision: prior.revision,
    });
    let mut stale = fixed.clone();
    stale.reconciles[0].expected_revision -= 1;
    assert_eq!(
        lab.agent("stale-repair", LedgerCommand::TurnDisposition(stale))
            .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
    lab.agent("repair", LedgerCommand::TurnDisposition(fixed))
        .await
        .unwrap();
    let detail = lab.detail(task).await;
    assert_eq!(detail.turn_dispositions[0].run_id, lab.run);
    let prior = detail
        .turn_dispositions
        .iter()
        .find(|value| value.run_id == old_run)
        .unwrap();
    assert_eq!(prior.status, "reconciled");
    assert_eq!(prior.reconciled_by_run_id, Some(lab.run));
    lab.finish().await;
}

#[tokio::test]
async fn expired_request_does_not_count_as_a_live_wait() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let request = lab
        .open("question", ask("required-format", Some(task)))
        .await;
    sqlx::query("UPDATE ledger_requests SET expires_ms=1 WHERE id=?")
        .bind(request.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let item = TaskTurnDisposition {
        task_id: task,
        expected_revision: lab.detail(task).await.task.revision,
        state: TaskWorkState::Waiting,
        summary: "The old question must be checked".into(),
        next_action: Some("Inspect whether the question is current".into()),
        responsible: ResponsibleParty::Owner,
        request_id: Some(request.id),
        dependency_key: None,
        continuation_id: None,
        goal_next: None,
    };
    assert_eq!(
        lab.agent(
            "expired",
            LedgerCommand::TurnDisposition(record(&lab, vec![item]).await)
        )
        .await,
        Err(ResourceError::Conflict("ledger_turn_wait_unrecorded"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn internal_work_cannot_contradict_owner_requests_or_recorded_conditions() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let mut item = checkpoint(&lab, task).await;
    let request = lab
        .open("question", ask("required-format", Some(task)))
        .await;
    item.expected_revision = lab.detail(task).await.task.revision;
    assert_eq!(
        lab.agent(
            "blocked-internal",
            LedgerCommand::TurnDisposition(record(&lab, vec![item.clone()]).await)
        )
        .await,
        Err(ResourceError::Conflict("ledger_turn_internal_blocked"))
    );
    lab.agent(
        "cancel-question",
        LedgerCommand::RequestCancel(RequestCancel {
            request_id: request.id,
            reason: Some("Synthetic question withdrawn".into()),
            expected_request_revision: None,
        }),
    )
    .await
    .unwrap();
    let update = serde_json::from_value(json!({
        "kind":"work.fields.update", "subject":{"kind":"task","id":task},
        "expected_revision":lab.detail(task).await.task.revision,
        "wait":{"kind":"conditions","conditions":[{
            "condition":"The external reviewer returns a result", "actor":{"kind":"external","label":"Synthetic reviewer"},
            "reason":"The next report step depends on that result"
        }]}
    })).unwrap();
    lab.agent("condition", update).await.unwrap();
    item.expected_revision = lab.detail(task).await.task.revision;
    assert_eq!(
        lab.agent(
            "condition-internal",
            LedgerCommand::TurnDisposition(record(&lab, vec![item]).await)
        )
        .await,
        Err(ResourceError::Conflict("ledger_turn_internal_blocked"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn migration_checksum_and_zero_loss_rollback_guard_are_consistent() {
    use sha2::{Digest, Sha384};
    assert_eq!(
        format!(
            "{:x}",
            Sha384::digest(include_bytes!(
                "../../../migrations/0124_ledger_turn_dispositions.sql"
            ))
        ),
        ROLLBACK_0124_SHA384
    );
    let lab = Lab::new().await;
    assert_eq!(lab.count(ROLLBACK_0124_CHECK).await, 0);
    let command = record(&lab, vec![]).await;
    lab.agent("record", LedgerCommand::TurnDisposition(command))
        .await
        .unwrap();
    assert!(lab.count(ROLLBACK_0124_CHECK).await > 0);
    lab.finish().await;
}
