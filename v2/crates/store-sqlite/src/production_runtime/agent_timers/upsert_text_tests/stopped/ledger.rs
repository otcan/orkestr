use super::*;
use orkestr_v2_contracts::ledger::{
    GoalUpdate, LedgerCommand, LedgerCommandEnvelope, LedgerGoalId, LedgerTaskId, TaskCheckpoint,
    TaskCreate,
};

async fn new_task(f: &Case, c: &ConversationId, g: &str, key: &str) -> LedgerTaskId {
    f.store
        .ledger_agent_command(
            g,
            c,
            &LedgerCommandEnvelope {
                command_id: key.into(),
                command: LedgerCommand::TaskCreate(TaskCreate {
                    task_key: key.into(),
                    title: format!("Synthetic {key}"),
                    outcome: "Publish the results.".into(),
                    acceptance: "All results are present.".into(),
                    priority: None,
                    deadline_ms: None,
                    deadline_timezone: None,
                    parent_task_id: None,
                    lifecycle: None,
                    registration: None,
                }),
            },
        )
        .await
        .unwrap()
        .task
        .unwrap()
        .id
}

async fn goal_progress(f: &Case, c: &ConversationId, g: &str, goal_id: LedgerGoalId, key: &str) {
    f.store
        .ledger_agent_command(
            g,
            c,
            &LedgerCommandEnvelope {
                command_id: key.into(),
                command: LedgerCommand::GoalUpdate(GoalUpdate {
                    goal_id,
                    title: Some("Synthetic goal".into()),
                    status: None,
                    owner: None,
                    as_of_ms: None,
                    progress: Some(format!("Progress on {key}.")),
                    next_step: None,
                    evidence: None,
                    blockers: None,
                    linked_task_ids: None,
                }),
            },
        )
        .await
        .unwrap();
}

async fn share_mandate(
    f: &Case,
    task: LedgerTaskId,
    goal: LedgerGoalId,
    source: &ProviderAdmission,
) {
    sqlx::query(
        "INSERT INTO ledger_work_authority_sources(owner_id,conversation_id,task_id,goal_id,message_id)
         SELECT owner_id,conversation_id,?,?,message_id FROM production_runs WHERE id=?",
    )
    .bind(task.to_string())
    .bind(goal.to_string())
    .bind(source.run.run_id.to_string())
    .execute(&f.store.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn stopped_ledger_work_fences_a_timer_with_a_new_label_schedule_and_instruction() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let browser = format!("browser:{}", Uuid::new_v4().simple());
    f.store.save_session(&browser, &f.owner).await.unwrap();
    f.store
        .ledger_enroll(&browser, &f.owner, &c, true)
        .await
        .unwrap();

    sqlx::query("INSERT INTO ledger_goal_settings(owner_id,conversation_id) VALUES(?,?)")
        .bind(f.owner.to_string())
        .bind(c.to_string())
        .execute(&f.store.pool)
        .await
        .unwrap();

    let goal = LedgerGoalId(Uuid::new_v4());
    let (_, turn) = asking_turn(&f, &c, "task-start").await;
    goal_progress(&f, &c, &g, goal, "start").await;
    let task = new_task(&f, &c, &g, "report").await;
    share_mandate(&f, task, goal, &turn).await;
    let due = now_ms() + DAY;
    let watcher = f
        .store
        .create_agent_timer(
            &g,
            &c,
            &upsert("report", "Report check", due, "Check the report."),
        )
        .await
        .unwrap()
        .timer
        .namespace;
    finish(&f, &c, &turn, "Set.", "task-start").await;

    let checkpoint = |command: &str, text: &str| LedgerCommandEnvelope {
        command_id: command.into(),
        command: LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: None,
            checkpoint: text.into(),
            next_step: None,
        }),
    };
    let stopped = owner_turn(&f, &c, "report-in-progress").await;
    goal_progress(&f, &c, &g, goal, "in-progress").await;
    f.store
        .ledger_agent_command(
            &g,
            &c,
            &checkpoint("report-in-progress", "Checking the tables."),
        )
        .await
        .unwrap();
    stop(&f, &c, stopped).await;

    let later = owner_turn(&f, &c, "report-revisited").await;
    f.store
        .ledger_agent_command(
            &g,
            &c,
            &checkpoint("report-revisited", "Revisiting the report."),
        )
        .await
        .unwrap();
    let replacement = upsert(
        "replacement",
        "Validate tables",
        due + 60_000,
        "Ensure every table is present.",
    );
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    assert_eq!(
        f.store.agent_timers(&g, &c).await.unwrap().timers[0].namespace,
        watcher
    );
    finish(&f, &c, &later, "Done.", "report-revisited").await;

    let independent_turn = owner_turn(&f, &c, "independent-task").await;
    goal_progress(&f, &c, &g, goal, "independent-progress").await;
    let independent_task = new_task(&f, &c, &g, "inventory").await;
    assert_ne!(independent_task, task);
    share_mandate(&f, independent_task, goal, &turn).await;
    let same_instruction = upsert(
        "report-under-new-task",
        "Renamed report check",
        due + 120_000,
        "Check the report.",
    );
    assert_eq!(
        f.store.create_agent_timer(&g, &c, &same_instruction).await,
        refused("agent_timer_owner_stopped")
    );
    let unrelated = upsert("inventory", "Inventory check", due, "Check the inventory.");
    assert!(
        f.store
            .create_agent_timer(&g, &c, &unrelated)
            .await
            .unwrap()
            .changed
    );
    finish(&f, &c, &independent_turn, "Done.", "independent-task").await;
}
