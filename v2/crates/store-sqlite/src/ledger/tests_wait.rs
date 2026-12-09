//! Waits and dependencies (ORK-896): one scheduled continuation per wait,
//! replacement, typed and acyclic dependencies, who satisfied what and why,
//! the per-run budget and the cascade of a closing task.
use super::tests_fixture::*;
use super::*;

const HOUR: i64 = 3_600_000;

#[tokio::test]
async fn a_wait_schedules_one_continuation_and_a_new_wait_replaces_it() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let until = lab_now() + HOUR;
    let first = lab.agent("wait-1", wait(task, until)).await.unwrap();
    assert!(first.applied);
    let scheduled = first.system_continuation.clone().unwrap();
    assert_eq!(
        (scheduled.state, scheduled.due_ms, scheduled.hop),
        (SystemContinuationState::Scheduled, until, 0)
    );
    // An identical wait in a later command is unchanged.
    let again = lab.agent("wait-2", wait(task, until)).await.unwrap();
    assert_eq!(
        (again.applied, again.note.as_deref()),
        (false, Some("unchanged"))
    );
    assert_eq!(again.system_continuation.unwrap().id, scheduled.id);
    let detail = lab.detail(task).await;
    assert_eq!(detail.task.next_check_ms, Some(until));
    assert_eq!(
        detail.task.next_check_timezone.as_deref(),
        Some("Europe/Berlin")
    );
    assert_eq!(detail.dependencies.len(), 1);
    assert_eq!(detail.dependencies[0].kind, DependencyKind::ScheduledTime);
    assert_eq!(detail.system_continuations.len(), 1);
    let k = &detail.system_continuations[0];
    assert_eq!(
        (k.cause, k.created_by, k.created_run_id),
        (SystemCause::WaitElapsed, LedgerActor::Agent, Some(lab.run))
    );
    assert!(detail
        .events
        .iter()
        .any(|e| e.event == "continuation.system_scheduled" && e.entity_id == scheduled.id.0));
    // A later time replaces the wait and its scheduled continuation.
    let later = lab.agent("wait-3", wait(task, until + HOUR)).await.unwrap();
    let replaced = later.system_continuation.unwrap();
    assert_ne!(replaced.id, scheduled.id);
    let detail = lab.detail(task).await;
    let states: Vec<_> = detail.dependencies.iter().map(|d| d.state).collect();
    assert_eq!(
        states,
        [DependencyState::Superseded, DependencyState::Waiting]
    );
    let closed: Vec<_> = detail
        .system_continuations
        .iter()
        .map(|k| (k.state, k.closed))
        .collect();
    assert_eq!(
        closed,
        [
            (
                SystemContinuationState::Superseded,
                Some(SystemClosed::Replaced)
            ),
            (SystemContinuationState::Scheduled, None)
        ]
    );
    assert_eq!(detail.task.next_check_ms, Some(until + HOUR));
    lab.finish().await;
}

#[tokio::test]
async fn waits_are_bounded_agent_commands_of_an_enrolled_conversation() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    for until in [lab_now() - 1, lab_now() + LEDGER_WAIT_MAX_MS + HOUR] {
        assert_eq!(
            lab.agent(&format!("w-{until}"), wait(task, until)).await,
            Err(ResourceError::Conflict("ledger_wait_out_of_range"))
        );
    }
    // The owner answers and controls; waits and dependencies are the agent's.
    for command in [
        wait(task, lab_now() + HOUR),
        record(task, "fact", None),
        satisfy(task, "fact"),
    ] {
        assert_eq!(
            lab.owner("owner-wait", command).await,
            Err(ResourceError::Invalid)
        );
    }
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    assert_eq!(
        lab.agent("w-unenrolled", wait(task, lab_now() + HOUR))
            .await,
        Err(ResourceError::Conflict("ledger_not_enrolled"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn dependencies_are_typed_keyed_and_acyclic() {
    let lab = Lab::new().await;
    let a = lab.task("draft").await;
    let b = lab.task("review").await;
    let c = lab.task("submit").await;
    assert!(
        lab.agent("d1", record(b, "draft", Some(a)))
            .await
            .unwrap()
            .applied
    );
    assert!(
        lab.agent("d2", record(c, "review", Some(b)))
            .await
            .unwrap()
            .applied
    );
    let repeat = lab.agent("d3", record(b, "draft", Some(a))).await.unwrap();
    assert_eq!(repeat.note.as_deref(), Some("unchanged"));
    assert_eq!(
        lab.agent("d4", record(b, "draft", Some(c))).await,
        Err(ResourceError::Conflict("ledger_dependency_key_conflict"))
    );
    // a -> b -> c already; c unblocking a would close a loop.
    assert_eq!(
        lab.agent("d5", record(a, "submitted", Some(c))).await,
        Err(ResourceError::Conflict("ledger_dependency_cycle"))
    );
    // A task of another conversation is not this agent's to name.
    let other = lab.case.conversation("Other").await;
    sqlx::query("UPDATE ledger_tasks SET conversation_id=? WHERE id=?")
        .bind(other.to_string())
        .bind(a.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        lab.agent("d6", record(c, "foreign", Some(a))).await,
        Err(ResourceError::NotFound)
    );
    lab.finish().await;
}

#[tokio::test]
async fn satisfying_the_last_dependency_records_who_and_schedules_once() {
    let lab = Lab::new().await;
    let draft = lab.task("draft").await;
    let task = lab.task("review").await;
    lab.agent("d1", record(task, "draft", Some(draft)))
        .await
        .unwrap();
    lab.agent("d2", record(task, "price", None)).await.unwrap();
    // A task outcome needs the upstream task completed.
    assert_eq!(
        lab.agent("s1", satisfy(task, "draft")).await,
        Err(ResourceError::Conflict("ledger_upstream_not_completed"))
    );
    lab.agent("c1", complete(draft)).await.unwrap();
    let first = lab.agent("s2", satisfy(task, "draft")).await.unwrap();
    assert_eq!(
        (first.applied, first.note.as_deref()),
        (true, Some("still_waiting"))
    );
    assert!(first.system_continuation.is_none());
    let last = lab.agent("s3", satisfy(task, "price")).await.unwrap();
    let scheduled = last.system_continuation.unwrap();
    assert_eq!(
        (scheduled.state, scheduled.hop),
        (SystemContinuationState::Scheduled, 0)
    );
    let again = lab.agent("s4", satisfy(task, "price")).await.unwrap();
    assert_eq!(
        (again.applied, again.note.as_deref()),
        (false, Some("already_satisfied"))
    );
    let detail = lab.detail(task).await;
    let draft_dep = detail
        .dependencies
        .iter()
        .find(|d| d.dependency_key == "draft")
        .unwrap();
    assert_eq!(draft_dep.state, DependencyState::Satisfied);
    assert_eq!(
        (
            draft_dep.satisfied_by,
            draft_dep.satisfied_run_id,
            draft_dep.satisfied_system_id
        ),
        (Some(LedgerActor::Agent), Some(lab.run), None)
    );
    assert!(draft_dep.satisfied_version.is_some());
    assert_eq!(draft_dep.evidence.len(), 1);
    assert_eq!(
        draft_dep.satisfied_reason.as_deref(),
        Some("draft was confirmed")
    );
    assert_eq!(detail.system_continuations.len(), 1);
    assert_eq!(
        detail.system_continuations[0].cause,
        SystemCause::DependencySatisfied
    );
    // A time is the system's to satisfy, never an agent's.
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    let key: String = sqlx::query_scalar("SELECT dependency_key FROM ledger_dependencies WHERE kind='scheduled_time' AND state='waiting'")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        lab.agent("s5", satisfy(task, &key)).await,
        Err(ResourceError::Conflict("ledger_dependency_is_wait"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn open_blockers_hold_and_one_run_causes_at_most_three() {
    let lab = Lab::new().await;
    let blocked = lab.task("blocked").await;
    lab.agent("d0", record(blocked, "fact", None))
        .await
        .unwrap();
    let r = lab.open("ask-1", ask("address", Some(blocked))).await;
    let held = lab.agent("s0", satisfy(blocked, "fact")).await.unwrap();
    assert_eq!(held.note.as_deref(), Some("still_waiting"));
    assert_eq!(held.remaining_blockers, vec![r.short_ref.clone()]);
    for n in 1..=3 {
        let task = lab.task(&format!("t{n}")).await;
        lab.agent(&format!("d{n}"), record(task, "fact", None))
            .await
            .unwrap();
        let done = lab
            .agent(&format!("s{n}"), satisfy(task, "fact"))
            .await
            .unwrap();
        assert!(done.system_continuation.is_some(), "{n}");
    }
    let fourth = lab.task("t4").await;
    lab.agent("d4", record(fourth, "fact", None)).await.unwrap();
    assert_eq!(
        lab.agent("s4", satisfy(fourth, "fact")).await,
        Err(ResourceError::Conflict("ledger_run_budget_spent"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn closing_a_task_cancels_its_waits_and_scheduled_continuation() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.agent("w1", wait(task, lab_now() + HOUR)).await.unwrap();
    lab.agent("d1", record(task, "fact", None)).await.unwrap();
    lab.owner("x1", control(task, TaskControlOp::Cancel, None))
        .await
        .unwrap();
    let detail = lab.detail(task).await;
    assert!(detail
        .dependencies
        .iter()
        .all(|d| d.state == DependencyState::Cancelled));
    let k = &detail.system_continuations[0];
    assert_eq!(
        (k.state, k.closed),
        (
            SystemContinuationState::Cancelled,
            Some(SystemClosed::TaskClosed)
        )
    );
    assert_eq!(detail.task.next_check_ms, None);
    assert_eq!(
        lab.agent("w2", wait(task, lab_now() + HOUR)).await,
        Err(ResourceError::Conflict("ledger_task_closed"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn oversized_evidence_is_an_invalid_command() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    lab.agent("d1", record(task, "fact", None)).await.unwrap();
    let big = Evidence {
        kind: EvidenceKind::Artifact,
        reference: "r".repeat(LEDGER_LINE_MAX),
        sha256: None,
        validation: "v".repeat(LEDGER_LINE_MAX),
    };
    let command = LedgerCommand::DependencySatisfy(DependencySatisfy {
        task_id: task,
        dependency_key: "fact".into(),
        evidence: vec![big; LEDGER_EVIDENCE_MAX],
        reason: "confirmed".into(),
    });
    assert_eq!(lab.agent("s1", command).await, Err(ResourceError::Invalid));
    lab.finish().await;
}
