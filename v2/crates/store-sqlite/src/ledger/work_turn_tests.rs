use super::super::{tests_fixture::*, *};
use orkestr_v2_contracts::task_center::{
    TaskCenterState, TaskListQuery, TaskRow, TaskRuntimeObservation, WorkTurnRepairReason,
};
use orkestr_v2_contracts::InputAuthor;

async fn owner_task(lab: &Lab, key: &str, source: Vec<Uuid>) -> LedgerTaskId {
    lab.owner(
        key,
        LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
            conversation_id: lab.c.clone(),
            title: "Check a synthetic sample".into(),
            done_when: "Record the sample result".into(),
            due_ms: None,
            goal_id: None,
            source_message_ids: source,
            origin: TaskLinkOrigin::Owner,
            start_now: false,
        }),
    )
    .await
    .unwrap()
    .task
    .unwrap()
    .id
}

async fn rows(lab: &Lab) -> Vec<TaskRow> {
    lab.store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery {
                conversation: Some(lab.c.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .rows
}

async fn results(lab: &Lab) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT entity_id,event FROM ledger_events WHERE command_id=?
         AND event LIKE 'task.work_turn_%' AND event<>'task.work_turn_checkpoint'
         ORDER BY entity_id",
    )
    .bind(format!("work-turn:{}", lab.run))
    .fetch_all(&lab.store().pool)
    .await
    .unwrap()
}

fn checkpoint(task_id: LedgerTaskId, revision: i64, next_step: Option<&str>) -> LedgerCommand {
    LedgerCommand::TaskCheckpoint(TaskCheckpoint {
        task_id,
        expected_revision: Some(revision),
        checkpoint: "Checked the synthetic report".into(),
        next_step: next_step.map(str::to_owned),
    })
}

fn work_fields(task_id: LedgerTaskId) -> WorkFieldsUpdate {
    WorkFieldsUpdate {
        subject: WorkSubject::Task { id: task_id },
        expected_revision: 1,
        responsible: None,
        next_check: None,
        goal: None,
        wait: None,
    }
}

fn review_condition() -> RecordedWait {
    RecordedWait::Conditions {
        conditions: vec![RecordedCondition {
            condition: "Synthetic reviewer returns the sample review".into(),
            actor: ResponsibleParty::External {
                label: "Synthetic reviewer".into(),
            },
            reason: "The result is required before the sample can continue".into(),
            evidence_ids: Vec::new(),
        }],
    }
}

#[tokio::test]
async fn accepted_final_keeps_its_delivery_and_flags_only_associated_missing_work() {
    let lab = Lab::new().await;
    let associated = owner_task(&lab, "associated", vec![lab.input]).await;
    let unrelated = owner_task(&lab, "unrelated", vec![]).await;
    lab.case.finish_turn(&lab.c, "accepted").await;

    let accepted: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM production_acceptances a
         JOIN production_runs r ON r.id=a.run_id AND r.state='succeeded'
         JOIN events e ON e.id=a.event_id
         JOIN outbox o ON o.event_id=e.id WHERE a.run_id=?)",
    )
    .bind(lab.run.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert!(accepted);
    {
        let mut tx = lab.store().pool.begin().await.unwrap();
        super::record(&mut tx, &lab.run.to_string(), false)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(
        results(&lab).await,
        [(
            associated.to_string(),
            "task.work_turn_repair_required".into()
        )]
    );
    let page = rows(&lab).await;
    let row = |id| page.iter().find(|row| row.task_id == id).unwrap();
    let repair = row(associated).work_turn_repair.as_ref().unwrap();
    assert_eq!(repair.reason, WorkTurnRepairReason::MissingDisposition);
    assert_eq!(repair.run_id, lab.run);
    assert_eq!(row(associated).last_progress_ms, None);
    assert!(row(unrelated).work_turn_repair.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn unlinked_primary_replies_do_not_infer_work_from_chat_or_final_text() {
    let mut lab = Lab::new().await;
    let brief = lab
        .message(
            "brief",
            "How is the synthetic sample?",
            Some(InputAuthor::Owner),
        )
        .await;
    lab.next_turn("brief").await;
    assert_eq!(lab.input, brief);
    let brief_run = lab.run;
    let implementation = lab
        .message(
            "implementation",
            "Implement the synthetic sample checker and run its fixture.",
            Some(InputAuthor::Owner),
        )
        .await;
    lab.next_turn("implementation").await;
    assert_eq!(lab.input, implementation);
    lab.case
        .finish_turn_with_parts(
            &lab.c,
            "unlinked",
            &["I implemented the synthetic checker and ran its fixture."],
        )
        .await;

    let accepted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM production_acceptances a
         JOIN production_runs r ON r.id=a.run_id AND r.role='deep' AND r.deep_slot=0
         JOIN message_authors m ON m.message_id=r.message_id AND m.author='owner'
         JOIN outbox o ON o.event_id=a.event_id
         WHERE r.state='succeeded' AND r.id IN (?,?)",
    )
    .bind(brief_run.to_string())
    .bind(lab.run.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(accepted, 2);
    assert!(results(&lab).await.is_empty());
    let brief_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_events WHERE command_id=? AND event LIKE 'task.work_turn_%'",
    )
    .bind(format!("work-turn:{brief_run}"))
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(brief_events, 0);
    assert!(rows(&lab).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn changed_checkpoint_completion_and_current_wait_have_distinct_outcomes() {
    let lab = Lab::new().await;
    let checked = lab.task("checked").await;
    let completed = lab.task("completed").await;
    let waiting = lab.task("waiting").await;
    let scheduled = lab.task("scheduled").await;
    let checkpoint_receipt = lab
        .agent("checked", checkpoint(checked, 1, Some("Check page two")))
        .await
        .unwrap();
    lab.agent("completed", complete(completed)).await.unwrap();
    lab.open("wait", ask("sample", Some(waiting))).await;
    lab.agent(
        "schedule",
        LedgerCommand::TaskWait(TaskWait {
            task_id: scheduled,
            until_ms: now_ms() + 60_000,
            timezone: "UTC".into(),
            reason: "Check for the synthetic report after the scheduled cutoff".into(),
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "done").await;

    let actual: std::collections::BTreeMap<_, _> = results(&lab).await.into_iter().collect();
    assert_eq!(actual[&checked.to_string()], "task.work_turn_continuing");
    assert_eq!(actual[&completed.to_string()], "task.work_turn_completed");
    assert_eq!(actual[&waiting.to_string()], "task.work_turn_waiting");
    assert_eq!(actual[&scheduled.to_string()], "task.work_turn_waiting");
    let page = rows(&lab).await;
    let row = page.iter().find(|row| row.task_id == checked).unwrap();
    assert_eq!(row.state, TaskCenterState::Unknown);
    assert_eq!(row.linked_runtime, Some(TaskRuntimeObservation::Idle));
    let internal = row.internal_work.as_ref().unwrap();
    assert_eq!(internal.run_id, lab.run);
    assert_eq!(internal.next_action, "Check page two");
    assert_eq!(
        internal.checkpoint_event_sequence,
        checkpoint_receipt.event_sequence
    );
    assert!(page.iter().all(|row| row.work_turn_repair.is_none()));
    assert!(page
        .iter()
        .filter(|row| row.task_id != checked)
        .all(|row| row.internal_work.is_none()));
    lab.owner(
        "pause-internal",
        control(checked, TaskControlOp::Pause, None),
    )
    .await
    .unwrap();
    assert!(rows(&lab)
        .await
        .iter()
        .all(|row| row.internal_work.is_none()));
    lab.finish().await;
}

#[tokio::test]
async fn applied_structured_waits_and_reviews_are_recorded_without_a_timer_or_checkpoint() {
    let lab = Lab::new().await;
    let condition_task = owner_task(&lab, "condition-task", vec![]).await;
    let review_task = owner_task(&lab, "review-task", vec![]).await;
    let unchanged_task = owner_task(&lab, "unchanged-task", vec![]).await;
    let linked_task = owner_task(&lab, "linked-task", vec![lab.input]).await;

    lab.agent(
        "wait-condition",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            wait: Some(review_condition()),
            ..work_fields(condition_task)
        }),
    )
    .await
    .unwrap();
    lab.agent(
        "review-date",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            next_check: Some(AdvisoryCheck::Date {
                date: "2098-01-02".into(),
                timezone: "Europe/Berlin".into(),
                note: Some("Review synthetic evidence".into()),
            }),
            ..work_fields(review_task)
        }),
    )
    .await
    .unwrap();
    let mut existing = WorkFieldsUpdate {
        wait: Some(review_condition()),
        ..work_fields(unchanged_task)
    };
    lab.owner(
        "owner-wait",
        LedgerCommand::WorkFieldsUpdate(existing.clone()),
    )
    .await
    .unwrap();
    existing.expected_revision += 1;
    let repeated = lab
        .agent("unchanged-wait", LedgerCommand::WorkFieldsUpdate(existing))
        .await
        .unwrap();
    assert!(!repeated.applied);
    lab.owner(
        "metadata-only",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            responsible: Some(ResponsibleParty::Agent {
                conversation_id: lab.c.clone(),
            }),
            ..work_fields(linked_task)
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "structured-wait").await;

    let actual: std::collections::BTreeMap<_, _> = results(&lab).await.into_iter().collect();
    assert_eq!(
        actual[&condition_task.to_string()],
        "task.work_turn_waiting"
    );
    assert_eq!(actual[&review_task.to_string()], "task.work_turn_waiting");
    assert!(!actual.contains_key(&unchanged_task.to_string()));
    assert_eq!(
        actual[&linked_task.to_string()],
        "task.work_turn_repair_required"
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    let page = rows(&lab).await;
    assert!(page.iter().all(|row| row.internal_work.is_none()));
    assert!(page
        .iter()
        .filter(|row| row.task_id != linked_task)
        .all(|row| row.work_turn_repair.is_none()));
    lab.finish().await;
}

#[tokio::test]
async fn internal_work_requires_the_exact_checkpoint_command_payload() {
    let lab = Lab::new().await;
    let task = lab.task("internal-proof").await;
    lab.agent(
        "unversioned-checkpoint",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: None,
            checkpoint: "Read the synthetic fixture".into(),
            next_step: Some("Review the synthetic evidence".into()),
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "internal-proof").await;
    assert!(rows(&lab).await[0].internal_work.is_some());
    // Simulate inconsistent persisted data at the same revision. The
    // unproven replacement must not inherit the original receipt.
    sqlx::query("UPDATE ledger_tasks SET next_step='Different step' WHERE id=?")
        .bind(task.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(rows(&lab).await[0].internal_work.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn newer_task_revision_needs_its_own_disposition_and_ignores_stale_repair() {
    let lab = Lab::new().await;
    let task = lab.task("stale").await;
    let prior = lab
        .agent("check", checkpoint(task, 1, Some("Check page two")))
        .await
        .unwrap();
    let replay = lab
        .agent("check", checkpoint(task, 1, Some("Check page two")))
        .await
        .unwrap();
    assert!(replay.duplicate);
    assert_eq!(prior.event_sequence, replay.event_sequence);
    lab.agent(
        "repeated-content",
        checkpoint(task, 2, Some("Check page three")),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "stale").await;

    assert_eq!(results(&lab).await[0].1, "task.work_turn_repair_required");
    assert!(rows(&lab).await[0].work_turn_repair.is_some());
    lab.owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    assert!(rows(&lab).await[0].work_turn_repair.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn an_interrupted_primary_is_distinct_from_read_only_and_unenrolled_runs() {
    let mut lab = Lab::new().await;
    let interrupted = owner_task(&lab, "interrupt", vec![lab.input]).await;
    {
        let mut tx = lab.store().pool.begin().await.unwrap();
        sqlx::query("UPDATE production_runs SET deep_slot=1,state='failed' WHERE id=?")
            .bind(lab.run.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        super::record(&mut tx, &lab.run.to_string(), true)
            .await
            .unwrap();
        let outcomes: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM ledger_events WHERE command_id=? AND event LIKE 'task.work_turn_%'",
        )
        .bind(format!("work-turn:{}", lab.run))
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(outcomes, 0);
        tx.rollback().await.unwrap();
    }
    assert!(results(&lab).await.is_empty());
    lab.case.fail_turn(&lab.c).await;
    assert_eq!(results(&lab).await[0].0, interrupted.to_string());
    assert_eq!(
        rows(&lab).await[0]
            .work_turn_repair
            .as_ref()
            .unwrap()
            .reason,
        WorkTurnRepairReason::InterruptedWithoutDisposition
    );
    lab.case.running_turn(&lab.c, "opt-out").await;
    (lab.run, lab.input) = lab.case.running_run(&lab.c).await;
    owner_task(&lab, "unenrolled", vec![lab.input]).await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    lab.case.finish_turn(&lab.c, "opt-out").await;
    assert!(results(&lab).await.is_empty());
    lab.finish().await;
}
