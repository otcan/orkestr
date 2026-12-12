use super::*;
use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, Wake, Waker},
};
use tokio::sync::Notify;

struct CloseWake(Notify);

impl Wake for CloseWake {
    fn wake(self: Arc<Self>) {
        self.0.notify_one();
    }
}

fn poll_close<F: Future>(close: Pin<&mut F>, wake: &Arc<CloseWake>) -> Poll<F::Output> {
    let waker = Waker::from(wake.clone());
    close.poll(&mut Context::from_waker(&waker))
}

async fn assert_closed_and_reopens(store: &Store, dir: &Directory) {
    assert!(store.pool.is_closed());
    assert_eq!(store.pool.size(), 0);
    assert!(matches!(
        store.pool.acquire().await,
        Err(sqlx::Error::PoolClosed)
    ));
    for suffix in ["-wal", "-shm"] {
        assert!(
            !sidecar(&dir.db(), suffix).exists(),
            "last-connection cleanup left {suffix} behind"
        );
    }
    let current = Store::open_current(&dir.db()).await.unwrap();
    current.close().await;
}

#[tokio::test]
async fn close_waits_for_a_borrower_after_draining_an_idle_connection() {
    let dir = Directory::new();
    let store = Store::open(&dir.db()).await.unwrap();
    let mut borrowed = store.pool.acquire().await.unwrap();
    let mut idle = store.pool.acquire().await.unwrap();
    sqlx::query("BEGIN EXCLUSIVE")
        .execute(&mut *borrowed)
        .await
        .unwrap();
    idle.return_to_pool().await;
    assert_eq!(store.pool.size(), 2);
    assert_eq!(store.pool.num_idle(), 1);

    let wake = Arc::new(CloseWake(Notify::new()));
    let mut close = Box::pin(store.close());
    // The first wake is the idle connection's shutdown acknowledgement (or
    // our drain wait if it closed synchronously). No wall-clock race is used.
    let returned_early = if poll_close(close.as_mut(), &wake).is_ready() {
        true
    } else {
        wake.0.notified().await;
        poll_close(close.as_mut(), &wake).is_ready()
    };
    assert!(store.pool.is_closed());
    assert_eq!(store.pool.size(), 1);
    assert!(matches!(
        store.pool.acquire().await,
        Err(sqlx::Error::PoolClosed)
    ));

    // The live writer must still be refused by the snapshot guards. Release
    // it before asserting so even the old early-return implementation exits.
    let guarded = super::super::current(&dir.db()).await;
    sqlx::query("ROLLBACK")
        .execute(&mut *borrowed)
        .await
        .unwrap();
    borrowed.close().await.unwrap();
    if !returned_early {
        close.await;
    }
    assert!(matches!(guarded, Err(OpenError::Transient)));
    assert!(
        !returned_early,
        "close returned while a writer was still borrowed"
    );
    assert_closed_and_reopens(&store, &dir).await;
}

#[tokio::test]
async fn close_drains_a_return_that_passed_the_initial_closed_check() {
    let dir = Directory::new();
    let mut store = Store::open(&dir.db()).await.unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let gate = (entered.clone(), release.clone());
    let pool = store
        .pool
        .options()
        .clone()
        .max_connections(1)
        .after_release(move |_, _| {
            let (entered, release) = gate.clone();
            Box::pin(async move {
                entered.notify_one();
                release.notified().await;
                Ok(true)
            })
        })
        .connect_with((*store.pool.connect_options()).clone())
        .await
        .unwrap();
    store.close().await;
    store.pool = pool;
    let mut connection = store.pool.acquire().await.unwrap();
    let returning = tokio::spawn(connection.return_to_pool());
    entered.notified().await;
    let mut closing = Box::pin(store.close());
    // The return passed SQLx's closed check before this final permit wait.
    std::future::poll_fn(|cx| {
        assert!(closing.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    release.notify_one();
    returning.await.unwrap();
    closing.await;
    assert_closed_and_reopens(&store, &dir).await;
}
