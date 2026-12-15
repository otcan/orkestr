use super::*;
use orkestr_v2_contracts::InputAuthor;

fn work_fields(task_id: LedgerTaskId) -> WorkFieldsUpdate {
    WorkFieldsUpdate {
        blockers: None,
        gates: None,
        subject: WorkSubject::Task { id: task_id },
        expected_revision: 1,
        responsible: None,
        next_check: None,
        goal: None,
        wait: None,
    }
}

fn review_condition() -> RecordedWait {
    RecordedWait::Conditions {
        conditions: vec![RecordedCondition {
            condition: "Synthetic reviewer returns the sample review".into(),
            actor: ResponsibleParty::External {
                label: "Synthetic reviewer".into(),
            },
            reason: "The result is required before the sample can continue".into(),
            evidence_ids: Vec::new(),
        }],
    }
}

fn review_date() -> AdvisoryCheck {
    AdvisoryCheck::Date {
        date: "2098-01-02".into(),
        timezone: "Europe/Berlin".into(),
        note: Some("Review synthetic evidence".into()),
    }
}

async fn waiting(lab: &Lab, task_id: LedgerTaskId) -> TaskTurnDisposition {
    TaskTurnDisposition {
        task_id,
        expected_revision: lab.detail(task_id).await.task.revision,
        state: TaskWorkState::Waiting,
        summary: "The recorded review is still pending".into(),
        next_action: Some("Review the recorded condition or review date".into()),
        responsible: ResponsibleParty::Agent {
            conversation_id: lab.c.clone(),
        },
        request_id: None,
        dependency_key: None,
        continuation_id: None,
        goal_next: None,
    }
}

async fn declaration(lab: &Lab, tasks: Vec<TaskTurnDisposition>) -> LedgerCommand {
    let turn = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap()
        .turn_dispositions
        .into_iter()
        .find(|turn| turn.run_id == lab.run)
        .unwrap();
    LedgerCommand::TurnDisposition(TurnDispositionRecord {
        run_id: lab.run,
        input_message_id: lab.input,
        expected_revision: turn.revision,
        summary: "Synthetic structured wait".into(),
        no_change: false,
        unreconciled_reason: None,
        tasks,
        reconciles: vec![],
    })
}

#[tokio::test]
async fn unlinked_primary_replies_do_not_infer_work_from_chat_or_final_text() {
    let mut lab = Lab::new().await;
    let brief = lab
        .message(
            "brief",
            "How is the synthetic sample?",
            Some(InputAuthor::Owner),
        )
        .await;
    lab.next_turn("brief").await;
    assert_eq!(lab.input, brief);
    let brief_run = lab.run;
    let implementation = lab
        .message(
            "implementation",
            "Implement the synthetic sample checker and run its fixture.",
            Some(InputAuthor::Owner),
        )
        .await;
    lab.next_turn("implementation").await;
    assert_eq!(lab.input, implementation);
    lab.case
        .finish_turn_with_parts(
            &lab.c,
            "unlinked",
            &["I implemented the synthetic checker and ran its fixture."],
        )
        .await;

    let accepted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM production_acceptances a
         JOIN production_runs r ON r.id=a.run_id AND r.role='deep' AND r.deep_slot=0
         JOIN message_authors m ON m.message_id=r.message_id AND m.author='owner'
         JOIN outbox o ON o.event_id=a.event_id
         WHERE r.state='succeeded' AND r.id IN (?,?)",
    )
    .bind(brief_run.to_string())
    .bind(lab.run.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(accepted, 2);
    assert!(results(&lab).await.is_empty());
    let brief_events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_events WHERE command_id=? AND event LIKE 'task.work_turn_%'",
    )
    .bind(format!("work-turn:{brief_run}"))
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(brief_events, 0);
    assert!(rows(&lab).await.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn historical_structured_waits_and_reviews_are_recorded_without_a_timer_or_checkpoint() {
    let lab = Lab::new().await;
    let condition_task = owner_task(&lab, "condition-task", vec![]).await;
    let review_task = owner_task(&lab, "review-task", vec![]).await;
    let unchanged_task = owner_task(&lab, "unchanged-task", vec![]).await;
    let linked_task = owner_task(&lab, "linked-task", vec![lab.input]).await;

    lab.agent(
        "wait-condition",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            wait: Some(review_condition()),
            ..work_fields(condition_task)
        }),
    )
    .await
    .unwrap();
    lab.agent(
        "review-date",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            next_check: Some(AdvisoryCheck::Date {
                date: "2098-01-02".into(),
                timezone: "Europe/Berlin".into(),
                note: Some("Review synthetic evidence".into()),
            }),
            ..work_fields(review_task)
        }),
    )
    .await
    .unwrap();
    let mut existing = WorkFieldsUpdate {
        blockers: None,
        gates: None,
        wait: Some(review_condition()),
        ..work_fields(unchanged_task)
    };
    lab.owner(
        "owner-wait",
        LedgerCommand::WorkFieldsUpdate(existing.clone()),
    )
    .await
    .unwrap();
    existing.expected_revision += 1;
    let repeated = lab
        .agent("unchanged-wait", LedgerCommand::WorkFieldsUpdate(existing))
        .await
        .unwrap();
    assert!(!repeated.applied);
    lab.owner(
        "metadata-only",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            responsible: Some(ResponsibleParty::Agent {
                conversation_id: lab.c.clone(),
            }),
            ..work_fields(linked_task)
        }),
    )
    .await
    .unwrap();
    historical_turn(&lab).await;
    lab.case.finish_turn(&lab.c, "structured-wait").await;

    let actual: std::collections::BTreeMap<_, _> = results(&lab).await.into_iter().collect();
    assert_eq!(
        actual[&condition_task.to_string()],
        "task.work_turn_waiting"
    );
    assert_eq!(actual[&review_task.to_string()], "task.work_turn_waiting");
    assert!(!actual.contains_key(&unchanged_task.to_string()));
    assert_eq!(
        actual[&linked_task.to_string()],
        "task.work_turn_repair_required"
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    let page = rows(&lab).await;
    assert!(page.iter().all(|row| row.internal_work.is_none()));
    assert!(page
        .iter()
        .filter(|row| row.task_id != linked_task)
        .all(|row| row.work_turn_repair.is_none()));
    lab.finish().await;
}

#[tokio::test]
async fn canonical_structured_waits_still_require_the_turn_disposition() {
    for explicit in [false, true] {
        let lab = Lab::new().await;
        let condition = owner_task(&lab, "condition", vec![]).await;
        let review = owner_task(&lab, "review", vec![]).await;
        for (key, fields) in [
            (
                "condition",
                WorkFieldsUpdate {
                    blockers: None,
                    gates: None,
                    wait: Some(review_condition()),
                    ..work_fields(condition)
                },
            ),
            (
                "review",
                WorkFieldsUpdate {
                    blockers: None,
                    gates: None,
                    next_check: Some(review_date()),
                    ..work_fields(review)
                },
            ),
        ] {
            lab.agent(key, LedgerCommand::WorkFieldsUpdate(fields))
                .await
                .unwrap();
        }
        if explicit {
            let mut condition_wait = waiting(&lab, condition).await;
            condition_wait.responsible = ResponsibleParty::External {
                label: "Synthetic reviewer".into(),
            };
            declare(&lab, vec![condition_wait, waiting(&lab, review).await]).await;
        }
        lab.case.finish_turn(&lab.c, "structured").await;
        let actual = results(&lab).await;
        assert_eq!(actual.len(), 2);
        let event = if explicit {
            "task.work_turn_waiting"
        } else {
            "task.work_turn_repair_required"
        };
        assert!(actual.iter().all(|(_, actual)| actual == event));
        let page = rows(&lab).await;
        assert_eq!(page.len(), 2);
        for row in &page {
            let disposition = row.work_disposition.as_ref().unwrap();
            assert_eq!(
                disposition.status,
                if explicit { "recorded" } else { "unreconciled" }
            );
            assert!(row.internal_work.is_none());
            if explicit {
                assert_eq!(
                    disposition.task.as_ref().unwrap().state,
                    TaskWorkState::Waiting
                );
            }
        }
        for table in [
            "ledger_system_continuations",
            "ledger_continuations",
            "ledger_requests",
            "ledger_dependencies",
        ] {
            assert_eq!(lab.count(&format!("SELECT count(*) FROM {table}")).await, 0);
        }
        lab.finish().await;
    }
}

#[tokio::test]
async fn canonical_review_wait_is_revision_bound_and_cannot_hide_invalid_references() {
    let lab = Lab::new().await;
    let task = lab.task("review").await;
    lab.agent("checkpoint", checkpoint(task, 1, Some("Review the report")))
        .await
        .unwrap();
    let missing = waiting(&lab, task).await;
    assert_eq!(
        lab.agent("missing", declaration(&lab, vec![missing.clone()]).await)
            .await,
        Err(ResourceError::Conflict("ledger_turn_wait_unrecorded")),
    );
    lab.agent(
        "review",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            expected_revision: missing.expected_revision,
            next_check: Some(review_date()),
            ..work_fields(task)
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        lab.agent("stale", declaration(&lab, vec![missing]).await)
            .await,
        Err(ResourceError::Conflict("ledger_revision_conflict")),
    );
    let current = waiting(&lab, task).await;
    let mut internal = current.clone();
    internal.state = TaskWorkState::WorkingInternally;
    assert_eq!(
        lab.agent("internal", declaration(&lab, vec![internal]).await)
            .await,
        Err(ResourceError::Conflict("ledger_turn_internal_blocked")),
    );
    let mut wrong = current.clone();
    wrong.dependency_key = Some("unrecorded-condition".into());
    assert_eq!(
        lab.agent("wrong-ref", declaration(&lab, vec![wrong]).await)
            .await,
        Err(ResourceError::Conflict("ledger_turn_wait_unrecorded")),
    );
    declare(&lab, vec![current.clone()]).await;
    lab.owner(
        "clear-review",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            expected_revision: current.expected_revision,
            next_check: Some(AdvisoryCheck::NoCheckNeeded),
            ..work_fields(task)
        }),
    )
    .await
    .unwrap();
    lab.case.finish_turn(&lab.c, "stale-at-acceptance").await;
    assert_eq!(results(&lab).await[0].1, "task.work_turn_repair_required");
    let page = rows(&lab).await;
    assert_eq!(
        page[0].work_disposition.as_ref().unwrap().status,
        "unreconciled"
    );
    assert!(page[0].internal_work.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn completed_task_can_name_a_structured_goal_wait_without_fabricated_dependencies() {
    let lab = Lab::new().await;
    let finished = lab.task("finished").await;
    let review = lab.task("review").await;
    let goal = lab
        .owner(
            "goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Create {
                    conversation_id: lab.c.clone(),
                },
                position: None,
                tell_thread: false,
                fields: GoalFields {
                    title: "Synthetic reviewed result".into(),
                    objective: "Record a reviewed synthetic report.".into(),
                    status: GoalStatus::Active,
                    progress: None,
                    next_step: None,
                },
            }),
        )
        .await
        .unwrap()
        .goal
        .unwrap();
    for (key, task) in [("link-finished", finished), ("link-review", review)] {
        lab.owner(
            key,
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: task,
                goal_id: Some(goal.id),
                expected_revision: lab.detail(task).await.task.revision,
            }),
        )
        .await
        .unwrap();
    }
    lab.agent(
        "review",
        LedgerCommand::WorkFieldsUpdate(WorkFieldsUpdate {
            blockers: None,
            gates: None,
            expected_revision: lab.detail(review).await.task.revision,
            next_check: Some(review_date()),
            ..work_fields(review)
        }),
    )
    .await
    .unwrap();
    lab.agent("complete", complete(finished)).await.unwrap();
    let review_wait = waiting(&lab, review).await;
    let mut done = waiting(&lab, finished).await;
    done.state = TaskWorkState::Completed;
    done.next_action = None;
    done.goal_next = Some(GoalAfterTask::Waiting {
        goal_id: goal.id,
        expected_goal_revision: goal.revision,
        task_id: review,
        expected_task_revision: review_wait.expected_revision,
        request_id: None,
        dependency_key: None,
    });
    declare(&lab, vec![done, review_wait]).await;
    lab.case.finish_turn(&lab.c, "goal-wait").await;
    let actual: std::collections::BTreeMap<_, _> = results(&lab).await.into_iter().collect();
    assert_eq!(actual[&finished.to_string()], "task.work_turn_completed");
    assert_eq!(actual[&review.to_string()], "task.work_turn_waiting");
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_dependencies").await,
        0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    lab.finish().await;
}
