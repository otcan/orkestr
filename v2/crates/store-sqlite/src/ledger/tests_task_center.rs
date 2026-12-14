use super::tests_fixture::*;
use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;
use orkestr_v2_contracts::{
    task_center::{TaskCenterState, TaskListQuery, ThreadListQuery},
    SidebarKey,
};

#[path = "tests_task_center/counters.rs"]
mod counters;
#[path = "tests_task_center/goals.rs"]
mod goals;

pub(super) async fn seed_tasks(
    case: &LedgerCase,
    conversation: &ConversationId,
    start: i64,
    end: i64,
) {
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT ?3 UNION ALL SELECT i+1 FROM n WHERE i<?4)
         INSERT INTO ledger_tasks(id,owner_id,conversation_id,number,task_key,title,outcome,
             acceptance,lifecycle,control,priority,revision,created_by,created_ms,updated_ms)
         SELECT printf('10000000-0000-4000-8000-%012d',i),?1,?2,i,'task-'||i,'Synthetic task',
             'Synthetic outcome','Synthetic criteria','active','enabled',1,1,'agent',100,100 FROM n",
    )
    .bind(case.owner().to_string())
    .bind(conversation.to_string())
    .bind(start)
    .bind(end)
    .execute(&case.store().pool)
    .await
    .unwrap();
}

async fn seed_requests(case: &LedgerCase, conversation: &ConversationId, start: i64, end: i64) {
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT ?3 UNION ALL SELECT i+1 FROM n WHERE i<?4)
         INSERT INTO ledger_requests(id,owner_id,conversation_id,number,request_key,kind,
             question,after_answer,blocking,state,revision,delivery,created_ms,updated_ms)
         SELECT printf('20000000-0000-4000-8000-%012d',i),?1,?2,i,'request-'||i,'information',
             'Synthetic question','Continue.',0,'open',1,'web_only',100,100 FROM n",
    )
    .bind(case.owner().to_string())
    .bind(conversation.to_string())
    .bind(start)
    .bind(end)
    .execute(&case.store().pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn task_center_counts_past_legacy_caps_and_pages_priority_ties() {
    let case = LedgerCase::new().await;
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let conversation = case.conversation("Synthetic-tasks").await;
    let unrelated = case.conversation("Unrelated-activity").await;
    seed_tasks(&case, &conversation, 1, 5_017).await;
    seed_requests(&case, &conversation, 1, 221).await;
    sqlx::query("UPDATE ledger_tasks SET priority=3 WHERE number=1")
        .execute(&store.pool)
        .await
        .unwrap();

    let result = store.task_center_counters(browser, owner).await.unwrap();
    assert!(result.counters.exact);
    assert_eq!(result.counters.total, 5_017);
    assert_eq!(result.counters.unknown, 5_017);
    assert_eq!(result.counters.needs_you, 221);
    assert_eq!(result.counters.working, 0);
    assert_eq!(result.counters.completed, 0);

    let query = TaskListQuery {
        status: Some(TaskCenterState::Unknown),
        conversation: Some(conversation),
        limit: Some(2),
        ..Default::default()
    };
    let first = store
        .task_center_tasks(browser, owner, &query)
        .await
        .unwrap();
    let numbers = |page: &orkestr_v2_contracts::task_center::TaskListPage| {
        page.rows
            .iter()
            .map(|row| row.task_number)
            .collect::<Vec<_>>()
    };
    assert_eq!(numbers(&first), [1, 5_017]);
    assert_eq!(first.total, 5_017);
    assert!(first.truncated);
    let unknown = &first.rows[0];
    assert_eq!(unknown.status, None);
    assert_eq!(unknown.waiting_for, None);
    assert_eq!(unknown.responsible, None);
    assert_eq!(unknown.last_progress_ms, None);
    assert_eq!(unknown.evidence, None);
    assert_eq!(unknown.objective.as_deref(), Some("Synthetic outcome"));
    assert_eq!(
        unknown.completion_criteria.as_deref(),
        Some("Synthetic criteria")
    );

    let next = TaskListQuery {
        cursor: first.next_cursor.clone(),
        ..query.clone()
    };
    let second = store
        .task_center_tasks(browser, owner, &next)
        .await
        .unwrap();
    assert_eq!(numbers(&second), [5_016, 5_015]);
    assert_eq!(second.total, first.total);
    assert_eq!(
        store
            .task_center_tasks(browser, owner, &next)
            .await
            .unwrap(),
        second
    );
    let different_filter = TaskListQuery {
        status: None,
        ..next.clone()
    };
    assert_eq!(
        store
            .task_center_tasks(browser, owner, &different_filter)
            .await,
        Err(ResourceError::Conflict("task_center_cursor_stale"))
    );
    sqlx::query("INSERT INTO ledger_events(owner_id,conversation_id,entity,entity_id,entity_revision,event,actor,channel,occurred_ms)
                 VALUES(?,?,'task',?,1,'task.checkpointed','agent','agent',100)")
        .bind(owner.to_string())
        .bind(unrelated.to_string())
        .bind(Uuid::new_v4().to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    assert_ne!(
        store
            .task_center_counters(browser, owner)
            .await
            .unwrap()
            .snapshot_revision,
        result.snapshot_revision
    );
    assert_eq!(
        store
            .task_center_tasks(browser, owner, &next)
            .await
            .unwrap(),
        second
    );

    let all = TaskListQuery {
        status: None,
        ..query
    };
    let first_all = store.task_center_tasks(browser, owner, &all).await.unwrap();
    let second_all = store
        .task_center_tasks(
            browser,
            owner,
            &TaskListQuery {
                cursor: first_all.next_cursor.clone(),
                ..all
            },
        )
        .await
        .unwrap();
    assert_eq!(numbers(&first_all), numbers(&first));
    assert_eq!(numbers(&second_all), numbers(&second));
    case.finish().await;
}

#[tokio::test]
async fn task_center_uses_sidebar_visibility_and_lists_unenrolled_threads() {
    let case = LedgerCase::new().await;
    let (store, browser, owner) = (case.store(), case.browser(), case.owner());
    let visible = case.conversation("Visible").await;
    let hidden = case.conversation("Hidden").await;
    let archived = case.conversation("Archived").await;
    let descendant = case.conversation("Archived-descendant").await;
    for (number, conversation) in [&visible, &hidden, &archived, &descendant]
        .into_iter()
        .enumerate()
    {
        let n = number as i64 + 1;
        seed_tasks(&case, conversation, n, n).await;
        seed_requests(&case, conversation, n, n).await;
        goals::seed(&case, conversation).await;
    }
    store
        .set_sidebar_hidden(browser, owner, &SidebarKey::V2(hidden.clone()), true, None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO whatsapp_chat_provisions(owner_id,request_key,conversation_id,name,v1_thread_id,
             remote_thread_id,stage,archived,created_at_ms,updated_at_ms)
         VALUES(?,?,?,'Fixture','fixture-archived',?,6,1,100,100)",
    )
    .bind(owner.to_string())
    .bind(Uuid::new_v4().to_string())
    .bind(archived.to_string())
    .bind(Uuid::new_v4().to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO conversation_lineage(owner_id,conversation_id,source_instance,source_thread_id,
             source_parent_thread_id,recorded_at_ms)
         VALUES(?,?,'fixture','fixture-child','fixture-archived',100)",
    )
    .bind(owner.to_string())
    .bind(descendant.to_string())
    .execute(&store.pool)
    .await
    .unwrap();
    for index in 0..55 {
        let conversation = case.conversation(&format!("Visible-fixture-{index}")).await;
        goals::seed(&case, &conversation).await;
    }

    goals::verify_visibility(&case, &visible, [&hidden, &archived, &descendant]).await;

    let sidebar = store.sidebar_conversations(browser, owner).await.unwrap();
    let tasks = store
        .task_center_tasks(browser, owner, &TaskListQuery::default())
        .await
        .unwrap();
    let counts = store
        .task_center_counters(browser, owner)
        .await
        .unwrap()
        .counters;
    assert_eq!((counts.total, counts.needs_you, counts.unknown), (1, 1, 1));
    assert_eq!(tasks.rows[0].conversation.id, visible);
    for conversation in [hidden, archived, descendant] {
        assert!(sidebar.hidden.contains(&format!("v2:{conversation}")));
        let query = TaskListQuery {
            conversation: Some(conversation),
            ..Default::default()
        };
        assert_eq!(
            store.task_center_tasks(browser, owner, &query).await,
            Err(ResourceError::NotFound)
        );
    }
    let first = store
        .task_center_threads(browser, owner, &ThreadListQuery::default())
        .await
        .unwrap();
    assert_eq!(first.rows.len(), 50);
    assert_eq!(first.total, 57);
    let second = store
        .task_center_threads(
            browser,
            owner,
            &ThreadListQuery {
                cursor: first.next_cursor.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second.rows.len(), 7);
    let again = store
        .task_center_threads(
            browser,
            owner,
            &ThreadListQuery {
                cursor: first.next_cursor.clone(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second, again);
    assert_eq!(second.total, first.total);
    assert!(second.next_cursor.is_none());
    let mut rows = first.rows.iter().chain(&second.rows);
    for summary in rows.clone() {
        assert!(!summary.enrolled);
        assert!(summary.enrollment_source.is_none());
        assert!(!sidebar
            .hidden
            .contains(&format!("v2:{}", summary.conversation.id)));
    }
    let summary = rows.find(|row| row.conversation.id == visible).unwrap();
    assert_eq!(summary.counters, counts);
    assert_eq!(summary.objective.as_deref(), Some("Synthetic outcome"));
    assert_eq!(summary.blockers, ["Synthetic question"]);
    let enrollments: i64 = sqlx::query_scalar("SELECT count(*) FROM ledger_enrollments")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(enrollments, 0);
    case.finish().await;
}

#[tokio::test]
async fn task_center_review_expiry_and_runtime_changes_share_a_snapshot() {
    let lab = Lab::new().await;
    let (store, browser, owner) = (lab.store(), lab.case.browser(), lab.case.owner());
    let task = lab.task("review").await;
    let review = lab
        .open(
            "review",
            RequestOpen {
                request_kind: RequestKind::Review,
                context: Some("Draft result is available".into()),
                ..ask("review", Some(task))
            },
        )
        .await;
    let summary = || store.task_center_counters(browser, owner);
    let before = summary().await.unwrap();
    assert_eq!(
        (before.counters.ready_for_review, before.counters.needs_you),
        (1, 1)
    );

    // Expiry is derived from the read clock, with no ledger sweep or write.
    let cutoff = now_ms() + 10_000;
    sqlx::query("UPDATE ledger_requests SET expires_ms=? WHERE id=?")
        .bind(cutoff)
        .bind(review.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    let mut tx = store.pool.begin().await.unwrap();
    for (sample, expected) in [(cutoff - 1, (1, 1, 0)), (cutoff, (0, 0, 1))] {
        let counts = super::task_center::counters_at(&mut tx, owner, sample)
            .await
            .unwrap();
        assert_eq!(
            (counts.needs_you, counts.ready_for_review, counts.working),
            expected
        );
    }
    tx.commit().await.unwrap();
    let state: String = sqlx::query_scalar("SELECT state FROM ledger_requests WHERE id=?")
        .bind(review.id.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(state, "open");

    let expiry = now_ms();
    sqlx::query("UPDATE ledger_requests SET expires_ms=? WHERE id=?")
        .bind(expiry)
        .bind(review.id.to_string())
        .execute(&store.pool)
        .await
        .unwrap();
    let working = summary().await.unwrap();
    let query = TaskListQuery::default();
    let task_page = || store.task_center_tasks(browser, owner, &query);
    let working_row = &task_page().await.unwrap().rows[0];
    assert_eq!(
        working_row.active_run_id,
        Some(lab.case.running_run(&lab.c).await.0)
    );
    lab.case.finish_turn(&lab.c, "projection-runtime").await;
    let finished = summary().await.unwrap();
    assert_eq!(
        (finished.counters.completed, finished.counters.stalled),
        (0, 1)
    );
    assert_ne!(working.snapshot_revision, finished.snapshot_revision);
    assert!(task_page().await.unwrap().rows[0].active_run_id.is_none());
    assert_eq!(finished.counters.needs_you, 0);
    assert!(store
        .ledger_enrollment(browser, owner, &lab.c)
        .await
        .unwrap());
    lab.finish().await;
}

#[tokio::test]
async fn task_center_rejects_another_owner_or_non_browser_credentials() {
    let case = LedgerCase::new().await;
    let (store, owner) = (case.store(), case.owner());
    let other = OwnerId(Uuid::new_v4());
    for (credential, owner) in [
        (case.token(), owner),
        (case.adapter(), owner),
        (case.browser(), &other),
    ] {
        assert_eq!(
            store.task_center_counters(credential, owner).await,
            Err(ResourceError::Unauthorized)
        );
        assert_eq!(
            store
                .task_center_tasks(credential, owner, &TaskListQuery::default())
                .await,
            Err(ResourceError::Unauthorized)
        );
        assert_eq!(
            store
                .task_center_threads(credential, owner, &ThreadListQuery::default())
                .await,
            Err(ResourceError::Unauthorized)
        );
    }
    case.finish().await;
}

#[tokio::test]
async fn task_center_review_requires_an_answer_and_recorded_completion() {
    let lab = Lab::new().await;
    let (store, browser, owner) = (lab.store(), lab.case.browser(), lab.case.owner());
    let task = lab.task("owner-review").await;
    lab.agent(
        "review-checkpoint",
        LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: None,
            checkpoint: "Synthetic draft ready to review".into(),
            next_step: None,
        }),
    )
    .await
    .unwrap();
    let review = lab
        .open(
            "owner-review",
            RequestOpen {
                request_kind: RequestKind::Review,
                ..ask("check-result", Some(task))
            },
        )
        .await;
    let complete = LedgerCommand::TaskComplete(TaskComplete {
        task_id: task,
        expected_revision: None,
        summary: "Reviewed synthetic result".into(),
        evidence: vec![Evidence {
            kind: EvidenceKind::Link,
            reference: "https://example.invalid/synthetic-result".into(),
            sha256: None,
            validation: "Owner reviewed the draft".into(),
        }],
    });
    let row = || async {
        store
            .task_center_tasks(browser, owner, &TaskListQuery::default())
            .await
            .unwrap()
            .rows
            .remove(0)
    };
    let pending = row().await;
    assert_eq!(pending.state, TaskCenterState::ReadyForReview);
    assert_eq!(pending.request_ids, [review.id]);
    assert_eq!(pending.responsible.as_deref(), Some("owner"));
    assert_eq!(
        lab.owner("complete-too-soon", complete.clone()).await,
        Err(ResourceError::Conflict("ledger_open_requests"))
    );
    lab.owner(
        "accept-review",
        respond(review.id, review.revision, text("Approved")),
    )
    .await
    .unwrap();
    assert_ne!(row().await.state, TaskCenterState::Completed);
    lab.owner("complete-after-review", complete).await.unwrap();
    let done = row().await;
    assert_eq!(done.state, TaskCenterState::Completed);
    assert_eq!(done.evidence.unwrap().len(), 1);
    assert!(done.last_progress_ms.is_some());
    lab.finish().await;
}
