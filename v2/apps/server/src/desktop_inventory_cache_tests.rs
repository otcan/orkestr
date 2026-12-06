use super::*;
use std::{
    future::{poll_fn, Future},
    pin::pin,
    task::Poll,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::{mpsc, oneshot},
};

const GOOD: &str = r#"{"ok":true,"sessions":[{"slug":"fixture","status":"running"}]}"#;
const STOPPED: &str = r#"{"ok":true,"sessions":[{"slug":"fixture","status":"stopped"}]}"#;

struct FakeV1 {
    broker: Arc<Broker>,
    calls: mpsc::UnboundedReceiver<oneshot::Sender<(u16, &'static str)>>,
}

impl FakeV1 {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let (send, calls) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let send = send.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    while !request.ends_with(b"\r\n\r\n") {
                        request.push(socket.read_u8().await.unwrap());
                    }
                    assert!(request.starts_with(b"GET /api/browser-sessions?inventory=owner "));
                    let (reply, answer) = oneshot::channel::<(u16, &'static str)>();
                    send.send(reply).unwrap();
                    let (status, body) = answer.await.unwrap();
                    let response = format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });
        Self {
            broker: Arc::new(Broker::new(&url, "t".repeat(32)).unwrap()),
            calls,
        }
    }

    fn age(&self, age: Duration) {
        let mut state = self.broker.inventory.0.lock().unwrap();
        let sample = state.sample.as_ref().unwrap();
        state.sample = Some(Arc::new(Sample {
            resources: sample.resources.clone(),
            observed_at_ms: sample.observed_at_ms,
            observed: Instant::now() - age,
            generation: sample.generation,
        }));
    }

    async fn reply(&mut self, status: u16, body: &'static str) {
        self.calls
            .recv()
            .await
            .unwrap()
            .send((status, body))
            .unwrap();
    }
}

fn sample(result: Result<Arc<Sample>, crate::Error>) -> Arc<Sample> {
    result.unwrap_or_else(|e| panic!("{}", e.1))
}

#[tokio::test]
async fn explicit_refreshes_share_one_flight_even_with_a_fresh_sample() {
    let mut v1 = FakeV1::start().await;
    let broker = Arc::clone(&v1.broker);
    let first = tokio::join!(InventoryCache::read(&broker, false), v1.reply(200, GOOD)).0;
    let first = sample(first);
    let mut a = pin!(InventoryCache::read(&broker, true));
    let mut b = pin!(InventoryCache::read(&broker, true));
    poll_fn(|cx| {
        assert!(a.as_mut().poll(cx).is_pending());
        assert!(b.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    let cached = sample(InventoryCache::read(&broker, false).await);
    assert!(Arc::ptr_eq(&cached, &first));
    v1.reply(200, STOPPED).await;
    let refreshed = sample(a.await);
    assert_eq!(refreshed.resources[0].state, "stopped");
    assert!(Arc::ptr_eq(&refreshed, &sample(b.await)));
    assert!(v1.calls.try_recv().is_err());
    broker.inventory.invalidate();
    assert!(!broker.inventory.is_current(&refreshed));
}

#[tokio::test]
async fn fresh_and_stale_share_one_refresh_and_keep_the_original_observation_time() {
    let mut v1 = FakeV1::start().await;
    let broker = Arc::clone(&v1.broker);
    let mut a = pin!(InventoryCache::read(&broker, false));
    let mut b = pin!(InventoryCache::read(&broker, false));
    poll_fn(|cx| {
        assert!(a.as_mut().poll(cx).is_pending());
        assert!(b.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    v1.reply(200, GOOD).await;
    let first = sample(a.await);
    assert!(Arc::ptr_eq(&first, &sample(b.await)));
    assert!(Arc::ptr_eq(
        &first,
        &sample(InventoryCache::read(&broker, false).await)
    ));
    assert!(v1.calls.try_recv().is_err());

    v1.age(FRESH);
    for _ in 0..3 {
        let stale = sample(InventoryCache::read(&broker, false).await);
        assert_eq!(stale.observed_at_ms, first.observed_at_ms);
        assert_eq!(stale.resources[0].state, "running");
    }
    let mut refresh = broker.inventory.0.lock().unwrap().refresh.clone().unwrap();
    v1.reply(200, STOPPED).await;
    assert!(refresh
        .wait_for(Option::is_some)
        .await
        .unwrap()
        .as_ref()
        .unwrap()
        .is_ok());
    assert_eq!(
        sample(InventoryCache::read(&broker, false).await).resources[0].state,
        "stopped"
    );
    assert!(v1.calls.try_recv().is_err());
}

#[tokio::test]
async fn failed_refresh_cannot_renew_stale_data_or_poison_the_next_read() {
    let mut v1 = FakeV1::start().await;
    let broker = Arc::clone(&v1.broker);
    let first = tokio::join!(InventoryCache::read(&broker, false), v1.reply(200, GOOD)).0;
    let first = sample(first);
    v1.age(FRESH);
    assert_eq!(
        sample(InventoryCache::read(&broker, false).await).observed_at_ms,
        first.observed_at_ms
    );
    let mut refresh = broker.inventory.0.lock().unwrap().refresh.clone().unwrap();
    v1.reply(503, "{}").await;
    assert!(refresh
        .wait_for(Option::is_some)
        .await
        .unwrap()
        .as_ref()
        .unwrap()
        .is_err());
    assert!(
        broker
            .inventory
            .0
            .lock()
            .unwrap()
            .sample
            .as_ref()
            .unwrap()
            .observed
            .elapsed()
            >= FRESH
    );

    v1.age(MAX_AGE);
    let (a, b, ()) = tokio::join!(
        InventoryCache::read(&broker, false),
        InventoryCache::read(&broker, false),
        v1.reply(200, r#"{"ok":false,"sessions":[]}"#)
    );
    assert!(a.is_err() && b.is_err());
    assert!(v1.calls.try_recv().is_err());
    let recovered = tokio::join!(InventoryCache::read(&broker, false), v1.reply(200, STOPPED)).0;
    assert_eq!(sample(recovered).resources[0].state, "stopped");
}

#[tokio::test]
async fn invalidation_discards_a_refresh_already_in_flight() {
    let mut v1 = FakeV1::start().await;
    let broker = Arc::clone(&v1.broker);
    let query = InventoryCache::read(&broker, false);
    let update = async {
        let in_flight = v1.calls.recv().await.unwrap();
        drop(InvalidateOnDrop(&broker.inventory));
        in_flight.send((200, GOOD)).unwrap();
        v1.reply(200, STOPPED).await;
    };
    let result = sample(tokio::join!(query, update).0);
    assert_eq!(result.resources[0].state, "stopped");
}

#[test]
fn display_inventory_is_invalidated_by_v1_desktop_mutations() {
    for path in [
        "/api/desktops/desk/acquire",
        "/api/desktops/desk/release",
        "/api/browsers/desk/start",
        "/api/browsers/desk/stop",
        "/api/browsers/desk/restart",
        "/api/desktops/desk/share",
        "/api/desktops/desk/share-if-absent",
        "/api/desktop-shares/share/revoke",
    ] {
        assert!(mutates_inventory("POST", path));
        assert!(!mutates_inventory("GET", path));
    }
    assert!(!mutates_inventory("POST", "/api/desktops/desk/heartbeat"));
    assert!(!mutates_inventory(
        "GET",
        "/api/browser-sessions?inventory=owner"
    ));
}
