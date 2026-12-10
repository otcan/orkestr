use super::*;

fn owner_set(target: GoalSetTarget, objective: &str) -> LedgerCommand {
    LedgerCommand::GoalSet(GoalSet {
        target,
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
