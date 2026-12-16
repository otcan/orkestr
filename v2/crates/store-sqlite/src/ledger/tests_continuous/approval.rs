use super::{
    audit::pass,
    outcomes::{finish, follow_up, owner_text, status, submit},
    *,
};

#[tokio::test]
async fn continuous_refusal_and_revised_direction_close_the_proposal_without_reasking() {
    for (authority, action, revised) in [
        (
            ActionAuthority::NewOutreach,
            "Contact the reference maintainer",
            false,
        ),
        (
            ActionAuthority::Credentials,
            "Use the private dataset credential",
            true,
        ),
    ] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 24).await;
        let first = "Check the sample manifest";
        let second = "Validate the clean synthetic dataset";
        let priorities = &[first, second, action];
        let mut baseline = pass(
            &lab,
            goal,
            task,
            "baseline",
            IterationKind::Measurement,
            "O",
            priorities,
        )
        .await;
        baseline.iteration.attempted_action = Some(first.into());
        let baseline = submit(&lab, "baseline", baseline).await;
        lab.agent("first-next", next(&baseline)).await.unwrap();
        follow_up(&lab, "after-first").await;
        let classify = |result: &mut ContinuousGoalResult| {
            result
                .iteration
                .action_authority
                .push(RankedActionAuthority {
                    action: action.into(),
                    authority,
                });
        };
        let mut repeated = pass(
            &lab,
            goal,
            task,
            "repeat",
            IterationKind::Measurement,
            "O",
            priorities,
        )
        .await;
        classify(&mut repeated);
        submit(&lab, "repeat", repeated).await;
        let request = lab.detail(task).await.requests.remove(0);
        assert_eq!(request.kind, RequestKind::Approval);
        assert_eq!(
            request.action.as_ref().unwrap().digest,
            crate::digest(action)
        );
        finish(&lab, "held").await;
        let answer = if revised {
            format!(
                "{}@{} answer: Instead: compare only the public manifest.",
                request.short_ref, request.revision
            )
        } else {
            "No.".to_owned()
        };
        owner_text(&lab, &answer, true).await;
        // The retained versioned composer form binds in the background;
        // complete that canonical response before dispatching its owner turn.
        lab.store().ledger_bind_owner_messages(50).await.unwrap();
        if revised {
            let answered = lab.detail(task).await;
            assert_eq!(answered.requests[0].state, RequestState::Declined);
            assert_eq!(answered.responses.len(), 1);
            assert_eq!(
                answered.responses[0].value,
                text("Instead: compare only the public manifest.")
            );
        }
        lab.case.run_queued_turn(&lab.c, "owner-direction").await;
        let mut unchanged = pass(
            &lab,
            goal,
            task,
            "after-answer",
            IterationKind::Measurement,
            "O",
            priorities,
        )
        .await;
        unchanged.iteration.attempted_action = Some(second.into());
        classify(&mut unchanged);
        submit(&lab, "after-answer", unchanged).await;
        let requests = lab.detail(task).await.requests;
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].state, RequestState::Declined);
        assert!(status(&lab).await.owner_question.is_none());
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_goal_iterations WHERE execution_id IS NOT NULL")
                .await,
            1
        );
        assert_eq!(lab.count("SELECT count(*) FROM ledger_responses WHERE validation='accepted' AND json_extract(value,'$.kind')='text'").await, 1);
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_continuations WHERE request_id IS NOT NULL")
                .await,
            i64::from(revised)
        );
        lab.finish().await;
    }
}
