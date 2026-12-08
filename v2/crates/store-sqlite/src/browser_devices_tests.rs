use super::*;
use crate::owner_password::PasswordChange;

const HASH: &str = "synthetic-hash";

async fn fixture() -> (std::path::PathBuf, Store, OwnerId) {
    let root = std::env::temp_dir().join(format!("browser-devices-{}", Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let store = crate::test_template::open(&root.join("core.sqlite3")).await;
    store.setup("synthetic-owner", HASH).await.unwrap();
    let owner = store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    (root, store, owner)
}
fn token() -> String {
    format!("browser:{}", Uuid::new_v4().simple())
}
async fn remaining(store: &Store, token: &str) -> Option<i64> {
    sqlx::query_scalar("SELECT expires_at-unixepoch() FROM auth_sessions WHERE token_hash=?")
        .bind(digest(token))
        .fetch_optional(&store.pool)
        .await
        .unwrap()
}
async fn shift(store: &Store, device: &str, expires_in: i64, hard_in: Option<i64>, seen_ago: i64) {
    sqlx::query("UPDATE browser_devices SET expires_at=unixepoch()+?, hard_expires_at=coalesce(unixepoch()+?, hard_expires_at), last_seen_at=unixepoch()-? WHERE id=?")
        .bind(expires_in)
        .bind(hard_in)
        .bind(seen_ago)
        .bind(device)
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE auth_sessions SET expires_at=unixepoch()+? WHERE token_hash IN (SELECT token_hash FROM browser_device_sessions WHERE device_id=?)")
        .bind(expires_in)
        .bind(device)
        .execute(&store.pool)
        .await
        .unwrap();
}
const DAY: i64 = 86_400;

#[test]
fn policy_defaults_are_valid_and_nonsense_is_refused() {
    let policy = DevicePolicy::default();
    assert_eq!(
        (
            policy.sliding_secs,
            policy.hard_cap_secs,
            policy.renew_after_secs
        ),
        (30 * DAY, 180 * DAY, 3_600)
    );
    assert_eq!(policy.validated(), Some(policy));
    for bad in [
        DevicePolicy {
            sliding_secs: 60,
            ..policy
        },
        DevicePolicy {
            hard_cap_secs: 29 * DAY,
            ..policy
        },
        DevicePolicy {
            renew_after_secs: 10,
            ..policy
        },
        DevicePolicy {
            renew_after_secs: 30 * DAY,
            ..policy
        },
    ] {
        assert_eq!(bad.validated(), None, "{bad:?}");
    }
}

#[test]
fn labels_are_short_printable_or_replaced() {
    assert_eq!(device_label("  Firefox on Linux "), "Firefox on Linux");
    assert_eq!(device_label(""), "Browser");
    assert_eq!(device_label("bad\nlabel"), "Browser");
    assert_eq!(device_label(&"x".repeat(100)).chars().count(), 64);
}

#[tokio::test]
async fn ordinary_sign_in_keeps_its_fixed_twelve_hours_and_no_device() {
    let (root, store, owner) = fixture().await;
    let plain = token();
    assert!(store
        .save_verified_session(&plain, &owner, HASH)
        .await
        .unwrap());
    let left = remaining(&store, &plain).await.unwrap();
    assert!((43_190..=43_200).contains(&left), "{left}");
    assert_eq!(
        store
            .renew_device_session(&plain, DevicePolicy::default())
            .await
            .unwrap(),
        None
    );
    assert!(store.list_devices(&owner, &plain).await.unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn remembered_sign_in_creates_a_listed_device_and_a_thirty_day_session() {
    let (root, store, owner) = fixture().await;
    let remembered = token();
    assert_eq!(
        store
            .save_verified_device_session(
                &remembered,
                &owner,
                "changed-hash",
                "Firefox",
                DevicePolicy::default()
            )
            .await
            .unwrap(),
        None,
        "a changed password must not create a device"
    );
    assert!(store
        .list_devices(&owner, &remembered)
        .await
        .unwrap()
        .is_empty());
    let id = store
        .save_verified_device_session(
            &remembered,
            &owner,
            HASH,
            "Firefox",
            DevicePolicy::default(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        store.authenticate(&remembered).await.unwrap(),
        Some(owner.clone())
    );
    let left = remaining(&store, &remembered).await.unwrap();
    assert!((30 * DAY - 10..=30 * DAY).contains(&left), "{left}");
    let other = token();
    let devices = store.list_devices(&owner, &other).await.unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(
        (
            devices[0].id.as_str(),
            devices[0].label.as_str(),
            devices[0].current
        ),
        (id.as_str(), "Firefox", false)
    );
    assert!(store.list_devices(&owner, &remembered).await.unwrap()[0].current);
    assert!(store
        .save_verified_device_session("machine:x", &owner, HASH, "x", DevicePolicy::default())
        .await
        .is_err());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn renewal_is_throttled_and_never_passes_the_hard_cap() {
    let (root, store, owner) = fixture().await;
    let policy = DevicePolicy::default();
    let remembered = token();
    let id = store
        .save_verified_device_session(&remembered, &owner, HASH, "Phone", policy)
        .await
        .unwrap()
        .unwrap();
    // Seen less than an hour ago: unchanged.
    shift(&store, &id, 30 * DAY - 1_800, None, 1_800).await;
    let left = store
        .renew_device_session(&remembered, policy)
        .await
        .unwrap()
        .unwrap();
    assert!(
        (30 * DAY - 1_810..=30 * DAY - 1_800).contains(&left),
        "{left}"
    );
    // Seen two hours ago: back to the full sliding window.
    shift(&store, &id, 30 * DAY - 7_200, None, 7_200).await;
    let left = store
        .renew_device_session(&remembered, policy)
        .await
        .unwrap()
        .unwrap();
    assert!((30 * DAY - 10..=30 * DAY).contains(&left), "{left}");
    // Close to the hard cap: never beyond it.
    shift(&store, &id, 600, Some(900), 7_200).await;
    let left = store
        .renew_device_session(&remembered, policy)
        .await
        .unwrap()
        .unwrap();
    assert!((890..=900).contains(&left), "{left}");
    // Past the hard cap: no renewal and no access.
    shift(&store, &id, -1, Some(-1), 7_200).await;
    assert_eq!(
        store
            .renew_device_session(&remembered, policy)
            .await
            .unwrap(),
        None
    );
    assert_eq!(store.authenticate(&remembered).await.unwrap(), None);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn revoking_a_device_ends_its_session_once() {
    let (root, store, owner) = fixture().await;
    let remembered = token();
    let id = store
        .save_verified_device_session(&remembered, &owner, HASH, "Laptop", DevicePolicy::default())
        .await
        .unwrap()
        .unwrap();
    assert!(!store
        .revoke_device(&owner, &Uuid::new_v4().to_string())
        .await
        .unwrap());
    assert!(store.revoke_device(&owner, &id).await.unwrap());
    assert_eq!(store.authenticate(&remembered).await.unwrap(), None);
    assert!(store
        .list_devices(&owner, &remembered)
        .await
        .unwrap()
        .is_empty());
    assert!(
        !store.revoke_device(&owner, &id).await.unwrap(),
        "revoked twice"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn signing_out_revokes_the_device_and_leaves_other_sessions() {
    let (root, store, owner) = fixture().await;
    let remembered = token();
    let plain = token();
    store
        .save_verified_device_session(&remembered, &owner, HASH, "Laptop", DevicePolicy::default())
        .await
        .unwrap()
        .unwrap();
    assert!(store
        .save_verified_session(&plain, &owner, HASH)
        .await
        .unwrap());
    store.revoke_session(&remembered).await.unwrap();
    assert_eq!(store.authenticate(&remembered).await.unwrap(), None);
    assert!(store.list_devices(&owner, &plain).await.unwrap().is_empty());
    assert_eq!(
        store.authenticate(&plain).await.unwrap(),
        Some(owner.clone())
    );
    store.revoke_session(&plain).await.unwrap();
    assert_eq!(store.authenticate(&plain).await.unwrap(), None);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_new_password_revokes_every_device() {
    let (root, store, owner) = fixture().await;
    let first = token();
    let second = token();
    for (token, label) in [(&first, "Laptop"), (&second, "Phone")] {
        store
            .save_verified_device_session(token, &owner, HASH, label, DevicePolicy::default())
            .await
            .unwrap()
            .unwrap();
    }
    assert_eq!(store.list_devices(&owner, &first).await.unwrap().len(), 2);
    assert_eq!(
        store
            .change_owner_password(&first, HASH, "replacement-hash")
            .await
            .unwrap(),
        PasswordChange::Changed
    );
    assert!(store.list_devices(&owner, &first).await.unwrap().is_empty());
    assert_eq!(store.authenticate(&first).await.unwrap(), None);
    assert_eq!(store.authenticate(&second).await.unwrap(), None);
    let revoked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM browser_devices WHERE revoked_at IS NOT NULL")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(revoked, 2);
    std::fs::remove_dir_all(root).unwrap();
}

async fn observer(path: &std::path::Path) -> sqlx::SqliteConnection {
    use sqlx::Connection;
    sqlx::SqliteConnection::connect(&format!("sqlite://{}", path.display()))
        .await
        .unwrap()
}
/// Changes whenever another connection commits a write (SQLite PRAGMA data_version).
async fn data_version(conn: &mut sqlx::SqliteConnection) -> i64 {
    sqlx::query_scalar("PRAGMA data_version")
        .fetch_one(conn)
        .await
        .unwrap()
}
async fn sessions(store: &Store, token: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM auth_sessions WHERE token_hash=?")
        .bind(digest(token))
        .fetch_one(&store.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn renewal_writes_nothing_until_it_is_due() {
    let (root, store, owner) = fixture().await;
    let policy = DevicePolicy::default();
    let remembered = token();
    let id = store
        .save_verified_device_session(&remembered, &owner, HASH, "Phone", policy)
        .await
        .unwrap()
        .unwrap();
    let mut watch = observer(&root.join("core.sqlite3")).await;
    // Seen 30 minutes ago: not due, so no commit by the store at all.
    shift(&store, &id, 30 * DAY - 1_800, None, 1_800).await;
    let before = data_version(&mut watch).await;
    for _ in 0..3 {
        assert!(store
            .renew_device_session(&remembered, policy)
            .await
            .unwrap()
            .is_some());
    }
    assert_eq!(
        data_version(&mut watch).await,
        before,
        "a renewal that was not due wrote"
    );
    // Seen two hours ago: due, exactly then it writes.
    shift(&store, &id, 30 * DAY - 7_200, None, 7_200).await;
    let before = data_version(&mut watch).await;
    store
        .renew_device_session(&remembered, policy)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(data_version(&mut watch).await, before);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_revoked_or_expired_session_is_never_renewed_or_recreated() {
    let (root, store, owner) = fixture().await;
    let policy = DevicePolicy::default();
    // Revoked device, renewal due: no session comes back.
    let revoked = token();
    let id = store
        .save_verified_device_session(&revoked, &owner, HASH, "Old phone", policy)
        .await
        .unwrap()
        .unwrap();
    assert!(store.revoke_device(&owner, &id).await.unwrap());
    sqlx::query("UPDATE browser_devices SET last_seen_at=unixepoch()-7200 WHERE id=?")
        .bind(&id)
        .execute(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        store.renew_device_session(&revoked, policy).await.unwrap(),
        None
    );
    assert_eq!(sessions(&store, &revoked).await, 0);
    assert_eq!(store.authenticate(&revoked).await.unwrap(), None);
    // Expired session on a live device, renewal due: stays expired.
    let expired = token();
    let id = store
        .save_verified_device_session(&expired, &owner, HASH, "Tablet", policy)
        .await
        .unwrap()
        .unwrap();
    sqlx::query("UPDATE auth_sessions SET expires_at=unixepoch()-1 WHERE token_hash=?")
        .bind(digest(&expired))
        .execute(&store.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE browser_devices SET last_seen_at=unixepoch()-7200 WHERE id=?")
        .bind(&id)
        .execute(&store.pool)
        .await
        .unwrap();
    assert_eq!(
        store.renew_device_session(&expired, policy).await.unwrap(),
        None
    );
    let left: i64 =
        sqlx::query_scalar("SELECT expires_at-unixepoch() FROM auth_sessions WHERE token_hash=?")
            .bind(digest(&expired))
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert!(left <= 0, "expired session was extended");
    assert_eq!(store.authenticate(&expired).await.unwrap(), None);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn the_rollback_down_step_refuses_devices_and_drops_only_empty_tables() {
    let (root, store, owner) = fixture().await;
    let remembered = token();
    store
        .save_verified_device_session(&remembered, &owner, HASH, "Laptop", DevicePolicy::default())
        .await
        .unwrap()
        .unwrap();
    // With a device: the check refuses, nothing is changed.
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let found: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(found, 3, "one device, one link and the 0108 table");
    tx.rollback().await.unwrap();
    assert_eq!(
        store.authenticate(&remembered).await.unwrap(),
        Some(owner.clone())
    );
    assert_eq!(
        store.list_devices(&owner, &remembered).await.unwrap().len(),
        1
    );
    // A revoked device still holds rows: still refused (no silent data loss).
    let id = store.list_devices(&owner, &remembered).await.unwrap()[0]
        .id
        .clone();
    assert!(store.revoke_device(&owner, &id).await.unwrap());
    let found: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(found, 2, "the revoked device and the 0108 table");
    // Empty tables: the DDL drops exactly the two tables and the 0107 record.
    sqlx::query("DELETE FROM browser_devices")
        .execute(&store.pool)
        .await
        .unwrap();
    let plain = token();
    assert!(store
        .save_verified_session(&plain, &owner, HASH)
        .await
        .unwrap());
    // 0108 still exists: the 0107 down-step is refused until 0108 is undone.
    let found: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(found, 1, "push_subscriptions (0108) must be undone first");
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let subscriptions: i64 = sqlx::query_scalar(crate::push_subscriptions::ROLLBACK_0108_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(subscriptions, 0);
    sqlx::raw_sql(crate::push_subscriptions::ROLLBACK_0108_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let found: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(found, 0);
    sqlx::raw_sql(ROLLBACK_0107_DDL)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name IN ('browser_devices','browser_device_sessions')")
        .fetch_one(&store.pool).await.unwrap();
    assert_eq!(left, 0);
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version=107")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(recorded, 0);
    assert_eq!(store.authenticate(&plain).await.unwrap(), Some(owner));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_106_database_upgrades_to_107_and_keeps_ordinary_sessions() {
    let (root, store, owner) = fixture().await;
    let plain = token();
    assert!(store
        .save_verified_session(&plain, &owner, HASH)
        .await
        .unwrap());
    let expires: i64 =
        sqlx::query_scalar("SELECT expires_at FROM auth_sessions WHERE token_hash=?")
            .bind(digest(&plain))
            .fetch_one(&store.pool)
            .await
            .unwrap();
    // Exactly schema 106: 0110 and 0109 first (`downgrade_task_ledger`),
    // then 0108 (push subscriptions, A3: it references 0107's devices, and
    // the 0107 check refuses while its table exists), then the reviewed 0107
    // down-step on empty device tables.
    crate::history_import::timers::scan_action::migration_fixture::downgrade_task_ledger(&store)
        .await;
    let found: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(found, 1);
    sqlx::raw_sql(crate::push_subscriptions::ROLLBACK_0108_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
    let found: i64 = sqlx::query_scalar(ROLLBACK_0107_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(found, 0);
    sqlx::raw_sql(ROLLBACK_0107_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
    let versions: (i64, i64, i64) =
        sqlx::query_as("SELECT count(*), min(version), max(version) FROM _sqlx_migrations")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(versions, (106, 1, 106));
    store.close().await;
    // Reopening applies 0107 and every later migration on top of 106.
    let upgraded = Store::open(&root.join("core.sqlite3")).await.unwrap();
    let versions: (i64, i64, i64) =
        sqlx::query_as("SELECT count(*), min(version), max(version) FROM _sqlx_migrations")
            .fetch_one(&upgraded.pool)
            .await
            .unwrap();
    let migrator = sqlx::migrate!("./migrations");
    let latest = migrator.iter().map(|m| m.version).max().unwrap();
    assert_eq!(versions, (migrator.iter().count() as i64, 1, latest));
    assert_eq!(
        upgraded.authenticate(&plain).await.unwrap(),
        Some(owner.clone())
    );
    let after: i64 = sqlx::query_scalar("SELECT expires_at FROM auth_sessions WHERE token_hash=?")
        .bind(digest(&plain))
        .fetch_one(&upgraded.pool)
        .await
        .unwrap();
    assert_eq!(
        after, expires,
        "the ordinary 12 h session must keep its expiry"
    );
    assert!(upgraded
        .list_devices(&owner, &plain)
        .await
        .unwrap()
        .is_empty());
    std::fs::remove_dir_all(root).unwrap();
}
