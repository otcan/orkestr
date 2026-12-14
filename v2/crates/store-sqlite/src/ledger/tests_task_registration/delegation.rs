use super::*;

#[tokio::test]
async fn delegated_internal_task_retains_its_relay_author_and_scope() {
    let mut lab = Lab::new().await;
    let message = lab
        .message(
            "internal-delegation",
            "Check the sample internally.",
            Some(InputAuthor::V1Agent),
        )
        .await;
    lab.next_turn("delegated-work").await;
    assert_eq!(lab.input, message);
    let goal_id = goal(&lab, &lab.c, "Review samples").await;
    let task = create("sample-delegated-review");
    let mut owner_registration = task.clone();
    owner_registration.registration = Some(TaskAutoRegistration {
        source_message_id: Some(message),
        goal_id: Some(goal_id),
    });
    assert!(matches!(
        lab.agent(
            "relayed-owner-form",
            LedgerCommand::TaskCreate(owner_registration)
        )
        .await,
        Err(ResourceError::Conflict("ledger_source_not_owner"))
    ));
    let command = LedgerCommand::TaskCreate(task);
    let created = lab
        .agent("delegated-create", command.clone())
        .await
        .unwrap()
        .task
        .unwrap();
    let replay = lab.agent("delegated-create", command).await.unwrap();
    assert!(replay.duplicate && replay.registration_confirmation.is_none());
    let linked = lab
        .agent(
            "delegated-source",
            LedgerCommand::TaskLinkMessage(TaskMessageLink {
                task_id: created.id,
                expected_revision: created.revision,
                message_id: message,
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    let linked = lab
        .agent(
            "delegated-goal",
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: linked.id,
                expected_revision: linked.revision,
                goal_id: Some(goal_id),
            }),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    let (author, origin): (String, String) = sqlx::query_as(
        "SELECT a.author,l.origin FROM ledger_task_message_links l
         JOIN message_authors a ON a.message_id=l.message_id WHERE l.task_id=? AND l.message_id=?",
    )
    .bind(linked.id.to_string())
    .bind(message.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!((author.as_str(), origin.as_str()), ("v1_agent", "agent"));
    let other = lab.case.conversation("Other-sample-thread").await;
    let foreign = goal(&lab, &other, "Foreign goal").await;
    assert!(matches!(
        lab.agent(
            "delegated-cross-thread",
            LedgerCommand::TaskSetGoal(TaskSetGoal {
                task_id: linked.id,
                expected_revision: linked.revision,
                goal_id: Some(foreign),
            })
        )
        .await,
        Err(ResourceError::NotFound)
    ));
    lab.finish().await;
}
