use super::super::{tests_fixture::*, *};
use orkestr_v2_contracts::{
    task_center::{TaskCenterSnapshot, ThreadListQuery, ThreadSummary},
    InputAuthor, MessageId, MessageRevisionKind, MessageRevisionRequest, MessageRevisionSource,
};

fn declaration(lab: &Lab) -> WorkUnassigned {
    WorkUnassigned {
        run_id: lab.run,
        source_message_id: lab.input,
        next_action: "Determine which existing synthetic task should own the work".into(),
    }
}

async fn declare(lab: &Lab, input: WorkUnassigned) -> Result<LedgerReceipt> {
    lab.agent(&input.command_id(), LedgerCommand::WorkUnassigned(input))
        .await
}

async fn visible(lab: &Lab) -> Vec<UnassignedWork> {
    lab.store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap()
        .current_work
        .unwrap()
        .unassigned_work
}

async fn owner_view(lab: &Lab) -> ThreadSummary {
    lab.store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap()
        .rows
        .into_iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap()
}

async fn owner_watch(lab: &Lab) -> TaskCenterSnapshot {
    lab.store()
        .task_center_counters(lab.case.browser(), lab.case.owner())
        .await
        .unwrap()
}

#[tokio::test]
async fn unassigned_work_requires_the_canonical_agent_owned_turn_disposition() {
    let lab = Lab::new().await;
    let declared = declare(&lab, declaration(&lab)).await.unwrap();
    let unassigned = declared.unassigned_work.unwrap();
    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let pending = snapshot
        .turn_dispositions
        .iter()
        .find(|turn| turn.run_id == lab.run)
        .unwrap();
    assert_eq!(pending.status, "pending");
    assert!(pending.affected_task_ids.is_empty());
    let no_change = TurnDispositionRecord {
        run_id: lab.run,
        input_message_id: lab.input,
        expected_revision: pending.revision,
        summary: "Synthetic work still needs its task association".into(),
        no_change: true,
        unreconciled_reason: None,
        tasks: vec![],
        reconciles: vec![],
    };
    assert_eq!(
        lab.agent(
            "unassigned-no-change",
            LedgerCommand::TurnDisposition(no_change.clone())
        )
        .await,
        Err(ResourceError::Conflict("ledger_turn_changed"))
    );

    let reason = "Determine the task association for the original synthetic owner input";
    let receipt = lab
        .agent(
            "unassigned-turn-disposition",
            LedgerCommand::TurnDisposition(TurnDispositionRecord {
                no_change: false,
                unreconciled_reason: Some(reason.into()),
                ..no_change
            }),
        )
        .await
        .unwrap();
    let recorded = receipt.turn_disposition.unwrap();
    assert_eq!(recorded.status, "unreconciled");
    assert_eq!(recorded.reason.as_deref(), Some(reason));
    assert_eq!(recorded.input_message_id, lab.input);
    assert!(recorded.affected_task_ids.is_empty());
    assert_eq!(
        recorded.repair_owner,
        ResponsibleParty::Agent {
            conversation_id: lab.c.clone()
        }
    );

    // Provider success preserves the original unresolved work and its one
    // canonical turn record. It neither creates a task nor settles the work.
    lab.case.finish_turn(&lab.c, "unassigned-reply").await;
    let ended = {
        let mut tx = lab.store().pool.begin().await.unwrap();
        let turn = disposition::load(&mut tx, &lab.case.owner().to_string(), &lab.run.to_string())
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        turn
    };
    assert_eq!(ended.status, "unreconciled");
    assert_eq!(ended.reason.as_deref(), Some(reason));
    assert_eq!(ended.observed_run_state.as_deref(), Some("succeeded"));
    assert_eq!(ended.input_message_id, lab.input);
    assert_eq!(ended.repair_owner, recorded.repair_owner);
    assert!(ended.affected_task_ids.is_empty());
    assert_eq!(owner_view(&lab).await.unassigned_work, Some(unassigned));
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_turn_dispositions")
            .await,
        1
    );
    for table in [
        "ledger_tasks",
        "ledger_requests",
        "ledger_continuations",
        "ledger_system_continuations",
    ] {
        assert_eq!(lab.count(&format!("SELECT count(*) FROM {table}")).await, 0);
    }
    lab.finish().await;
}

#[tokio::test]
async fn explicit_unassigned_replays_and_requires_the_exact_link_to_clear() {
    let mut lab = Lab::new().await;
    assert!(visible(&lab).await.is_empty());
    // Sharing a run with a different task cannot assign the original input.
    let task = lab.task("other-source").await;
    let input = declaration(&lab);
    let first = declare(&lab, input.clone()).await.unwrap();
    assert!(first.applied);
    let saved = first.unassigned_work.as_ref().unwrap();
    assert_eq!(
        (saved.run_id, saved.source_message_id),
        (lab.run, lab.input)
    );
    let duplicate = declare(&lab, input.clone()).await.unwrap();
    assert!(duplicate.duplicate);
    assert_eq!(duplicate.unassigned_work, first.unassigned_work);
    let conflict = declare(
        &lab,
        WorkUnassigned {
            next_action: "Use a different reconciliation step".into(),
            ..input.clone()
        },
    )
    .await;
    assert_eq!(
        conflict,
        Err(ResourceError::Conflict("ledger_command_conflict"))
    );
    assert_eq!(visible(&lab).await.as_slice(), std::slice::from_ref(saved));
    assert_eq!(owner_view(&lab).await.unassigned_work.as_ref(), Some(saved));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 1);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );

    lab.message(
        "second-input",
        "Review the synthetic result.",
        Some(InputAuthor::Owner),
    )
    .await;
    lab.next_turn("second-turn").await;
    assert_eq!(visible(&lab).await.as_slice(), std::slice::from_ref(saved));
    lab.owner(
        "unrelated-current-task",
        LedgerCommand::TaskLinkMessage(TaskMessageLink {
            task_id: task,
            expected_revision: 1,
            message_id: lab.input,
        }),
    )
    .await
    .unwrap();
    assert_eq!(visible(&lab).await.as_slice(), std::slice::from_ref(saved));
    assert_eq!(
        declare(&lab, input.clone()).await,
        Err(ResourceError::Conflict("ledger_unassigned_source_mismatch"))
    );
    lab.owner(
        "owner-link-confirmed",
        LedgerCommand::TaskLinkMessage(TaskMessageLink {
            task_id: task,
            expected_revision: 2,
            message_id: input.source_message_id,
        }),
    )
    .await
    .unwrap();
    assert!(visible(&lab).await.is_empty());
    assert!(owner_view(&lab).await.unassigned_work.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts WHERE kind='work.unassigned'")
            .await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM production_acceptances")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn unassigned_owner_watch_tracks_declaration_and_invalidated_source() {
    let lab = Lab::new().await;
    let before = owner_watch(&lab).await;
    let original = declare(&lab, declaration(&lab)).await.unwrap();
    let saved = original.unassigned_work.unwrap();
    let after = owner_watch(&lab).await;
    assert_ne!(before.snapshot_revision, after.snapshot_revision);
    assert_eq!(before.counters, after.counters);
    let row = owner_view(&lab).await;
    assert_eq!(row.unassigned_work.as_ref(), Some(&saved));
    assert_eq!((row.counters.total, row.counters.needs_you), (0, 0));
    assert!(saved.source_sequence > 0);

    lab.case.finish_turn(&lab.c, "preserved-final").await;
    let before_edit = owner_watch(&lab).await;
    lab.store()
        .revise_owner_message(
            lab.case.adapter(),
            lab.case.owner(),
            &lab.c,
            &MessageId(lab.input),
            &MessageRevisionRequest {
                request_key: "edit-synthetic-source".into(),
                kind: MessageRevisionKind::Edit,
                text: Some("Change the synthetic test input".into()),
                source: MessageRevisionSource::Whatsapp,
                expected_revision: Some(0),
                part: false,
            },
        )
        .await
        .unwrap();
    let after_edit = owner_watch(&lab).await;
    assert_ne!(before_edit.snapshot_revision, after_edit.snapshot_revision);
    assert_eq!(before_edit.counters, after_edit.counters);
    assert!(owner_view(&lab).await.unassigned_work.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts WHERE kind='work.unassigned'")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn unassigned_command_refuses_nonprimary_or_linked_sources_and_owner_transport() {
    let mut lab = Lab::new().await;
    let input = declaration(&lab);
    let id = input.command_id();
    assert_eq!(
        lab.owner(&id, LedgerCommand::WorkUnassigned(input.clone()))
            .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        lab.agent(
            "alternate-key",
            LedgerCommand::WorkUnassigned(input.clone())
        )
        .await,
        Err(ResourceError::Invalid)
    );
    sqlx::query("UPDATE production_runs SET deep_slot=1 WHERE id=?")
        .bind(lab.run.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert!(matches!(
        declare(&lab, input.clone()).await,
        Err(ResourceError::Unauthorized | ResourceError::Conflict("ledger_no_running_turn"))
    ));
    sqlx::query("UPDATE production_runs SET deep_slot=0 WHERE id=?")
        .bind(lab.run.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    lab.owner(
        "canonical-task",
        LedgerCommand::TaskOwnerCreate(TaskOwnerCreate {
            conversation_id: lab.c.clone(),
            title: "Check a synthetic sample".into(),
            done_when: "Record the sample result".into(),
            due_ms: None,
            goal_id: None,
            source_message_ids: vec![lab.input],
            origin: TaskLinkOrigin::Owner,
            start_now: false,
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        declare(&lab, input).await,
        Err(ResourceError::Conflict("ledger_unassigned_existing_work"))
    );
    lab.message(
        "member-input",
        "Check the synthetic response.",
        Some(InputAuthor::Member),
    )
    .await;
    lab.next_turn("member-turn").await;
    assert_eq!(
        declare(&lab, declaration(&lab)).await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_command_receipts WHERE kind='work.unassigned'")
            .await,
        0
    );
    lab.finish().await;
}
