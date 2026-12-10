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
    // In WAL mode BEGIN EXCLUSIVE holds the WAL writer lock, even while
    // readers can see the previous commit.
    assert!(matches!(
        super::super::inspect(&path, false).await,
        Err(StoreError::Unavailable)
    ));

    let release = async {
        tokio::time::sleep(Duration::from_secs(6)).await;
        sqlx::query("ROLLBACK").execute(&mut writer).await.unwrap();
    };
    let (store, ()) = tokio::join!(Store::open(&path), release);
    store.unwrap().close().await;
    writer.close().await.unwrap();
}

#[tokio::test]
async fn invalid_database_fails_without_retrying_or_changing_files() {
    let dir = Directory::new();
    fs::write(dir.db(), []).unwrap();
    let before = dir.files();
    let path = dir.db();
    let result = tokio::time::timeout(Duration::from_secs(1), Store::open(&path))
        .await
        .expect("an invalid database must fail before the first retry");
    assert!(matches!(result, Err(StoreError::Invalid)));
    assert_eq!(dir.files(), before);
}
