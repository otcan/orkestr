use super::*;

async fn accepted() -> (Fixture, Uuid, TaskRef) {
    let f = Fixture::new().await;
    let ask = f.propose().await.ask.ask_id;
    let receiver = f.receive().await;
    f.case
        .store()
        .respond_thread_handoff(&f.target_grant, &f.target, ask, &f.accept(&receiver))
        .await
        .unwrap();
    (f, ask, receiver)
}

async fn complete_receiver(f: &Fixture, task: &TaskRef) {
    f.case
        .store()
        .ledger_agent_command(
            &f.target_ledger,
            &f.target,
            &envelope(
                "receiver-delivered",
                LedgerCommand::TaskComplete(TaskComplete {
                    task_id: task.id,
                    expected_revision: Some(task.revision),
                    summary: "The scoped synthetic result is ready".into(),
                    evidence: vec![Evidence {
                        kind: EvidenceKind::Test,
                        reference: "synthetic://handoff-visibility-result".into(),
                        sha256: None,
                        validation: "The result satisfies the synthetic acceptance criteria".into(),
                    }],
                }),
            ),
        )
        .await
        .unwrap();
}

async fn source_orientation(f: &Fixture, already_stopped: bool) -> AgentWorkContext {
    if !already_stopped {
        f.case.finish_turn(&f.source, "source-before-refresh").await;
    }
    f.case
        .message(
            &f.source,
            "handoff-context-refresh",
            "Continue the source task with its current context",
            Some(orkestr_v2_contracts::InputAuthor::Owner),
            true,
        )
        .await;
    let dispatch = f.case.dispatch_next(&f.source, "handoff-context").await;
    dispatch.work_context().clone()
}

fn handoff_dependency(context: &AgentWorkContext, ask: Uuid) -> &WorkDependency {
    assert_eq!(context.state, WorkContextState::Available);
    context
        .dependencies
        .as_ref()
        .unwrap()
        .rows
        .iter()
        .find(|row| {
            matches!(&row.source, WorkDependencySource::ThreadHandoff { id, .. } if *id == ask)
        })
        .unwrap()
}

#[tokio::test]
async fn an_answered_handoff_still_shows_later_completion_with_current_authority() {
    let (f, ask, receiver) = accepted().await;
    f.case
        .finish_turn_with_parts(&f.target, "acceptance-answer", &["The task is accepted."])
        .await;
    let answered = f
        .case
        .store()
        .thread_ask_status(&f.source_grant, &f.source, ask)
        .await
        .unwrap();
    assert_eq!(answered.state, ThreadAskState::Answered);
    assert_eq!(
        answered.handoff.unwrap().receiver_task_lifecycle,
        Some(TaskLifecycle::Active)
    );
    f.case.running_turn(&f.target, "later-receiver-work").await;
    complete_receiver(&f, &receiver).await;
    let view = f
        .case
        .store()
        .thread_handoff(&f.source_grant, &f.source, ask)
        .await
        .unwrap();
    assert_eq!(view.state, ThreadHandoffState::Accepted);
    assert_eq!(view.receiver_task_lifecycle, Some(TaskLifecycle::Completed));
    assert_eq!(view.receiver_task_control, Some(TaskControl::Enabled));
    assert_eq!(f.dependencies().await.rows[0].state, "fulfilled");
    let context = source_orientation(&f, false).await;
    assert_eq!(handoff_dependency(&context, ask).state, "fulfilled");
    f.case.finish().await;
}

#[tokio::test]
async fn authority_changes_hide_fresh_receiver_state_but_keep_acceptance_and_owner_access() {
    for cut in [
        "revoked",
        "generation",
        "restricted",
        "source_stop",
        "target_stop",
    ] {
        let (f, ask, receiver) = accepted().await;
        let completion_after_cut = matches!(cut, "revoked" | "generation");
        if !completion_after_cut {
            complete_receiver(&f, &receiver).await;
        }
        let mut source_grant = f.source_grant.clone();
        let expected_reason = match cut {
            "revoked" => {
                f.case
                    .store()
                    .revoke_thread_ask_grant(f.case.token(), f.case.owner(), &f.source)
                    .await
                    .unwrap();
                assert_eq!(
                    f.case
                        .store()
                        .thread_ask_status(&source_grant, &f.source, ask)
                        .await,
                    Err(ResourceError::Unauthorized)
                );
                "thread_handoff_grant_changed"
            }
            "generation" => {
                source_grant = f
                    .case
                    .store()
                    .issue_thread_ask_grant(
                        f.case.token(),
                        f.case.owner(),
                        &f.source,
                        &ThreadAskGrantRequest {
                            targets: Some(vec![f.target.clone()]),
                        },
                    )
                    .await
                    .unwrap()
                    .grant;
                "thread_handoff_grant_changed"
            }
            "restricted" => {
                f.case
                    .store()
                    .update_restricted_thread(
                        f.case.token(),
                        f.case.owner(),
                        &f.target,
                        &orkestr_v2_contracts::RestrictedThreadUpdate {
                            expected_revision: 0,
                            enabled: true,
                            policy: serde_json::from_value(serde_json::json!({
                                "workspace": "/srv/synthetic-work", "endpoint": "stub"
                            }))
                            .unwrap(),
                        },
                    )
                    .await
                    .unwrap();
                "thread_handoff_conversation_unavailable"
            }
            "source_stop" => {
                f.case.owner_stop(&f.source).await;
                "thread_handoff_owner_stop"
            }
            _ => {
                f.case.owner_stop(&f.target).await;
                "thread_handoff_owner_stop"
            }
        };
        if completion_after_cut {
            complete_receiver(&f, &receiver).await;
        }
        let view = if cut == "revoked" {
            f.case
                .store()
                .thread_handoff(&f.target_grant, &f.target, ask)
                .await
                .unwrap()
        } else {
            f.case
                .store()
                .thread_ask_status(&source_grant, &f.source, ask)
                .await
                .unwrap()
                .handoff
                .unwrap()
        };
        assert_eq!(view.state, ThreadHandoffState::Accepted, "{cut}");
        assert_eq!(view.responsible_conversation_id, f.target, "{cut}");
        assert_eq!(view.receiver_task_id, Some(receiver.id), "{cut}");
        assert_eq!(
            view.receiver_task_revision,
            Some(receiver.revision),
            "{cut}"
        );
        assert!(view.decision_run_id.is_some(), "{cut}");
        assert_eq!(view.receiver_task_lifecycle, None, "{cut}");
        assert_eq!(view.receiver_task_control, None, "{cut}");
        assert_eq!(view.reason.as_deref(), Some(expected_reason), "{cut}");
        assert_eq!(
            f.dependencies().await.rows[0].state,
            "fulfilled",
            "owner-authenticated source work detail retains owner access: {cut}"
        );
        if cut == "generation" {
            let retry = f
                .case
                .store()
                .create_thread_ask(&source_grant, &f.source, &f.request(), true)
                .await
                .unwrap();
            assert!(!retry.created);
            assert_eq!(retry.ask.handoff.unwrap().receiver_task_lifecycle, None);
            let scoped = f
                .case
                .store()
                .thread_handoff(&source_grant, &f.source, ask)
                .await
                .unwrap();
            assert_eq!(scoped.receiver_task_lifecycle, None);
        }
        let context = source_orientation(&f, cut == "source_stop").await;
        let dependency = handoff_dependency(&context, ask);
        assert_eq!(dependency.state, "accepted", "{cut}");
        assert_eq!(dependency.reason.as_deref(), Some(expected_reason), "{cut}");
        assert_eq!(
            dependency.actor,
            ResponsibleParty::Thread {
                conversation_id: f.target.clone()
            },
            "{cut}"
        );
        f.case.finish().await;
    }
}
