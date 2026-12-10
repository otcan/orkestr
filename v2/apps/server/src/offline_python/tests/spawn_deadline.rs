use super::*;
use sqlx::{sqlite::SqliteConnectOptions, Connection, SqliteConnection};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grant_inside_the_result_margin_keeps_the_spent_receipt_without_spawning() {
    let _serial = SERIAL.lock().await;
    let f = Case::new().await;
    let dispatcher = f.dispatcher();
    let source = "print('past-spawn-cutoff')";
    let OfflinePythonAdmission::Fresh(grant) = f
        .handle
        .delegate_offline_python(&f.token, &f.parent, "tool", source, 1_500)
        .await
        .unwrap()
    else {
        panic!("fresh tool grant");
    };
    let (_control, signals) = offline_python_controls();
    let result = dispatcher.run(grant, signals).await;
    let OfflinePythonResult::Unknown {
        receipt,
        reason: UnknownReason::SpawnDeadline,
    } = result
    else {
        panic!("launch cutoff ended with {}", outcome(&result));
    };
    assert_eq!(receipt.state, OfflinePythonState::DeliveryUnknown);
    assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 0);
    let OfflinePythonAdmission::Existing(replay) = f
        .handle
        .delegate_offline_python(&f.token, &f.parent, "tool", source, 1_500)
        .await
        .unwrap()
    else {
        panic!("consumed grant must replay its receipt");
    };
    assert_eq!(receipt, replay);
    f.cleanup().await;
}

#[test]
fn consumed_grant_survives_blocking_pool_and_writer_delays_before_spawn() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let _serial = SERIAL.lock().await;
        let f = Case::new().await;
        let dispatcher = Arc::new(f.dispatcher());
        let grant = f.grant("tool", "print('after-contention')").await;
        let id = grant.id().to_string();
        let mut writer = SqliteConnection::connect_with(
            &SqliteConnectOptions::new().filename(f.root.join("core.sqlite3")),
        )
        .await
        .unwrap();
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
        tokio::time::sleep(Duration::from_millis(350)).await;

        let hold = writer.begin_with("BEGIN IMMEDIATE").await.unwrap();
        unblock.send(()).unwrap();
        blocker.await.unwrap();
        tokio::time::sleep(Duration::from_millis(350)).await;
        assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 0);
        hold.commit().await.unwrap();
        writer.close().await.unwrap();

        wait_started(&dispatcher, &mut work).await;
        let result = work.await.unwrap();
        match result {
            OfflinePythonResult::Finished {
                receipt,
                output: Some(output),
            } => {
                assert_eq!(receipt.state, OfflinePythonState::Completed);
                assert_eq!(output.stdout, b"after-contention\n");
            }
            other => panic!("delayed dispatch ended with {}", outcome(&other)),
        }
        assert_eq!(dispatcher.spawned.load(Ordering::Acquire), 1);
        f.cleanup().await;
    });
}
