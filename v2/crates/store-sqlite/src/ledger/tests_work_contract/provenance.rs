use super::*;
use orkestr_v2_contracts::{
    MessageId, MessageRevisionKind, MessageRevisionRequest, MessageRevisionSource,
};

type RowCounts = (i64, i64, i64, i64, i64, i64, i64);

async fn row_counts(lab: &Lab) -> RowCounts {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM ledger_tasks),
                (SELECT count(*) FROM ledger_work_authority_sources),
                (SELECT count(*) FROM ledger_command_receipts),
                (SELECT count(*) FROM ledger_task_goal_links),
                (SELECT count(*) FROM ledger_task_message_links),
                (SELECT count(*) FROM ledger_goals),
                (SELECT count(*) FROM ledger_events)",
    )
    .fetch_one(&lab.store().pool)
    .await
    .unwrap()
}

async fn reject(lab: &Lab, id: &str, command: LedgerCommand, error: ResourceError) {
    let before = row_counts(lab).await;
    assert_eq!(lab.agent(id, command).await, Err(error), "{id}");
    assert_eq!(row_counts(lab).await, before, "{id}");
}

async fn reject_current_source(lab: &Lab, id: &str) {
    let goal = LedgerGoalId(Uuid::new_v4());
    let create_goal = task_goal(lab, goal).await;
    let work = read(lab).await;
    assert_eq!(work.work_revision.unwrap().scope_message_id, lab.input);
    let changes = vec![create_goal, follow_on(create("sample"), goal, lab.input)];
    reject(lab, id, batch(&work, changes, None), source::NOT_OWNER).await;
}

async fn enroll(lab: &Lab, conversation: &ConversationId) {
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), conversation, true)
        .await
        .unwrap();
}

#[tokio::test]
async fn work_contract_rejects_delegated_source_without_writes() {
    let parent = trusted_lab().await;
    let c = parent.case.conversation("delegated-sample-thread").await;
    enroll(&parent, &c).await;
    parent.case.thread_ask(&parent.c, &c).await.unwrap();
    let delivery = parent
        .case
        .provider_supervisor()
        .advance_thread_asks(true, &mut Default::default())
        .await
        .unwrap();
    assert_eq!(delivery.queued, 1);
    let grant = parent.case.grant(&c).await;
    parent.case.run_queued_turn(&c, "delegated-sample").await;
    let (run, input) = parent.case.running_run(&c).await;
    let lab = Lab {
        case: parent.case,
        c,
        grant,
        run,
        input,
    };
    reject_current_source(&lab, "delegate-as-owner").await;
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_rejects_worker_relay_source_without_writes() {
    let mut lab = Lab::new().await;
    let relay = lab
        .message(
            "worker-report",
            "The sample is ready for review.",
            Some(InputAuthor::V1Agent),
        )
        .await;
    lab.next_turn("worker-report").await;
    assert_eq!(lab.input, relay);
    reject_current_source(&lab, "worker-as-owner").await;
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_rejects_foreign_thread_without_writes() {
    let lab = trusted_lab().await;
    let foreign = lab.case.conversation("other-sample-thread").await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let create_goal = task_goal(&lab, goal).await;
    let changes = vec![create_goal, follow_on(create("sample"), goal, lab.input)];
    let command = batch(&read(&lab).await, changes, None);
    let before = row_counts(&lab).await;
    assert_eq!(
        lab.store()
            .ledger_agent_command(&lab.grant, &foreign, &env("foreign-thread", command))
            .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(row_counts(&lab).await, before);
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_rejects_foreign_source_and_goal_without_writes() {
    let lab = trusted_lab().await;
    let foreign = lab.case.conversation("other-sample-thread").await;
    enroll(&lab, &foreign).await;
    let foreign_source = composer_input(&lab, &foreign, "Prepare the other sample report.").await;
    let foreign_goal = lab
        .owner(
            "foreign-goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Create {
                    conversation_id: foreign,
                },
                position: None,
                tell_thread: false,
                fields: GoalFields {
                    title: "Review the other sample".into(),
                    objective: "Verify the other sample's result.".into(),
                    status: GoalStatus::Active,
                    progress: None,
                    next_step: None,
                },
            }),
        )
        .await
        .unwrap()
        .goal
        .unwrap()
        .id;
    let goal = LedgerGoalId(Uuid::new_v4());
    let create_goal = task_goal(&lab, goal).await;
    let work = read(&lab).await;
    for (id, source, target, error) in [
        (
            "foreign-source",
            foreign_source,
            goal,
            ResourceError::Conflict("ledger_source_not_current"),
        ),
        (
            "foreign-goal",
            lab.input,
            foreign_goal,
            ResourceError::NotFound,
        ),
    ] {
        let changes = vec![
            create_goal.clone(),
            follow_on(create("valid-prefix"), goal, lab.input),
            follow_on(create("rejected"), target, source),
        ];
        reject(&lab, id, batch(&work, changes, None), error).await;
    }
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_rejects_incorrect_source_run_without_writes() {
    let lab = trusted_lab().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let create_goal = task_goal(&lab, goal).await;
    let changes = vec![create_goal, follow_on(create("sample"), goal, lab.input)];
    let LedgerCommand::WorkCommit(mut command) = batch(&read(&lab).await, changes, None) else {
        unreachable!()
    };
    command.source_run_id = Uuid::new_v4();
    reject(
        &lab,
        "wrong-run",
        LedgerCommand::WorkCommit(command),
        ResourceError::Conflict("ledger_turn_not_current"),
    )
    .await;
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_rejects_stale_source_without_writes() {
    let mut lab = trusted_lab().await;
    let stale = lab.input;
    let current = composer_input(&lab, &lab.c, "Review the updated sample report.").await;
    lab.next_turn("new-mandate").await;
    assert_eq!(lab.input, current);
    let goal = LedgerGoalId(Uuid::new_v4());
    let create_goal = task_goal(&lab, goal).await;
    let changes = vec![
        create_goal,
        follow_on(create("valid-prefix"), goal, current),
        follow_on(create("stale"), goal, stale),
    ];
    reject(
        &lab,
        "stale-source",
        batch(&read(&lab).await, changes, None),
        ResourceError::Conflict("ledger_source_not_current"),
    )
    .await;
    lab.finish().await;
}

#[tokio::test]
async fn work_contract_rejects_edited_source_without_writes() {
    let lab = trusted_lab().await;
    lab.store()
        .revise_owner_message(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            &MessageId(lab.input),
            &MessageRevisionRequest {
                request_key: "edit-mandate".into(),
                kind: MessageRevisionKind::Edit,
                text: Some("Review the sample without drafting a report.".into()),
                source: MessageRevisionSource::Web,
                expected_revision: None,
                part: false,
            },
        )
        .await
        .unwrap();
    reject_current_source(&lab, "edited-source").await;
    lab.finish().await;
}
