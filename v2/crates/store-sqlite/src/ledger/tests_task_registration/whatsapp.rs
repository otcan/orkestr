use super::*;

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
