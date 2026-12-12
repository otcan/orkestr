use super::*;
use crate::ledger::tests_fixture::*;
use sqlx::Connection;

async fn observe(lab: &Lab, role: Role, read_only: bool) -> AgentWorkContext {
    let mut tx = lab.store().pool.begin().await.unwrap();
    let value = capture(
        &mut tx,
        lab.case.owner(),
        &lab.c,
        lab.run,
        lab.input,
        role,
        read_only,
    )
    .await;
    tx.commit().await.unwrap();
    value
}

#[tokio::test]
async fn context_matches_canonical_snapshot_and_keeps_unverified_progress_reported() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.agent(
        "checkpoint",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: None,
            checkpoint: "Synthetic draft exists; no acceptance receipt yet".into(),
            next_step: Some("Review the synthetic draft".into()),
        }),
    )
    .await
    .unwrap();
    lab.open("question", ask("reviewer", Some(task))).await;
    let mut snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    let context = observe(&lab, Role::Deep, false).await;
    assert_eq!(context.state, WorkContextState::Available);
    // Both use the same canonical facts; independent observations have their
    // own timestamps. A task touched by this run is not an implicit assignment.
    snapshot.current_work.as_mut().unwrap().observed_ms = context
        .snapshot
        .as_ref()
        .unwrap()
        .current_work
        .as_ref()
        .unwrap()
        .observed_ms;
    assert_eq!(context.snapshot.as_ref().unwrap(), &snapshot);
    assert!(context.current_task_ids.is_empty());
    assert!(context.task_work[0].last_verified_progress.is_none());
    assert_eq!(
        context.task_work[0].fields.responsible,
        ResponsibleParty::Unknown
    );
    assert_eq!(
        context.dependencies.as_ref().unwrap().blockers,
        BlockerKnowledge::Waiting
    );
    assert_eq!(lab.detail(task).await.task.revision, 2);
    lab.finish().await;
}

#[tokio::test]
async fn other_conversations_are_not_loaded_and_workers_keep_only_their_assignment() {
    let lab = Lab::new().await;
    let task = lab.task("local").await;
    let other = lab.case.conversation("Another-scope").await;
    let grant = lab.case.grant(&other).await;
    lab.case.running_turn(&other, "other-run").await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    lab.store()
        .ledger_agent_command(
            &grant,
            &other,
            &env(
                "foreign-task",
                LedgerCommand::TaskCreate(create("foreign-private-text")),
            ),
        )
        .await
        .unwrap();
    let context = observe(&lab, Role::Deep, false).await;
    assert_eq!(context.snapshot.as_ref().unwrap().tasks[0].id, task);
    assert!(!serde_json::to_string(&context)
        .unwrap()
        .contains("foreign-private-text"));
    for role in [Role::Fast, Role::Deep] {
        let context = observe(&lab, role, true).await;
        assert!(context.read_only);
        assert!(context.snapshot.is_none());
        assert!(current_work(&context).is_none());
    }
    let worker = observe(&lab, Role::Worker, false).await;
    assert_eq!(worker.state, WorkContextState::DelegatedScope);
    assert!(worker.snapshot.is_none());
    assert!(worker.current_task_ids.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn revoked_grant_cannot_leak_facts_through_the_orientation_wrapper() {
    let lab = Lab::new().await;
    lab.task("synthetic-private-work").await;
    lab.store()
        .revoke_agent_timer_grant(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let context = observe(&lab, Role::Deep, false).await;
    assert_eq!(context.state, WorkContextState::Unavailable);
    assert!(context.snapshot.is_none());
    assert!(current_work(&context).is_none());
    assert!(!serde_json::to_string(&context)
        .unwrap()
        .contains("synthetic-private-work"));
    lab.finish().await;
}

#[tokio::test]
async fn next_dispatch_observes_new_state_and_unenrollment_is_explicit() {
    let lab = Lab::new().await;
    let task = lab.task("initial").await;
    let first = observe(&lab, Role::Deep, false).await;
    lab.agent(
        "updated",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: Some(1),
            checkpoint: "A newer synthetic result".into(),
            next_step: None,
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "turn-1").await;
    lab.message(
        "resume",
        "Continue the assigned work",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    let dispatched = lab.case.dispatch_next(&lab.c, "resumed-context").await;
    let next = dispatched.work_context();
    assert_eq!(first.snapshot.as_ref().unwrap().tasks[0].revision, 1);
    assert_eq!(next.snapshot.as_ref().unwrap().tasks[0].revision, 2);
    assert!(next.sampled_ms >= first.sampled_ms);
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    let disabled = observe(&lab, Role::Deep, false).await;
    assert_eq!(disabled.state, WorkContextState::NotEnrolled);
    assert!(disabled.snapshot.is_none());
    lab.finish().await;
}

#[tokio::test]
async fn unavailable_storage_is_not_reported_as_an_empty_snapshot() {
    let mut c = sqlx::SqliteConnection::connect("sqlite::memory:")
        .await
        .unwrap();
    let id = Uuid::new_v4();
    let value = capture(
        &mut c,
        &OwnerId(id),
        &ConversationId(id),
        id,
        id,
        Role::Deep,
        false,
    )
    .await;
    assert_eq!(value.state, WorkContextState::Unavailable);
    assert!(value.snapshot.is_none());
}
