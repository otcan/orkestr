use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::task_center::{TaskListQuery, TasksForMessagesQuery};
use orkestr_v2_contracts::InputAuthor;

mod delegation;
mod intake;
mod owner_edit;
mod page;
mod whatsapp;

fn owner_create(conversation: ConversationId, messages: Vec<Uuid>) -> TaskOwnerCreate {
    TaskOwnerCreate {
        conversation_id: conversation,
        title: "Check the sample".into(),
        done_when: "Record the sample result".into(),
        due_ms: Some(now_ms() + 60_000),
        goal_id: None,
        source_message_ids: messages,
        origin: TaskLinkOrigin::Owner,
        start_now: false,
    }
}

fn edit(task: &TaskRef, status: Option<OwnerTaskStatus>) -> TaskOwnerEdit {
    TaskOwnerEdit {
        task_id: task.id,
        expected_revision: task.revision,
        title: None,
        status,
        done_when: None,
        due_ms: None,
        goal_id: None,
    }
}

async fn goal(lab: &Lab, conversation: &ConversationId, title: &str) -> LedgerGoalId {
    let state = GoalState {
        title: title.into(),
        ..GoalState::default()
    };
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor) VALUES(?,?,?,?,1,'owner')")
        .bind(id.to_string()).bind(lab.case.owner().to_string()).bind(conversation.to_string())
        .bind(serde_json::to_string(&state).unwrap()).execute(&lab.store().pool).await.unwrap();
    LedgerGoalId(id)
}

#[tokio::test]
async fn task_registration_owner_edits_scope_cas_and_grouping() {
    let lab = Lab::new().await;
    let other = lab.case.conversation("Other-task-conversation").await;
    let empty_goal = goal(&lab, &lab.c, "Empty goal").await;
    let goal_id = goal(&lab, &lab.c, "Sample goal").await;
    // Deliberately differ from insertion order, which must not determine G-n.
    for (id, priority) in [(goal_id, 1), (empty_goal, 2)] {
        sqlx::query("UPDATE ledger_goals SET state=json_set(state,'$.priority',?) WHERE id=?")
            .bind(priority)
            .bind(id.to_string())
            .execute(&lab.store().pool)
            .await
            .unwrap();
    }
    let wrong_goal = goal(&lab, &other, "Other goal").await;
    let foreign_message = lab
        .case
        .message(
            &other,
            "elsewhere",
            "Elsewhere",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    let create = owner_create(lab.c.clone(), vec![lab.input]);
    let command = LedgerCommand::TaskOwnerCreate(create.clone());
    assert!(matches!(
        lab.agent("forged", command.clone()).await,
        Err(ResourceError::Unauthorized)
    ));
    let made = lab.owner("web-new", command.clone()).await.unwrap();
    let task = made.task.unwrap();
    assert_eq!(task.short_ref, "T-1");
    assert_eq!(task.lifecycle, TaskLifecycle::Planned);
    assert!(lab.owner("web-new", command).await.unwrap().duplicate);
    let mut invalid = create.clone();
    invalid.origin = TaskLinkOrigin::Auto;
    assert!(matches!(
        lab.owner("fake-origin", LedgerCommand::TaskOwnerCreate(invalid))
            .await,
        Err(ResourceError::Unauthorized)
    ));
    let mut bad_message = create;
    bad_message.source_message_ids = vec![foreign_message];
    assert!(matches!(
        lab.owner("wrong-message", LedgerCommand::TaskOwnerCreate(bad_message))
            .await,
        Err(ResourceError::NotFound)
    ));
    let invalid_owner = Caller::Owner {
        owner: OwnerId(Uuid::new_v4()),
        channel: LedgerChannel::Web,
        source_message: None,
        binding: None,
    };
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let wrong_owner_edit = env(
        "wrong-owner",
        LedgerCommand::TaskOwnerEdit(edit(&task, None)),
    );
    assert!(matches!(
        ledger_apply(&mut tx, &invalid_owner, &wrong_owner_edit).await,
        Err(ResourceError::NotFound)
    ));
    tx.rollback().await.unwrap();
    let assignment = TaskSetGoal {
        task_id: task.id,
        expected_revision: task.revision,
        goal_id: Some(goal_id),
    };
    assert!(matches!(
        lab.owner(
            "wrong-goal",
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                goal_id: Some(wrong_goal),
                ..assignment.clone()
            })
        )
        .await,
        Err(ResourceError::NotFound)
    ));
    let assigned = lab
        .owner("goal", LedgerCommand::TaskSetGoal(assignment))
        .await
        .unwrap()
        .task
        .unwrap();
    let ids = task_ids_for_goal(
        &mut lab.store().pool.acquire().await.unwrap(),
        &lab.case.owner().to_string(),
        goal_id,
    )
    .await
    .unwrap();
    assert_eq!(ids, vec![task.id]);
    assert!(matches!(
        lab.owner(
            "stale",
            LedgerCommand::TaskOwnerEdit(edit(&task, Some(OwnerTaskStatus::Dropped)))
        )
        .await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    ));
    for goal_id in [Some(empty_goal), None] {
        assert!(matches!(
            lab.agent(
                "replace-owner-goal",
                LedgerCommand::TaskSetGoal(TaskSetGoal {
                    task_id: assigned.id,
                    expected_revision: assigned.revision,
                    goal_id,
                })
            )
            .await,
            Err(ResourceError::Unauthorized)
        ));
    }
    let mut waiting = edit(&assigned, Some(OwnerTaskStatus::Waiting));
    waiting.title = Some("Check the updated sample".into());
    waiting.due_ms = Some(None);
    waiting.done_when = Some("Log pass or fail".into());
    assert!(matches!(
        lab.agent("agent-edit", LedgerCommand::TaskOwnerEdit(waiting.clone()))
            .await,
        Err(ResourceError::Unauthorized)
    ));
    let waiting = lab
        .owner("wait", LedgerCommand::TaskOwnerEdit(waiting))
        .await
        .unwrap()
        .task
        .unwrap();
    assert_eq!(waiting.control, TaskControl::Paused);
    let grouped = lab
        .store()
        .task_center_conversation_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(grouped.total, 1);
    let first = &grouped.groups[0].tasks[0];
    assert_eq!(first.t_ref, "T-1");
    assert_eq!(first.goal_id, Some(goal_id));
    assert_eq!(first.linked_message_ids, vec![lab.input]);
    assert_eq!(first.owner_status, OwnerTaskStatus::Waiting);
    assert_eq!(
        first.current_task.as_deref(),
        Some("Check the updated sample")
    );
    assert_eq!(
        first.completion_criteria.as_deref(),
        Some("Log pass or fail")
    );
    assert_eq!(first.due_ms, None);
    assert_eq!(grouped.groups[1].goal_id, Some(empty_goal));
    assert!(grouped.groups[1].tasks.is_empty());
    assert_eq!(grouped.groups[2].title, "No goal");

    let new_message = lab
        .message("second-message", "Follow-up", Some(InputAuthor::Owner))
        .await;
    let link = TaskMessageLink {
        task_id: task.id,
        expected_revision: waiting.revision,
        message_id: new_message,
    };
    let linked = lab
        .agent("link", LedgerCommand::TaskLinkMessage(link.clone()))
        .await
        .unwrap()
        .task
        .unwrap();
    let lookup = lab
        .store()
        .task_center_tasks_for_messages(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            &TasksForMessagesQuery {
                message_ids: vec![lab.input, new_message, foreign_message],
            },
        )
        .await
        .unwrap();
    assert_eq!(lookup.messages[0].tasks[0].t_ref, "T-1");
    assert_eq!(lookup.messages[1].tasks[0].task_id, task.id);
    assert!(lookup.messages[2].tasks.is_empty());
    let unlink = TaskMessageLink {
        expected_revision: linked.revision,
        ..link
    };
    assert!(matches!(
        lab.agent(
            "unlink-owner",
            LedgerCommand::TaskUnlinkMessage(TaskMessageLink {
                message_id: lab.input,
                ..unlink.clone()
            })
        )
        .await,
        Err(ResourceError::Unauthorized)
    ));
    let unlinked = lab
        .agent("unlink", LedgerCommand::TaskUnlinkMessage(unlink))
        .await
        .unwrap()
        .task
        .unwrap();
    let mut drop = edit(&unlinked, Some(OwnerTaskStatus::Dropped));
    drop.goal_id = Some(None);
    let dropped = lab
        .owner("drop", LedgerCommand::TaskOwnerEdit(drop))
        .await
        .unwrap()
        .task
        .unwrap();
    assert_eq!(dropped.lifecycle, TaskLifecycle::Cancelled);
    let grouped = lab
        .store()
        .task_center_conversation_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        grouped.groups[2].tasks[0].owner_status,
        OwnerTaskStatus::Dropped
    );
    assert_eq!(
        grouped.groups[2].tasks[0].linked_message_ids,
        vec![lab.input]
    );
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_migration_down_is_checksum_bound_and_reapplies() {
    let case = crate::production_runtime::ledger_fixture::LedgerCase::new().await;
    let store = case.store();
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    downgrade_task_links(&mut tx).await;
    assert!(sqlx::query("SELECT * FROM ledger_task_message_links")
        .execute(&mut *tx)
        .await
        .is_err());
    assert!(sqlx::query("SELECT * FROM ledger_task_goal_links")
        .execute(&mut *tx)
        .await
        .is_err());
    tx.commit().await.unwrap();
    store.close().await;
    let reopened = Store::open(&case.database()).await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('ledger_task_goal_links','ledger_task_message_links')")
        .fetch_one(&reopened.pool).await.unwrap();
    assert_eq!(count, 2);
    reopened
        .ledger_owner_command(
            case.browser(),
            case.owner(),
            &env(
                "rollback-use",
                LedgerCommand::TaskOwnerCreate(owner_create(case.home().clone(), vec![])),
            ),
        )
        .await
        .unwrap();
    let used: i64 = sqlx::query_scalar(ROLLBACK_0121_CHECK)
        .fetch_one(&reopened.pool)
        .await
        .unwrap();
    assert_eq!(
        used, 2,
        "the owner-created task and receipt count even when both link tables are empty"
    );
    reopened.close().await;
    case.finish().await;
}

#[tokio::test]
async fn task_registration_legacy_reserved_key_is_idempotent() {
    let lab = Lab::new().await;
    let mut command = create("legacy");
    let original = lab
        .agent("first", LedgerCommand::TaskCreate(command.clone()))
        .await
        .unwrap()
        .task
        .unwrap();
    command.task_key = "owner:legacy".into();
    assert!(matches!(
        lab.agent("reserved-new", LedgerCommand::TaskCreate(command.clone()))
            .await,
        Err(ResourceError::Invalid)
    ));
    sqlx::query("UPDATE ledger_tasks SET task_key=? WHERE id=?")
        .bind(&command.task_key)
        .bind(original.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let replay = lab
        .agent("legacy-key", LedgerCommand::TaskCreate(command))
        .await
        .unwrap();
    assert!(!replay.applied);
    assert_eq!(replay.task.unwrap(), original);
    assert_eq!(lab.count(ROLLBACK_0121_CHECK).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_rollback_counts_registration_receipts_by_themselves() {
    let lab = Lab::new().await;
    for (id, receipt) in [
        (
            "initial",
            r#"{"registration_confirmation":"Task T-1 registered: Sample"}"#,
        ),
        ("repeat", r#"{"note":"already_registered"}"#),
        ("plain", r#"{"note":"unchanged"}"#),
    ] {
        sqlx::query("INSERT INTO ledger_command_receipts(owner_id,scope,command_id,kind,digest,receipt,created_ms)
                     VALUES(?,'fixture',?,'task.create',?,?,0)")
            .bind(lab.case.owner().to_string()).bind(id).bind("0".repeat(64)).bind(receipt)
            .execute(&lab.store().pool).await.unwrap();
    }
    assert_eq!(lab.count(ROLLBACK_0121_CHECK).await, 2);
    lab.finish().await;
}
