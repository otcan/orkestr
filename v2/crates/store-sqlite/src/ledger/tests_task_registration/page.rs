use super::*;
use orkestr_v2_contracts::SidebarKey;

#[tokio::test]
async fn task_registration_grouped_cursor_keeps_link_truncation_on_its_row() {
    let lab = Lab::new().await;
    let store = lab.store();
    let browser = lab.case.browser();
    let owner = lab.case.owner();
    let other = lab.case.conversation("Other").await;
    let wrong_goal = goal(&lab, &other, "Foreign goal").await;
    let valid_goal = goal(&lab, &lab.c, "Own goal").await;
    let overflow = lab.task("overflow").await;
    let mut create = owner_create(lab.c.clone(), vec![lab.input]);
    create.goal_id = Some(valid_goal);
    let recent = lab
        .owner("recent", LedgerCommand::TaskOwnerCreate(create))
        .await
        .unwrap()
        .task
        .unwrap();
    sqlx::query(
        "INSERT INTO ledger_task_goal_links(owner_id,task_id,goal_id,set_by,set_ms)
                 VALUES(?,?,?,'agent',0)",
    )
    .bind(owner.to_string())
    .bind(overflow.to_string())
    .bind(wrong_goal.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    for n in 0..129 {
        lab.case
            .message(
                &lab.c,
                &format!("linked-{n}"),
                "Fixture",
                Some(InputAuthor::Owner),
                true,
            )
            .await;
    }
    sqlx::query(
        "INSERT INTO ledger_task_message_links(owner_id,message_id,task_id,origin,created_ms)
                 SELECT owner_id,id,?1,'agent',sequence FROM messages
                 WHERE owner_id=?2 AND conversation_id=?3 AND request_key GLOB 'linked-*'",
    )
    .bind(overflow.to_string())
    .bind(owner.to_string())
    .bind(lab.c.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    let query = TaskListQuery {
        limit: Some(1),
        ..TaskListQuery::default()
    };
    let first = store
        .task_center_conversation_tasks(browser, owner, &lab.c, &query)
        .await
        .unwrap();
    assert_eq!(first.total, 2);
    assert_eq!(first.groups[0].goal_id, Some(valid_goal));
    assert_eq!(first.groups[0].tasks[0].task_id, recent.id);
    assert_eq!(first.groups[0].tasks[0].linked_message_ids, vec![lab.input]);
    assert!(first.groups[1].tasks.is_empty());
    assert!(first.truncated);
    let query = TaskListQuery {
        cursor: Some(first.next_cursor.unwrap()),
        ..query
    };
    let second = store
        .task_center_conversation_tasks(browser, owner, &lab.c, &query)
        .await
        .unwrap();
    assert_eq!(second.total, 2);
    assert_eq!(second.groups[0].goal_id, Some(valid_goal));
    assert!(second.groups[0].tasks.is_empty());
    assert_eq!(second.groups[1].title, "No goal");
    let row = &second.groups[1].tasks[0];
    assert_eq!(row.task_id, overflow);
    assert_eq!(row.goal_id, None);
    assert_eq!(row.linked_message_ids.len(), 128);
    assert!(row.linked_messages_truncated);
    assert!(!second.truncated);
    assert!(second.next_cursor.is_none());
    assert!(matches!(
        store
            .task_center_conversation_tasks(browser, owner, &other, &query)
            .await,
        Err(ResourceError::Conflict("task_center_cursor_stale"))
    ));
    store
        .set_sidebar_hidden(browser, owner, &SidebarKey::V2(lab.c.clone()), true, None)
        .await
        .unwrap();
    assert!(matches!(
        store
            .task_center_conversation_tasks(browser, owner, &lab.c, &query)
            .await,
        Err(ResourceError::NotFound)
    ));
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_tasks_for_messages_validates_ids() {
    let lab = Lab::new().await;
    for message_ids in [
        vec![Uuid::nil()],
        (0..101).map(|_| Uuid::new_v4()).collect(),
    ] {
        assert!(matches!(
            lab.store()
                .task_center_tasks_for_messages(
                    lab.case.browser(),
                    lab.case.owner(),
                    &lab.c,
                    &TasksForMessagesQuery { message_ids },
                )
                .await,
            Err(ResourceError::Invalid)
        ));
    }
    lab.finish().await;
}
