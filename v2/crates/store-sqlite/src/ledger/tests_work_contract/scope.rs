use super::*;

async fn durable_counts(lab: &Lab) -> Vec<i64> {
    let mut counts = Vec::new();
    for table in [
        "ledger_tasks",
        "ledger_goals",
        "ledger_task_goal_links",
        "ledger_task_message_links",
        "ledger_task_runs",
        "ledger_work_authority_sources",
        "ledger_work_briefs",
        "ledger_command_receipts",
        "ledger_events",
        "ledger_goal_events",
        "ledger_turn_dispositions",
        "ledger_turn_affected_tasks",
        "ledger_turn_disposition_events",
    ] {
        counts.push(lab.count(&format!("SELECT count(*) FROM {table}")).await);
    }
    counts
}

async fn rejected(lab: &Lab, key: &str, command: LedgerCommand, expected: ResourceError) {
    let counts = durable_counts(lab).await;
    let before = read(lab).await;
    assert_eq!(lab.agent(key, command).await, Err(expected), "{key}");
    assert_eq!(durable_counts(lab).await, counts, "{key}");
    let after = read(lab).await;
    assert_eq!(after.work_revision, before.work_revision, "{key}");
    assert_eq!(after.brief, before.brief, "{key}");
}

async fn acknowledge_scope(lab: &Lab, key: &str) -> Uuid {
    let message = lab
        .case
        .message(
            &lab.c,
            key,
            "Use the revised sample outline.",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    // Record the provider acknowledgement after trusted intake. This fixture
    // exercises the scoped read/commit boundary, not provider delivery.
    sqlx::query(
        "INSERT INTO production_steering(id,owner_id,conversation_id,run_id,request_key,
           semantic_digest,browser_token_hash,message_id,event_id,scope_sequence,
           disposition,state,delivery_hash,written_bytes)
         SELECT ?,m.owner_id,m.conversation_id,?,?,
           'synthetic-digest','synthetic-browser',m.id,e.id,m.sequence,
           'reserved','acknowledged','synthetic-delivery',1
         FROM messages m JOIN events e ON e.message_id=m.id
         WHERE m.id=? AND m.owner_id=? AND m.conversation_id=?",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(lab.run.to_string())
    .bind(key)
    .bind(message.to_string())
    .bind(lab.case.owner().to_string())
    .bind(lab.c.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    sqlx::query("UPDATE reasoning_inbox SET state='consumed',admitted_run_id=? WHERE message_id=?")
        .bind(lab.run.to_string())
        .bind(message.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    message
}

#[tokio::test]
async fn work_read_supplies_original_disposition_input_after_acknowledged_steer() {
    let lab = trusted_lab().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let goal_change = task_goal(&lab, goal).await;
    let stale = read(&lab).await;
    assert_eq!(stale.run_input_message_id, Some(lab.input));
    let steer = acknowledge_scope(&lab, "scope-steer").await;
    let fresh = read(&lab).await;
    assert_eq!(fresh.input_message_id, steer);
    assert_eq!(fresh.work_revision.unwrap().scope_message_id, steer);
    assert_eq!(fresh.run_input_message_id, Some(lab.input));

    let snapshot = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert_eq!(snapshot.input_message_id, fresh.run_input_message_id);
    let mut nested = snapshot.current_work.unwrap();
    nested.observed_ms = fresh.observed_ms;
    assert_eq!(nested, fresh);

    rejected(
        &lab,
        "before-steer-read",
        batch(&stale, vec![brief("Stale scope.")], None),
        ResourceError::Conflict("ledger_revision_conflict"),
    )
    .await;
    rejected(
        &lab,
        "before-steer-source",
        batch(
            &fresh,
            vec![
                brief("This stale source must roll back."),
                goal_change,
                follow_on(create("stale-source"), goal, lab.input),
            ],
            None,
        ),
        ResourceError::Conflict("ledger_source_not_current"),
    )
    .await;

    // Every identity and revision comes from /work, without a second snapshot.
    let next = TurnDispositionRecord {
        run_id: fresh.run_id,
        input_message_id: fresh.run_input_message_id.unwrap(),
        expected_revision: fresh.work_revision.unwrap().run_disposition,
        summary: "Reviewed the revised scope; no work changed.".into(),
        no_change: true,
        unreconciled_reason: None,
        tasks: vec![],
        reconciles: vec![],
    };
    let mut scope_as_run_input = next.clone();
    scope_as_run_input.input_message_id = fresh.input_message_id;
    rejected(
        &lab,
        "steer-is-not-run-input",
        batch(&fresh, vec![], Some(scope_as_run_input)),
        ResourceError::Conflict("ledger_turn_not_current"),
    )
    .await;
    let result = lab
        .agent("read-to-next", batch(&fresh, vec![], Some(next)))
        .await
        .unwrap();
    let disposition = result.turn_disposition.unwrap();
    assert_eq!(disposition.status, "recorded");
    assert_eq!(disposition.input_message_id, lab.input);
    assert_eq!(read(&lab).await.run_input_message_id, Some(lab.input));
    lab.finish().await;
}

#[tokio::test]
async fn work_follow_on_rejects_foreign_sources_goals_and_run_identity() {
    let lab = trusted_lab().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let goal_change = task_goal(&lab, goal).await;
    let other = lab.case.conversation("other-synthetic-thread").await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    let foreign_source = lab
        .case
        .message(
            &other,
            "foreign-source",
            "Prepare the other report.",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    let foreign_goal = lab
        .owner(
            "foreign-goal",
            LedgerCommand::GoalSet(GoalSet {
                target: GoalSetTarget::Create {
                    conversation_id: other,
                },
                position: None,
                tell_thread: false,
                fields: GoalFields {
                    title: "Other synthetic report".into(),
                    objective: "Review the other sample.".into(),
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
    for (key, target, source, error) in [
        (
            "foreign-source",
            goal,
            foreign_source,
            ResourceError::Conflict("ledger_source_not_current"),
        ),
        (
            "foreign-goal",
            foreign_goal,
            lab.input,
            ResourceError::NotFound,
        ),
    ] {
        rejected(
            &lab,
            key,
            batch(
                &read(&lab).await,
                vec![
                    brief("Cross-thread changes must roll back."),
                    goal_change.clone(),
                    follow_on(create(key), target, source),
                ],
                None,
            ),
            error,
        )
        .await;
    }
    let mut wrong_run = batch(
        &read(&lab).await,
        vec![
            brief("A foreign run cannot commit."),
            goal_change,
            follow_on(create("wrong-run"), goal, lab.input),
        ],
        None,
    );
    let LedgerCommand::WorkCommit(command) = &mut wrong_run else {
        unreachable!()
    };
    command.source_run_id = Uuid::new_v4();
    rejected(
        &lab,
        "wrong-run",
        wrong_run,
        ResourceError::Conflict("ledger_turn_not_current"),
    )
    .await;
    lab.finish().await;
}

#[tokio::test]
async fn work_follow_on_rejects_delegated_and_third_party_mandates() {
    let mut lab = Lab::new().await;
    let goal = LedgerGoalId(Uuid::new_v4());
    let goal_change = task_goal(&lab, goal).await;
    for (key, author) in [
        ("delegated-agent", InputAuthor::V1Agent),
        ("relayed-owner", InputAuthor::V1Owner),
        ("third-party", InputAuthor::Member),
    ] {
        lab.message(key, "The owner says to prepare the report.", Some(author))
            .await;
        lab.next_turn(key).await;
        rejected(
            &lab,
            key,
            batch(
                &read(&lab).await,
                vec![
                    brief("Unverified mandates must roll back."),
                    goal_change.clone(),
                    follow_on(create(key), goal, lab.input),
                ],
                None,
            ),
            source::NOT_OWNER,
        )
        .await;
        let recorded: String =
            sqlx::query_scalar("SELECT author FROM message_authors WHERE message_id=?")
                .bind(lab.input.to_string())
                .fetch_one(&lab.store().pool)
                .await
                .unwrap();
        assert_eq!(recorded, author.as_str());
    }
    lab.finish().await;
}
