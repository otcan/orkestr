use super::*;

fn attach(subject: WorkSubject, expected_revision: i64, evidence: EvidenceInput) -> LedgerCommand {
    LedgerCommand::WorkEvidenceRecord(WorkEvidenceRecord {
        subject,
        expected_revision,
        evidence,
    })
}

fn mark(
    subject: WorkSubject,
    expected_revision: i64,
    progress_kind: ProgressKind,
    evidence: EvidenceInput,
) -> LedgerCommand {
    LedgerCommand::WorkProgressRecord(WorkProgressRecord {
        subject,
        expected_revision,
        progress_kind,
        evidence,
        summary: "The synthetic result is ready".into(),
    })
}

fn verified(mut evidence: EvidenceInput, sequence: i64) -> EvidenceInput {
    evidence.verification = Verification::Verified {
        receipt: EvidenceReceipt::LedgerEvent { sequence },
    };
    evidence
}

#[tokio::test]
async fn evidence_dedupes_before_the_per_subject_capacity_check() {
    let lab = Lab::new().await;
    let created = lab
        .agent("create-notes", LedgerCommand::TaskCreate(create("notes")))
        .await
        .unwrap();
    let subject = task_subject(created.task.unwrap().id);
    let other = task_subject(lab.task("other").await);
    let another_event = lab
        .agent("create-third", LedgerCommand::TaskCreate(create("third")))
        .await
        .unwrap()
        .event_sequence;
    sqlx::query(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<497)
         INSERT INTO ledger_evidence_refs(id,owner_id,conversation_id,task_id,kind,source_id,
             source_ms,reason,recorded_by,recorded_ms,command_id)
         SELECT printf('10000000-0000-4000-8000-%012d',i),?1,?2,?3,'pull_request',
             'https://example.invalid/fixture/pull/'||i,1,'Fixture','agent',1,'fixture' FROM n",
    )
    .bind(lab.case.owner().to_string())
    .bind(lab.c.to_string())
    .bind(subject.id().to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();

    let source = evidence(
        WorkEvidenceKind::PullRequest,
        "https://example.invalid/pull/42",
    );
    let first = lab
        .owner("initial", attach(subject, 1, source.clone()))
        .await
        .unwrap();
    assert!(first.applied);
    let first_verified = verified(source.clone(), created.event_sequence);
    let second = lab
        .owner("verify", attach(subject, 2, first_verified.clone()))
        .await
        .unwrap();
    assert!(second.applied);
    assert_ne!(
        second.work.as_ref().unwrap().evidence_id,
        first.work.as_ref().unwrap().evidence_id
    );
    assert!(
        lab.owner(
            "other-proof",
            attach(subject, 3, verified(source.clone(), another_event))
        )
        .await
        .unwrap()
        .applied
    );
    let before = inspect(&lab, subject).await;
    assert_eq!((before.revision, before.evidence_total), (4, 500));

    let mut repeated = source.clone();
    repeated.reason = "New description for the same source".into();
    repeated.source_ms += 1;
    for (key, entry, original) in [
        ("duplicate-report", repeated, first),
        ("duplicate-proof", first_verified, second),
    ] {
        let duplicate = lab.owner(key, attach(subject, 4, entry)).await.unwrap();
        let work = duplicate.work.unwrap();
        assert!(!duplicate.applied);
        assert_eq!(work.revision, 4);
        assert_eq!(work.evidence_id, original.work.unwrap().evidence_id);
    }

    let extra = evidence(
        WorkEvidenceKind::PullRequest,
        "https://example.invalid/pull/43",
    );
    let limit = Err(ResourceError::Conflict("ledger_evidence_limit"));
    assert_eq!(
        lab.owner("too-many", attach(subject, 4, extra.clone()))
            .await,
        limit
    );
    assert_eq!(
        lab.owner(
            "progress-at-cap",
            mark(subject, 4, ProgressKind::Deliverable, extra)
        )
        .await,
        limit
    );
    assert!(
        lab.owner("other-subject", attach(other, 1, source))
            .await
            .unwrap()
            .applied
    );
    let after = inspect(&lab, subject).await;
    assert_eq!((after.revision, after.evidence_total), (4, 500));
    lab.finish().await;
}

#[tokio::test]
async fn owner_evidence_sources_are_in_the_subject_conversation() {
    let lab = Lab::new().await;
    let subject = task_subject(lab.task("notes").await);
    let other = lab.case.conversation("Other-owner-conversation").await;
    let grant = lab.case.grant(&other).await;
    lab.case.running_turn(&other, "other-turn").await;
    let (run, message) = lab.case.running_run(&other).await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    let agent = async |id: &str, command| {
        lab.store()
            .ledger_agent_command(&grant, &other, &env(id, command))
            .await
    };
    let task = agent("other-create", LedgerCommand::TaskCreate(create("other")))
        .await
        .unwrap()
        .task
        .unwrap()
        .id;
    let request = agent(
        "other-ask",
        LedgerCommand::RequestOpen(ask("question", Some(task))),
    )
    .await
    .unwrap()
    .request
    .unwrap()
    .id;
    agent("other-blocker", record(task, "missing-file", None))
        .await
        .unwrap();
    let dependency = lab.detail(task).await.dependencies[0].id;
    let completed = agent(
        "other-complete",
        LedgerCommand::TaskCreate(create("completed")),
    )
    .await
    .unwrap()
    .task
    .unwrap()
    .id;
    agent("complete", complete(completed)).await.unwrap();
    for (kind, id) in [
        (WorkEvidenceKind::Message, message.to_string()),
        (WorkEvidenceKind::Run, run.to_string()),
        (WorkEvidenceKind::Task, completed.to_string()),
        (WorkEvidenceKind::Request, request.to_string()),
        (WorkEvidenceKind::Dependency, dependency.to_string()),
    ] {
        assert_eq!(
            lab.owner(kind.as_str(), attach(subject, 1, evidence(kind, id)))
                .await,
            Err(ResourceError::NotFound)
        );
    }
    assert_eq!(
        lab.owner(
            "foreign-deliverable",
            mark(
                subject,
                1,
                ProgressKind::Deliverable,
                evidence(WorkEvidenceKind::Task, completed)
            )
        )
        .await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(inspect(&lab, subject).await.evidence_total, 0);
    lab.finish().await;
}

async fn event_sequence(lab: &Lab, command_id: &str, event: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT sequence FROM ledger_events WHERE owner_id=? AND command_id=? AND event=?",
    )
    .bind(lab.case.owner().to_string())
    .bind(command_id)
    .bind(event)
    .fetch_one(&lab.store().pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn verified_request_resolution_requires_the_exact_satisfaction_event() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let subject = task_subject(task);
    let first = lab.open("first-ask", ask("first", Some(task))).await;
    let second = lab.open("second-ask", ask("second", Some(task))).await;
    lab.owner(
        "answer-first",
        respond(first.id, first.revision, text("One")),
    )
    .await
    .unwrap();
    lab.owner(
        "answer-second",
        respond(second.id, second.revision, text("Two")),
    )
    .await
    .unwrap();
    let first_answer = event_sequence(&lab, "answer-first", "request.satisfied").await;
    let second_answer = event_sequence(&lab, "answer-second", "request.satisfied").await;
    let opened = event_sequence(&lab, "second-ask", "request.opened").await;
    let rev = inspect(&lab, subject).await.revision;
    let source = evidence(WorkEvidenceKind::Request, second.id);
    let invalid = Err(ResourceError::Conflict("ledger_progress_unsubstantiated"));
    assert_eq!(
        lab.owner(
            "wrong-request",
            attach(subject, rev, verified(source.clone(), first_answer))
        )
        .await,
        invalid
    );
    assert_eq!(
        lab.owner(
            "wrong-event",
            mark(
                subject,
                rev,
                ProgressKind::BlockerResolution,
                verified(source.clone(), opened)
            )
        )
        .await,
        invalid
    );

    let source_receipt = evidence(WorkEvidenceKind::Receipt, second_answer);
    assert_eq!(
        lab.owner(
            "wrong-proof-for-receipt",
            mark(
                subject,
                rev,
                ProgressKind::BlockerResolution,
                verified(source_receipt.clone(), first_answer)
            )
        )
        .await,
        invalid
    );

    assert!(
        lab.owner(
            "exact-request",
            attach(subject, rev, verified(source.clone(), second_answer))
        )
        .await
        .unwrap()
        .applied
    );
    assert!(
        lab.owner(
            "exact-request-progress",
            mark(
                subject,
                rev + 1,
                ProgressKind::BlockerResolution,
                verified(source, second_answer)
            )
        )
        .await
        .unwrap()
        .applied
    );
    assert!(
        lab.owner(
            "exact-request-receipt",
            mark(
                subject,
                rev + 2,
                ProgressKind::BlockerResolution,
                verified(source_receipt, second_answer)
            )
        )
        .await
        .unwrap()
        .applied
    );
    lab.finish().await;
}

#[tokio::test]
async fn verified_dependency_resolution_distinguishes_blockers_on_the_same_task() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let subject = task_subject(task);
    for key in ["first", "second"] {
        lab.agent(&format!("record-{key}"), record(task, key, None))
            .await
            .unwrap();
        lab.agent(&format!("satisfy-{key}"), satisfy(task, key))
            .await
            .unwrap();
    }
    let dependency = lab
        .detail(task)
        .await
        .dependencies
        .into_iter()
        .find(|dependency| dependency.dependency_key == "second")
        .unwrap()
        .id;
    let first = event_sequence(&lab, "satisfy-first", "dependency.satisfied").await;
    let second = event_sequence(&lab, "satisfy-second", "dependency.satisfied").await;
    let rev = inspect(&lab, subject).await.revision;
    let source = evidence(WorkEvidenceKind::Dependency, dependency);
    let invalid = Err(ResourceError::Conflict("ledger_progress_unsubstantiated"));
    // Both events already identify the same task. Give the candidate the
    // first event's timestamp too, so the digest has to distinguish them.
    let set_satisfied_time = async |sequence: i64| {
        sqlx::query(
            "UPDATE ledger_dependencies
             SET satisfied_ms=(SELECT occurred_ms FROM ledger_events WHERE sequence=?)
             WHERE id=?",
        )
        .bind(sequence)
        .bind(dependency.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    };
    set_satisfied_time(first).await;
    assert_eq!(
        lab.owner(
            "wrong-dependency",
            mark(
                subject,
                rev,
                ProgressKind::BlockerResolution,
                verified(source.clone(), first)
            )
        )
        .await,
        invalid
    );
    assert_eq!(
        lab.owner(
            "wrong-dependency-evidence",
            attach(subject, rev, verified(source.clone(), first))
        )
        .await,
        invalid
    );
    set_satisfied_time(second).await;
    assert!(
        lab.owner(
            "exact-dependency",
            mark(
                subject,
                rev,
                ProgressKind::BlockerResolution,
                verified(source, second)
            )
        )
        .await
        .unwrap()
        .applied
    );
    lab.finish().await;
}
