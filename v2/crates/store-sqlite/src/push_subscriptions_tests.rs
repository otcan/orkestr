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

#[tokio::test]
async fn a_late_outcome_never_touches_a_replaced_or_recreated_subscription() {
    let (root, store, owner) = fixture().await;
    let (remembered, device) = remembered(&store, &owner).await;
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(1))
        .await
        .unwrap());
    let old = only_target(&store, &owner).await;
    assert!(store.push_target_is_current(&owner, &old).await.unwrap());

    // Replaced while a dispatch to the old endpoint was in flight.
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(2))
        .await
        .unwrap());
    assert!(!store.push_target_is_current(&owner, &old).await.unwrap());
    for outcome in [
        PushOutcome::Gone,
        PushOutcome::Failed(PushFailure::Unauthorized),
        PushOutcome::Delivered,
    ] {
        assert!(!store.record_push_result(&old, outcome).await.unwrap());
    }
    let current = only_target(&store, &owner).await;
    assert_eq!(current.subscription, subscription(2));
    assert_eq!(status(&store, &device).await, (None, None));

    // Unsubscribed, then the same browser subscription stored again later:
    // a new generation, which an outcome of the earlier one cannot touch.
    assert!(store
        .delete_push_subscription(&owner, &remembered)
        .await
        .unwrap());
    assert!(!store
        .record_push_result(&current, PushOutcome::Delivered)
        .await
        .unwrap());
    assert!(store
        .set_push_subscription(&owner, &remembered, &subscription(2))
        .await
        .unwrap());
    sqlx::query("UPDATE push_subscriptions SET created_at=created_at+1")
        .execute(&store.pool)
        .await
        .unwrap();
    assert!(!store
        .push_target_is_current(&owner, &current)
        .await
        .unwrap());
    assert!(!store
        .record_push_result(&current, PushOutcome::Gone)
        .await
        .unwrap());
    assert_eq!(count(&store).await, 1);

    // A revoked device is no longer a current target.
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
