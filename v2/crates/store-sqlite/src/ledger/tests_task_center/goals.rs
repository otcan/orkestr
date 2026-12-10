use super::*;
use orkestr_v2_contracts::task_center::GoalListQuery;
use std::collections::HashSet;

pub(super) async fn seed(case: &LedgerCase, conversation: &ConversationId) {
    let state = GoalState {
        title: "Synthetic goal".into(),
        ..GoalState::default()
    };
    sqlx::query(
        "INSERT INTO ledger_goals(id,owner_id,conversation_id,state,revision,last_actor)
        VALUES(?,?,?,?,1,'owner')",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(case.owner().to_string())
    .bind(conversation.to_string())
    .bind(serde_json::to_string(&state).unwrap())
    .execute(&case.store().pool)
    .await
    .unwrap();
}

pub(super) async fn verify_visibility(
    case: &LedgerCase,
    visible: &ConversationId,
    unlisted: [&ConversationId; 3],
) {
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let goals = store
        .task_center_goals_all(browser, owner, &GoalListQuery::default())
        .await
        .unwrap();
    assert_eq!(
        (goals.rows.len(), goals.total, goals.truncated),
        (50, 56, true)
    );
    let rest = store
        .task_center_goals_all(
            browser,
            owner,
            &GoalListQuery {
                cursor: goals.next_cursor,
                ..GoalListQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        (rest.rows.len(), rest.total, rest.truncated),
        (6, 56, false)
    );
    let goal_threads: HashSet<_> = goals
        .rows
        .iter()
        .chain(&rest.rows)
        .map(|row| row.conversation.id.clone())
        .collect();
    assert_eq!(goal_threads.len(), 56);
    assert!(goal_threads.contains(visible));
    for conversation in unlisted {
        assert!(!goal_threads.contains(conversation));
    }
    assert_eq!(
        store
            .task_center_goals_all(browser, &OwnerId(Uuid::new_v4()), &GoalListQuery::default())
            .await,
        Err(ResourceError::Unauthorized)
    );
}
