use super::*;
use sqlx::{Connection, SqliteConnection};

async fn open_fixture_db(f: &Fixture) -> SqliteConnection {
    SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(f.root.join("core.sqlite3")),
    )
    .await
    .unwrap()
}

async fn queue(
    f: &Fixture,
    conversation: &ConversationId,
    request: &ExecutionWindowRequest,
) -> ExecutionWindowQueued {
    f.store
        .enqueue_execution_window_authenticated(BROWSER, conversation, request)
        .await
        .unwrap()
}

async fn replay(
    f: &Fixture,
    conversation: &ConversationId,
    request: &ExecutionWindowRequest,
) -> ExecutionWindowQueued {
    f.store
        .queued_execution_window_authenticated(BROWSER, conversation, request)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn unavailable_source_check_retries_same_intent_and_preserves_fifo() {
    let f = fixture().await;
    let waiting = f.conversation("unavailable").await;
    let head = f.request(&waiting, "retry-head").await;
    let next = f.request(&waiting, "retry-next").await;
    let original = queue(&f, &waiting, &head).await;
    let following = queue(&f, &waiting, &next).await;
    let controller = f.controller(8);
    let mut db = open_fixture_db(&f).await;
    sqlx::query("ALTER TABLE source_admission_fences RENAME TO synthetic_unavailable_fences")
        .execute(&mut db)
        .await
        .unwrap();
    assert!(matches!(
        f.store
            .inspect_execution_window_request_authenticated(BROWSER, &waiting, &head)
            .await,
        Err(RuntimeStoreError::Unavailable)
    ));
    controller.drain_locked(BROWSER).await;
    assert!(controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .is_waiting(&original));
    assert_eq!(replay(&f, &waiting, &head).await, original);
    assert_eq!(replay(&f, &waiting, &next).await, following);

    sqlx::query("ALTER TABLE synthetic_unavailable_fences RENAME TO source_admission_fences")
        .execute(&mut db)
        .await
        .unwrap();
    controller.drain_locked(BROWSER).await;
    assert_eq!(
        replay(&f, &waiting, &head).await,
        original,
        "a wake cannot bypass backoff"
    );
    assert_eq!(replay(&f, &waiting, &next).await, following);
    controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .make_due(&head.input_event_id);
    controller.drain_locked(BROWSER).await;
    let dispatched = replay(&f, &waiting, &head).await;
    assert_eq!(dispatched.state, QueuedWindowState::Dispatched);
    assert_eq!(dispatched.input_event_id, original.input_event_id);
    assert_eq!(dispatched.request_key, original.request_key);
    controller.drain_locked(BROWSER).await;
    assert_eq!(replay(&f, &waiting, &head).await, dispatched);
    assert_eq!(f.windows(&waiting).await, 1);
}

#[tokio::test]
async fn permanent_source_fence_during_backoff_withdraws_without_admission() {
    let f = fixture().await;
    let waiting = f.conversation("fenced-retry").await;
    let request = f.request(&waiting, "fenced-retry").await;
    let controller = f.controller(8);
    let original = queue(&f, &waiting, &request).await;
    let mut db = open_fixture_db(&f).await;
    sqlx::query("UPDATE reasoning_inbox SET state='consumed' WHERE event_id=?")
        .bind(request.input_event_id.to_string())
        .execute(&mut db)
        .await
        .unwrap();
    // WAL readers still see the consumed input, but Core's confirming writer
    // receives SQLITE_BUSY while this separate connection holds the write lock.
    let blocker = db.begin_with("BEGIN IMMEDIATE").await.unwrap();
    controller.drain_locked(BROWSER).await;
    assert!(controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .is_waiting(&original));
    assert_eq!(replay(&f, &waiting, &request).await, original);
    blocker.rollback().await.unwrap();
    controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .make_due(&request.input_event_id);
    controller.drain_locked(BROWSER).await;
    let row = replay(&f, &waiting, &request).await;
    assert_eq!(row.state, QueuedWindowState::Withdrawn);
    assert_eq!(
        row.withdrawal,
        Some(QueuedWindowWithdrawal::InputUnavailable)
    );
    assert_eq!(f.windows(&waiting).await, 0);
}

#[tokio::test]
async fn unavailable_source_checks_stop_at_the_retry_budget() {
    let f = fixture().await;
    let waiting = f.conversation("persistent-unavailable").await;
    let request = f.request(&waiting, "persistent").await;
    let original = queue(&f, &waiting, &request).await;
    let controller = f.controller(8);
    let mut db = open_fixture_db(&f).await;
    sqlx::query("ALTER TABLE source_admission_fences RENAME TO synthetic_unavailable_fences")
        .execute(&mut db)
        .await
        .unwrap();

    for _ in 0..4 {
        controller.drain_locked(BROWSER).await;
        assert_eq!(replay(&f, &waiting, &request).await, original);
        controller
            .queue
            .store_retry
            .lock()
            .unwrap()
            .make_due(&request.input_event_id);
    }
    sqlx::query("CREATE TRIGGER synthetic_withdrawal_blocked BEFORE UPDATE OF withdrawal ON execution_window_queue BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END")
        .execute(&mut db).await.unwrap();
    controller.drain_locked(BROWSER).await;
    let mut restarted = original.clone();
    restarted.request_key.push_str(":retry1");
    assert!(controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .needs_settlement(&original));
    assert!(!controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .needs_settlement(&restarted));
    sqlx::query("DROP TRIGGER synthetic_withdrawal_blocked")
        .execute(&mut db)
        .await
        .unwrap();
    // Even if inspection could now succeed, dispatch has spent its five attempts.
    sqlx::query("ALTER TABLE synthetic_unavailable_fences RENAME TO source_admission_fences")
        .execute(&mut db)
        .await
        .unwrap();
    assert_eq!(replay(&f, &waiting, &request).await, original);
    controller.drain_locked(BROWSER).await;
    assert_eq!(replay(&f, &waiting, &request).await, original);
    controller
        .queue
        .store_retry
        .lock()
        .unwrap()
        .make_due(&request.input_event_id);
    controller.drain_locked(BROWSER).await;
    let withdrawn = replay(&f, &waiting, &request).await;
    assert_eq!(withdrawn.state, QueuedWindowState::Withdrawn);
    assert_eq!(
        withdrawn.withdrawal,
        Some(QueuedWindowWithdrawal::AdmissionRefused)
    );
    controller.drain_locked(BROWSER).await;
    assert_eq!(replay(&f, &waiting, &request).await, withdrawn);
    assert_eq!(f.windows(&waiting).await, 0);
}

#[tokio::test]
async fn withdrawal_rechecks_a_stale_fence_and_propagates_database_failure() {
    let f = fixture().await;
    let waiting = f.conversation("stale-source-fence").await;
    let request = f.request(&waiting, "stale-fence").await;
    let original = queue(&f, &waiting, &request).await;
    let withdraw = || {
        f.store
            .withdraw_ineligible_queued_execution_window_authenticated(
                BROWSER,
                &waiting,
                &request.request_key,
            )
    };
    // The writer's snapshot still sees an eligible input.
    assert!(!withdraw().await.unwrap());
    let mut db = open_fixture_db(&f).await;
    sqlx::query("ALTER TABLE source_admission_fences RENAME TO synthetic_unavailable_fences")
        .execute(&mut db)
        .await
        .unwrap();
    assert_eq!(withdraw().await, Err(RuntimeStoreError::Unavailable));
    assert_eq!(replay(&f, &waiting, &request).await, original);
}
