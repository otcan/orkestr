use super::*;

async fn another_goal(lab: &Lab, key: &str) -> LedgerGoalId {
    let id = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        key,
        command(json!({
            "kind":"goal.update", "goal_id":id, "title":format!("Synthetic goal {key}"),
            "status":"active",
        })),
    )
    .await
    .unwrap();
    id
}

async fn assigned(lab: &Lab, task: LedgerTaskId) -> Option<LedgerGoalId> {
    task_links::goal_for_task(
        &mut lab.store().pool.acquire().await.unwrap(),
        &lab.case.owner().to_string(),
        &task.to_string(),
    )
    .await
    .unwrap()
}

async fn owner_assign(lab: &Lab, key: &str, task: LedgerTaskId, goal: Option<LedgerGoalId>) {
    lab.owner(
        key,
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            goal_id: goal,
            expected_revision: lab.detail(task).await.task.revision,
        }),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn work_goal_changes_share_task_revision_and_owner_link_fences() {
    let lab = Lab::new().await;
    let first = goal(&lab).await;
    let second = another_goal(&lab, "second-goal").await;
    let task = lab.task("assigned").await;
    let subject = task_subject(task);
    let original = lab.detail(task).await.task;
    let linked = lab
        .owner(
            "owner-fields-link",
            fields(
                subject,
                original.revision,
                json!({
                    "goal":{"kind":"linked","goal_id":first},
                }),
            ),
        )
        .await
        .unwrap();
    let revision = linked.work.unwrap().revision;
    assert_eq!(revision, original.revision + 1);
    assert_eq!(assigned(&lab, task).await, Some(first));
    assert_eq!(lab.detail(task).await.task.updated_ms, original.updated_ms);

    let metadata = lab
        .agent(
            "agent-keeps-same-owner-link",
            fields(
                subject,
                revision,
                json!({
                    "goal":{"kind":"linked","goal_id":first},
                    "responsible":{"kind":"external","label":"Synthetic reviewer"},
                }),
            ),
        )
        .await
        .unwrap();
    let revision = metadata.work.unwrap().revision;
    assert_eq!(revision, original.revision + 2);
    let actor: String =
        sqlx::query_scalar("SELECT set_by FROM ledger_task_goal_links WHERE task_id=?")
            .bind(task.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(actor, "owner");
    assert_eq!(lab.detail(task).await.task.updated_ms, original.updated_ms);
    for (key, goal) in [
        ("agent-reassign", json!({"kind":"linked","goal_id":second})),
        ("agent-unlink", json!({"kind":"unknown"})),
    ] {
        assert_eq!(
            lab.agent(key, fields(subject, revision, json!({"goal":goal})))
                .await,
            Err(ResourceError::Unauthorized),
        );
    }
    assert_eq!(assigned(&lab, task).await, Some(first));
    assert_eq!(inspect(&lab, subject).await.revision, revision);
    let moved = lab
        .owner(
            "owner-reassign-fields",
            fields(
                subject,
                revision,
                json!({
                    "goal":{"kind":"linked","goal_id":second},
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(moved.work.unwrap().revision, revision + 1);
    assert_eq!(
        lab.owner(
            "stale-owner-link",
            fields(
                subject,
                revision,
                json!({
                    "goal":{"kind":"linked","goal_id":first},
                })
            )
        )
        .await,
        Err(ResourceError::Conflict("ledger_revision_conflict")),
    );
    assert_eq!(assigned(&lab, task).await, Some(second));
    owner_assign(&lab, "owner-unlink", task, None).await;
    let stored: String =
        sqlx::query_scalar("SELECT fields FROM ledger_work_fields WHERE task_id=?")
            .bind(task.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(
        serde_json::from_str::<WorkFields>(&stored).unwrap().goal,
        GoalLink::Linked { goal_id: second }
    );
    let current = inspect(&lab, subject).await;
    assert_eq!(current.fields.goal, GoalLink::Unknown);
    lab.agent(
        "metadata-after-unlink",
        fields(
            subject,
            current.revision,
            json!({
                "wait":{"kind":"no_blocker"},
            }),
        ),
    )
    .await
    .unwrap();
    assert_eq!(assigned(&lab, task).await, None);
    assert_eq!(inspect(&lab, subject).await.fields.goal, GoalLink::Unknown);
    lab.finish().await;
}

fn resolution(subject: WorkSubject, revision: i64, evidence: EvidenceInput) -> LedgerCommand {
    LedgerCommand::WorkProgressRecord(WorkProgressRecord {
        subject,
        expected_revision: revision,
        progress_kind: ProgressKind::BlockerResolution,
        evidence,
        summary: "The recorded request was answered.".into(),
    })
}

async fn satisfaction(lab: &Lab, command: &str) -> i64 {
    sqlx::query_scalar("SELECT sequence FROM ledger_events WHERE owner_id=? AND command_id=? AND event='request.satisfied'")
        .bind(lab.case.owner().to_string()).bind(command).fetch_one(&lab.store().pool).await.unwrap()
}

fn proof(request: LedgerRequestId, sequence: i64) -> EvidenceInput {
    EvidenceInput {
        verification: Verification::Verified {
            receipt: EvidenceReceipt::LedgerEvent { sequence },
        },
        ..evidence(WorkEvidenceKind::Request, request)
    }
}

async fn contains_request(lab: &Lab, goal: LedgerGoalId, request: LedgerRequestId) -> bool {
    inspect(lab, WorkSubject::Goal { id: goal })
        .await
        .dependencies
        .rows
        .iter()
        .any(|row| matches!(row.source, WorkDependencySource::Request { id, .. } if id == request))
}

#[tokio::test]
async fn goal_blockers_and_verified_resolution_follow_current_owner_membership() {
    let lab = Lab::new().await;
    let old = goal(&lab).await;
    let new = another_goal(&lab, "new-goal-choice").await;
    let task = lab.task("blocked").await;
    lab.agent(
        "legacy-link-report",
        command(json!({
            "kind":"goal.update", "goal_id":old, "linked_task_ids":[task],
        })),
    )
    .await
    .unwrap();
    lab.owner(
        "fields-link",
        fields(
            task_subject(task),
            lab.detail(task).await.task.revision,
            json!({
                "goal":{"kind":"linked","goal_id":old},
            }),
        ),
    )
    .await
    .unwrap();
    let request = lab
        .open("value-needed", ask("value-needed", Some(task)))
        .await;
    let other = lab
        .open("another-value", ask("another-value", Some(task)))
        .await;
    assert!(contains_request(&lab, old, request.id).await);
    assert!(!contains_request(&lab, new, request.id).await);
    owner_assign(&lab, "owner-moves-task", task, Some(new)).await;
    assert!(!contains_request(&lab, old, request.id).await);
    assert!(contains_request(&lab, new, request.id).await);
    assert_eq!(
        inspect(&lab, task_subject(task)).await.fields.goal,
        GoalLink::Linked { goal_id: new }
    );
    lab.owner(
        "answer-value",
        respond(request.id, request.revision, text("One")),
    )
    .await
    .unwrap();
    lab.owner(
        "answer-other",
        respond(other.id, other.revision, text("Two")),
    )
    .await
    .unwrap();
    let exact = proof(request.id, satisfaction(&lab, "answer-value").await);
    let wrong = proof(request.id, satisfaction(&lab, "answer-other").await);
    let old_subject = WorkSubject::Goal { id: old };
    let new_subject = WorkSubject::Goal { id: new };
    let invalid = Err(ResourceError::Conflict("ledger_progress_unsubstantiated"));
    assert_eq!(
        lab.owner(
            "old-goal-cannot-claim",
            resolution(
                old_subject,
                inspect(&lab, old_subject).await.revision,
                exact.clone()
            )
        )
        .await,
        invalid
    );
    assert_eq!(
        lab.owner(
            "wrong-receipt",
            resolution(
                new_subject,
                inspect(&lab, new_subject).await.revision,
                wrong
            )
        )
        .await,
        invalid
    );
    assert_eq!(
        lab.agent(
            "agent-cannot-verify",
            resolution(
                new_subject,
                inspect(&lab, new_subject).await.revision,
                exact.clone()
            )
        )
        .await,
        Err(ResourceError::Unauthorized)
    );
    assert!(
        lab.owner(
            "verify-current-goal",
            resolution(
                new_subject,
                inspect(&lab, new_subject).await.revision,
                exact.clone()
            )
        )
        .await
        .unwrap()
        .applied
    );
    let verified = inspect(&lab, new_subject)
        .await
        .last_verified_progress
        .unwrap();
    assert_eq!(verified.subject, new_subject);
    assert_eq!(verified.evidence.evidence, exact);
    owner_assign(&lab, "owner-removes-task", task, None).await;
    assert!(!contains_request(&lab, old, request.id).await);
    assert!(!contains_request(&lab, new, request.id).await);
    for (key, subject) in [("unlinked-old", old_subject), ("unlinked-new", new_subject)] {
        assert_eq!(
            lab.owner(
                key,
                resolution(
                    subject,
                    inspect(&lab, subject).await.revision,
                    exact.clone()
                )
            )
            .await,
            invalid
        );
    }
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_progress_marks")
            .await,
        1
    );
    assert!(inspect(&lab, old_subject)
        .await
        .last_verified_progress
        .is_none());
    assert_eq!(
        inspect(&lab, new_subject).await.last_verified_progress,
        Some(verified)
    );
    lab.finish().await;
}

#[tokio::test]
async fn direct_goal_proposal_resolution_keeps_its_explicit_goal_scope() {
    let lab = Lab::new().await;
    let id = goal(&lab).await;
    let unrelated = another_goal(&lab, "unrelated-goal").await;
    let request = lab
        .agent(
            "goal-proposal",
            LedgerCommand::GoalPropose(GoalPropose {
                goal_id: id,
                objective: "Verify two sample results.".into(),
                next_recommendation: "Review the two results.".into(),
            }),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    assert!(contains_request(&lab, id, request.id).await);
    lab.owner(
        "approve-proposal",
        respond(
            request.id,
            request.revision,
            ResponseValue::Choice {
                option: "approve".into(),
                note: None,
            },
        ),
    )
    .await
    .unwrap();
    let exact = proof(request.id, satisfaction(&lab, "approve-proposal").await);
    let wrong_goal = WorkSubject::Goal { id: unrelated };
    assert_eq!(
        lab.owner(
            "cannot-claim-other-goal",
            resolution(
                wrong_goal,
                inspect(&lab, wrong_goal).await.revision,
                exact.clone()
            )
        )
        .await,
        Err(ResourceError::Conflict("ledger_progress_unsubstantiated"))
    );
    let subject = WorkSubject::Goal { id };
    assert!(
        lab.owner(
            "verify-goal-proposal",
            resolution(subject, inspect(&lab, subject).await.revision, exact)
        )
        .await
        .unwrap()
        .applied
    );
    assert!(inspect(&lab, subject)
        .await
        .last_verified_progress
        .is_some());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_goal_links")
            .await,
        0
    );
    lab.finish().await;
}
