use super::{
    outcomes::{finish, follow_up, owner_text, set_limits, status, submit},
    *,
};
use orkestr_v2_contracts::{
    InputAuthor, MessageId, MessageRevisionKind, MessageRevisionRequest, MessageRevisionSource,
};

fn active_task(key: &str) -> TaskCreate {
    TaskCreate {
        lifecycle: Some(TaskLifecycle::Active),
        ..create(key)
    }
}

async fn mandate_turn(lab: &mut Lab) {
    owner_text(lab, "Compare the second synthetic dataset locally.", true).await;
    lab.next_turn("owner-mandate").await;
}

async fn follow_on(lab: &Lab, goal: LedgerGoalId, task: TaskCreate, source: Uuid) -> LedgerCommand {
    let work = lab
        .store()
        .ledger_agent_work(&lab.grant, &lab.c, None)
        .await
        .unwrap();
    LedgerCommand::WorkCommit(Box::new(WorkCommit {
        source_run_id: work.run_id,
        expected_work_revision: work.work_revision.unwrap(),
        changes: vec![WorkChange::FollowOn(WorkFollowOn {
            task,
            goal_id: goal,
            source_message_id: source,
            next_step: "Validate the sample manifest locally.".into(),
        })],
        next: None,
    }))
}

async fn mandated_task(lab: &Lab, goal: LedgerGoalId) -> LedgerTaskId {
    let command = follow_on(lab, goal, active_task("compare-second-sample"), lab.input).await;
    let receipt = lab.agent("organize-owner-mandate", command).await.unwrap();
    receipt.changes[0].task.as_ref().unwrap().id
}

async fn schedule_next(lab: &Lab, goal: LedgerGoalId, task: LedgerTaskId, key: &str) {
    let mut result = verified_evidence(lab, goal, task, key).await;
    result.expected_policy_revision = 2;
    let result = submit(lab, key, result).await;
    assert!(lab
        .agent(&format!("{key}-next"), next(&result))
        .await
        .unwrap()
        .system_continuation
        .is_some());
}

#[tokio::test]
async fn bounded_follow_up_accepts_an_agent_task_with_a_current_owner_mandate() {
    let mut lab = Lab::new().await;
    let (goal, _) = setup(&lab, 5).await;
    mandate_turn(&mut lab).await;
    let mandate = lab.input;
    let task = mandated_task(&lab, goal).await;
    let authors: (String, String) = sqlx::query_as(
        "SELECT t.created_by,l.set_by FROM ledger_tasks t
         JOIN ledger_task_goal_links l ON l.owner_id=t.owner_id AND l.task_id=t.id WHERE t.id=?",
    )
    .bind(task.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(authors, ("agent".into(), "agent".into()));

    let rule = policy(goal, task, 1, 5);
    assert_eq!(
        lab.agent("agent-cannot-enable", rule.clone()).await,
        Err(ResourceError::Unauthorized)
    );
    lab.owner("apply-bounded-policy", rule).await.unwrap();
    schedule_next(&lab, goal, task, "local-comparison").await;
    follow_up(&lab, "bounded-follow-up").await;
    assert_eq!(status(&lab).await.wakes_used, 1);
    lab.case.owner_stop(&lab.c).await;

    owner_text(&lab, "What was the last sample size?", true).await;
    lab.case.run_queued_turn(&lab.c, "unrelated-question").await;
    assert_eq!(
        status(&lab).await.hold.as_deref(),
        Some("standing_work_ineligible")
    );
    assert_eq!(
        lab.owner("old-mandate-cannot-be-reused", policy(goal, task, 2, 6))
            .await,
        Err(ResourceError::Conflict(
            "continuous_goal_requires_standing_task"
        ))
    );
    let replacement = TaskCreate {
        outcome: "A second sample comparison.".into(),
        ..create("replacement-sample-check")
    };
    assert_eq!(
        lab.agent(
            "replacement-with-old-mandate",
            follow_on(&lab, goal, replacement.clone(), mandate).await,
        )
        .await,
        Err(ResourceError::Conflict("ledger_source_not_current"))
    );
    owner_text(
        &lab,
        "Start a new comparison on the alternate sample.",
        true,
    )
    .await;
    lab.next_turn("new-owner-mandate").await;
    let command = follow_on(&lab, goal, replacement, lab.input).await;
    let fresh = lab.agent("new-mandate", command).await.unwrap();
    let task = fresh.changes[0].task.as_ref().unwrap().id;
    lab.owner("opt-in-after-stop", policy(goal, task, 2, 6))
        .await
        .unwrap();
    lab.finish().await;
}

async fn assert_ineligible(lab: &Lab, goal: LedgerGoalId, task: LedgerTaskId, revision: i64) {
    let page = lab
        .store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap();
    let row = page.goals.iter().find(|row| row.id == goal).unwrap();
    assert!(row.state.linked_task_ids.contains(&task));
    assert!(!row.continuous_task_options.contains(&task));
    assert_eq!(
        lab.owner("reject-ineligible", policy(goal, task, revision, 6))
            .await,
        Err(ResourceError::Conflict(
            "continuous_goal_requires_standing_task"
        ))
    );
}

#[tokio::test]
async fn agent_relayed_and_delegated_inputs_cannot_make_a_task_eligible() {
    for (key, author) in [
        ("agent-authored", Some(InputAuthor::V1Agent)),
        ("relayed-owner", Some(InputAuthor::V1Owner)),
        ("delegated", None),
    ] {
        let mut lab = Lab::new().await;
        let (goal, _) = setup(&lab, 5).await;
        let source = if let Some(author) = author {
            lab.message(
                key,
                "Compare the sample on the owner's behalf.",
                Some(author),
            )
            .await
        } else {
            let sender = lab.case.conversation("Synthetic-delegating-thread").await;
            lab.case.running_turn(&sender, "delegate-sample").await;
            lab.case.thread_ask(&sender, &lab.c).await.unwrap();
            lab.case.finish_turn(&sender, "delegated-sample").await;
            sqlx::query_scalar::<_, String>(
                "SELECT input_message_id FROM thread_asks WHERE target_conversation_id=?",
            )
            .bind(lab.c.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap()
            .parse()
            .unwrap()
        };
        lab.next_turn(key).await;
        assert_eq!(lab.input, source, "{key}");
        let create = active_task(key);
        let task = lab
            .agent("prepare-task", LedgerCommand::TaskCreate(create.clone()))
            .await
            .unwrap()
            .task
            .unwrap();
        lab.owner(
            "link-goal",
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: task.id,
                expected_revision: task.revision,
                goal_id: Some(goal),
            }),
        )
        .await
        .unwrap();
        let command = follow_on(&lab, goal, create, source).await;
        assert_eq!(
            lab.agent("propose-mandate", command).await,
            Err(source::NOT_OWNER),
            "{key}"
        );
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_work_authority_sources")
                .await,
            0
        );
        assert_ineligible(&lab, goal, task.id, 1).await;
        lab.finish().await;
    }
}

#[tokio::test]
async fn editing_or_retiring_the_mandate_removes_eligibility() {
    for edited in [true, false] {
        let mut lab = Lab::new().await;
        let (goal, _) = setup(&lab, 5).await;
        mandate_turn(&mut lab).await;
        let task = mandated_task(&lab, goal).await;
        lab.owner("opt-in-mandate", policy(goal, task, 1, 5))
            .await
            .unwrap();
        if edited {
            lab.store()
                .revise_owner_message(
                    lab.case.browser(),
                    lab.case.owner(),
                    &lab.c,
                    &MessageId(lab.input),
                    &MessageRevisionRequest {
                        request_key: "edit-mandate".into(),
                        kind: MessageRevisionKind::Edit,
                        text: Some("Leave the second sample alone.".into()),
                        source: MessageRevisionSource::Web,
                        expected_revision: Some(0),
                        part: false,
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                lab.count("SELECT count(*) FROM owner_input_retirements")
                    .await,
                0
            );
        } else {
            // The retirement API only retires unstarted inputs. Seed the
            // receipt for an already-cited input to exercise this fence alone.
            let receipt = sqlx::query(
                "INSERT INTO owner_input_retirements
                 (id,owner_id,conversation_id,message_id,event_id,scope_sequence,request_key,reason,retired_at_ms,receipt_json)
                 SELECT ?,m.owner_id,m.conversation_id,m.id,i.event_id,i.sequence,
                        'retire-mandate','Fixture retirement',?,'{}'
                 FROM reasoning_inbox i JOIN messages m ON m.id=i.message_id WHERE m.id=?",
            )
            .bind(Uuid::new_v4().to_string())
            .bind(now_ms())
            .bind(lab.input.to_string())
            .execute(&lab.store().pool)
            .await
            .unwrap();
            assert_eq!(receipt.rows_affected(), 1);
        }
        assert_ineligible(&lab, goal, task, 2).await;
        assert_eq!(
            status(&lab).await.hold.as_deref(),
            Some("standing_work_ineligible")
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn a_current_owner_mandate_does_not_make_an_agent_goal_eligible() {
    let mut lab = Lab::new().await;
    setup(&lab, 5).await;
    mandate_turn(&mut lab).await;
    let goal = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "create-agent-goal",
        LedgerCommand::GoalUpdate(
            serde_json::from_value(serde_json::json!({
                "goal_id": goal,
                "title": "Check the alternate report",
                "status": "active"
            }))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    let task = mandated_task(&lab, goal).await;
    let mut conn = lab.store().pool.acquire().await.unwrap();
    assert!(
        continuous::standing_tasks(&mut conn, &lab.case.owner().to_string(), goal)
            .await
            .unwrap()
            .is_empty()
    );
    drop(conn);
    assert_ineligible(&lab, goal, task, 0).await;
    lab.finish().await;
}

#[tokio::test]
async fn mandate_commit_replays_without_duplicating_receipts_or_membership() {
    let mut lab = Lab::new().await;
    let (goal, _) = setup(&lab, 5).await;
    mandate_turn(&mut lab).await;
    let command = follow_on(&lab, goal, active_task("replayed-task"), lab.input).await;
    let first = lab.agent("commit-once", command.clone()).await.unwrap();
    let replay = lab.agent("commit-once", command).await.unwrap();
    assert!(first.applied && !first.duplicate);
    assert!(replay.duplicate);
    assert_eq!(replay.changes, first.changes);
    let task = first.changes[0].task.as_ref().unwrap().id;
    let counts: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM ledger_work_authority_sources WHERE task_id=?1),
                (SELECT count(*) FROM ledger_task_goal_links WHERE task_id=?1),
                (SELECT count(*) FROM ledger_events WHERE entity_id=?1 AND event='task.authority_source_linked')",
    )
    .bind(task.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(counts, (1, 1, 1));
    lab.finish().await;
}

#[tokio::test]
async fn mandated_attachment_links_once_after_a_second_authority_row_is_rejected() {
    let mut lab = Lab::new().await;
    let (goal, _) = setup(&lab, 5).await;
    mandate_turn(&mut lab).await;
    let original_source = lab.input;
    let task = mandated_task(&lab, goal).await;
    owner_text(&lab, "Use a different sample for the next task.", true).await;
    lab.next_turn("second-source").await;
    let caller = Caller::Agent {
        owner: lab.case.owner().clone(),
        conversation: lab.c.clone(),
        run_id: lab.run,
        input: lab.input,
    };
    let ctx = command::Ctx {
        caller: &caller,
        command_id: "attach-mandate",
        owner: lab.case.owner().to_string(),
        now: now_ms(),
    };
    let mut tx = lab.store().pool.begin().await.unwrap();
    sqlx::query("DELETE FROM ledger_task_goal_links WHERE task_id=?")
        .bind(task.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        task_links::goal_for_task(&mut tx, &ctx.owner, &task.to_string()).await,
        Ok(None)
    );
    assert_ne!(original_source, lab.input);
    let duplicate = sqlx::query(
        "INSERT INTO ledger_work_authority_sources (owner_id,conversation_id,task_id,goal_id,message_id)
         VALUES(?,?,?,?,?)",
    )
    .bind(&ctx.owner)
    .bind(lab.c.to_string())
    .bind(task.to_string())
    .bind(goal.to_string())
    .bind(lab.input.to_string())
    .execute(&mut *tx)
    .await
    .unwrap_err();
    assert!(duplicate.as_database_error().unwrap().is_unique_violation());
    task_links::attach_mandated_goal(&mut tx, &ctx, task)
        .await
        .unwrap();
    assert_eq!(
        task_links::task_ids_for_goal(&mut tx, &ctx.owner, goal)
            .await
            .unwrap()
            .iter()
            .filter(|&&id| id == task)
            .count(),
        1
    );
    tx.commit().await.unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn mandate_backed_follow_ups_respect_conversation_limits_and_owner_stop() {
    for (key, expected_hold, closed, deferred) in [
        ("hop", "continuous_conversation_hop_limit", 1, 0),
        ("hourly", "hourly_limit", 0, 1),
        ("disabled", "continuous_conversation_limits_disabled", 0, 1),
        ("stop", "standing_work_ineligible", 1, 0),
    ] {
        let mut lab = Lab::new().await;
        let (goal, _) = setup(&lab, 24).await;
        mandate_turn(&mut lab).await;
        let task = mandated_task(&lab, goal).await;
        lab.owner("opt-in-mandate", policy(goal, task, 1, 24))
            .await
            .unwrap();
        let mut limits = LedgerSystemLimits::DEFAULT;
        if key == "hop" {
            limits.max_hops = 1;
        } else if key == "hourly" {
            limits.per_hour = 1;
        }
        set_limits(&lab, limits).await;
        schedule_next(&lab, goal, task, "first-check").await;
        follow_up(&lab, "first-check").await;
        schedule_next(&lab, goal, task, "second-check").await;
        if key == "stop" {
            lab.case.owner_stop(&lab.c).await;
        } else {
            if key == "disabled" {
                limits.per_hour = 0;
                set_limits(&lab, limits).await;
            }
            finish(&lab, "second-check").await;
        }
        let supervisor = lab
            .store()
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        let tick = supervisor.advance_ledger_system(true, &[]).await.unwrap();
        assert_eq!(
            (tick.admitted, tick.closed, tick.deferred),
            (0, closed, deferred),
            "{key}"
        );
        let result = status(&lab).await;
        assert_eq!(result.hold.as_deref(), Some(expected_hold), "{key}");
        assert_eq!(result.wakes_used, 1, "{key}");
        supervisor.retire_timer_supervisor().await.unwrap();
        lab.finish().await;
    }
}
