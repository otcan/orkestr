use super::*;
use crate::browser_devices::DevicePolicy;
use uuid::Uuid;

const HASH: &str = "synthetic-hash";

async fn fixture() -> (std::path::PathBuf, Store, OwnerId) {
    let root = std::env::temp_dir().join(format!("push-subscriptions-{}", Uuid::new_v4()));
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
fn subscription(n: u8) -> PushSubscription {
    PushSubscription {
        endpoint: format!("https://push.example.test/send/{n}"),
        p256dh: format!("synthetic-p256dh-{n}"),
        auth: format!("synthetic-auth-{n}"),
    }
}
async fn remembered(store: &Store, owner: &OwnerId) -> (String, String) {
    let token = token();
    let device = store
        .save_verified_device_session(&token, owner, HASH, "Phone", DevicePolicy::default())
        .await
        .unwrap()
        .unwrap();
    (token, device)
}
async fn count(store: &Store) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM push_subscriptions")
        .fetch_one(&store.pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn only_a_remembered_device_can_subscribe_and_replacing_keeps_one() {
    let (root, store, owner) = fixture().await;
    let plain = token();
    assert!(store
        .save_verified_session(&plain, &owner, HASH)
        .await
        .unwrap());
    assert!(!store
        .set_push_subscription(&owner, &plain, &subscription(1))
        .await
        .unwrap());
    let (remembered, device) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(1))
        .await
        .unwrap());
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(2))
        .await
        .unwrap());
    assert_eq!(count(&store).await, 1);
    let targets = store.push_targets(&owner).await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(
        (&targets[0].device_id, &targets[0].subscription),
        (&device, &subscription(2))
    );
    assert!(store
        .has_push_subscription(&owner, &remembered)
        .await
        .unwrap());
    assert!(!store.has_push_subscription(&owner, &plain).await.unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn malformed_subscriptions_are_refused() {
    let (root, store, owner) = fixture().await;
    let (remembered, _) = remembered(&store, &owner).await;
    for bad in [
        PushSubscription {
            endpoint: "http://push.example.test/x".into(),
            ..subscription(1)
        },
        PushSubscription {
            endpoint: "https://push.example.test/\nx".into(),
            ..subscription(1)
        },
        PushSubscription {
            endpoint: format!("https://{}", "a".repeat(2050)),
            ..subscription(1)
        },
        PushSubscription {
            p256dh: String::new(),
            ..subscription(1)
        },
        PushSubscription {
            auth: "a".repeat(65),
            ..subscription(1)
        },
    ] {
        assert!(
            !store
                .set_push_subscription(&owner, &remembered, &bad)
                .await
                .unwrap(),
            "{bad:?}"
        );
    }
    assert_eq!(count(&store).await, 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn revoke_logout_and_password_change_end_the_subscription() {
    let (root, store, owner) = fixture().await;
    // Revoking the device.
    let (first, first_device) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &first, &subscription(1))
        .await
        .unwrap());
    assert!(store.revoke_device(&owner, &first_device).await.unwrap());
    assert_eq!(count(&store).await, 0);
    // Signing out of the device.
    let (second, _) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &second, &subscription(2))
        .await
        .unwrap());
    store.revoke_session(&second).await.unwrap();
    assert_eq!(count(&store).await, 0);
    // A new password.
    let (third, _) = remembered(&store, &owner).await;
    let (fourth, _) = remembered(&store, &owner).await;
    for (token, n) in [(&third, 3), (&fourth, 4)] {
        assert!(store
            .set_push_subscription(&owner, token, &subscription(n))
            .await
            .unwrap());
    }
    assert_eq!(count(&store).await, 2);
    assert_eq!(
        store
            .change_owner_password(&third, HASH, "replacement-hash")
            .await
            .unwrap(),
        crate::owner_password::PasswordChange::Changed
    );
    assert_eq!(count(&store).await, 0);
    std::fs::remove_dir_all(root).unwrap();
}

async fn status(store: &Store, device: &str) -> (Option<i64>, Option<String>) {
    sqlx::query_as("SELECT last_ok_at,last_error FROM push_subscriptions WHERE device_id=?")
        .bind(device)
        .fetch_one(&store.pool)
        .await
        .unwrap()
}
async fn only_target(store: &Store, owner: &OwnerId) -> DevicePush {
    let mut targets = store.push_targets(owner).await.unwrap();
    assert_eq!(targets.len(), 1);
    targets.pop().unwrap()
}

#[tokio::test]
async fn unsubscribing_and_gone_endpoints_delete_and_errors_are_fixed_codes() {
    let (root, store, owner) = fixture().await;
    let (remembered, device) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(1))
        .await
        .unwrap());
    let target = only_target(&store, &owner).await;
    assert!(store
        .record_push_result(&target, PushOutcome::Delivered)
        .await
        .unwrap());
    assert!(store
        .record_push_result(&target, PushOutcome::Failed(PushFailure::Timeout))
        .await
        .unwrap());
    let (ok, error) = status(&store, &device).await;
    assert!(ok.is_some());
    assert_eq!(error.as_deref(), Some("timeout"));
    assert!(store
        .record_push_result(&target, PushOutcome::Delivered)
        .await
        .unwrap());
    assert_eq!(status(&store, &device).await.1, None);
    assert!(store
        .record_push_result(&target, PushOutcome::Gone)
        .await
        .unwrap());
    assert_eq!(count(&store).await, 0);
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(2))
        .await
        .unwrap());
    assert!(store
        .delete_push_subscription(&owner, &remembered)
        .await
        .unwrap());
    assert!(!store
        .delete_push_subscription(&owner, &remembered)
        .await
        .unwrap());
    for failure in [
        PushFailure::Unauthorized,
        PushFailure::Rejected,
        PushFailure::RateLimited,
        PushFailure::ServiceError,
        PushFailure::Timeout,
        PushFailure::Network,
        PushFailure::HostNotAllowed,
    ] {
        let code = failure.code();
        assert!(code.len() <= 64 && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// `stale` is not current and no outcome for it changes the stored row.
async fn assert_stale(store: &Store, owner: &OwnerId, device: &str, stale: &DevicePush) {
    let current = only_target(store, owner).await;
    let before = status(store, device).await;
    assert_ne!(current.generation, stale.generation);
    assert!(!store.push_target_is_current(owner, stale).await.unwrap());
    for outcome in [
        PushOutcome::Delivered,
        PushOutcome::Failed(PushFailure::Unauthorized),
        PushOutcome::Gone,
    ] {
        assert!(
            !store.record_push_result(stale, outcome).await.unwrap(),
            "{outcome:?}"
        );
        assert_eq!(only_target(store, owner).await, current, "{outcome:?}");
        assert_eq!(status(store, device).await, before, "{outcome:?}");
    }
    assert!(store.push_target_is_current(owner, &current).await.unwrap());
}

#[tokio::test]
async fn a_late_outcome_never_touches_a_replaced_or_recreated_subscription() {
    let (root, store, owner) = fixture().await;
    let (remembered, device) = remembered(&store, &owner).await;
    let set = |n| {
        let (store, owner, remembered) = (&store, &owner, &remembered);
        async move {
            assert!(store
                .set_push_subscription(owner, remembered, &subscription(n))
                .await
                .unwrap());
        }
    };
    set(1).await;
    let first = only_target(&store, &owner).await;
    assert!(store.push_target_is_current(&owner, &first).await.unwrap());

    // A -> B: replaced while a dispatch to A was in flight.
    set(2).await;
    assert_stale(&store, &owner, &device, &first).await;

    // A -> B -> A with identical bytes, at once (no clock involved): the
    // second A is a new generation that a late outcome of the first A
    // cannot touch.
    set(1).await;
    let again = only_target(&store, &owner).await;
    assert_eq!(again.subscription, first.subscription);
    assert_stale(&store, &owner, &device, &first).await;

    // DELETE -> A with identical bytes, at once.
    assert!(store
        .delete_push_subscription(&owner, &remembered)
        .await
        .unwrap());
    for outcome in [PushOutcome::Delivered, PushOutcome::Gone] {
        assert!(!store.record_push_result(&again, outcome).await.unwrap());
    }
    set(1).await;
    let recreated = only_target(&store, &owner).await;
    assert_eq!(recreated.subscription, again.subscription);
    assert_stale(&store, &owner, &device, &again).await;
    assert_stale(&store, &owner, &device, &first).await;
    assert_eq!(count(&store).await, 1);

    // The current generation still takes its outcomes.
    assert!(store
        .record_push_result(&recreated, PushOutcome::Gone)
        .await
        .unwrap());
    assert_eq!(count(&store).await, 0);

    // A revoked device is no longer a current target.
    set(3).await;
    let fresh = only_target(&store, &owner).await;
    assert!(store.push_target_is_current(&owner, &fresh).await.unwrap());
    assert!(store.revoke_device(&owner, &device).await.unwrap());
    assert!(!store.push_target_is_current(&owner, &fresh).await.unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn the_same_subscription_sent_again_keeps_its_generation_and_status() {
    let (root, store, owner) = fixture().await;
    let (remembered, device) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(1))
        .await
        .unwrap());
    let target = only_target(&store, &owner).await;
    assert!(store
        .record_push_result(&target, PushOutcome::Delivered)
        .await
        .unwrap());
    let before = status(&store, &device).await;
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(1))
        .await
        .unwrap());
    assert_eq!(only_target(&store, &owner).await, target);
    assert_eq!(status(&store, &device).await, before);
    assert!(store.push_target_is_current(&owner, &target).await.unwrap());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn debug_output_shows_only_the_push_service_host() {
    let shown = format!(
        "{:?}",
        DevicePush {
            device_id: "device".into(),
            subscription: subscription(7),
            generation: "0".repeat(32),
            subscribed_at: 1,
        }
    );
    assert!(shown.contains("push.example.test"), "{shown}");
    for secret in ["/send/7", "synthetic-p256dh-7", "synthetic-auth-7"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}

#[tokio::test]
async fn the_0108_down_step_refuses_subscriptions() {
    let (root, store, owner) = fixture().await;
    let (remembered, _) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(1))
        .await
        .unwrap());
    let found: i64 = sqlx::query_scalar(ROLLBACK_0108_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(found, 1);
    assert!(store
        .delete_push_subscription(&owner, &remembered)
        .await
        .unwrap());
    let found: i64 = sqlx::query_scalar(ROLLBACK_0108_CHECK)
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(found, 0);
    sqlx::raw_sql(ROLLBACK_0108_DDL)
        .execute(&store.pool)
        .await
        .unwrap();
    let left: i64 =
        sqlx::query_scalar("SELECT count(*) FROM sqlite_master WHERE name='push_subscriptions'")
            .fetch_one(&store.pool)
            .await
            .unwrap();
    assert_eq!(left, 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn endpoints_with_a_user_name_or_without_a_host_are_refused_and_never_shown() {
    let (root, store, owner) = fixture().await;
    let (token, _) = remembered(&store, &owner).await;
    for endpoint in [
        "https://user@push.example.test/send/1",
        "https://user:secret@push.example.test/send/1",
        "https:///send/1",
    ] {
        let refused = PushSubscription {
            endpoint: endpoint.into(),
            ..subscription(1)
        };
        assert!(!store
            .set_push_subscription(&owner, &token, &refused)
            .await
            .unwrap());
        let shown = format!("{refused:?}");
        assert!(
            !shown.contains("user") && !shown.contains("secret"),
            "{shown}"
        );
    }
    assert_eq!(count(&store).await, 0);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn operator_password_recovery_ends_every_subscription_of_the_owner() {
    let (root, store, owner) = fixture().await;
    for n in [1, 2] {
        let (token, _) = remembered(&store, &owner).await;
        assert!(store
            .set_push_subscription(&owner, &token, &subscription(n))
            .await
            .unwrap());
    }
    assert_eq!(count(&store).await, 2);
    assert_eq!(
        store
            .recover_owner_password("synthetic-owner", "replacement-hash", true)
            .await
            .unwrap(),
        crate::owner_password::PasswordChange::Changed
    );
    assert_eq!(count(&store).await, 0);
    assert!(store.push_targets(&owner).await.unwrap().is_empty());
    std::fs::remove_dir_all(root).unwrap();
}

/// A second owner on the same store (production setup is a singleton; the
/// fixture bypasses only that CHECK, as tracker/review_annotation_tests.rs does).
async fn second_owner(store: &Store) -> OwnerId {
    let second = OwnerId(Uuid::new_v4());
    let mut conn = store.pool.acquire().await.unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=ON")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("INSERT INTO owners(id,username,password_hash,singleton) VALUES(?,'synthetic-second-owner',?,2)")
        .bind(second.to_string())
        .bind(HASH)
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query("PRAGMA ignore_check_constraints=OFF")
        .execute(&mut *conn)
        .await
        .unwrap();
    second
}

#[tokio::test]
async fn one_owner_never_sees_or_changes_another_owners_subscription() {
    let (root, store, owner) = fixture().await;
    let second = second_owner(&store).await;
    let (mine, _) = remembered(&store, &owner).await;
    let (theirs, _) = remembered(&store, &second).await;
    assert!(store
        .set_push_subscription(&owner, &mine, &subscription(1))
        .await
        .unwrap());
    assert!(store
        .set_push_subscription(&second, &theirs, &subscription(2))
        .await
        .unwrap());
    // Each owner's targets are its own.
    let first_targets = store.push_targets(&owner).await.unwrap();
    let second_targets = store.push_targets(&second).await.unwrap();
    assert_eq!(first_targets.len(), 1);
    assert_eq!(second_targets.len(), 1);
    assert_eq!(first_targets[0].subscription, subscription(1));
    assert_eq!(second_targets[0].subscription, subscription(2));
    // Another owner's token or target changes nothing.
    assert!(!store
        .set_push_subscription(&second, &mine, &subscription(3))
        .await
        .unwrap());
    assert!(!store.has_push_subscription(&second, &mine).await.unwrap());
    assert!(!store
        .delete_push_subscription(&second, &mine)
        .await
        .unwrap());
    assert!(!store
        .push_target_is_current(&second, &first_targets[0])
        .await
        .unwrap());
    assert_eq!(count(&store).await, 2);
    // One owner's password change leaves the other's subscription.
    assert_eq!(
        store
            .change_owner_password(&mine, HASH, "replacement-hash")
            .await
            .unwrap(),
        crate::owner_password::PasswordChange::Changed
    );
    assert_eq!(store.push_targets(&owner).await.unwrap(), Vec::new());
    assert_eq!(store.push_targets(&second).await.unwrap(), second_targets);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn expired_devices_get_no_pushes_and_the_sweep_removes_their_subscriptions() {
    let (root, store, owner) = fixture().await;
    let (expiring, expiring_device) = remembered(&store, &owner).await;
    let (live, _) = remembered(&store, &owner).await;
    for (token, n) in [(&expiring, 1), (&live, 2)] {
        assert!(store
            .set_push_subscription(&owner, token, &subscription(n))
            .await
            .unwrap());
    }
    let before = store.push_targets(&owner).await.unwrap();
    assert_eq!(before.len(), 2);
    sqlx::query("UPDATE browser_devices SET expires_at=unixepoch()-1 WHERE id=?")
        .bind(&expiring_device)
        .execute(&store.pool)
        .await
        .unwrap();
    // Not a target any more, and not current for a dispatch already read.
    let targets = store.push_targets(&owner).await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].subscription, subscription(2));
    let stale = before
        .iter()
        .find(|target| target.device_id == expiring_device)
        .unwrap();
    assert!(!store.push_target_is_current(&owner, stale).await.unwrap());
    // Its row stays until the sweep, which removes only it.
    assert_eq!(count(&store).await, 2);
    assert_eq!(store.sweep_push_subscriptions().await.unwrap(), 1);
    assert_eq!(count(&store).await, 1);
    assert_eq!(store.sweep_push_subscriptions().await.unwrap(), 0);
    assert_eq!(store.push_targets(&owner).await.unwrap(), targets);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn clearing_removes_every_subscription() {
    let (root, store, owner) = fixture().await;
    for n in [1, 2] {
        let (token, _) = remembered(&store, &owner).await;
        assert!(store
            .set_push_subscription(&owner, &token, &subscription(n))
            .await
            .unwrap());
    }
    assert_eq!(store.clear_push_subscriptions().await.unwrap(), 2);
    assert_eq!(count(&store).await, 0);
    std::fs::remove_dir_all(root).unwrap();
}
