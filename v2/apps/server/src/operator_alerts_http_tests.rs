use super::*;
use crate::conversation_resources_http::tests::{case, send, Case};
use axum::body::Body;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const ORIGIN: &str = "Origin: http://127.0.0.1:19882";

fn event() -> Value {
    json!({
        "source": "synthetic:dev", "name": "capacity", "event_id": "notice-1",
        "severity": "crit", "action_item": true, "title": "<script>synthetic</script>"
    })
}

fn bearer(token: &str) -> String {
    format!("Authorization: Bearer {token}")
}

fn session(cookie: &str) -> String {
    format!("Cookie: orkestr_v2_session={cookie}")
}

async fn issue(case: &Case) -> String {
    case.state
        .store
        .create_alerts_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "synthetic alerts",
            TOKEN,
        )
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn operator_alerts_http_auth_matrix() {
    let case = case().await;
    let id = issue(&case).await;
    let adapter = "1".repeat(64);
    let coordinator = "2".repeat(64);
    let adapter_session = "3".repeat(64);
    let browser = format!("browser:{}", case.cookie);
    for (secret, scope) in [(&adapter, None), (&coordinator, Some(&case.conversation))] {
        case.state
            .store
            .create_scoped_service_credential(
                &browser,
                "synthetic-hash",
                "other service",
                secret,
                scope,
            )
            .await
            .unwrap()
            .unwrap();
    }
    assert!(case
        .state
        .store
        .exchange_service_session(&adapter, &format!("browser:{adapter_session}"))
        .await
        .unwrap()
        .is_some());
    let owner_cookie = session(&case.cookie);
    let service_cookie = session(&adapter_session);
    let alerts = bearer(TOKEN);
    let owner = case.auth();
    let adapter = bearer(&adapter);
    let coordinator = bearer(&coordinator);
    let grant = format!("{AGENT_TIMER_GRANT_HEADER}: synthetic");
    let payload = event().to_string();

    for (headers, status) in [
        (&[][..], 401),
        (&[owner.as_str()][..], 401),
        (&[adapter.as_str()][..], 401),
        (&[coordinator.as_str()][..], 401),
        (&[grant.as_str()][..], 401),
        (&[&alerts, grant.as_str()][..], 401),
        (&[alerts.as_str(), alerts.as_str()][..], 401),
        (&[&alerts, ORIGIN][..], 403),
        (&[owner_cookie.as_str()][..], 403),
        (&[service_cookie.as_str()][..], 403),
    ] {
        assert_eq!(
            send(&case.state, "POST", PATH, headers, &payload).await.0,
            status,
            "{headers:?}"
        );
    }
    let read_headers: &[&[&str]] = &[
        &[][..],
        &[alerts.as_str()][..],
        &[owner.as_str()][..],
        &[service_cookie.as_str()][..],
        &[grant.as_str()][..],
        &[&owner_cookie, grant.as_str()][..],
    ];
    for headers in read_headers {
        assert_eq!(
            send(&case.state, "GET", PATH, headers, "").await.0,
            401,
            "{headers:?}"
        );
    }
    assert_eq!(
        send(&case.state, "GET", "/api/v2/ledger", &[&alerts], "")
            .await
            .0,
        401
    );
    assert_eq!(
        send(
            &case.state,
            "POST",
            "/api/v2/ledger/commands",
            &[&alerts],
            "{}"
        )
        .await
        .0,
        401
    );
    let coordinator_answers = case.path("/ledger/coordinator-answers");
    assert_eq!(
        send(&case.state, "GET", &coordinator_answers, &[&alerts], "")
            .await
            .0,
        401
    );
    assert_eq!(
        send(
            &case.state,
            "POST",
            "/api/v2/machine/service-session",
            &[],
            &json!({"service_token": TOKEN}).to_string()
        )
        .await
        .0,
        401
    );

    let (status, list) = send(
        &case.state,
        "GET",
        "/api/v2/browser/service-credentials",
        &[&owner_cookie],
        "",
    )
    .await;
    assert_eq!(status, 200);
    let row = list
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap();
    assert_eq!(row["purpose"], "alerts");
    assert!(row.get("conversation_scope").is_none());

    let (status, receipt) = send(&case.state, "POST", PATH, &[&alerts], &payload).await;
    assert_eq!(status, 200, "{receipt}");
    assert_eq!(receipt, json!({"accepted": 1, "duplicates": 0}));
    let (_, receipt) = send(
        &case.state,
        "POST",
        PATH,
        &[&alerts],
        &json!([event()]).to_string(),
    )
    .await;
    assert_eq!(receipt, json!({"accepted": 0, "duplicates": 1}));
    let (status, snapshot) = send(&case.state, "GET", PATH, &[&owner_cookie], "").await;
    assert_eq!(status, 200);
    assert_eq!(
        snapshot["totals"],
        json!({"firing_action": 1, "firing": 1, "resolved": 0})
    );
    assert_eq!(snapshot["alerts"][0]["title"], event()["title"]);
    assert_eq!(snapshot["alerts"][0]["count"], 1);

    assert_eq!(
        send(
            &case.state,
            "POST",
            PATH,
            &[&alerts],
            &json!(vec![event(); 51]).to_string()
        )
        .await
        .0,
        400
    );
    let mut impersonation = event();
    impersonation["owner_id"] = json!("foreign");
    assert_eq!(
        send(
            &case.state,
            "POST",
            PATH,
            &[&alerts],
            &impersonation.to_string()
        )
        .await
        .0,
        422
    );
    case.state
        .store
        .revoke_service_credential(&browser, &id)
        .await
        .unwrap();
    assert_eq!(
        send(&case.state, "POST", PATH, &[&alerts], &payload)
            .await
            .0,
        401
    );
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_http_commit_wakes_existing_live_channel() {
    use axum::body::HttpBody;
    use std::{future::poll_fn, pin::Pin, time::Duration};

    async fn chunk(body: &mut Body) -> String {
        let frame = poll_fn(|cx| Pin::new(&mut *body).poll_frame(cx))
            .await
            .unwrap()
            .unwrap();
        String::from_utf8_lossy(&frame.into_data().unwrap()).into_owned()
    }

    let case = case().await;
    issue(&case).await;
    let router = crate::router(case.state.clone());
    let response = router
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/api/v2/live/events?w={PATH}"))
                .header(header::HOST, "127.0.0.1:19882")
                .header(
                    header::COOKIE,
                    format!("orkestr_v2_session={}", case.cookie),
                )
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut stream = response.into_body();
    let mut seen = String::new();
    tokio::time::timeout(Duration::from_secs(8), async {
        while !(seen.contains("event: watching") && seen.contains(PATH)) {
            seen.push_str(&chunk(&mut stream).await);
        }
        seen.clear();
        let status = send(
            &case.state,
            "POST",
            PATH,
            &[&bearer(TOKEN)],
            &event().to_string(),
        )
        .await
        .0;
        assert_eq!(status, 200);
        while !(seen.contains("event: changed") && seen.contains(PATH)) {
            seen.push_str(&chunk(&mut stream).await);
        }
    })
    .await
    .expect("the first alert write should wake the channel without polling");
    drop(stream);
    case.finish().await;
}

#[tokio::test]
async fn operator_alerts_http_issuance_requires_password_and_no_scope() {
    use argon2::{password_hash::SaltString, Argon2, PasswordHasher};
    use sha2::{Digest, Sha256};

    let case = case().await;
    let password = "synthetic-alerts-owner-password";
    let salt = SaltString::encode_b64(b"synthetic-test-salt").unwrap();
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .unwrap()
        .to_string();
    let browser = format!("browser:{}", case.cookie);
    case.state
        .store
        .change_owner_password(&browser, "synthetic-hash", &hash)
        .await
        .unwrap();
    let owner = case
        .state
        .store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    case.state
        .store
        .save_session(&browser, &owner)
        .await
        .unwrap();
    let csrf = format!(
        "{:x}",
        Sha256::digest(format!("orkestr-v2-browser-csrf-v1:{}", case.cookie))
    );
    let issue_path = "/api/v2/browser/service-credentials";
    let cookie = session(&case.cookie);
    let csrf = format!("X-Orkestr-CSRF: {csrf}");
    let headers = [cookie.as_str(), ORIGIN, csrf.as_str()];
    let mut issue = json!({
        "username": "synthetic-owner", "current_password": password,
        "label": "Synthetic alert sender", "purpose": "alerts", "conversation_scope": case.conversation,
    });
    assert_eq!(
        send(
            &case.state,
            "POST",
            issue_path,
            &headers,
            &issue.to_string()
        )
        .await
        .0,
        400
    );
    issue.as_object_mut().unwrap().remove("conversation_scope");
    issue["current_password"] = json!("synthetic-wrong-password");
    assert_eq!(
        send(
            &case.state,
            "POST",
            issue_path,
            &headers,
            &issue.to_string()
        )
        .await
        .0,
        401
    );
    issue["current_password"] = json!(password);
    let (status, value) = send(
        &case.state,
        "POST",
        issue_path,
        &headers,
        &issue.to_string(),
    )
    .await;
    assert_eq!(status, 200);
    let mut numeric_action = event();
    numeric_action["action_item"] = json!(1);
    let (status, response) = send(
        &case.state,
        "POST",
        PATH,
        &[&bearer(value["service_token"].as_str().unwrap())],
        &numeric_action.to_string(),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    case.finish().await;
}
