use super::{tests_fixture::*, *};
use orkestr_v2_contracts::{InputAuthor, MessageRequest, OwnerInputSource};
use serde_json::json;

async fn read(lab: &Lab) -> CurrentWork {
    lab.store()
        .ledger_agent_work(&lab.grant, &lab.c, None)
        .await
        .unwrap()
}

fn batch(
    work: &CurrentWork,
    changes: Vec<WorkChange>,
    next: Option<TurnDispositionRecord>,
) -> LedgerCommand {
    LedgerCommand::WorkCommit(Box::new(WorkCommit {
        source_run_id: work.run_id,
        expected_work_revision: work.work_revision.unwrap(),
        changes,
        next,
    }))
}

fn brief(approach: &str) -> WorkChange {
    WorkChange::Brief(WorkBriefUpdate {
        approach: Some(approach.into()),
        lesson: None,
        constraints: None,
    })
}

async fn task_goal(lab: &Lab, goal: LedgerGoalId) -> WorkChange {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    WorkChange::Goal(
        serde_json::from_value(json!({
            "goal_id": goal, "title": "Finish the sample report", "status": "active"
        }))
        .unwrap(),
    )
}

fn follow_on(task: TaskCreate, goal_id: LedgerGoalId, source_message_id: Uuid) -> WorkChange {
    WorkChange::FollowOn(WorkFollowOn {
        task,
        goal_id,
        source_message_id,
        next_step: "Draft the sample outline.".into(),
    })
}

async fn composer_input(lab: &Lab, conversation: &ConversationId, text: &str) -> Uuid {
    lab.store()
        .admit_message_request(
            lab.case.browser(),
            lab.case.owner(),
            conversation,
            MessageRequest {
                client_message_id: Uuid::new_v4().to_string(),
                text: text.into(),
                reply_to: None,
                expected_provider_generation: None,
                continuation_source_run_id: None,
                author: Some(InputAuthor::Owner),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: Some(OwnerInputSource::WebComposer),
            },
            None,
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

async fn trusted_lab() -> Lab {
    let mut lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "initial").await;
    composer_input(
        &lab,
        &lab.c,
        "Prepare the sample report over the next two days.",
    )
    .await;
    lab.case.run_queued_turn(&lab.c, "sample-mandate").await;
    (lab.run, lab.input) = lab.case.running_run(&lab.c).await;
    lab
}

#[tokio::test]
async fn work_contract_one_current_work_source_for_snapshot_and_scoped_read() {
    let lab = trusted_lab().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let create_goal = task_goal(&lab, goal).await;
    lab.agent(
        "plan",
        batch(
            &read(&lab).await,
            vec![
                create_goal,
                follow_on(create("outline"), goal, lab.input),
                brief("Draft the outline first."),
            ],
            None,
        ),
    )
    .await
    .unwrap();
    let shared = read(&lab).await;
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let mut legacy = snapshot.current_work.unwrap();
    legacy.observed_ms = shared.observed_ms;
    assert_eq!(shared, legacy);
    assert_eq!(
        shared.brief.unwrap().approach.as_deref(),
        Some("Draft the outline first.")
    );
    let task = &shared.tasks[0];
    assert_eq!(shared.current_task_id, Some(task.id));
    assert_eq!(task.goal_id, Some(goal));
    assert_eq!(task.next_step.as_deref(), Some("Draft the sample outline."));
    assert_eq!(snapshot.goals[0].state.linked_task_ids, [task.id]);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    for index in 0..4 {
        lab.task(&format!("higher-number-{index}")).await;
    }
    let last = lab.task("retrieve-beyond-page").await;
    let latest = read(&lab).await;
    assert!(latest.more_rows && latest.tasks.iter().all(|task| task.id != last));
    let focused = lab
        .store()
        .ledger_agent_work(&lab.grant, &lab.c, Some(CurrentWorkFocus::Task(last)))
        .await
        .unwrap();
    assert_eq!(focused.tasks[0].id, last);
    assert_eq!(focused.work_revision, latest.work_revision);
    assert!(matches!(
        lab.store()
            .ledger_agent_work(
                &lab.grant,
                &lab.c,
                Some(CurrentWorkFocus::Task(LedgerTaskId(Uuid::new_v4())))
            )
            .await,
        Err(ResourceError::NotFound)
    ));
}

#[tokio::test]
async fn work_contract_conflict_safe_updates_preserve_the_owner_edit() {
    let lab = Lab::new().await;
    let task = lab.task("owner-steering").await;
    let stale = read(&lab).await;
    let revision = stale.tasks[0].revision;
    lab.owner(
        "owner-edit",
        LedgerCommand::TaskOwnerEdit(TaskOwnerEdit {
            task_id: task,
            expected_revision: revision,
            title: Some("New owner direction".into()),
            status: None,
            done_when: None,
            due_ms: None,
            goal_id: None,
        }),
    )
    .await
    .unwrap();
    let (a, b) = tokio::join!(
        lab.agent(
            "stale-a",
            batch(&stale, vec![brief("Stale direction A")], None)
        ),
        lab.agent(
            "stale-b",
            batch(&stale, vec![brief("Stale direction B")], None)
        ),
    );
    for result in [a, b] {
        assert_eq!(
            result,
            Err(ResourceError::Conflict("ledger_revision_conflict"))
        );
    }
    let current = read(&lab).await;
    assert!(current.brief.is_none());
    assert_eq!(current.tasks[0].title, "New owner direction");
    let winner = batch(
        &current,
        vec![brief("Use the owner's new direction.")],
        None,
    );
    assert!(lab.agent("fresh", winner.clone()).await.unwrap().applied);
    assert!(lab.agent("fresh", winner).await.unwrap().duplicate);
    let before_input = read(&lab).await;
    lab.case
        .message(
            &lab.c,
            "owner-correction",
            "Use the revised sampling plan.",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    assert_eq!(
        lab.agent(
            "before-steer",
            batch(&before_input, vec![brief("Old sampling plan.")], None)
        )
        .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
}

#[tokio::test]
async fn work_contract_preserves_task_link_and_owner_source_authorship() {
    let lab = trusted_lab().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let goal_change = task_goal(&lab, goal).await;
    let result = lab
        .agent(
            "follow",
            batch(
                &read(&lab).await,
                vec![goal_change, follow_on(create("scope"), goal, lab.input)],
                None,
            ),
        )
        .await
        .unwrap();
    let id = result.changes[1].task.as_ref().unwrap().id;
    let identity: (String, String, String) = sqlx::query_as(
        "SELECT t.created_by,l.set_by,a.author FROM ledger_tasks t
         JOIN ledger_task_goal_links l ON l.task_id=t.id
         JOIN ledger_work_authority_sources s ON s.task_id=t.id
         JOIN message_authors a ON a.message_id=s.message_id WHERE t.id=?",
    )
    .bind(id.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(identity, ("agent".into(), "agent".into(), "owner".into()));
    let current = read(&lab).await;
    assert_eq!(
        current.tasks[0].authority_source,
        Some(WorkAuthoritySource {
            message_id: lab.input,
            goal_id: goal
        })
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    let forged = json!({
        "kind": "work.commit", "source_run_id": lab.run,
        "expected_work_revision": current.work_revision,
        "changes": [{"kind":"request.respond","response":{"kind":"approval","approved":true}}]
    });
    assert!(serde_json::from_value::<LedgerCommand>(forged).is_err());
}

#[tokio::test]
async fn work_contract_retries_and_equivalent_keys_create_no_duplicate_task() {
    let lab = trusted_lab().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let goal_change = task_goal(&lab, goal).await;
    let follow = follow_on(create("draft"), goal, lab.input);
    let first = batch(&read(&lab).await, vec![goal_change, follow.clone()], None);
    let receipt = lab.agent("create-draft", first.clone()).await.unwrap();
    assert!(lab.agent("create-draft", first).await.unwrap().duplicate);
    let same = lab
        .agent(
            "new-operation-id",
            batch(&read(&lab).await, vec![follow], None),
        )
        .await
        .unwrap();
    assert_eq!(receipt.changes[1].task, same.changes[0].task);
    assert!(!same.applied);
    let legacy = TaskCreate {
        registration: Some(TaskAutoRegistration {
            source_message_id: Some(lab.input),
            goal_id: Some(goal),
        }),
        ..create("legacy-draft")
    };
    let legacy = lab
        .agent("older-registration", LedgerCommand::TaskCreate(legacy))
        .await
        .unwrap();
    assert_eq!(legacy.task, same.changes[0].task);
    assert_eq!(
        lab.agent(
            "same-outcome-different-key",
            batch(
                &read(&lab).await,
                vec![follow_on(create("draft-again"), goal, lab.input)],
                None
            )
        )
        .await,
        Err(ResourceError::Conflict("ledger_task_key_conflict"))
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 1);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_work_authority_sources")
            .await,
        1
    );
}

mod attention;
mod held_wait;
mod provenance;
mod reuse;
mod rollback;
mod scope;
mod transaction;

pub(super) async fn downgrade_empty_work_contract(c: &mut Conn) {
    rollback::later_migrations(c).await;
    let used: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM ledger_work_authority_sources)
          +(SELECT count(*) FROM ledger_work_briefs)
          +(SELECT count(*) FROM ledger_work_attention)
          +(SELECT count(*) FROM ledger_command_receipts WHERE kind='work.commit')",
    )
    .fetch_one(&mut *c)
    .await
    .unwrap();
    assert_eq!(
        used, 0,
        "historical fixture must preserve work contract records"
    );
    sqlx::raw_sql(
        "DROP TABLE ledger_work_authority_sources;
      DROP TABLE ledger_work_briefs;
      DROP TABLE ledger_work_attention;
      DROP INDEX ledger_events_by_thread;
      DROP INDEX ledger_goal_events_by_thread;
      DROP INDEX ledger_turn_disposition_events_by_thread;
      DELETE FROM _sqlx_migrations WHERE version=131;",
    )
    .execute(c)
    .await
    .unwrap();
}
