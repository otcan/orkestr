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

#[tokio::test]
async fn goal_thread_facets_are_search_scoped_and_decisions_page_first() {
    use orkestr_v2_contracts::task_center::{GoalThreadCounts, GoalThreadFilter};

    let case = LedgerCase::new().await;
    let ordinary = case.conversation("Synthetic-ordinary").await;
    let urgent = case.conversation("Synthetic-urgent").await;
    let empty = case.conversation("Synthetic-empty").await;
    let hidden = case.conversation("Synthetic-hidden").await;
    for conversation in [&ordinary, &urgent, &hidden] {
        seed(&case, conversation).await;
    }
    super::seed_requests(&case, &urgent, 1, 1).await;
    sqlx::query(
        "INSERT INTO ledger_goal_proposals(request_id,goal_id,objective,recommendation)
         SELECT r.id,g.id,'Synthetic outcome','Verify the sample'
         FROM ledger_goals g JOIN ledger_requests r USING (owner_id,conversation_id)
         WHERE g.conversation_id=?",
    )
    .bind(urgent.to_string())
    .execute(&case.store().pool)
    .await
    .unwrap();
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    store
        .set_sidebar_hidden(browser, owner, &SidebarKey::V2(hidden), true, None)
        .await
        .unwrap();
    let mut query = ThreadListQuery {
        goals: Some(GoalThreadFilter::All),
        search: Some("synthetic".into()),
        limit: Some(1),
        ..Default::default()
    };
    let counts = GoalThreadCounts {
        all: 3,
        with_goals: 2,
        decision_needed: 1,
        no_goal_yet: 1,
    };
    for conversation in [&urgent, &ordinary, &empty] {
        let page = store
            .task_center_threads(browser, owner, &query)
            .await
            .unwrap();
        assert_eq!(page.total, counts.all);
        assert_eq!(page.goal_counts.as_ref(), Some(&counts));
        assert_eq!(&page.rows[0].conversation.id, conversation);
        query.cursor = page.next_cursor;
    }
    assert!(query.cursor.is_none());
    query.goals = Some(GoalThreadFilter::NoGoalYet);
    let page = store
        .task_center_threads(browser, owner, &query)
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.goal_counts.as_ref(), Some(&counts));
    assert_eq!(page.rows[0].conversation.id, empty);
    query.search = Some("urgent".into());
    let page = store
        .task_center_threads(browser, owner, &query)
        .await
        .unwrap();
    assert_eq!(page.total, 0);
    assert_eq!(
        page.goal_counts.unwrap(),
        GoalThreadCounts {
            all: 1,
            with_goals: 1,
            decision_needed: 1,
            no_goal_yet: 0,
        }
    );
    case.finish().await;
}
