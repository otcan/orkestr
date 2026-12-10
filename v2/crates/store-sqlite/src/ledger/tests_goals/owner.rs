use super::*;

fn owner_set(target: GoalSetTarget, objective: &str) -> LedgerCommand {
    LedgerCommand::GoalSet(GoalSet {
        target,
        position: None,
        tell_thread: false,
        fields: GoalFields {
            title: "Maintain sample coverage".into(),
            objective: objective.into(),
            status: GoalStatus::Active,
            progress: None,
            next_step: None,
        },
    })
}

#[tokio::test]
async fn goal_set_audits_owner_actions_and_supersedes_proposals_on_scope_edits() {
    let lab = Lab::new().await;
    let create = owner_set(
        GoalSetTarget::Create {
            conversation_id: lab.c.clone(),
        },
        "Two verified samples are available",
    );
    let first = lab.owner("set", create.clone()).await.unwrap();
    let id = first.goal.unwrap().id;
    assert!(lab.owner("set", create).await.unwrap().duplicate);
    enabled(&lab, true).await.unwrap();
    let pending = lab
        .agent("propose", proposal(id, "Add a third sample"))
        .await
        .unwrap()
        .request
        .unwrap();
    let edit = owner_set(
        GoalSetTarget::Edit {
            goal_id: id,
            expected_revision: Some(2),
        },
        "Two verified samples with receipts are available",
    );
    let edited = lab.owner("edit", edit).await.unwrap().goal.unwrap();
    assert_eq!(edited.revision, 3);
    let goal = page(&lab).await.goals.remove(0);
    assert!(goal.state.owner_authored);
    assert!(goal.pending_decision.is_none());
    assert_eq!(goal.latest_decision.unwrap().state, RequestState::Cancelled);
    let late = lab
        .owner("answer-old", respond(pending.id, 1, choose("approve")))
        .await
        .unwrap();
    assert!(!late.applied);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events WHERE event='goal.set' AND actor='owner' AND agent_run_id IS NULL").await,
        2
    );
    let new = lab
        .agent(
            "new-proposal",
            proposal(id, "Publish two independently verified samples"),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let before = page(&lab).await.goals.remove(0);
    assert_ne!(
        before.state.objective.as_deref(),
        Some("Publish two independently verified samples")
    );
    lab.owner("approve-new", respond(new.id, 1, choose("approve")))
        .await
        .unwrap();
    let after = page(&lab).await.goals.remove(0);
    assert_eq!(
        after.state.objective.as_deref(),
        Some("Publish two independently verified samples")
    );
    assert!(after.state.owner_authored);
    lab.finish().await;
}

#[tokio::test]
async fn goals_keep_dense_priority_across_agent_adds_and_owner_moves() {
    let lab = Lab::new().await;
    let add = || GoalSetTarget::Create {
        conversation_id: lab.c.clone(),
    };
    let first = lab
        .owner("first", owner_set(add(), "First outcome"))
        .await
        .unwrap()
        .goal
        .unwrap()
        .id;
    enabled(&lab, true).await.unwrap();
    let agent_goal = LedgerGoalId(Uuid::new_v4());
    lab.agent(
        "agent-goal",
        update(agent_goal, json!({"title":"Sample audit"})),
    )
    .await
    .unwrap();
    let last = lab
        .owner("last", owner_set(add(), "Last outcome"))
        .await
        .unwrap()
        .goal
        .unwrap()
        .id;
    let positions = |goals: Vec<LedgerGoal>| {
        goals
            .into_iter()
            .map(|goal| (goal.id, goal.state.priority.unwrap()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        positions(page(&lab).await.goals),
        [(first, 1), (agent_goal, 2), (last, 3)]
    );
    let LedgerCommand::GoalSet(mut main) = owner_set(
        GoalSetTarget::Edit {
            goal_id: last,
            expected_revision: Some(1),
        },
        "Last outcome",
    ) else {
        unreachable!()
    };
    main.position = Some(1);
    lab.owner("prioritize", LedgerCommand::GoalSet(main))
        .await
        .unwrap();
    let agent = lab
        .store()
        .ledger_agent_snapshot(&lab.grant, &lab.c)
        .await
        .unwrap();
    assert_eq!(
        positions(agent.goals),
        [(last, 1), (first, 2), (agent_goal, 3)]
    );
    let authored = page(&lab).await.goals;
    assert_eq!(
        authored
            .iter()
            .map(|goal| goal.revision)
            .collect::<Vec<_>>(),
        [2, 2, 2]
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_goal_events WHERE event='goal.reordered'")
            .await,
        2
    );
    lab.finish().await;
}

#[tokio::test]
async fn goal_notice_is_delivered_once_by_the_next_existing_deep_turn() {
    let lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "turn-1").await;
    let LedgerCommand::GoalSet(mut create) = owner_set(
        GoalSetTarget::Create {
            conversation_id: lab.c.clone(),
        },
        "A durable result",
    ) else {
        unreachable!()
    };
    create.tell_thread = true;
    let inputs = lab.count("SELECT count(*) FROM messages").await;
    let runs = lab.count("SELECT count(*) FROM production_runs").await;
    lab.owner("mark", LedgerCommand::GoalSet(create))
        .await
        .unwrap();
    assert_eq!(lab.count("SELECT count(*) FROM messages").await, inputs);
    assert_eq!(
        lab.count("SELECT count(*) FROM production_runs").await,
        runs
    );
    assert_eq!(page(&lab).await.goals[0].state.notify_revision, Some(1));
    for (key, expected) in [("notice", true), ("no-repeat", false)] {
        lab.message(
            key,
            "Synthetic owner message",
            Some(orkestr_v2_contracts::InputAuthor::Owner),
        )
        .await;
        let text = lab.case.start_turn_text(&lab.c, key).await;
        assert_eq!(text.starts_with(GOAL_CHANGE_NOTE), expected);
        lab.case.finish_turn(&lab.c, key).await;
    }
    assert!(page(&lab).await.goals[0].state.notify_revision.is_none());
    lab.finish().await;
}
