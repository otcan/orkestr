//! Owner-authorized use of a desktop with an existing viewer.
use super::*;

async fn bind_demo(c: &Case, chat: &Chat, thread: &str) {
    let path = chat.path("/desktop-binding");
    let body = json!({"expected_revision":1,"v1_thread_id":thread,"desktop_slugs":["demo"]});
    let (status, result) = send(&c.state, "PUT", &path, &[&c.auth()], &body.to_string()).await;
    assert_eq!(status, 200, "{result}");
}

const CONSENT: &str = r#"{"binding_revision":2,"grant_generation":1}"#;

#[tokio::test]
async fn authenticated_owner_can_pair_one_existing_viewer_without_replacing_it() {
    let (c, v1, a, b) = setup(FakeV1 {
        desks: vec!["demo"],
        ..Default::default()
    })
    .await;
    bind_demo(&c, &a, "v1-a").await;
    bind_demo(&c, &b, "v1-b").await;
    let headers = browser(&c);
    let auth: Vec<&str> = headers.iter().map(String::as_str).collect();
    let path = a.path("/desktops/demo/allow-while-viewing");
    let other = b.path("/desktops/demo/allow-while-viewing");
    let (status, link) = send(&c.state, "POST", "/api/v2/desktops/demo/link", &auth, "{}").await;
    assert_eq!(status, 200, "{link}");
    assert_eq!(link["viewer_recorded"], true);
    assert_eq!(step(&c, &a, "demo").await.0, 409);
    for bad in [
        vec![],
        vec![a.header()],
        vec![c.auth()],
        headers[..2].to_vec(),
    ] {
        let h: Vec<_> = bad.iter().map(String::as_str).collect();
        let status = send(&c.state, "POST", &path, &h, CONSENT).await.0;
        assert!(matches!(status, 401 | 403), "{status}");
    }
    for body in [
        r#"{"binding_revision":1,"grant_generation":1}"#,
        r#"{"binding_revision":2,"grant_generation":0}"#,
    ] {
        assert_eq!(send(&c.state, "POST", &path, &auth, body).await.0, 409);
    }
    assert_eq!(
        send(
            &c.state,
            "POST",
            &a.path("/desktops/other/allow-while-viewing"),
            &auth,
            CONSENT
        )
        .await
        .0,
        409
    );
    let before = v1.lock().unwrap().calls.len();
    let (status, receipt) = send(&c.state, "POST", &path, &auth, CONSENT).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt["reservation"]["mine"], true);
    assert_eq!(receipt["reservation"]["kind"], "task");
    assert_eq!(receipt["owner_viewer"]["until_ms"], link["viewer_until_ms"]);
    assert_eq!(
        send(&c.state, "POST", &path, &auth, CONSENT).await.1,
        receipt
    );
    assert_eq!(send(&c.state, "POST", &other, &auth, CONSENT).await.0, 409);
    assert_eq!(v1.lock().unwrap().calls.len(), before);
    assert_eq!(step(&c, &a, "demo").await.0, 201);
    assert_eq!(step(&c, &b, "demo").await.0, 409);
    assert_eq!(
        send(
            &c.state,
            "DELETE",
            "/api/v2/desktops/demo/reservation",
            &auth,
            ""
        )
        .await
        .0,
        200
    );
    assert_eq!(step(&c, &a, "demo").await.0, 409);
    assert_eq!(v1_acquires(&v1, "demo"), 1);
    c.finish().await;
}

#[tokio::test]
async fn standalone_viewer_pairing_respects_handoff_and_running_system_step() {
    let (c, v1, a, b) = setup(FakeV1 {
        desks: vec!["demo"],
        ..Default::default()
    })
    .await;
    bind_demo(&c, &a, "v1-a").await;
    let path = a.path("/desktops/demo/allow-while-viewing");
    let headers = browser(&c);
    let auth: Vec<_> = headers.iter().map(String::as_str).collect();
    let (status, receipt) = send(&c.state, "POST", &path, &auth, CONSENT).await;
    assert_eq!(status, 200, "{receipt}");
    assert!(receipt["owner_viewer"].is_null());
    assert_eq!(receipt["reservation"]["mine"], true);
    assert!(receipt["reservation"]["until_ms"].as_i64().unwrap() <= now_ms() + 30 * 60_000);
    assert_eq!(step(&c, &a, "demo").await.0, 201);
    assert_eq!(
        reservation(&c, &a, "demo", json!({"op":"handoff"})).await.0,
        200
    );
    assert_eq!(send(&c.state, "POST", &path, &auth, CONSENT).await.0, 409);
    assert_eq!(
        reservation(&c, &a, "demo", json!({"op":"unreserve"}))
            .await
            .0,
        200
    );
    let acquire = b.path("/desktops/demo/acquire");
    let body = r#"{"ttl_ms":120000,"purpose":"sync","system_step":true}"#;
    let (status, held) = send(&c.state, "POST", &acquire, &[&b.header()], body).await;
    assert_eq!(status, 201, "{held}");
    let (status, error) = send(&c.state, "POST", &path, &auth, CONSENT).await;
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "desktop_lease_active");
    assert!(v1.lock().unwrap().leases.contains_key("demo"));
    c.finish().await;
}
