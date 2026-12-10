use super::*;
use crate::{
    ledger::tests_task_center::seed_tasks, production_runtime::ledger_fixture::LedgerCase,
};

#[tokio::test]
async fn signal_pages_count_past_preview_caps_using_task_and_dependency_indexes() {
    let case = LedgerCase::new().await;
    let conversation = case.conversation("Synthetic-neglect-planning").await;
    let owner = case.owner().to_string();
    let c = conversation.to_string();
    case.store()
        .ledger_enroll(case.browser(), case.owner(), &conversation, true)
        .await
        .unwrap();
    seed_tasks(&case, &conversation, 1, 5_017).await;
    sqlx::query("INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,kind,
        description,upstream_task_id,state,created_ms,updated_ms)
        SELECT printf('80000000-0000-4000-8000-%012d',number),owner_id,conversation_id,id,'synthetic',
          'task_outcome','Wait for upstream','10000000-0000-4000-8000-000000000001','waiting',100,100
        FROM ledger_tasks WHERE conversation_id=? AND number>1")
        .bind(&c).execute(&case.store().pool).await.unwrap();
    let now = lab_now();
    let mut tx = case.store().pool.begin().await.unwrap();
    let scope =
        serde_json::to_string(&conversation_scope(&mut tx, &owner, None).await.unwrap()).unwrap();
    let mut plan = Vec::new();
    for statement in statements() {
        let explain = format!("EXPLAIN QUERY PLAN {statement}");
        let query = sqlx::query_as::<_, (i64, i64, i64, String)>(&explain)
            .bind(&owner)
            .bind(now)
            .bind(&scope)
            .bind(Option::<&str>::None)
            .bind(CUT_RELEASE_SLACK_MS)
            .bind(OCCURRENCE_GRACE_MS)
            .bind(OBJECTIVE_GRACE_MS)
            .bind(STARTING_MS)
            .bind(CODEX_RUNNING_MS)
            .bind(CLAUDE_RUNNING_MS)
            .bind(OBSERVATION_SPACING_MS)
            .bind("[]");
        let query = if statement.contains("?13") {
            query.bind(STALE_ARCHIVE_MS)
        } else {
            query
        };
        plan.extend(
            query
                .fetch_all(&mut *tx)
                .await
                .unwrap()
                .into_iter()
                .map(|plan| plan.3),
        );
    }
    for index in [
        "ledger_tasks_by_conversation",
        "ledger_dependencies_by_task",
        "reasoning_inbox_active_sequence",
    ] {
        assert!(
            plan.iter().any(|step| step.contains(index)),
            "missing {index}: {plan:?}"
        );
    }
    let query = SignalListQuery {
        limit: Some(2),
        ..Default::default()
    };
    let start = std::time::Instant::now();
    let first = list(&mut tx, &owner, now, &query, "[]").await.unwrap();
    let elapsed = start.elapsed();
    eprintln!("5,017 tasks with 5,016 signals: {elapsed:?}");
    assert!(elapsed < std::time::Duration::from_secs(5), "{elapsed:?}");
    assert_eq!((first.total, first.rows.len()), (5_016, 2));
    let next = SignalListQuery {
        cursor: first.next_cursor.clone(),
        ..query
    };
    let second = list(&mut tx, &owner, now, &next, "[]").await.unwrap();
    assert_ne!(first.rows[1].key, second.rows[0].key);
    assert_eq!(first.total, second.total);
    tx.commit().await.unwrap();
    sqlx::query("UPDATE ledger_tasks SET control='paused',paused_by='owner' WHERE number=2")
        .execute(&case.store().pool)
        .await
        .unwrap();
    let mut tx = case.store().pool.begin().await.unwrap();
    assert_eq!(
        list(&mut tx, &owner, now, &next, "[]").await,
        Err(crate::ledger::task_center::page::STALE)
    );
    tx.commit().await.unwrap();
    case.finish().await;
}
