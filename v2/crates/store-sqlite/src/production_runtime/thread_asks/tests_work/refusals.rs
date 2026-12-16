use super::*;

#[tokio::test]
async fn handoff_scope_revision_and_evidence_refusals_do_not_send_work() {
    let f = Fixture::new().await;
    let before = f.counts().await;
    for changed in ["revision", "task", "evidence"] {
        let mut request = f.request();
        let handoff = request.handoff.as_mut().unwrap();
        let expected = match changed {
            "revision" => {
                handoff.expected_source_task_revision += 1;
                ResourceError::Conflict("thread_handoff_task_revision")
            }
            "task" => {
                handoff.source_task_id = LedgerTaskId(Uuid::new_v4());
                ResourceError::NotFound
            }
            _ => {
                handoff.evidence_ids.push(Uuid::new_v4());
                ResourceError::NotFound
            }
        };
        assert_eq!(
            f.case
                .store()
                .create_thread_ask(&f.source_grant, &f.source, &request, true)
                .await,
            Err(expected)
        );
        assert_eq!(f.counts().await, before);
    }
    let ask = f.propose().await;
    // The source cannot acknowledge on the receiver's behalf.
    assert_eq!(
        f.case
            .store()
            .respond_thread_handoff(
                &f.source_grant,
                &f.source,
                ask.ask.ask_id,
                &f.accept(&f.task)
            )
            .await,
        Err(ResourceError::NotFound)
    );
    let receiver = f.receive().await;
    // A task in the source thread is never a receiver-owned canonical assignment.
    assert_eq!(
        f.case
            .store()
            .respond_thread_handoff(
                &f.target_grant,
                &f.target,
                ask.ask.ask_id,
                &f.accept(&f.task)
            )
            .await,
        Err(ResourceError::NotFound)
    );
    let mut wrong_revision = f.accept(&receiver);
    wrong_revision.expected_revision += 1;
    assert_eq!(
        f.case
            .store()
            .respond_thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id, &wrong_revision)
            .await,
        Err(ResourceError::Conflict("thread_handoff_revision"))
    );
    let mut changed = f.request();
    changed.handoff.as_mut().unwrap().desired_result = "A different deliverable".into();
    assert_eq!(
        f.case
            .store()
            .create_thread_ask(&f.source_grant, &f.source, &changed, true)
            .await,
        Err(ResourceError::Conflict("thread_handoff_already_proposed"))
    );
    f.case.finish().await;
}

#[tokio::test]
async fn handoff_rechecks_revocation_owner_stops_and_task_changes_at_acceptance() {
    for cut in ["grant", "source_stop", "target_stop", "task"] {
        let f = Fixture::new().await;
        let ask = f.propose().await;
        let receiver = f.receive().await;
        let expected = match cut {
            "grant" => {
                f.case
                    .store()
                    .revoke_thread_ask_grant(f.case.token(), f.case.owner(), &f.source)
                    .await
                    .unwrap();
                "thread_handoff_grant_changed"
            }
            "source_stop" => {
                f.case.owner_stop(&f.source).await;
                "thread_handoff_owner_stop"
            }
            "target_stop" => {
                f.case.owner_stop(&f.target).await;
                "thread_handoff_owner_stop"
            }
            _ => {
                f.case
                    .store()
                    .ledger_agent_command(
                        &f.source_ledger,
                        &f.source,
                        &envelope(
                            "source-revised",
                            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                                task_id: f.task.id,
                                expected_revision: Some(f.task.revision),
                                checkpoint: "The scope changed".into(),
                                next_step: None,
                            }),
                        ),
                    )
                    .await
                    .unwrap();
                "thread_handoff_task_revision"
            }
        };
        let before = f.counts().await;
        assert_eq!(
            f.case
                .store()
                .respond_thread_handoff(
                    &f.target_grant,
                    &f.target,
                    ask.ask.ask_id,
                    &f.accept(&receiver)
                )
                .await,
            Err(ResourceError::Conflict(expected)),
            "{cut}"
        );
        let view = f
            .case
            .store()
            .thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id)
            .await
            .unwrap();
        assert_eq!(view.state, ThreadHandoffState::Unavailable, "{cut}");
        assert_eq!(view.responsible_conversation_id, f.source);
        assert_eq!(f.counts().await, before);
        f.case.finish().await;
    }
}

#[tokio::test]
async fn an_unrelated_target_turn_cannot_accept_a_handoff_it_has_not_received() {
    let f = Fixture::new().await;
    f.case
        .running_turn(&f.target, "unrelated-target-input")
        .await;
    let unrelated = create_task(&f.case, &f.target, &f.target_ledger, "unrelated-task").await;
    let ask = f.propose().await;
    assert_eq!(
        f.case
            .store()
            .respond_thread_handoff(
                &f.target_grant,
                &f.target,
                ask.ask.ask_id,
                &f.accept(&unrelated)
            )
            .await,
        Err(ResourceError::Conflict("thread_handoff_not_current_input"))
    );
    assert_eq!(
        f.case
            .store()
            .thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id)
            .await
            .unwrap()
            .state,
        ThreadHandoffState::Proposed
    );
    f.case.finish().await;
}
