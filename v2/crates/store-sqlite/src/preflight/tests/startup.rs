use super::*;
use std::time::Duration;

#[tokio::test]
async fn startup_retries_after_a_six_second_exclusive_writer() {
    let dir = Directory::new();
    let path = dir.db();
    Store::open(&path).await.unwrap().close().await;
    let mut writer = raw(&path).await;
    sqlx::query("BEGIN EXCLUSIVE")
        .execute(&mut writer)
        .await
        .unwrap();
    let held_since = tokio::time::Instant::now();
    // In WAL mode BEGIN EXCLUSIVE holds the WAL writer lock, even while
    // readers can see the previous commit.
    let preflight =
        tokio::time::timeout(Duration::from_secs(2), super::super::inspect(&path, false))
            .await
            .expect("snapshot lock contention must return promptly");
    assert!(matches!(preflight, Err(OpenError::Transient)));

    let release = async {
        tokio::time::sleep_until(held_since + Duration::from_secs(6)).await;
        sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
    };
    let open = async {
        // Keep the third attempt clear of the rollback scheduled at six seconds.
        tokio::time::sleep_until(held_since + Duration::from_millis(250)).await;
        Store::open(&path).await
    };
    let (store, ()) = tokio::join!(open, release);
    store.unwrap().close().await;
    writer.close().await.unwrap();
}

#[tokio::test]
async fn invalid_database_fails_without_retrying_or_changing_files() {
    let dir = Directory::new();
    fs::write(dir.db(), []).unwrap();
    let before = dir.files();
    let result = open_and_expect_one_attempt(&dir.db()).await;
    assert!(matches!(result, Err(StoreError::Invalid)));
    assert_eq!(dir.files(), before);
}

#[tokio::test]
async fn corrupt_database_and_missing_parent_fail_without_retrying() {
    let dir = Directory::new();
    let corrupt = dir.db();
    fs::write(&corrupt, [0xa5; 4096]).unwrap();
    let before = dir.files();
    for path in [corrupt, dir.0.join("missing").join("store.sqlite3")] {
        assert!(matches!(
            open_and_expect_one_attempt(&path).await,
            Err(StoreError::Unavailable)
        ));
    }
    assert_eq!(dir.files(), before);
}
