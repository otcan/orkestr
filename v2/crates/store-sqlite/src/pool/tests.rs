use crate::{conversation_resources::tests_settings::Case, Store};
use orkestr_v2_application::runtime::{
    ProductionSupervisorConfig, ProductionTakeover, ProviderKind,
};
use sqlx::{
    pool::PoolConnection, sqlite::SqliteTransactionManager, Acquire, Connection, Error, Sqlite,
    SqliteConnection, TransactionManager,
};
use std::{
    future::Future,
    pin::Pin,
    sync::{
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    task::{Context, Poll, Wake, Waker},
    time::Duration,
};

const HANDOFF_TIMEOUT: Duration = Duration::from_secs(5);
const MARKED_CACHE_SIZE: i64 = -1739;

struct PoolCase {
    owner: Case,
    supervisor: Store,
}

impl PoolCase {
    async fn new(bypass_release_check: bool) -> Self {
        let mut owner = Case::new().await;
        let mut options = owner.store.pool.options().clone().max_connections(1);
        if bypass_release_check {
            options = options.after_release(|_, _| Box::pin(async { Ok(true) }));
        }
        let pool = options
            .connect_with((*owner.store.pool.connect_options()).clone())
            .await
            .unwrap();
        owner.store.close().await;
        owner.store.pool = pool;
        let supervisor = owner
            .store
            .authorize_supervisor(
                &owner.token,
                ProductionSupervisorConfig {
                    provider: ProviderKind::Codex,
                    namespace: "fixture-namespace".into(),
                    supervisor_key: "fixture-supervisor".into(),
                    takeover: ProductionTakeover::First,
                },
            )
            .await
            .unwrap();
        Self { owner, supervisor }
    }

    async fn marked_connection(&self) -> PoolConnection<Sqlite> {
        let mut connection = self.owner.store.pool.acquire().await.unwrap();
        sqlx::query(&format!("PRAGMA cache_size={MARKED_CACHE_SIZE}"))
            .execute(&mut *connection)
            .await
            .unwrap();
        connection
    }

    async fn assert_pool_works(&self, evicted: bool) {
        let store = &self.owner.store;
        let mut read = store
            .owner_scope(
                &self.owner.token,
                &self.owner.owner,
                &self.owner.conversation,
                false,
            )
            .await
            .unwrap();
        let cache_size: i64 = sqlx::query_scalar("PRAGMA cache_size")
            .fetch_one(&mut *read)
            .await
            .unwrap();
        assert_eq!(
            cache_size != MARKED_CACHE_SIZE,
            evicted,
            "unexpected pooled connection identity"
        );
        read.commit().await.unwrap();

        let before = store.changes().revision();
        let mut write = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("UPDATE conversations SET sequence=sequence WHERE id=?")
            .bind(self.owner.conversation.to_string())
            .execute(&mut *write)
            .await
            .unwrap();
        write.commit().await.unwrap();
        assert_eq!(store.changes().revision(), before + 1);

        self.supervisor.heartbeat_supervisor().await.unwrap();
        assert_eq!(store.changes().revision(), before + 1);
    }
}

#[tokio::test]
async fn release_evicts_raw_begin() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    sqlx::query("BEGIN")
        .execute(&mut *connection)
        .await
        .unwrap();
    connection.return_to_pool().await;
    assert_eq!(case.owner.store.pool.num_idle(), 0);
    case.assert_pool_works(true).await;
    case.owner.finish().await;
}

#[tokio::test]
async fn acquire_evicts_raw_begin_from_idle_pool() {
    let case = PoolCase::new(true).await;
    let mut connection = case.marked_connection().await;
    sqlx::query("BEGIN")
        .execute(&mut *connection)
        .await
        .unwrap();
    connection.return_to_pool().await;
    assert_eq!(case.owner.store.pool.num_idle(), 1);
    case.assert_pool_works(true).await;
    case.owner.finish().await;
}

#[tokio::test]
async fn release_evicts_nonzero_depth_with_autocommit_on() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    let mut tx = Connection::begin(&mut *connection).await.unwrap();
    sqlx::query("ROLLBACK").execute(&mut *tx).await.unwrap();
    // Simulate losing the owner without queuing a rollback, leaving only SQLx's depth stale.
    std::mem::forget(tx);
    assert!(!connection.in_transaction().await.unwrap());
    assert_eq!(
        SqliteTransactionManager::get_transaction_depth(&connection),
        1
    );
    connection.return_to_pool().await;
    assert_eq!(case.owner.store.pool.num_idle(), 0);
    case.assert_pool_works(true).await;
    case.owner.finish().await;
}

/// Stop SQLite until the test polls the future once, then stop the worker
/// again as it publishes the response, before it can process another command.
struct SqlHandoff {
    start_sql: Sender<()>,
    reply_ready: Receiver<()>,
    waker: Waker,
    _resume_on_drop: Sender<()>,
}

struct ReplyWake {
    ready: Sender<()>,
    resume: Mutex<Receiver<()>>,
}

impl Wake for ReplyWake {
    fn wake(self: Arc<Self>) {
        if self.ready.send(()).is_ok() {
            let _ = self.resume.lock().unwrap().recv_timeout(HANDOFF_TIMEOUT);
        }
    }
}

impl SqlHandoff {
    async fn pause_next(connection: &mut SqliteConnection) -> Self {
        let (start_sql, start) = mpsc::channel();
        let mut start = Some(start);
        connection
            .lock_handle()
            .await
            .unwrap()
            .set_progress_handler(1, move || {
                if let Some(start) = start.take() {
                    let _ = start.recv_timeout(HANDOFF_TIMEOUT);
                }
                true
            });
        let (ready, reply_ready) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        Self {
            start_sql,
            reply_ready,
            waker: Arc::new(ReplyWake {
                ready,
                resume: Mutex::new(wait),
            })
            .into(),
            _resume_on_drop: resume,
        }
    }

    fn poll<F: Future + ?Sized>(&self, future: Pin<&mut F>) -> Poll<F::Output> {
        future.poll(&mut Context::from_waker(&self.waker))
    }

    fn reach_reply<F: Future + ?Sized>(&self, future: Pin<&mut F>) {
        assert!(self.poll(future).is_pending());
        self.start_sql.send(()).unwrap();
        self.reply_ready.recv_timeout(HANDOFF_TIMEOUT).unwrap();
    }
}

#[tokio::test]
async fn custom_begin_has_no_cancellation_point_after_ack() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    let handoff = SqlHandoff::pause_next(&mut connection).await;
    let mut begin = Box::pin(connection.begin_with("BEGIN IMMEDIATE"));
    handoff.reach_reply(begin.as_mut());
    // Consume the acknowledgment while the worker is still paused. If begin
    // awaits any further worker action, cancelling now used to leak the BEGIN.
    let finished = match handoff.poll(begin.as_mut()) {
        Poll::Ready(result) => {
            drop(result.unwrap());
            true
        }
        Poll::Pending => false,
    };
    drop(begin);
    drop(handoff);
    let leaked = connection.in_transaction().await.unwrap();
    connection.return_to_pool().await;
    // Also exercise pool recovery from this exact leak when run against the old begin.
    case.assert_pool_works(leaked).await;
    case.owner.finish().await;
    assert!(!leaked, "cancelled custom BEGIN stranded a transaction");
    assert!(
        finished,
        "custom BEGIN awaited the worker after acknowledgment"
    );
}

#[tokio::test]
async fn cancelling_begin_with_reply_unconsumed_rolls_back() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    for statement in [None, Some("BEGIN IMMEDIATE")] {
        let handoff = SqlHandoff::pause_next(&mut connection).await;
        let mut begin = match statement {
            Some(statement) => connection.begin_with(statement),
            None => Connection::begin(&mut *connection),
        };
        handoff.reach_reply(begin.as_mut());
        drop(begin);
        drop(handoff);
        assert!(!connection.in_transaction().await.unwrap());
        assert_eq!(
            SqliteTransactionManager::get_transaction_depth(&connection),
            0
        );
    }
    connection.return_to_pool().await;
    case.assert_pool_works(false).await;
    case.owner.finish().await;
}

#[tokio::test]
async fn cancelled_nested_finish_only_ignores_its_own_drop_rollback() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    let mut outer = Connection::begin(&mut *connection).await.unwrap();
    let expiry: i64 = sqlx::query_scalar("SELECT max(expires_at) FROM auth_sessions")
        .fetch_one(&mut *outer)
        .await
        .unwrap();
    for commit in [true, false] {
        let mut nested = outer.begin().await.unwrap();
        let handoff = SqlHandoff::pause_next(&mut nested).await;
        let mut finish: Pin<Box<dyn Future<Output = Result<(), Error>>>> = if commit {
            Box::pin(nested.commit())
        } else {
            Box::pin(nested.rollback())
        };
        handoff.reach_reply(finish.as_mut());
        drop(finish);
        drop(handoff);
        assert!(outer.in_transaction().await.unwrap());
        assert_eq!(SqliteTransactionManager::get_transaction_depth(&outer), 1);

        let mut next = outer.begin().await.unwrap();
        sqlx::query("UPDATE auth_sessions SET expires_at=expires_at+1")
            .execute(&mut *next)
            .await
            .unwrap();
        drop(next);
        let current_expiry: i64 = sqlx::query_scalar("SELECT max(expires_at) FROM auth_sessions")
            .fetch_one(&mut *outer)
            .await
            .unwrap();
        assert_eq!(
            current_expiry, expiry,
            "an unrelated drop rollback was swallowed"
        );
        assert_eq!(SqliteTransactionManager::get_transaction_depth(&outer), 1);
    }
    outer.commit().await.unwrap();
    connection.return_to_pool().await;
    case.assert_pool_works(false).await;
    case.owner.finish().await;
}

#[tokio::test]
async fn failed_queued_rollback_stops_worker() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    let mut outer = Connection::begin(&mut *connection).await.unwrap();
    let mut nested = outer.begin().await.unwrap();
    // SQLite keeps the outer transaction open, but the queued ROLLBACK TO
    // will fail because the savepoint no longer exists.
    sqlx::query("RELEASE SAVEPOINT _sqlx_savepoint_1")
        .execute(&mut *nested)
        .await
        .unwrap();
    let handoff = SqlHandoff::pause_next(&mut nested).await;
    drop(nested);
    let mut ping = outer.ping();
    // Queue the ping before the failing rollback can complete. Queued
    // responses must be released even though the connection still owns the sender.
    assert!(handoff.poll(ping.as_mut()).is_pending());
    handoff.start_sql.send(()).unwrap();
    drop(handoff);
    let ping = tokio::time::timeout(HANDOFF_TIMEOUT, ping)
        .await
        .expect("queued ping waited for a worker that stopped");
    if ping.is_ok() {
        assert!(outer.in_transaction().await.unwrap());
        assert_eq!(SqliteTransactionManager::get_transaction_depth(&outer), 2);
    }
    // Leave the already-broken worker's depth and SQLite state for pool eviction.
    std::mem::forget(outer);
    connection.return_to_pool().await;
    case.assert_pool_works(true).await;
    case.owner.finish().await;
    assert!(matches!(ping, Err(Error::WorkerCrashed)));
}

#[tokio::test]
async fn invalid_custom_begin_returns_begin_failed_without_stale_depth() {
    let case = PoolCase::new(false).await;
    let mut connection = case.marked_connection().await;
    assert!(matches!(
        connection.begin_with("SELECT 1").await,
        Err(Error::BeginFailed)
    ));
    assert_eq!(
        SqliteTransactionManager::get_transaction_depth(&connection),
        0
    );
    connection.return_to_pool().await;
    case.assert_pool_works(false).await;
    case.owner.finish().await;
}
