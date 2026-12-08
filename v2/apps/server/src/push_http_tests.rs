use super::*;
use crate::browser_devices::tests::{case, cookie, login, origin, send, Case, Reply};
use crate::push_vapid::b64url;

const PATH: &str = "/api/v2/push/subscription";

fn enable(case: Case) -> Case {
    let push = Push::configure(&case.root, Some("on"), None)
        .unwrap()
        .unwrap();
    Case {
        state: case.state.with_push(push),
        root: case.root,
    }
}
fn body(endpoint: &str) -> String {
    let mut point = [7_u8; 65];
    point[0] = 0x04;
    serde_json::json!({
        "endpoint": endpoint,
        "expirationTime": null,
        "keys": {"p256dh": b64url(&point), "auth": b64url(&[9_u8; 16])},
    })
    .to_string()
}
const ENDPOINT: &str = "https://fcm.googleapis.com/fcm/send/synthetic-subscription-0001";
fn csrf(value: &str) -> String {
    format!("x-orkestr-csrf: {value}")
}
async fn rows(case: &Case) -> i64 {
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new()
            .filename(case.root.join("core.sqlite3"))
            .read_only(true),
    )
    .await
    .unwrap();
    let count = sqlx::query_scalar("SELECT count(*) FROM push_subscriptions")
        .fetch_one(&pool)
        .await
        .unwrap();
    pool.close().await;
    count
}
async fn subscribe(case: &Case, value: &str, token: &str, payload: &str) -> Reply {
    send(
        &case.state,
        "PUT",
        PATH,
        &[origin(), cookie(value), csrf(token)],
        payload,
    )
    .await
}
async fn status(case: &Case, value: &str) -> serde_json::Value {
    let reply = send(&case.state, "GET", PATH, &[cookie(value)], "").await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.json()
}

#[tokio::test]
async fn off_hides_every_route_and_the_health_feature() {
    let case = case().await;
    let (value, token, _) = login(&case, Some(true)).await;
    for (method, path, payload) in [
        ("GET", "/api/v2/push/vapid-key", String::new()),
        ("GET", PATH, String::new()),
        ("PUT", PATH, body(ENDPOINT)),
        ("DELETE", PATH, String::new()),
    ] {
        let reply = send(
            &case.state,
            method,
            path,
            &[origin(), cookie(&value), csrf(&token)],
            &payload,
        )
        .await;
        assert_eq!(reply.status, 404, "{method} {path}");
        assert_eq!(reply.json()["code"], "push_disabled");
    }
    let health = send(&case.state, "GET", "/api/v2/health", &[], "").await;
    assert!(!health.body.contains("push_v1"));
    assert!(!case.root.join(crate::push_vapid::KEY_FILE).exists());
    let case = enable(case);
    let health = send(&case.state, "GET", "/api/v2/health", &[], "").await;
    assert!(health.json()["features"]
        .as_array()
        .unwrap()
        .contains(&"push_v1".into()));
    assert!(
        !case.root.join(crate::push_vapid::KEY_FILE).exists(),
        "no key before first use"
    );
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[test]
fn the_switch_and_host_list_are_strict() {
    let home = std::path::Path::new("/nonexistent");
    assert!(
        Push::configure(home, None, None).unwrap().is_none(),
        "off by default"
    );
    assert!(Push::configure(home, Some("off"), None).unwrap().is_none());
    assert!(Push::configure(home, Some("on"), None).unwrap().is_some());
    for switch in ["", "0", "false", "OFF", "yes"] {
        assert!(
            Push::configure(home, Some(switch), None).is_err(),
            "{switch:?}"
        );
    }
    for hosts in [
        "",
        "*",
        "*.com",
        "localhost",
        "Push.Example.Test",
        "a..b",
        "-a.b",
        "a.b,",
        "10.0.0.1",
        "*.0.1",
        "https://a.b",
    ] {
        assert!(
            Push::configure(home, None, Some(hosts)).is_err(),
            "{hosts:?}"
        );
    }
    let push = Push::configure(home, Some("on"), None).unwrap().unwrap();
    for allowed in [
        "web.push.apple.com",
        "fcm.googleapis.com",
        "updates.push.services.mozilla.com",
        "wns2-par02p.notify.windows.com",
    ] {
        assert!(push.allows(allowed), "{allowed}");
    }
    for refused in [
        "push.apple.com",
        "evilpush.apple.com",
        "web.push.apple.com.example.test",
        "fcm.googleapis.com.example.test",
        "googleapis.com",
        "127.0.0.1",
    ] {
        assert!(!push.allows(refused), "{refused}");
    }
    let own = Push::configure(
        home,
        Some("on"),
        Some(" push.example.test , *.relay.example.test"),
    )
    .unwrap()
    .unwrap();
    assert!(own.allows("push.example.test") && own.allows("a.relay.example.test"));
    assert!(!own.allows("fcm.googleapis.com"));
}

#[tokio::test]
async fn the_public_key_needs_a_session_and_never_includes_the_private_key() {
    let case = enable(case().await);
    let anonymous = send(&case.state, "GET", "/api/v2/push/vapid-key", &[], "").await;
    assert_eq!(anonymous.status, 401);
    let (value, _, _) = login(&case, Some(false)).await;
    let reply = send(
        &case.state,
        "GET",
        "/api/v2/push/vapid-key",
        &[cookie(&value)],
        "",
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(reply
        .head
        .to_ascii_lowercase()
        .contains("cache-control: no-store"));
    let json = reply.json();
    assert_eq!(json.as_object().unwrap().len(), 1);
    let public = crate::push_vapid::b64url_decode(json["public_key"].as_str().unwrap()).unwrap();
    assert_eq!((public.len(), public[0]), (65, 0x04));
    let key = std::fs::read(case.root.join(crate::push_vapid::KEY_FILE)).unwrap();
    assert!(!reply.body.contains(&b64url(&key)));
    let again = send(
        &case.state,
        "GET",
        "/api/v2/push/vapid-key",
        &[cookie(&value)],
        "",
    )
    .await;
    assert_eq!(again.json(), json, "one key per installation");
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn a_remembered_device_subscribes_and_unsubscribes_without_the_endpoint_echoed() {
    let case = enable(case().await);
    let (value, token, _) = login(&case, Some(true)).await;
    assert_eq!(
        status(&case, &value).await,
        serde_json::json!({"remembered": true, "subscribed": false})
    );
    let reply = subscribe(&case, &value, &token, &body(ENDPOINT)).await;
    assert_eq!(reply.status, 204, "{}", reply.body);
    let shown = status(&case, &value).await;
    assert_eq!(
        shown,
        serde_json::json!({"remembered": true, "subscribed": true})
    );
    assert!(!shown.to_string().contains("synthetic-subscription"));
    // Replacing keeps one row; unsubscribing is idempotent.
    let replaced = subscribe(
        &case,
        &value,
        &token,
        &body("https://web.push.apple.com/synthetic-subscription-0002"),
    )
    .await;
    assert_eq!(replaced.status, 204);
    assert_eq!(rows(&case).await, 1);
    for _ in 0..2 {
        let removed = send(
            &case.state,
            "DELETE",
            PATH,
            &[origin(), cookie(&value), csrf(&token)],
            "",
        )
        .await;
        assert_eq!(removed.status, 204);
    }
    assert_eq!(status(&case, &value).await["subscribed"], false);
    assert_eq!(rows(&case).await, 0);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn an_ordinary_twelve_hour_session_cannot_subscribe() {
    let case = enable(case().await);
    let (value, token, _) = login(&case, Some(false)).await;
    assert_eq!(
        status(&case, &value).await,
        serde_json::json!({"remembered": false, "subscribed": false})
    );
    let reply = subscribe(&case, &value, &token, &body(ENDPOINT)).await;
    assert_eq!(reply.status, 403);
    assert_eq!(reply.json()["code"], "remembered_device_required");
    assert_eq!(rows(&case).await, 0);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn cross_origin_or_missing_csrf_is_refused() {
    let case = enable(case().await);
    let (value, token, _) = login(&case, Some(true)).await;
    let foreign = send(
        &case.state,
        "PUT",
        PATH,
        &[
            "Origin: https://attacker.example.test".into(),
            cookie(&value),
            csrf(&token),
        ],
        &body(ENDPOINT),
    )
    .await;
    assert_eq!(foreign.status, 403);
    let no_csrf = send(
        &case.state,
        "PUT",
        PATH,
        &[origin(), cookie(&value)],
        &body(ENDPOINT),
    )
    .await;
    assert_eq!(
        (no_csrf.status, no_csrf.json()["code"].as_str()),
        (403, Some("csrf_rejected"))
    );
    let wrong_csrf = subscribe(&case, &value, &"0".repeat(64), &body(ENDPOINT)).await;
    assert_eq!(wrong_csrf.status, 403);
    let bearer = send(
        &case.state,
        "PUT",
        PATH,
        &[origin(), "Authorization: Bearer synthetic".into()],
        &body(ENDPOINT),
    )
    .await;
    assert_eq!(bearer.status, 401);
    assert_eq!(rows(&case).await, 0);
    // Unsubscribing is guarded the same way.
    assert_eq!(
        subscribe(&case, &value, &token, &body(ENDPOINT))
            .await
            .status,
        204
    );
    let foreign_delete = send(
        &case.state,
        "DELETE",
        PATH,
        &[
            "Origin: https://attacker.example.test".into(),
            cookie(&value),
            csrf(&token),
        ],
        "",
    )
    .await;
    assert_eq!(foreign_delete.status, 403);
    assert_eq!(rows(&case).await, 1);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn a_revoked_device_loses_its_subscription_and_cannot_subscribe_again() {
    let case = enable(case().await);
    let (phone, phone_token, _) = login(&case, Some(true)).await;
    let (laptop, laptop_token, _) = login(&case, Some(true)).await;
    assert_eq!(
        subscribe(&case, &phone, &phone_token, &body(ENDPOINT))
            .await
            .status,
        204
    );
    let devices = send(
        &case.state,
        "GET",
        "/api/v2/browser/devices",
        &[cookie(&laptop)],
        "",
    )
    .await;
    let phone_id = devices.json()["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["current"] == false)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let revoked = send(
        &case.state,
        "DELETE",
        &format!("/api/v2/browser/devices/{phone_id}"),
        &[origin(), cookie(&laptop), csrf(&laptop_token)],
        "",
    )
    .await;
    assert_eq!(revoked.status, 204);
    assert_eq!(rows(&case).await, 0);
    let again = subscribe(&case, &phone, &phone_token, &body(ENDPOINT)).await;
    assert_eq!(again.status, 401);
    assert_eq!(rows(&case).await, 0);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn malformed_or_foreign_subscriptions_get_fixed_codes() {
    let case = enable(case().await);
    let (value, token, _) = login(&case, Some(true)).await;
    let not_allowed = subscribe(
        &case,
        &value,
        &token,
        &body("https://push.example.test/synthetic"),
    )
    .await;
    assert_eq!(not_allowed.status, 400);
    assert_eq!(not_allowed.json()["code"], "push_host_not_allowed");
    assert!(!not_allowed.body.contains("push.example.test"), "no echo");
    let long = format!("https://fcm.googleapis.com/{}", "a".repeat(2048));
    let mut short_key = serde_json::from_str::<serde_json::Value>(&body(ENDPOINT)).unwrap();
    short_key["keys"]["p256dh"] = b64url(&[4_u8; 33]).into();
    let mut long_auth = serde_json::from_str::<serde_json::Value>(&body(ENDPOINT)).unwrap();
    long_auth["keys"]["auth"] = b64url(&[1_u8; 32]).into();
    let mut extra = serde_json::from_str::<serde_json::Value>(&body(ENDPOINT)).unwrap();
    extra["note"] = "x".into();
    for payload in [
        body("http://fcm.googleapis.com/fcm/send/x"),
        body("https://fcm.googleapis.com:8443/fcm/send/x"),
        body("https://user@fcm.googleapis.com/fcm/send/x"),
        body("https://fcm.googleapis.com"),
        body("https://fcm.googleapis.com/"),
        body("https://fcm.googleapis.com/fcm/send/x#y"),
        body("https://fcm.googleapis.com/fcm/send/a b"),
        body("https://FCM.googleapis.com/fcm/send/x"),
        body("https://127.0.0.1/fcm/send/x"),
        body(&long),
        short_key.to_string(),
        long_auth.to_string(),
        extra.to_string(),
        "{}".into(),
        "not json".into(),
    ] {
        let reply = subscribe(&case, &value, &token, &payload).await;
        assert_eq!(reply.status, 400, "{payload}");
        assert_eq!(reply.json()["code"], "subscription_invalid", "{payload}");
    }
    // The default port is accepted as browsers may report it.
    let port = subscribe(
        &case,
        &value,
        &token,
        &body("https://fcm.googleapis.com:443/fcm/send/synthetic"),
    )
    .await;
    assert_eq!(port.status, 204);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[test]
fn the_push_contact_is_a_mailto_or_https_address() {
    let home = std::path::Path::new("/nonexistent");
    let push = || Push::configure(home, Some("on"), None).unwrap().unwrap();
    assert_eq!(push().contact(), DEFAULT_CONTACT);
    for good in [
        "mailto:owner@example.test",
        "https://orkestr.example.test",
        "https://orkestr.example.test/contact",
    ] {
        assert_eq!(push().with_contact(Some(good)).unwrap().contact(), good);
    }
    for bad in [
        "",
        "mailto:",
        "mailto:nobody",
        "http://orkestr.example.test",
        "https://",
        "https://127.0.0.1",
        "mailto:a b@example.test",
        &format!("mailto:{}@example.test", "a".repeat(200)),
    ] {
        assert!(push().with_contact(Some(bad)).is_err(), "{bad:?}");
    }
}

#[tokio::test]
async fn needs_you_is_owner_only_and_off_with_push() {
    let case = case().await;
    let (value, _, _) = login(&case, Some(false)).await;
    let off = send(
        &case.state,
        "GET",
        "/api/v2/push/needs-you",
        &[cookie(&value)],
        "",
    )
    .await;
    assert_eq!(
        (off.status, off.json()["code"].as_str()),
        (404, Some("push_disabled"))
    );
    let case = enable(case);
    let anonymous = send(&case.state, "GET", "/api/v2/push/needs-you", &[], "").await;
    assert_eq!(anonymous.status, 401);
    let reply = send(
        &case.state,
        "GET",
        "/api/v2/push/needs-you",
        &[cookie(&value)],
        "",
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.json(), serde_json::json!({"items": []}));
    assert!(reply
        .head
        .to_ascii_lowercase()
        .contains("cache-control: no-store"));
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn startup_clears_subscriptions_made_under_a_key_this_home_no_longer_has() {
    let case = enable(case().await);
    let (value, token, _) = login(&case, Some(true)).await;
    let reply = subscribe(&case, &value, &token, &body(ENDPOINT)).await;
    assert_eq!(reply.status, 204, "{}", reply.body);
    assert_eq!(rows(&case).await, 1);
    // The key exists: nothing is cleared (and no live device expired).
    let _ = crate::push_vapid::Vapid::load_or_create(&case.root).unwrap();
    assert_eq!(startup(&case.state.store, &case.root).await.unwrap(), 0);
    assert_eq!(rows(&case).await, 1);
    // A home without its key: every stored subscription was made under a key
    // that is gone, so it is removed before anything is sent.
    std::fs::remove_file(case.root.join(crate::push_vapid::KEY_FILE)).unwrap();
    assert_eq!(startup(&case.state.store, &case.root).await.unwrap(), 1);
    assert_eq!(rows(&case).await, 0);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[test]
fn an_endpoint_shows_only_its_host_in_debug_output() {
    let shown = format!("{:?}", parse_endpoint(ENDPOINT).unwrap());
    assert!(shown.contains("fcm.googleapis.com"), "{shown}");
    assert!(!shown.contains("synthetic-subscription"), "{shown}");
    assert!(!shown.contains("/fcm/send"), "{shown}");
}
