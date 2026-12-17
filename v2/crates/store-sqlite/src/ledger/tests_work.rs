use super::{tests_fixture::*, *};
use orkestr_v2_contracts::task_center::{TaskListQuery, ThreadListQuery};
use serde_json::json;

mod canonical_links;
mod dependencies;
mod evidence_review;
mod fields_review;

fn command(value: serde_json::Value) -> LedgerCommand {
    serde_json::from_value(value).unwrap()
}

fn task_subject(id: LedgerTaskId) -> WorkSubject {
    WorkSubject::Task { id }
}

async fn inspect(lab: &Lab, subject: WorkSubject) -> WorkDetail {
    lab.store()
        .task_center_work(lab.case.browser(), lab.case.owner(), subject)
        .await
        .unwrap()
}

fn fields(subject: WorkSubject, rev: i64, changes: serde_json::Value) -> LedgerCommand {
    let mut value = json!({"kind":"work.fields.update","subject":subject,"expected_revision":rev});
    value
        .as_object_mut()
        .unwrap()
        .extend(changes.as_object().unwrap().clone());
    command(value)
}

fn evidence(kind: WorkEvidenceKind, source_id: impl ToString) -> EvidenceInput {
    EvidenceInput {
        kind,
        source_id: source_id.to_string(),
        source_ms: lab_now(),
        reason: "Source for the synthetic report".into(),
        verification: Verification::Reported,
    }
}

async fn goal(lab: &Lab) -> LedgerGoalId {
    let id = LedgerGoalId(Uuid::new_v4());
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    lab.agent(
        "new-goal",
        command(json!({
            "kind":"goal.update","goal_id":id,"title":"Publish research notes","status":"active"
        })),
    )
    .await
    .unwrap();
    id
}

#[tokio::test]
async fn metadata_is_optional_and_versioned_and_never_admits_work() {
    let lab = Lab::new().await;
    let goal_id = goal(&lab).await;
    let id = lab.task("notes").await;
    let subject = task_subject(id);
    let before = lab.detail(id).await;
    assert_eq!(inspect(&lab, subject).await.fields, WorkFields::default());

    let request = fields(
        subject,
        1,
        json!({
            "responsible":{"kind":"external","label":"Test reviewer"},
            "goal":{"kind":"linked","goal_id":goal_id},
            "next_check":{"kind":"date","date":"2028-02-29","timezone":"Europe/Berlin","note":"Inspect the draft"},
            "wait":{"kind":"no_blocker"}
        }),
    );
    let first = lab.agent("annotate", request.clone()).await.unwrap();
    let replay = lab.agent("annotate", request.clone()).await.unwrap();
    assert_eq!(first.work, replay.work);
    assert!(replay.duplicate);
    assert_eq!(
        lab.agent("stale", request).await,
        Err(ResourceError::Conflict("ledger_revision_conflict"))
    );
    let n = inspect(&lab, subject).await;
    assert_eq!(n.revision, 2);
    assert_eq!(n.fields.goal, GoalLink::Linked { goal_id });
    assert_eq!(n.dependencies.blockers, BlockerKnowledge::NoBlocker);
    let tasks = lab
        .store()
        .task_center_tasks(
            lab.case.browser(),
            lab.case.owner(),
            &TaskListQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(tasks.rows[0].work_fields, n.fields);
    let after = lab.detail(id).await;
    assert_eq!(before.task.updated_ms, after.task.updated_ms);
    assert_eq!(before.task.display, after.task.display);
    assert_eq!(before.task.next_check_ms, after.task.next_check_ms);
    for table in ["ledger_continuations", "ledger_system_continuations"] {
        assert_eq!(lab.count(&format!("SELECT count(*) FROM {table}")).await, 0);
    }
    let clear = fields(
        subject,
        2,
        json!({
            "goal":{"kind":"unknown"}, "next_check":{"kind":"no_check_needed"}
        }),
    );
    lab.owner("clear", clear).await.unwrap();
    let n = inspect(&lab, subject).await;
    assert_eq!(n.fields.goal, GoalLink::Unknown);
    assert_eq!(n.fields.next_check, AdvisoryCheck::NoCheckNeeded);
    lab.finish().await;
}

#[tokio::test]
async fn standing_goal_and_advisory_date_are_visible_with_zero_tasks() {
    let lab = Lab::new().await;
    let id = goal(&lab).await;
    let subject = WorkSubject::Goal { id };
    lab.agent("fields", fields(subject, 1, json!({
        "responsible":{"kind":"agent","conversation_id":lab.c},
        "next_check":{"kind":"date","date":"2027-01-02","timezone":"UTC"},
        "wait":{"kind":"conditions","conditions":[{
            "condition":"Review is ready","actor":{"kind":"owner"},"reason":"Approval is required"
        }]}
    }))).await.unwrap();
    let checkpoint = lab
        .agent(
            "goal-checkpoint",
            command(json!({
                "kind":"goal.update","goal_id":id,"progress":"Draft independently reviewed"
            })),
        )
        .await
        .unwrap();
    let mut proof = evidence(WorkEvidenceKind::Run, lab.run);
    proof.verification = Verification::Verified {
        receipt: EvidenceReceipt::GoalEvent {
            sequence: checkpoint.goal_event_sequence.unwrap(),
        },
    };
    lab.owner(
        "verify-goal",
        LedgerCommand::WorkProgressRecord(WorkProgressRecord {
            subject,
            expected_revision: 3,
            progress_kind: ProgressKind::Checkpoint,
            summary: "Draft independently reviewed".into(),
            evidence: proof,
        }),
    )
    .await
    .unwrap();
    let page = lab
        .store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap();
    let row = page
        .rows
        .iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert_eq!(row.counters.total, 0);
    assert!(row.enrolled);
    assert_eq!(row.goals[0].id, id);
    assert_eq!(
        row.goals[0].work_fields,
        inspect(&lab, subject).await.fields
    );
    assert!(matches!(row.next_check, AdvisoryCheck::Date { .. }));
    assert_eq!(row.dependencies.total, 1);
    assert_eq!(
        row.dependencies.rows[0].reason.as_deref(),
        Some("Approval is required")
    );
    assert_eq!(row.dependencies.blockers, BlockerKnowledge::Waiting);
    let verified = row.last_verified_progress.as_ref().unwrap();
    assert_eq!(verified.subject, subject);
    assert_eq!(row.goals[0].last_verified_progress.as_ref(), Some(verified));
    lab.finish().await;
}

#[tokio::test]
async fn evidence_scope_and_verification_are_enforced() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let subject = task_subject(task);
    let other = lab.case.conversation("Unrelated-test-conversation").await;
    let other_message = lab
        .case
        .message(&other, "other", "Synthetic", None, true)
        .await;
    let attach = |evidence| {
        LedgerCommand::WorkEvidenceRecord(WorkEvidenceRecord {
            subject,
            expected_revision: 1,
            evidence,
        })
    };
    let missing = Uuid::new_v4();
    assert_eq!(
        lab.owner(
            "foreign",
            attach(evidence(WorkEvidenceKind::Message, missing))
        )
        .await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(
        lab.agent(
            "outside-grant",
            attach(evidence(WorkEvidenceKind::Message, other_message))
        )
        .await,
        Err(ResourceError::NotFound)
    );
    let other_owner = OwnerId(Uuid::new_v4());
    assert_eq!(
        lab.store()
            .task_center_work(lab.case.browser(), &other_owner, subject)
            .await,
        Err(ResourceError::Unauthorized)
    );
    let mut proof = evidence(WorkEvidenceKind::Run, lab.run);
    proof.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent { sequence: 1 },
    };
    assert_eq!(
        lab.agent("verify", attach(proof.clone())).await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        lab.whatsapp("web-quote", attach(proof.clone()), lab.input)
            .await,
        Err(ResourceError::Unauthorized)
    );
    proof.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent { sequence: i64::MAX },
    };
    assert_eq!(
        lab.owner("forged-receipt", attach(proof)).await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(inspect(&lab, subject).await.evidence_total, 0);
    lab.finish().await;
}

#[tokio::test]
async fn only_material_progress_marks_advance_the_verified_pointer() {
    let lab = Lab::new().await;
    let task_id = lab.task("notes").await;
    let subject = task_subject(task_id);
    let cp = |checkpoint: &str| {
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id,
            expected_revision: None,
            checkpoint: checkpoint.into(),
            next_step: None,
        })
    };
    let first = lab
        .agent("checkpoint", cp("Draft has three sections"))
        .await
        .unwrap();
    let mark = |rev, evidence| {
        LedgerCommand::WorkProgressRecord(WorkProgressRecord {
            subject,
            expected_revision: rev,
            progress_kind: ProgressKind::Checkpoint,
            summary: "Draft has three sections".into(),
            evidence,
        })
    };
    let proof = evidence(WorkEvidenceKind::Run, lab.run);
    lab.agent("reported", mark(2, proof.clone())).await.unwrap();
    let state = inspect(&lab, subject).await;
    assert_eq!(
        state.last_reported_progress.unwrap().evidence.recorded_by,
        LedgerActor::Agent
    );
    assert!(state.last_verified_progress.is_none());
    let mut verified = proof;
    verified.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent {
            sequence: first.event_sequence,
        },
    };
    lab.owner("owner-verified", mark(3, verified.clone()))
        .await
        .unwrap();
    let before = inspect(&lab, subject).await.last_verified_progress.unwrap();

    lab.owner(
        "admin",
        fields(subject, 4, json!({"responsible":{"kind":"owner"}})),
    )
    .await
    .unwrap();
    let repeated = lab
        .agent("repeat-checkpoint", cp("Draft has three sections"))
        .await
        .unwrap();
    verified.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent {
            sequence: repeated.event_sequence,
        },
    };
    let again = lab
        .owner("repeat-mark", mark(6, verified.clone()))
        .await
        .unwrap();
    assert!(!again.applied);
    assert_eq!(
        inspect(&lab, subject).await.last_verified_progress,
        Some(before)
    );

    let changed = lab
        .agent("changed-checkpoint", cp("Updated final table"))
        .await
        .unwrap();
    verified.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent {
            sequence: changed.event_sequence,
        },
    };
    assert!(
        lab.owner("new-mark", mark(7, verified))
            .await
            .unwrap()
            .applied
    );
    let state = inspect(&lab, subject).await;
    assert_eq!(state.evidence_total, 3);
    assert_eq!(
        state.last_verified_progress.unwrap().evidence.recorded_by,
        LedgerActor::Owner
    );
    let page = lab
        .store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap();
    let thread = page
        .rows
        .iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert!(thread.last_verified_progress.is_some());
    lab.finish().await;
}

#[tokio::test]
async fn a_deliverable_needs_material_completion_and_a_blocker_must_be_satisfied() {
    let lab = Lab::new().await;
    let create = lab
        .agent("create-result", LedgerCommand::TaskCreate(create("result")))
        .await
        .unwrap();
    let task = create.task.as_ref().unwrap().id;
    let waiting = lab.task("waiting").await;
    let mut proof = evidence(
        WorkEvidenceKind::PullRequest,
        "https://example.invalid/projects/demo/pull/42",
    );
    proof.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent {
            sequence: create.event_sequence,
        },
    };
    let deliverable = |expected_revision, evidence| {
        LedgerCommand::WorkProgressRecord(WorkProgressRecord {
            subject: task_subject(task),
            expected_revision,
            progress_kind: ProgressKind::Deliverable,
            summary: "Published test report".into(),
            evidence,
        })
    };
    let invalid = ResourceError::Conflict("ledger_progress_unsubstantiated");
    assert_eq!(
        lab.owner("premature", deliverable(1, proof.clone())).await,
        Err(invalid)
    );

    let completed = lab.agent("complete-result", complete(task)).await.unwrap();
    proof.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent {
            sequence: completed.event_sequence,
        },
    };
    assert!(
        lab.owner("verified-result", deliverable(2, proof))
            .await
            .unwrap()
            .applied
    );
    lab.agent("record-wait", record(waiting, "missing-file", None))
        .await
        .unwrap();
    let dependency = lab.detail(waiting).await.dependencies[0].id;
    let resolved = |expected_revision, evidence| {
        LedgerCommand::WorkProgressRecord(WorkProgressRecord {
            subject: task_subject(waiting),
            expected_revision,
            progress_kind: ProgressKind::BlockerResolution,
            summary: "Required test file arrived".into(),
            evidence,
        })
    };
    let proof = evidence(WorkEvidenceKind::Dependency, dependency);
    assert_eq!(
        lab.agent(
            "still-waiting",
            resolved(lab.detail(waiting).await.task.revision, proof.clone())
        )
        .await,
        Err(invalid)
    );
    lab.agent("satisfy-fact", satisfy(waiting, "missing-file"))
        .await
        .unwrap();
    assert!(
        lab.agent(
            "resolved",
            resolved(lab.detail(waiting).await.task.revision, proof)
        )
        .await
        .unwrap()
        .applied
    );

    let checked = lab
        .agent(
            "routine-check",
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: waiting,
                expected_revision: None,
                checkpoint: "Checked the synthetic report".into(),
                next_step: None,
            }),
        )
        .await
        .unwrap();
    let mut proof = evidence(WorkEvidenceKind::Run, lab.run);
    proof.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent {
            sequence: checked.event_sequence,
        },
    };
    lab.owner(
        "verified-routine-check",
        LedgerCommand::WorkProgressRecord(WorkProgressRecord {
            subject: task_subject(waiting),
            expected_revision: lab.detail(waiting).await.task.revision,
            progress_kind: ProgressKind::Checkpoint,
            summary: "Checked the synthetic report".into(),
            evidence: proof,
        }),
    )
    .await
    .unwrap();
    // Both marks are outside Catch up's recent-work window but within Today.
    sqlx::query(
        "UPDATE ledger_progress_marks SET occurred_ms=occurred_ms-? WHERE conversation_id=?",
    )
    .bind(3 * 60 * 60 * 1000_i64)
    .bind(lab.c.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let page = lab
        .store()
        .task_center_threads(
            lab.case.browser(),
            lab.case.owner(),
            &ThreadListQuery::default(),
        )
        .await
        .unwrap();
    let row = page
        .rows
        .iter()
        .find(|row| row.conversation.id == lab.c)
        .unwrap();
    assert_eq!(
        row.last_verified_progress.as_ref().unwrap().progress_kind,
        ProgressKind::Checkpoint
    );
    let outcome = row.outcome_before_checkpoint.as_ref().unwrap();
    assert_eq!(outcome.progress_kind, ProgressKind::Deliverable);
    assert_eq!(outcome.summary, "Published test report");
    lab.finish().await;
}
