#[path = "tests_goals/owner.rs"]
mod owner;

use super::{tests_fixture::*, *};
use orkestr_v2_contracts::task_center::ThreadListQuery;
use serde_json::{json, Value};

#[path = "tests_goals/review.rs"]
mod review;

#[path = "tests_goals/links.rs"]
mod links;

fn command(value: Value) -> LedgerCommand {
    serde_json::from_value(value).unwrap()
}

fn update(id: LedgerGoalId, fields: Value) -> LedgerCommand {
    let Value::Object(mut fields) = fields else {
        unreachable!()
    };
    fields.insert("kind".into(), json!("goal.update"));
    fields.insert("goal_id".into(), json!(id));
    command(fields.into())
}

async fn enabled(lab: &Lab, enabled: bool) -> Result<bool> {
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, enabled)
        .await
}

async fn page(lab: &Lab) -> GoalPage {
    lab.store()
        .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
        .await
        .unwrap()
}

async fn assert_no_work(lab: &Lab) {
    for table in ["ledger_continuations", "ledger_system_continuations"] {
        assert_eq!(
            lab.count(&format!("SELECT count(*) FROM {table}")).await,
            0,
            "{table}"
        );
    }
}

#[tokio::test]
async fn outreach_fixture_records_one_verified_failure_and_one_recommendation() {
    let lab = Lab::named("Synthetic-Outreach-Lane").await;
    assert!(enabled(&lab, true).await.unwrap());
    let id = LedgerGoalId(Uuid::new_v4());
    let create = update(
        id,
        json!({"title":"Qualify a sample list","status":"active"}),
    );
    lab.agent("first", create).await.unwrap();
    let event = LedgerCommand::GoalEvent(GoalEvent {
        goal_id: id,
        run_id: lab.run,
        event_kind: GoalEventKind::Failed,
        tool_ref: None,
        reason_code: "input_unavailable".into(),
    });
    assert!(matches!(
        lab.agent("unverified", event.clone()).await,
        Err(ResourceError::Conflict("ledger_goal_run_result_unverified"))
    ));
    lab.case.fail_turn(&lab.c).await;
    lab.case.running_turn(&lab.c, "turn-2").await;
    let (active_run, _) = lab.case.running_run(&lab.c).await;
    let runs = lab.count("SELECT count(*) FROM production_runs").await;
    let receipt = lab.agent("failure", event.clone()).await.unwrap();
    assert!(receipt.applied && receipt.request.is_none());
    let updated = page(&lab).await;
    assert_eq!(updated.total, 1);
    let goal = &updated.goals[0];
    assert_eq!(goal.state.status, GoalStatus::Failed);
    assert_eq!(goal.last_agent_run_id, Some(active_run));
    assert_eq!(goal.source_failure.as_ref().unwrap().run_id, lab.run);
    assert_eq!(
        goal.state.blockers,
        [GoalBlocker::Legacy(
            "Waiting for recovery from input_unavailable".into()
        )]
    );
    assert!(goal
        .state
        .next_recommendation
        .as_deref()
        .unwrap()
        .contains("recovery"));
    assert!(goal.pending_decision.is_none());
    let events = lab.count("SELECT count(*) FROM ledger_goal_events").await;
    let duplicate = lab.agent("failure-again", event).await.unwrap();
    assert_eq!(duplicate.note.as_deref(), Some("unchanged"));
    assert!(!duplicate.applied);
    assert_eq!(page(&lab).await, updated);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events").await,
        events
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM production_runs").await,
        runs
    );
    assert_no_work(&lab).await;

    lab.case.finish_turn(&lab.c, "completed-second").await;
    lab.case.running_turn(&lab.c, "turn-3").await;
    lab.agent(
        "completion",
        LedgerCommand::GoalEvent(GoalEvent {
            goal_id: id,
            run_id: active_run,
            event_kind: GoalEventKind::Completed,
            tool_ref: None,
            reason_code: "sample_ready".into(),
        }),
    )
    .await
    .unwrap();
    let recovered = page(&lab).await.goals.remove(0);
    assert_eq!(recovered.state.status, GoalStatus::Unknown);
    assert!(recovered.state.blockers.is_empty());
    assert!(recovered
        .state
        .next_recommendation
        .unwrap()
        .contains("remaining work"));
    assert_no_work(&lab).await;
    lab.finish().await;
}

#[tokio::test]
async fn sales_fixture_keeps_unknown_and_unchanged_turns_quiet() {
    let lab = Lab::named("Synthetic-Sales-Desk").await;
    let id = LedgerGoalId(Uuid::new_v4());
    let another = LedgerGoalId(Uuid::new_v4());
    let create = update(
        id,
        json!({"title": "Synthetic sales review", "blockers": [
            {"text":"Source report","since_ms":1,"owner":"agent"},
            {"text":"Draft review","since_ms":1,"owner":"owner"},
        ]}),
    );
    assert!(matches!(
        lab.agent("disabled", create.clone()).await,
        Err(ResourceError::Conflict("ledger_goals_disabled"))
    ));
    assert!(enabled(&lab, true).await.unwrap());
    let first = lab.agent("create", create.clone()).await.unwrap();
    let replay = lab.agent("create", create).await.unwrap();
    assert!(first.applied && replay.applied && replay.duplicate);
    assert_eq!(first.event_sequence, replay.event_sequence);
    assert!(matches!(
        lab.agent("create", update(id, json!({}))).await,
        Err(ResourceError::Conflict("ledger_command_conflict"))
    ));
    lab.agent(
        "another",
        update(another, json!({"title": "Maintain a sample catalog"})),
    )
    .await
    .unwrap();
    let before = page(&lab).await;
    let totals = || {
        lab.store()
            .task_center_counters(lab.case.browser(), lab.case.owner())
    };
    let projection = totals().await.unwrap();
    let count = lab.count("SELECT count(*) FROM ledger_goal_events").await;
    let unchanged = lab
        .agent(
            "unchanged",
            update(
                id,
                json!({
                    "as_of_ms": now_ms(), "blockers": [
                        {"text":"Draft review","since_ms":1,"owner":"owner"},
                        {"text":"Source report","since_ms":1,"owner":"agent"},
                        {"text":"Draft review","since_ms":1,"owner":"owner"},
                    ]
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(unchanged.note.as_deref(), Some("unchanged"));
    assert!(!unchanged.applied && unchanged.request.is_none());
    assert_eq!(
        count,
        lab.count("SELECT count(*) FROM ledger_goal_events").await
    );
    assert_eq!(before, page(&lab).await);
    assert_eq!(projection, totals().await.unwrap());
    assert_eq!(before.total, 2);
    assert!(before
        .goals
        .iter()
        .all(|goal| goal.state.status == GoalStatus::Unknown));
    let thread = lab
        .store()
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
        .unwrap();
    let agent_snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert_eq!(thread.goals, before.goals);
    assert_eq!(agent_snapshot.goals, before.goals);
    assert_eq!(agent_snapshot.goals_total, before.total);
    assert_eq!(thread.counters.total, 0);
    assert_eq!(thread.counters.needs_you, 0);

    let other = lab.case.conversation("Synthetic-Personal-Lane").await;
    let grant = lab.case.grant(&other).await;
    lab.case.running_turn(&other, "other-turn").await;
    assert!(lab
        .store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &other, true,)
        .await
        .is_err());
    assert!(lab
        .store()
        .ledger_agent_command(
            &grant,
            &lab.c,
            &env("wrong-grant", update(id, json!({"status":"done"}))),
        )
        .await
        .is_err());
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    assert!(matches!(
        lab.store()
            .ledger_agent_command(
                &grant,
                &other,
                &env(
                    "wrong-goal",
                    update(id, json!({"title":"Other copy","status":"done"}))
                ),
            )
            .await,
        Err(ResourceError::NotFound)
    ));
    assert_eq!(page(&lab).await, before);
    assert_no_work(&lab).await;
    lab.finish().await;
}

fn proposal(id: LedgerGoalId, objective: &str) -> LedgerCommand {
    LedgerCommand::GoalPropose(GoalPropose {
        goal_id: id,
        objective: objective.into(),
        next_recommendation: "Review the proposed coverage in the next owner-directed turn.".into(),
    })
}

fn choose(option: &str) -> ResponseValue {
    ResponseValue::Choice {
        option: option.into(),
        note: None,
    }
}

#[tokio::test]
async fn jobs_inbox_keeps_the_unlinked_approval_separate_from_optional_goal_review() {
    let lab = Lab::named("Jobs").await;
    enabled(&lab, true).await.unwrap();
    let goal_id = LedgerGoalId(Uuid::new_v4());
    lab.agent("jobs-goal", update(goal_id, json!({
                "title": "Qualified freelance leads and recruiter replies are ready for review",
        "status": "active",
                "progress": "Listing B has a conversation-only DPIA question.",
    }))).await.unwrap();
    let review = lab
        .agent(
            "jobs-objective",
            proposal(goal_id, "Each candidate accepts a verified engagement."),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let mut send = approval("recruiter-reply", None, 'e');
    send.question = "Send the revised recruiter reply shown below?".into();
    let send = lab
        .agent("recruiter-reply", LedgerCommand::RequestOpen(send))
        .await
        .unwrap()
        .request
        .unwrap();
    let snapshot = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert_eq!(
        (
            snapshot.total,
            snapshot.optional_goal_reviews,
            snapshot.items.len()
        ),
        (2, 1, 2)
    );
    let review_card = snapshot
        .items
        .iter()
        .find(|item| item.request.id == review.id)
        .unwrap();
    assert!(review_card.is_optional_goal_review());
    assert_eq!(
        review_card.goal_review,
        Some(GoalReview {
            goal_id,
            current_objective: None
        })
    );
    assert_eq!(review_card.request.delivery, RequestDelivery::WebOnly);
    let send_card = snapshot
        .items
        .iter()
        .find(|item| item.request.id == send.id)
        .unwrap();
    assert!(!send_card.is_optional_goal_review());
    assert_eq!(send_card.request.revision, send.revision);
    assert_eq!(send_card.request.state, send.state);
    assert_eq!(
        send_card.request.action.as_ref().unwrap().digest,
        "e".repeat(64)
    );
    assert!(send_card.request.blocking && send_card.request.task_id.is_none());
    assert!(page(&lab).await.goals[0].state.linked_task_ids.is_empty());
    assert_no_work(&lab).await;
    lab.finish().await;
}

#[tokio::test]
async fn radar_fixture_keeps_a_paused_lane_and_uses_one_owner_card_per_direction() {
    let lab = Lab::named("Synthetic-Customer-Radar").await;
    enabled(&lab, true).await.unwrap();
    let task = lab.task("radar-sample").await;
    lab.owner("pause", control(task, TaskControlOp::Pause, None))
        .await
        .unwrap();
    let goal_id = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "create",
        update(
            goal_id,
            json!({
                "title":"Sample radar coverage","status":"paused"
            }),
        ),
    )
    .await
    .unwrap();
    lab.owner(
        "assign-radar-task",
        LedgerCommand::TaskSetGoal(TaskSetGoal {
            task_id: task,
            goal_id: Some(goal_id),
            expected_revision: lab.detail(task).await.task.revision,
        }),
    )
    .await
    .unwrap();
    assert!(matches!(
        lab.agent("unpause", update(goal_id, json!({"status":"active"})))
            .await,
        Err(ResourceError::Conflict("ledger_goal_paused"))
    ));
    let observed = lab
        .agent(
            "paused-tool-failed",
            LedgerCommand::GoalEvent(GoalEvent {
                goal_id,
                run_id: lab.run,
                event_kind: GoalEventKind::Failed,
                tool_ref: Some("example-sample-check".into()),
                reason_code: "sample_unavailable".into(),
            }),
        )
        .await
        .unwrap();
    assert!(observed.applied && observed.request.is_none());
    assert_eq!(page(&lab).await.goals[0].state.status, GoalStatus::Paused);

    let new_direction = proposal(goal_id, "Compare two synthetic capture feeds");
    let opened = lab.agent("propose", new_direction.clone()).await.unwrap();
    assert!(opened.applied && opened.continuation.is_none());
    let request = opened.request.unwrap();
    let duplicate = lab.agent("same-proposal", new_direction).await.unwrap();
    assert_eq!(duplicate.request.unwrap(), request);
    assert!(!duplicate.applied);
    let projected = page(&lab).await.goals.remove(0);
    assert!(projected.state.objective.is_none());
    let pending = projected.pending_decision.unwrap();
    assert_eq!(pending.id, request.id);
    assert_eq!(pending.kind, RequestKind::Choice);
    assert_eq!(pending.delivery, RequestDelivery::WebOnly);
    let counter = lab
        .store()
        .task_center_counters(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert_eq!(counter.counters.needs_you, 1);
    assert_eq!(counter.counters.total, 1);
    // The paused task is visible. Its optional web-only proposal must
    // supply neither a WhatsApp question nor a numbered answer binding.
    let footer = lab
        .store()
        .ledger_whatsapp_footer(lab.case.adapter(), lab.case.owner(), &lab.c, "Sample")
        .await
        .unwrap()
        .unwrap();
    assert!(footer.text.is_empty() && footer.items.is_empty());
    assert_eq!(
        footer.work.as_deref(),
        Some("—\n*This thread*\n🟡 Waiting · Task radar-sample · Paused")
    );
    let mut forged = ask(&pending.request_key, None);
    forged.question = "Replace the unchanged scope".into();
    assert!(matches!(
        lab.agent("rewrite", LedgerCommand::RequestOpen(forged))
            .await,
        Err(ResourceError::Conflict("ledger_goal_request_managed"))
    ));
    assert!(matches!(
        lab.agent("bind", bind(request.id, 1, choose("approve"), lab.input))
            .await,
        Err(ResourceError::Conflict("ledger_goal_needs_owner_form"))
    ));
    let stale = lab
        .owner("old", respond(request.id, 2, choose("approve")))
        .await
        .unwrap();
    assert_eq!(
        stale.response.unwrap().validation,
        ResponseValidation::Stale
    );
    assert!(page(&lab).await.goals[0].state.objective.is_none());

    let approved = lab
        .owner("approve", respond(request.id, 1, choose("approve")))
        .await
        .unwrap();
    assert!(approved.applied && approved.continuation.is_none());
    let state = page(&lab).await.goals.remove(0);
    assert_eq!(
        state.state.objective.as_deref(),
        Some("Compare two synthetic capture feeds")
    );
    assert_eq!(state.state.status, GoalStatus::Paused);
    assert_eq!(state.last_actor, LedgerActor::Owner);
    assert!(state.last_agent_run_id.is_none());
    assert!(state.pending_decision.is_none());
    let new = lab
        .agent(
            "second-proposal",
            LedgerCommand::GoalPropose(GoalPropose {
                goal_id,
                objective: "Compare two synthetic capture feeds".into(),
                next_recommendation: "Review one synthetic feed first.".into(),
            }),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let pending = page(&lab).await.goals.remove(0);
    assert_eq!(pending.state.objective, state.state.objective);
    assert_eq!(
        pending.state.next_recommendation.as_deref(),
        Some("Review one synthetic feed first.")
    );
    let declined = lab
        .owner("decline", respond(new.id, 1, choose("decline")))
        .await
        .unwrap();
    assert!(declined.applied && declined.continuation.is_none());
    assert_eq!(declined.request.unwrap().state, RequestState::Declined);
    let final_goal = &page(&lab).await.goals[0];
    assert_eq!(final_goal.state, state.state);
    assert_eq!(final_goal.latest_decision.as_ref().unwrap().id, new.id);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_tasks WHERE control='paused'")
            .await,
        1
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 2);
    assert_no_work(&lab).await;
    enabled(&lab, false).await.unwrap();
    assert!(!page(&lab).await.goals_enabled);
    assert!(matches!(
        lab.agent(
            "opted-out",
            update(goal_id, json!({"progress":"Still waiting"}))
        )
        .await,
        Err(ResourceError::Conflict("ledger_goals_disabled"))
    ));
    lab.finish().await;
}

#[tokio::test]
async fn goals_down_step_refuses_used_state_and_reapplies_from_empty() {
    let lab = Lab::named("Synthetic-Migration-Check").await;
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    let count: i64 = sqlx::query_scalar(ROLLBACK_0115_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(
        count, 3,
        "The 0129, 0121 and 0120 inverses must run before the 0115 inverse"
    );
    crate::test_template::downgrade_read_indexes(&mut tx).await;
    crate::operator_alerts::rollback::downgrade(&mut tx).await;
    let count: i64 = sqlx::query_scalar(ROLLBACK_0115_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(count, 0);
    sqlx::raw_sql(ROLLBACK_0115_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let migrated = Store::open(&lab.case.database()).await.unwrap();
    migrated.close().await;
    enabled(&lab, true).await.unwrap();
    enabled(&lab, false).await.unwrap();
    assert_eq!(
        lab.count(ROLLBACK_0129_CHECK).await,
        2,
        "Both goal settings events retain their recorded channels"
    );
    let count: i64 = sqlx::query_scalar(ROLLBACK_0115_CHECK)
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        count, 5,
        "The installed 0129, 0121 and 0120 and both goal settings audit rows prevent rollback"
    );
    lab.finish().await;
}

#[tokio::test]
async fn dispatch_exposes_goals_only_for_enrolled_opted_in_turns() {
    let lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "turn-1").await;
    lab.message(
        "before-opt-in",
        "Synthetic input",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    assert!(
        !lab.case
            .start_turn_goals_enabled(&lab.c, "before-opt-in")
            .await
    );
    lab.case.finish_turn(&lab.c, "before-opt-in").await;
    enabled(&lab, true).await.unwrap();
    lab.message(
        "enabled",
        "Synthetic input",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    assert!(lab.case.start_turn_goals_enabled(&lab.c, "enabled").await);
    lab.case.finish_turn(&lab.c, "enabled").await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    assert!(!page(&lab).await.goals_enabled);
    lab.message(
        "unenrolled",
        "Synthetic input",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    assert!(
        !lab.case
            .start_turn_goals_enabled(&lab.c, "unenrolled")
            .await
    );
    lab.finish().await;
}
