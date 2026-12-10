use super::*;

#[tokio::test]
async fn field_actor_references_follow_the_callers_conversation_scope() {
    let lab = Lab::new().await;
    let task = lab.task("notes").await;
    let subject = task_subject(task);
    let other = lab.case.conversation("Other-owner-conversation").await;

    let responsible = |rev, conversation_id| {
        fields(
            subject,
            rev,
            json!({"responsible":{"kind":"agent","conversation_id":conversation_id}}),
        )
    };
    let wait = |rev, conversation_id| {
        fields(
            subject,
            rev,
            json!({"wait":{"kind":"conditions","conditions":[{
                "condition":"Review is ready","reason":"Review is required",
                "actor":{"kind":"thread","conversation_id":conversation_id}
            }]}}),
        )
    };
    assert_eq!(
        lab.agent("agent-other-responsible", responsible(1, other.clone()))
            .await,
        Err(ResourceError::NotFound)
    );
    assert_eq!(
        lab.agent("agent-other-wait", wait(1, other.clone())).await,
        Err(ResourceError::NotFound)
    );
    assert!(
        lab.agent("agent-local-responsible", responsible(1, lab.c.clone()))
            .await
            .unwrap()
            .applied
    );
    assert!(
        lab.agent("agent-local-wait", wait(2, lab.c.clone()))
            .await
            .unwrap()
            .applied
    );
    assert_eq!(
        lab.owner(
            "owner-missing-wait",
            wait(3, ConversationId(Uuid::new_v4()))
        )
        .await,
        Err(ResourceError::NotFound)
    );
    assert!(
        lab.owner("owner-other-responsible", responsible(3, other.clone()))
            .await
            .unwrap()
            .applied
    );
    assert!(
        lab.owner("owner-other-wait", wait(4, other.clone()))
            .await
            .unwrap()
            .applied
    );
    assert_eq!(
        lab.agent("agent-reasserts-owner-wait", wait(5, other.clone()))
            .await,
        Err(ResourceError::NotFound)
    );
    let before = inspect(&lab, subject).await.fields;
    lab.agent(
        "agent-advisory-only",
        fields(subject, 5, json!({"next_check":{"kind":"no_check_needed"}})),
    )
    .await
    .unwrap();
    let after = inspect(&lab, subject).await.fields;
    assert_eq!(after.responsible, before.responsible);
    assert_eq!(after.wait, before.wait);
    lab.finish().await;
}

#[tokio::test]
async fn a_goal_cannot_be_linked_from_a_goal_subject() {
    let lab = Lab::new().await;
    let id = goal(&lab).await;
    let subject = WorkSubject::Goal { id };
    let link = fields(subject, 1, json!({"goal":{"kind":"linked","goal_id":id}}));
    assert_eq!(
        lab.owner("goal-link", link).await,
        Err(ResourceError::Invalid)
    );
    assert_eq!(inspect(&lab, subject).await.revision, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_task_goal_link_requires_the_conversation_to_enable_goals() {
    let lab = Lab::new().await;
    let id = goal(&lab).await;
    let subject = task_subject(lab.task("notes").await);
    let link = fields(subject, 1, json!({"goal":{"kind":"linked","goal_id":id}}));
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap();
    assert_eq!(
        lab.agent("agent-disabled-link", link.clone()).await,
        Err(ResourceError::Conflict("ledger_goals_disabled"))
    );
    assert_eq!(
        lab.owner("owner-disabled-link", link.clone()).await,
        Err(ResourceError::Conflict("ledger_goals_disabled"))
    );
    assert_eq!(inspect(&lab, subject).await.revision, 1);
    lab.store()
        .set_task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c, true)
        .await
        .unwrap();
    assert!(lab.owner("enabled-link", link).await.unwrap().applied);
    assert_eq!(
        inspect(&lab, subject).await.fields.goal,
        GoalLink::Linked { goal_id: id }
    );
    lab.finish().await;
}
