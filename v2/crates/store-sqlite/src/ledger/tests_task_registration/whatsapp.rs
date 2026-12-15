use super::*;
use orkestr_v2_contracts::task_center::TaskCenterState;

#[tokio::test]
async fn evidence_drives_idle_working_and_timed_wait_labels_and_footer_counts() {
    use orkestr_v2_contracts::task_center::{idle_task_label, TaskListQuery};

    let mut lab = Lab::new().await;
    let idle = lab.task("idle").await;
    lab.agent(
        "checkpoint-idle",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: idle,
            expected_revision: Some(1),
            checkpoint: "Checked the synthetic report".into(),
            next_step: Some("Check page two".into()),
        }),
    )
    .await
    .unwrap();
    let waiting = lab.task("waiting").await;
    let until = super::super::now_ms() + 3_600_000;
    let date = jiff::Timestamp::from_millisecond(until)
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M UTC")
        .to_string();
    lab.agent("schedule", wait(waiting, until)).await.unwrap();
    let blank = lab.task("missing-action").await;
    lab.message(
        "new-turn",
        "Review the next sample",
        Some(InputAuthor::Owner),
    )
    .await;
    lab.next_turn("running").await;
    let working = lab.task("working").await;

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
    let rows: Vec<_> = web.groups.iter().flat_map(|group| &group.tasks).collect();
    let row = |id| *rows.iter().find(|row| row.task_id == id).unwrap();
    let idle_row = row(idle);
    assert_eq!(idle_row.state, TaskCenterState::Idle);
    assert_eq!(idle_row.runtime_state.as_deref(), Some("succeeded"));
    assert_eq!(
        idle_task_label(idle_row.next_action.as_deref()),
        "Idle · next: Check page two"
    );
    assert!(idle_row.direction_proposal.is_none());
    let waiting_row = row(waiting);
    assert_eq!(waiting_row.state, TaskCenterState::Waiting);
    let wait = format!("Waiting until {date} · The synthetic buyer answers on Fridays");
    assert_eq!(waiting_row.waiting_for.as_deref(), Some(wait.as_str()));
    assert_eq!(row(working).state, TaskCenterState::Working);
    let blank_row = row(blank);
    assert_eq!(blank_row.state, TaskCenterState::Idle);
    assert_eq!(
        idle_task_label(blank_row.next_action.as_deref()),
        "Idle · no next action recorded"
    );
    assert_eq!(blank_row.direction_proposal.as_deref(),
        Some("Review the task against the completion criteria: The report opens and has three sections"));

    assert_eq!(lab.detail(idle).await.task.display, DisplayState::Idle);
    let detail = lab.detail(waiting).await.task;
    assert_eq!(detail.display, DisplayState::Waiting);
    assert_eq!(detail.waiting_for.as_deref(), Some(wait.as_str()));
    assert_eq!(
        lab.detail(working).await.task.display,
        DisplayState::Working
    );

    let footer = lab
        .store()
        .ledger_whatsapp_tasks(lab.case.adapter(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    assert_eq!(footer.open_count, rows.len() as u64);
    assert_eq!(
        footer.waiting_count,
        rows.iter()
            .filter(|row| row.state == TaskCenterState::Waiting)
            .count() as u64
    );
    assert_eq!(
        footer.idle_count,
        rows.iter()
            .filter(|row| row.state == TaskCenterState::Idle)
            .count() as u64
    );
    let counters = lab
        .store()
        .task_center_counters(lab.case.browser(), lab.case.owner())
        .await
        .unwrap()
        .counters;
    assert_eq!(footer.waiting_count, counters.waiting);
    assert_eq!(footer.idle_count, counters.idle);
    let footer_label = |id| {
        footer
            .tasks
            .iter()
            .find(|task| task.t_number == row(id).task_number)
            .unwrap()
            .status_label
            .as_deref()
    };
    assert_eq!(footer_label(idle), Some("Idle · next: Check page two"));
    assert_eq!(footer_label(waiting), Some(wait.as_str()));
    assert_eq!(footer_label(working), Some("Working"));
    assert_eq!(footer_label(blank), Some("Idle · no next action recorded"));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    lab.finish().await;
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
