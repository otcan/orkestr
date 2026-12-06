use super::*;
use crate::conversation_resources_http::tests::{case, send};
use serde_json::{json, Value};
use std::sync::{Arc as StdArc, Mutex as StdMutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const V1_TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaa";

/// Synthetic V1 lease broker with V1's observable semantics: one lease per
/// slug, same-thread acquire renews with the same token, stale token -> 404,
/// other thread -> 409.
#[derive(Default)]
struct FakeV1 {
    grants: Vec<String>,
    lease: Option<(String, String, String, i64)>,
    counter: i64,
    calls: Vec<String>,
    owner_open_status: u16,
    owner_open_delay_ms: u64,
}
fn reply(status: u16, body: Value) -> (u16, Value) {
    (status, body)
}
fn handle(v1: &mut FakeV1, method: &str, path: &str, auth: bool, body: Value) -> (u16, Value) {
    v1.calls.push(format!("{method} {path}"));
    if !auth {
        return reply(401, json!({"error":"unauthorized"}));
    }
    if method == "GET" && path == "/api/browser-sessions?inventory=owner" {
        let lease = v1
            .lease
            .as_ref()
            .filter(|(slug, _, _, _)| slug == "sales-nav")
            .map(|(_, thread, _, _)| json!({"threadId":thread}));
        return reply(
            200,
            json!({"ok":true,"sessions":[{"slug":"sales-nav","label":"Sales desk","status":"running","lease":lease,"profilePath":"never-expose"},{"slug":"unbound-desk","status":"stopped"}]}),
        );
    }
    if method == "GET" && path.ends_with("/desktop-grants") {
        let grants: Vec<Value> = v1
            .grants
            .iter()
            .map(|s| json!({"desktopSlug": s, "permissions": ["discover","acquire"]}))
            .collect();
        return reply(200, json!({"grants": grants}));
    }
    if method == "POST" && path.ends_with("/share-if-absent") {
        if body["threadId"] != "v1-parent" {
            return reply(403, json!({"error":"wrong_thread"}));
        }
        let status = if v1.owner_open_status == 0 {
            201
        } else {
            v1.owner_open_status
        };
        return reply(
            status,
            json!({"url":"https://desktop.example.test/desktop-share/example?key=synthetic"}),
        );
    }
    let slug = path.split('/').nth(3).unwrap_or_default().to_owned();
    let thread = body["threadId"].as_str().unwrap_or_default().to_owned();
    let token = body["fencingToken"].as_str().unwrap_or_default().to_owned();
    let lease = |t: &str, k: &str, v: i64| {
        json!({"id": format!("{slug}:u:{t}:{v}"), "desktopSlug": slug, "threadId": t,
        "fencingToken": k, "fencingVersion": v, "expiresAt": "2026-10-20T13:00:00.000Z"})
    };
    match path.rsplit('/').next() {
        // V1's lease read answers for the admin bearer; it carries the token.
        Some("lease") if method == "GET" => match v1.lease.clone() {
            Some((s, t, k, v)) if s == slug => {
                let mut held = lease(&t, &k, v);
                held["releasedAt"] = Value::Null;
                held["active"] = json!(true);
                reply(200, json!({"ok": true, "lease": held}))
            }
            _ => reply(200, json!({"ok": true, "lease": null})),
        },
        Some("acquire") => match v1.lease.clone() {
            Some((s, t, k, v)) if s == slug && t == thread => {
                reply(201, json!({"ok": true, "lease": lease(&t, &k, v)}))
            }
            Some((s, _, _, _)) if s == slug => reply(409, json!({"error":"desktop_leased"})),
            _ => {
                v1.counter += 1;
                let key = format!("{:08}-0000-4000-8000-000000000000", v1.counter);
                v1.lease = Some((slug.clone(), thread.clone(), key.clone(), v1.counter));
                reply(
                    201,
                    json!({"ok": true, "lease": lease(&thread, &key, v1.counter)}),
                )
            }
        },
        Some("restart") => match v1.lease.clone() {
            Some((s, t, k, _)) if s == slug && t == thread && k == token => {
                reply(200, json!({"browser":{"slug":slug,"status":"running"}}))
            }
            _ => reply(409, json!({"error":"lease_lost"})),
        },
        Some(action @ ("heartbeat" | "release")) => match v1.lease.clone() {
            Some((s, t, _, _)) if s == slug && t != thread => {
                reply(409, json!({"error":"lease_owned_by_other_thread"}))
            }
            Some((s, _, k, v)) if s == slug && k == token => {
                if action == "release" {
                    v1.lease = None;
                }
                reply(200, json!({"ok": true, "lease": lease(&thread, &k, v)}))
            }
            _ => reply(404, json!({"error":"lease_fencing_token_invalid"})),
        },
        _ => reply(404, json!({"error":"not_found"})),
    }
}

#[tokio::test]
async fn owner_open_is_bound_owner_only_and_old_bridge_fails_closed() {
    let mut case = case().await;
    let v1 = StdArc::new(StdMutex::new(FakeV1 {
        grants: vec!["sales-nav".into()],
        ..Default::default()
    }));
    let url = fake_v1(v1.clone()).await;
    case.state.desktop_broker = Some(Arc::new(
        desktop_broker::Broker::new(&url, V1_TOKEN.into()).unwrap(),
    ));
    let auth = case.auth();
    let (status, _) = send(
        &case.state,
        "PUT",
        &case.path("/desktop-binding"),
        &[&auth],
        r#"{"expected_revision":0,"v1_thread_id":"v1-parent","desktop_slugs":["sales-nav"]}"#,
    )
    .await;
    assert_eq!(status, 200);
    let calls_before = v1.lock().unwrap().calls.len();
    let (status, _) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/open"),
        &[],
        "{}",
    )
    .await;
    assert_eq!(status, 401);
    let (status, _) = send(
        &case.state,
        "POST",
        &case.path("/desktops/unbound/open"),
        &[&auth],
        "{}",
    )
    .await;
    assert!(!matches!(status, 200 | 201));
    assert_eq!(v1.lock().unwrap().calls.len(), calls_before);
    // A scoped authenticated owner operation survives the ordinary ten-second deadline.
    v1.lock().unwrap().owner_open_delay_ms = 11_000;
    let (status, opened) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/open"),
        &[&auth],
        "{}",
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(opened["challenge_required"], true);
    assert!(opened.get("fencing_token").is_none());
    v1.lock().unwrap().owner_open_delay_ms = 0;
    v1.lock().unwrap().owner_open_status = 404;
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/open"),
        &[&auth],
        "{}",
    )
    .await;
    assert_eq!(status, 503);
    assert_eq!(value["code"], "desktop_owner_open_unsupported");
    v1.lock().unwrap().owner_open_status = 409;
    let (status, _) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/open"),
        &[&auth],
        "{}",
    )
    .await;
    assert_eq!(status, 409);
}
async fn fake_v1(v1: StdArc<StdMutex<FakeV1>>) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            loop {
                let n = socket.read(&mut buf).await.unwrap();
                raw.extend_from_slice(&buf[..n]);
                if let Some(end) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).to_string();
                    let length = head
                        .lines()
                        .find_map(|l| l.strip_prefix("Content-Length: "))
                        .map_or(0, |v| v.parse().unwrap());
                    if raw.len() >= end + 4 + length || n == 0 {
                        let line = head.lines().next().unwrap().to_owned();
                        let mut parts = line.split(' ');
                        let (method, path) = (
                            parts.next().unwrap().to_owned(),
                            parts.next().unwrap().to_owned(),
                        );
                        let auth = head
                            .lines()
                            .any(|l| l == format!("Authorization: Bearer {V1_TOKEN}"));
                        let body = serde_json::from_slice(&raw[end + 4..]).unwrap_or(Value::Null);
                        let delay = if path.ends_with("/share-if-absent") {
                            v1.lock().unwrap().owner_open_delay_ms
                        } else {
                            0
                        };
                        if delay > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                        }
                        let (status, value) =
                            handle(&mut v1.lock().unwrap(), &method, &path, auth, body);
                        let text = value.to_string();
                        let response = format!("HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
                        socket.write_all(response.as_bytes()).await.unwrap();
                        break;
                    }
                }
                if n == 0 {
                    break;
                }
            }
        }
    });
    format!("http://{address}")
}

#[tokio::test]
async fn worker_grant_acquires_heartbeats_and_releases_through_v1() {
    let mut case = case().await;
    let v1 = StdArc::new(StdMutex::new(FakeV1 {
        grants: vec!["sales-nav".into()],
        ..Default::default()
    }));
    let url = fake_v1(v1.clone()).await;
    let auth = case.auth();
    // Unconfigured broker: lease routes fail closed.
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/acquire"),
        &[&auth],
        r#"{"ttl_ms":600000}"#,
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (503, Some("desktop_broker_unconfigured"))
    );
    case.state.desktop_broker = Some(Arc::new(
        desktop_broker::Broker::new(&url, V1_TOKEN.into()).unwrap(),
    ));
    // Binding is checked against the V1 grant of the thread.
    let bind = |slugs: &[&str]| {
        json!({"expected_revision":0,"v1_thread_id":"v1-parent","desktop_slugs":slugs}).to_string()
    };
    let (status, value) = send(
        &case.state,
        "PUT",
        &case.path("/desktop-binding"),
        &[&auth],
        &bind(&["sales-nav", "gmail"]),
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (403, Some("desktop_not_granted_by_v1"))
    );
    let (status, _) = send(
        &case.state,
        "PUT",
        &case.path("/desktop-binding"),
        &[&auth],
        &bind(&["sales-nav"]),
    )
    .await;
    assert_eq!(status, 200);
    let (status, issued) = send(
        &case.state,
        "POST",
        &case.path("/desktop-binding/grant"),
        &[&auth],
        "",
    )
    .await;
    assert_eq!(status, 201);
    let grant = format!(
        "{DESKTOP_GRANT_HEADER}: {}",
        issued["grant"].as_str().unwrap()
    );
    // Grant cannot be combined with owner credentials or an Origin.
    let (status, _) = send(
        &case.state,
        "GET",
        &case.path("/desktops"),
        &[&grant, &auth],
        "",
    )
    .await;
    assert_eq!(status, 401);
    // Grant is not owner authority.
    let (status, _) = send(&case.state, "GET", &case.path("/settings"), &[&grant], "").await;
    assert_eq!(status, 401);
    let (status, granted) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/acquire"),
        &[&grant],
        r#"{"ttl_ms":600000,"purpose":"sales navigator"}"#,
    )
    .await;
    assert_eq!(status, 201, "{granted}");
    let token = granted["fencing_token"].as_str().unwrap().to_owned();
    assert_eq!(
        (
            granted["lease"]["v1_thread_id"].as_str(),
            granted["lease"]["fencing_version"].as_i64()
        ),
        (Some("v1-parent"), Some(1))
    );
    // Listing never exposes the token.
    let (_, list) = send(&case.state, "GET", &case.path("/desktops"), &[&grant], "").await;
    assert!(!list.to_string().contains(&token));
    // Wrong token is fenced by V2 before reaching V1.
    let calls = v1.lock().unwrap().calls.len();
    let wrong = json!({"fencing_token": "99999999-0000-4000-8000-000000000000"}).to_string();
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/heartbeat"),
        &[&grant],
        &wrong,
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("desktop_fence_rejected"))
    );
    assert_eq!(v1.lock().unwrap().calls.len(), calls);
    let beat = json!({"fencing_token": token, "extend_ttl_ms": 900000}).to_string();
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/heartbeat"),
        &[&grant],
        &beat,
    )
    .await;
    assert_eq!(
        (status, value["state"].as_str()),
        (200, Some("active")),
        "{value}"
    );
    let release = json!({"fencing_token": token, "reason": "done"}).to_string();
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/sales-nav/release"),
        &[&grant],
        &release,
    )
    .await;
    assert_eq!(
        (
            status,
            value["state"].as_str(),
            value["end_reason"].as_str()
        ),
        (200, Some("released"), Some("done"))
    );
    assert!(v1.lock().unwrap().lease.is_none());
    case.finish().await;
}

#[tokio::test]
async fn v1_conflicts_and_lost_leases_fail_closed() {
    let mut case = case().await;
    let v1 = StdArc::new(StdMutex::new(FakeV1 {
        grants: vec!["gmail".into()],
        ..Default::default()
    }));
    let url = fake_v1(v1.clone()).await;
    case.state.desktop_broker = Some(Arc::new(
        desktop_broker::Broker::new(&url, V1_TOKEN.into()).unwrap(),
    ));
    let auth = case.auth();
    let bind = json!({"expected_revision":0,"v1_thread_id":"v1-parent","desktop_slugs":["gmail"]})
        .to_string();
    send(
        &case.state,
        "PUT",
        &case.path("/desktop-binding"),
        &[&auth],
        &bind,
    )
    .await;
    // A V1 thread already holds the desktop.
    v1.lock().unwrap().lease = Some((
        "gmail".into(),
        "v1-other".into(),
        "aaaaaaaa-0000-4000-8000-000000000000".into(),
        9,
    ));
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/gmail/acquire"),
        &[&auth],
        r#"{"ttl_ms":600000}"#,
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("desktop_leased"))
    );
    v1.lock().unwrap().lease = None;
    let (status, granted) = send(
        &case.state,
        "POST",
        &case.path("/desktops/gmail/acquire"),
        &[&auth],
        r#"{"ttl_ms":600000}"#,
    )
    .await;
    assert_eq!(status, 201);
    let token = granted["fencing_token"].as_str().unwrap().to_owned();
    // V1 force-acquired it for another thread: heartbeat reports lost and V2 ends it.
    v1.lock().unwrap().lease = Some((
        "gmail".into(),
        "v1-other".into(),
        "bbbbbbbb-0000-4000-8000-000000000000".into(),
        10,
    ));
    let beat = json!({"fencing_token": token}).to_string();
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/gmail/heartbeat"),
        &[&auth],
        &beat,
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("desktop_lease_lost"))
    );
    let (_, list) = send(&case.state, "GET", &case.path("/desktops"), &[&auth], "").await;
    assert_eq!(
        (
            list["leases"][0]["state"].as_str(),
            list["leases"][0]["end_reason"].as_str()
        ),
        (Some("lost"), Some("v1_lease_lost"))
    );
    // Ungranted slug is refused before V1 acquire.
    let (status, value) = send(
        &case.state,
        "POST",
        &case.path("/desktops/linkedin/acquire"),
        &[&auth],
        r#"{"ttl_ms":600000}"#,
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("desktop_not_granted"))
    );
    assert!(!v1
        .lock()
        .unwrap()
        .calls
        .iter()
        .any(|c| c.contains("linkedin")));
    case.finish().await;
}

async fn acquire_pa3(
    case: &crate::conversation_resources_http::tests::Case,
    auth: &str,
) -> (u16, Value) {
    send(
        &case.state,
        "POST",
        &case.path("/desktops/pa-3/acquire"),
        &[auth],
        r#"{"ttl_ms":600000}"#,
    )
    .await
}

/// 2026-11-26: V1 finished a release after V2 had stopped waiting, so V2 kept
/// its row and refused the same chat's next acquires of that desk.
#[tokio::test]
async fn an_own_row_that_v1_no_longer_holds_does_not_block_the_next_acquire() {
    let mut case = case().await;
    let v1 = StdArc::new(StdMutex::new(FakeV1 {
        grants: vec!["pa-3".into()],
        ..Default::default()
    }));
    let url = fake_v1(v1.clone()).await;
    case.state.desktop_broker = Some(Arc::new(
        desktop_broker::Broker::new(&url, V1_TOKEN.into()).unwrap(),
    ));
    let auth = case.auth();
    let bind = json!({"expected_revision":0,"v1_thread_id":"v1-parent","desktop_slugs":["pa-3"]})
        .to_string();
    send(
        &case.state,
        "PUT",
        &case.path("/desktop-binding"),
        &[&auth],
        &bind,
    )
    .await;
    let v1_acquires = || {
        v1.lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| c.as_str() == "POST /api/desktops/pa-3/acquire")
            .count()
    };
    let (status, first) = acquire_pa3(&case, &auth).await;
    assert_eq!(status, 201, "{first}");
    assert_eq!(first["lease"]["fencing_version"].as_i64(), Some(1));
    // V1 still holds exactly that lease: the refusal stands and V1 gets no acquire.
    let (status, value) = acquire_pa3(&case, &auth).await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("desktop_lease_held"))
    );
    assert_eq!(v1_acquires(), 1);
    // V1 released it after V2 gave up waiting; the V2 row is still active.
    v1.lock().unwrap().lease = None;
    let (status, second) = acquire_pa3(&case, &auth).await;
    assert_eq!(status, 201, "{second}");
    assert_eq!(second["lease"]["fencing_version"].as_i64(), Some(2));
    let (_, list) = send(&case.state, "GET", &case.path("/desktops"), &[&auth], "").await;
    let ended: Vec<_> = list["leases"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|l| l["end_reason"] == "v1_lease_gone")
        .collect();
    assert_eq!(ended.len(), 1, "{list}");
    assert_eq!(
        (
            ended[0]["state"].as_str(),
            ended[0]["fencing_version"].as_i64()
        ),
        (Some("lost"), Some(1))
    );
    // Another thread took it at V1: the stale row ends and V1's refusal is returned.
    v1.lock().unwrap().lease = Some((
        "pa-3".into(),
        "v1-other".into(),
        "cccccccc-0000-4000-8000-000000000000".into(),
        7,
    ));
    let (status, value) = acquire_pa3(&case, &auth).await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("desktop_leased"))
    );
    let (_, list) = send(&case.state, "GET", &case.path("/desktops"), &[&auth], "").await;
    assert!(list["leases"]
        .as_array()
        .unwrap()
        .iter()
        .all(|l| l["state"] != "active"));
    case.finish().await;
}

#[test]
fn broker_url_must_be_ipv4_loopback_http() {
    for url in [
        "https://127.0.0.1:18912",
        "http://10.0.0.1:18912",
        "http://localhost:18912",
        "http://127.0.0.1",
        "http://127.0.0.1:0",
    ] {
        assert!(
            desktop_broker::Broker::new(url, V1_TOKEN.into()).is_err(),
            "{url}"
        );
    }
    assert!(desktop_broker::Broker::new("http://127.0.0.1:18912/", V1_TOKEN.into()).is_ok());
    assert!(desktop_broker::Broker::new("http://127.0.0.1:18912", "short".into()).is_err());
    let chunked =
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n";
    assert_eq!(
        desktop_broker::parse_response(chunked),
        Some((200, json!({"a":1})))
    );
}

#[path = "desktop_inventory_integration_tests.rs"]
mod inventory_tests;
#[path = "desktop_sharing_http_tests.rs"]
mod sharing_tests;
