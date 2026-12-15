use super::*;
use orkestr_v2_contracts::task_center::TaskCenterState;

#[tokio::test]
async fn whatsapp_task_totals_match_web_for_dependency_waits_due_tasks_and_blocked_runs() {
    let lab = Lab::new().await;
    let create = owner_create(lab.c.clone(), vec![]);
    let active = TaskOwnerCreate {
        start_now: true,
        ..create.clone()
    };
    lab.owner("planned", LedgerCommand::TaskOwnerCreate(create))
        .await
        .unwrap();
    lab.owner("active", LedgerCommand::TaskOwnerCreate(active.clone()))
        .await
        .unwrap();
    let waiting = lab
        .owner(
            "waiting",
            LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
                due_ms: Some(1),
                ..active.clone()
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    let reason = format!("Sample   review {}", "é".repeat(100));
    lab.owner(
        "record-wait",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            subject: WorkSubject::Task { id: waiting.id },
            expected_revision: waiting.revision,
            responsible: None,
            next_check: None,
            goal: None,
            wait: Some(RecordedWait::Conditions {
                conditions: vec![RecordedCondition {
                    condition: "The *sample* review\u{202e} arrives from @123".into(),
                    actor: ResponsibleParty::External {
                        label: "Synthetic reviewer".into(),
                    },
                    reason,
                    evidence_ids: vec![],
                }],
            }),
        }),
    )
    .await
    .unwrap();
    let stalled = lab.task("recover-sample").await;
    let dependent = lab.task("check-dependency").await;
    lab.agent("record-dependency", record(dependent, "sample", None))
        .await
        .unwrap();
    let dropped = lab
        .owner("drop-me", LedgerCommand::TaskOwnerCreate(active))
        .await
        .unwrap()
        .task
        .unwrap();
    lab.owner(
        "drop",
        LedgerCommand::TaskOwnerEdit(edit(&dropped, Some(OwnerTaskStatus::Dropped))),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE production_runs SET state='blocked' WHERE id=?")
        .bind(lab.run.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();

    let response = lab
        .store()
        .ledger_whatsapp_tasks(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert_eq!(
        (
            response.open_count,
            response.waiting_count,
            response.stalled_count,
            response.due_count
        ),
        (5, 2, 1, 1)
    );
    let web = lab
        .store()
        .task_center_conversation_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    assert!(web.next_cursor.is_none());
    let rows = || web.groups.iter().flat_map(|group| &group.tasks);
    let web_waiting = rows()
        .filter(|row| row.state == TaskCenterState::Waiting)
        .count();
    assert_eq!(web_waiting as u64, response.waiting_count);
    let dependency = rows().find(|row| row.task_id == dependent).unwrap();
    assert_eq!(dependency.state, TaskCenterState::Waiting);
    assert_eq!(
        lab.detail(dependent).await.task.control,
        TaskControl::Enabled
    );
    assert_eq!(
        dependency.waiting_for.as_deref(),
        Some("The synthetic condition sample holds")
    );
    assert_eq!(
        rows().find(|row| row.task_id == stalled).unwrap().state,
        TaskCenterState::Stalled
    );
    let [planned, active, due, recovery, dependent] = response.tasks.as_slice() else {
        panic!("expected five open tasks");
    };
    assert_eq!(planned.state, WhatsappTaskState::Planned);
    assert_eq!(active.state, WhatsappTaskState::Waiting);
    assert_eq!(active.waiting_reason, None);
    assert_eq!(due.state, WhatsappTaskState::Due);
    assert_eq!(
        due.waiting_reason.as_deref(),
        Some(format!("Sample review {}…", "é".repeat(85)).as_str())
    );
    assert_eq!(
        due.resume_condition.as_deref(),
        Some("The ＊sample＊ review arrives from ＠123")
    );
    assert_eq!(recovery.state, WhatsappTaskState::Stalled);
    assert_eq!(recovery.title, lab.detail(stalled).await.task.title);
    assert_eq!(recovery.waiting_reason, None);
    assert_eq!(dependent.waiting_reason, dependency.waiting_for);
}

#[tokio::test]
async fn whatsapp_task_source_is_idempotent_and_retired_before_commit() {
    let lab = Lab::new().await;
    let store = lab.store();
    let owner = lab.case.owner();
    let adapter = lab.case.adapter();
    let source = WhatsappTaskSource {
        command_id: Uuid::new_v4(),
        kind: WhatsappTaskCommandKind::Drop,
        task_n: 1,
    };
    let register =
        |credential| store.ledger_whatsapp_task_source(credential, owner, &lab.c, &source);
    let (first, replay) = tokio::join!(register(adapter), register(adapter));
    let (message, first_duplicate) = first.unwrap();
    let (same, replay_duplicate) = replay.unwrap();
    assert_eq!(message, same);
    assert_ne!(first_duplicate, replay_duplicate);
    let row: (String, String, String, Option<String>) = sqlx::query_as(
        "SELECT m.text,i.state,s.owner_input_source,i.admitted_run_id FROM messages m
         JOIN message_request_sources s ON s.message_id=m.id JOIN reasoning_inbox i ON i.message_id=m.id
         WHERE m.id=?",
    )
    .bind(message.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "drop T-1".into(),
            "retired".into(),
            "whatsapp_adapter".into(),
            None
        )
    );
    assert!(matches!(
        store
            .ledger_whatsapp_task_source(
                adapter,
                owner,
                &lab.c,
                &WhatsappTaskSource {
                    task_n: 2,
                    ..source
                }
            )
            .await,
        Err(ResourceError::Conflict("ledger_source_key_conflict"))
    ));
}

#[tokio::test]
async fn task_registration_whatsapp_requires_real_adapter_owner_command() {
    let lab = Lab::new().await;
    let one = lab
        .owner(
            "one",
            LedgerCommand::TaskOwnerCreate(owner_create(lab.c.clone(), vec![])),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    let two = lab
        .owner(
            "two",
            LedgerCommand::TaskOwnerCreate(owner_create(lab.c.clone(), vec![])),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    let a = lab.case.adapter();
    let w = lab.case.browser();
    let owner = lab.case.owner();
    let store = lab.store();
    assert!(matches!(
        store.ledger_whatsapp_tasks(w, owner, &lab.c).await,
        Err(ResourceError::Unauthorized)
    ));
    let tasks = store.ledger_whatsapp_tasks(a, owner, &lab.c).await.unwrap();
    assert_eq!(tasks.open_count, 2);
    assert_eq!(tasks.tasks[0].t_number, 1);
    assert_eq!(tasks.tasks[0].state, WhatsappTaskState::Planned);
    let source = lab
        .message("wa-done", "done T-1", Some(InputAuthor::Owner))
        .await;
    let command = WhatsappTaskCommand {
        command_id: "wa-action".into(),
        source_message_id: source,
        kind: WhatsappTaskCommandKind::Done,
        task_n: 1,
    };
    let member = lab
        .message("wa-member", "drop T-2", Some(InputAuthor::Member))
        .await;
    assert!(matches!(
        store
            .ledger_whatsapp_task_command(
                a,
                owner,
                &lab.c,
                &WhatsappTaskCommand {
                    source_message_id: member,
                    ..command.clone()
                }
            )
            .await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    ));
    // Let the background binder get here before the task route.
    store.ledger_bind_owner_messages(100).await.unwrap();
    let binding = || {
        sqlx::query_scalar::<_, String>(
            "SELECT binding FROM ledger_message_links WHERE owner_id=? AND message_id=?",
        )
        .bind(owner.to_string())
        .bind(source.to_string())
        .fetch_optional(&store.pool)
    };
    assert_eq!(binding().await.unwrap(), None);
    assert!(matches!(
        store
            .ledger_whatsapp_task_command(
                a,
                owner,
                &lab.c,
                &WhatsappTaskCommand {
                    command_id: "wrong-task".into(),
                    task_n: 2,
                    ..command.clone()
                }
            )
            .await,
        Err(ResourceError::Conflict("ledger_source_not_task_command"))
    ));
    assert_eq!(binding().await.unwrap(), None);
    let receipt = store
        .ledger_whatsapp_task_command(a, owner, &lab.c, &command)
        .await
        .unwrap();
    assert_eq!(receipt.task.unwrap().lifecycle, TaskLifecycle::Completed);
    assert_eq!(binding().await.unwrap().as_deref(), Some("none"));
    assert!(
        store
            .ledger_whatsapp_task_command(a, owner, &lab.c, &command)
            .await
            .unwrap()
            .duplicate
    );
    assert!(matches!(
        store
            .ledger_whatsapp_task_command(
                a,
                owner,
                &lab.c,
                &WhatsappTaskCommand {
                    task_n: 2,
                    ..command.clone()
                }
            )
            .await,
        Err(ResourceError::Conflict("ledger_command_conflict"))
    ));
    let detail = store.ledger_task_detail(w, owner, &one.id).await.unwrap();
    let evidence = detail.task.completion.unwrap().evidence;
    assert_eq!(evidence[0].reference, format!("owner-confirmed:{source}"));
    let reopened = lab
        .owner("reopen", control(one.id, TaskControlOp::Reopen, None))
        .await
        .unwrap()
        .task
        .unwrap();
    assert_eq!(reopened.lifecycle, TaskLifecycle::Active);
    assert!(matches!(
        store
            .ledger_whatsapp_task_command(
                a,
                owner,
                &lab.c,
                &WhatsappTaskCommand {
                    command_id: "wa-action-after-restart".into(),
                    ..command
                }
            )
            .await,
        Err(ResourceError::Conflict("ledger_source_already_used"))
    ));
    assert_eq!(lab.detail(one.id).await.task.revision, reopened.revision);
    let dropped_message = lab
        .message("wa-drop", "drop T-2", Some(InputAuthor::Owner))
        .await;
    let dropped = WhatsappTaskCommand {
        command_id: "wa-drop-command".into(),
        source_message_id: dropped_message,
        kind: WhatsappTaskCommandKind::Drop,
        task_n: 2,
    };
    let other = lab.case.conversation("Wrong-chat").await;
    assert!(store
        .ledger_whatsapp_task_command(a, owner, &other, &dropped)
        .await
        .is_err());
    let receipt = store
        .ledger_whatsapp_task_command(a, owner, &lab.c, &dropped)
        .await
        .unwrap();
    assert_eq!(receipt.task.unwrap().id, two.id);
    assert_eq!(
        store
            .ledger_whatsapp_tasks(a, owner, &lab.c)
            .await
            .unwrap()
            .open_count,
        1
    );
    lab.finish().await;
}
