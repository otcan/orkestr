use super::*;
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grant_with_only_the_result_margin_is_refused_before_consume() {
    let _serial = SERIAL.lock().await;
    let f = Case::new().await;
    let dispatcher = f.dispatcher();
    let source = "print('past-spawn-cutoff')";
    let OfflinePythonAdmission::Fresh(grant) = f
        .handle
        .delegate_offline_python(&f.token, &f.parent, "tool", source, 2_000)
        .await
        .unwrap()
    else {
        panic!("fresh tool grant");
    };
    let (_control, signals) = offline_python_controls();
    let result = dispatcher.run(grant, signals).await;
    let OfflinePythonResult::NotDispatched {
        delegation,
        reason: QueueRefusal::InsufficientGrantLifetime,
    } = result
    else {
        panic!("launch cutoff ended with {}", outcome(&result));
    };
    assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 0);
    let OfflinePythonAdmission::Existing(replay) = f
        .handle
        .delegate_offline_python(&f.token, &f.parent, "tool", source, 2_000)
        .await
        .unwrap()
    else {
        panic!("delegation metadata");
    };
    assert_eq!(replay.delegation_id, delegation.id());
    assert_eq!(replay.state, OfflinePythonState::Delegated);
    assert_eq!(replay.revision, 1);
    f.cleanup().await;
}

#[test]
fn consumed_grant_survives_blocking_pool_and_writer_delays_before_spawn() {
    run_with_writer_hold(false);
}

#[test]
fn cutoff_expires_inside_the_fence_without_spawning() {
    run_with_writer_hold(true);
}

fn run_with_writer_hold(expire: bool) {
    // The real Store fence needs a multi-thread runtime. Give just its
    // inner cutoff check a paused clock that this test can advance.
    let fence_clock = expire.then(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap()
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let _serial = SERIAL.lock().await;
        let f = Case::new().await;
        let (before_fence, mut entering_fence) = tokio::sync::mpsc::unbounded_channel();
        let mut dispatcher = f.dispatcher();
        dispatcher.before_fence = Some(Arc::new(move |deadline| {
            before_fence.send(deadline).unwrap();
        }));
        dispatcher.fence_clock = fence_clock.as_ref().map(|clock| clock.handle().clone());
        let dispatcher = Arc::new(dispatcher);
        let grant = f.grant("tool", "print('after-contention')").await;
        let id = grant.id().to_string();
        let mut writer = writer(&f).await;
        let (busy, occupied) = oneshot::channel();
        let (unblock, released) = oneshot::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            busy.send(()).unwrap();
            let _ = released.blocking_recv();
        });
        occupied.await.unwrap();
        let (_control, signals) = offline_python_controls();
        let d = dispatcher.clone();
        let mut work = tokio::spawn(async move { d.run(grant, signals).await });
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let state: String =
                    sqlx::query_scalar("SELECT state FROM worker_tool_delegations WHERE id=?")
                        .bind(&id)
                        .fetch_one(&mut writer)
                        .await
                        .unwrap();
                if state == "delivery_unknown" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("grant was consumed while the spawn was queued");
        let hold = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
        unblock.send(()).unwrap();
        blocker.await.unwrap();
        let deadline = tokio::time::timeout(Duration::from_secs(2), entering_fence.recv())
            .await
            .expect("blocking task reached the fence after leaving the queue")
            .unwrap();
        if let Some(clock) = &fence_clock {
            tokio::task::block_in_place(|| {
                clock.block_on(async {
                    tokio::time::advance(
                        deadline
                            .spawn_by()
                            .saturating_duration_since(tokio::time::Instant::now()),
                    )
                    .await;
                });
            });
        }
        assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 0);
        hold.commit().await.unwrap();
        writer.close().await.unwrap();

        if !expire {
            wait_started(&dispatcher, &mut work).await;
        }
        let result = work.await.unwrap();
        match (expire, result) {
            (
                false,
                OfflinePythonResult::Finished {
                    receipt,
                    output: Some(output),
                },
            ) => {
                assert_eq!(receipt.state, OfflinePythonState::Completed);
                assert_eq!(output.stdout, b"after-contention\n");
            }
            (
                true,
                OfflinePythonResult::Unknown {
                    receipt,
                    reason: UnknownReason::SpawnDeadline,
                },
            ) => assert_eq!(receipt.state, OfflinePythonState::DeliveryUnknown),
            (_, other) => panic!("delayed dispatch ended with {}", outcome(&other)),
        }
        assert_eq!(
            dispatcher.spawned.load(Ordering::Acquire),
            usize::from(!expire)
        );
        f.cleanup().await;
    });
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_run_before_the_fence_skips_the_writer_and_spawn() {
    let _serial = SERIAL.lock().await;
    let f = Case::new().await;
    let mut dispatcher = f.dispatcher();
    let (at_fence, mut queued) = tokio::sync::mpsc::unbounded_channel();
    let (release, released) = oneshot::channel();
    let released = std::sync::Mutex::new(Some(released));
    dispatcher.before_fence = Some(Arc::new(move |_| {
        at_fence.send(()).unwrap();
        let _ = released.lock().unwrap().take().unwrap().blocking_recv();
    }));
    let dispatcher = Arc::new(dispatcher);
    let grant = f.grant("tool", "print('cancelled')").await;
    let (_control, signals) = offline_python_controls();
    let d = dispatcher.clone();
    let work = tokio::spawn(async move { d.run(grant, signals).await });
    tokio::time::timeout(Duration::from_secs(2), queued.recv())
        .await
        .unwrap()
        .unwrap();
    let mut writer = writer(&f).await;
    let hold = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
    work.abort();
    assert!(matches!(work.await, Err(error) if error.is_cancelled()));
    release.send(()).unwrap();
    // Attempting the fence would wait for this SQLite writer before returning.
    wait_reaped().await;
    assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 0);
    hold.commit().await.unwrap();
    writer.close().await.unwrap();
    f.cleanup().await;
}

async fn writer(f: &Case) -> SqliteConnection {
    SqliteConnection::connect_with(
        &SqliteConnectOptions::new().filename(f.root.join("core.sqlite3")),
    )
    .await
    .unwrap()
}
