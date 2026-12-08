use super::*;
use argon2::{
    password_hash::{rand_core::OsRng, SaltString},
    Argon2, PasswordHasher,
};
use sha2::Digest;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const HOST: &str = "127.0.0.1:19883";
const ORIGIN: &str = "http://127.0.0.1:19883";
const PASSWORD: &str = "synthetic-password-0000";
const FIREFOX: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";

pub(crate) struct Case {
    pub(crate) root: std::path::PathBuf,
    pub(crate) state: AppState,
}
pub(crate) async fn case() -> Case {
    let root = std::env::temp_dir().join(format!("browser-devices-http-{}", Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    let hash = Argon2::default()
        .hash_password(PASSWORD.as_bytes(), &SaltString::generate(&mut OsRng))
        .unwrap()
        .to_string();
    store.setup("synthetic-owner", &hash).await.unwrap();
    let state = AppState::new(store, "e".repeat(64), ORIGIN.into()).unwrap();
    Case { root, state }
}
pub(crate) struct Reply {
    pub(crate) status: u16,
    pub(crate) head: String,
    pub(crate) body: String,
}
impl Reply {
    pub(crate) fn cookie(&self) -> Option<String> {
        self.head
            .lines()
            .find(|line| line.to_ascii_lowercase().starts_with("set-cookie:"))
            .map(|line| line.split_once(':').unwrap().1.trim().to_owned())
    }
    pub(crate) fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.body).unwrap()
    }
}
pub(crate) async fn send(
    state: &AppState,
    method: &str,
    path: &str,
    headers: &[String],
    body: &str,
) -> Reply {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let app =
        crate::router(state.clone()).into_make_service_with_connect_info::<std::net::SocketAddr>();
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = stopped.await;
            })
            .await
            .unwrap();
    });
    let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
    let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n", body.len());
    for header in headers {
        request.push_str(header);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    request.push_str(body);
    socket.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    socket.read_to_end(&mut response).await.unwrap();
    let _ = stop.send(());
    server.await.unwrap();
    let text = String::from_utf8_lossy(&response).to_string();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    let body = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        body.split("\r\n").skip(1).step_by(2).collect::<String>()
    } else {
        body.to_owned()
    };
    Reply {
        status: head[9..12].parse().unwrap(),
        head: head.to_owned(),
        body,
    }
}
pub(crate) fn origin() -> String {
    format!("Origin: {ORIGIN}")
}
pub(crate) async fn login(case: &Case, remember: Option<bool>) -> (String, String, Reply) {
    let mut body = serde_json::json!({"username": "synthetic-owner", "password": PASSWORD});
    if let Some(remember) = remember {
        body["remember"] = remember.into();
    }
    let reply = send(
        &case.state,
        "POST",
        "/api/v2/browser/session",
        &[origin(), format!("User-Agent: {FIREFOX}")],
        &body.to_string(),
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let set = reply.cookie().unwrap();
    let value = set
        .split(';')
        .next()
        .unwrap()
        .split_once('=')
        .unwrap()
        .1
        .to_owned();
    let csrf = reply.json()["csrf_token"].as_str().unwrap().to_owned();
    (value, csrf, reply)
}
pub(crate) fn cookie(value: &str) -> String {
    format!("Cookie: orkestr_v2_session={value}")
}
fn max_age(set_cookie: &str) -> i64 {
    set_cookie
        .split(';')
        .find_map(|part| part.trim().strip_prefix("Max-Age="))
        .unwrap()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn ordinary_sign_in_keeps_twelve_hours_and_no_device() {
    let case = case().await;
    for remember in [None, Some(false)] {
        let (value, _, reply) = login(&case, remember).await;
        let set = reply.cookie().unwrap();
        assert!(set.contains("HttpOnly; SameSite=Strict"));
        assert_eq!(max_age(&set), 43_200);
        let session = send(
            &case.state,
            "GET",
            "/api/v2/browser/session",
            &[cookie(&value)],
            "",
        )
        .await;
        assert_eq!(session.status, 200);
        assert_eq!(
            session.cookie(),
            None,
            "an ordinary session's cookie is not refreshed"
        );
        let devices = send(
            &case.state,
            "GET",
            "/api/v2/browser/devices",
            &[cookie(&value)],
            "",
        )
        .await;
        assert_eq!(devices.json()["devices"], serde_json::json!([]));
    }
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn remembered_sign_in_lists_this_device_without_secrets() {
    let case = case().await;
    let (value, _, reply) = login(&case, Some(true)).await;
    let set = reply.cookie().unwrap();
    assert!(set.contains("HttpOnly; SameSite=Strict"));
    assert_eq!(max_age(&set), 30 * 86_400);
    let session = send(
        &case.state,
        "GET",
        "/api/v2/browser/session",
        &[cookie(&value)],
        "",
    )
    .await;
    let refreshed = session.cookie().unwrap();
    assert!((30 * 86_400 - 5..=30 * 86_400).contains(&max_age(&refreshed)));
    let devices = send(
        &case.state,
        "GET",
        "/api/v2/browser/devices",
        &[cookie(&value)],
        "",
    )
    .await;
    assert_eq!(devices.status, 200);
    let list = devices.json()["devices"].as_array().unwrap().clone();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["label"], "Firefox on Linux");
    assert_eq!(list[0]["current"], true);
    let keys: Vec<_> = list[0].as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        [
            "created_at",
            "current",
            "expires_at",
            "id",
            "label",
            "last_seen_at"
        ]
    );
    assert!(!devices.body.contains(&value), "token in the device list");
    let digest = format!(
        "{:x}",
        sha2::Sha256::digest(format!("browser:{value}").as_bytes())
    );
    assert!(
        !devices.body.contains(&digest),
        "token hash in the device list"
    );
    // A machine bearer cannot use the browser device routes.
    let bearer = send(
        &case.state,
        "GET",
        "/api/v2/browser/devices",
        &["Authorization: Bearer synthetic".into()],
        "",
    )
    .await;
    assert_eq!(bearer.status, 401);
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn revoking_needs_origin_and_csrf_and_ends_that_device_only() {
    let case = case().await;
    let (first, first_csrf, _) = login(&case, Some(true)).await;
    let (second, _, _) = login(&case, Some(true)).await;
    let list = send(
        &case.state,
        "GET",
        "/api/v2/browser/devices",
        &[cookie(&first)],
        "",
    )
    .await
    .json();
    let other = list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["current"] == false)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = list["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["current"] == true)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/api/v2/browser/devices/{other}");
    // No CSRF, wrong Origin: refused, nothing revoked.
    assert_eq!(
        send(
            &case.state,
            "DELETE",
            &path,
            &[cookie(&first), origin()],
            ""
        )
        .await
        .status,
        403
    );
    assert_eq!(
        send(
            &case.state,
            "DELETE",
            &path,
            &[
                cookie(&first),
                "Origin: http://evil.example".into(),
                format!("x-orkestr-csrf: {first_csrf}")
            ],
            ""
        )
        .await
        .status,
        403
    );
    assert_eq!(
        send(
            &case.state,
            "GET",
            "/api/v2/browser/session",
            &[cookie(&second)],
            ""
        )
        .await
        .status,
        200
    );
    // With Origin and CSRF: the other device ends, this one stays.
    let csrf = format!("x-orkestr-csrf: {first_csrf}");
    let revoked = send(
        &case.state,
        "DELETE",
        &path,
        &[cookie(&first), origin(), csrf.clone()],
        "",
    )
    .await;
    assert_eq!(revoked.status, 204);
    assert_eq!(revoked.cookie(), None);
    assert_eq!(
        send(
            &case.state,
            "GET",
            "/api/v2/browser/session",
            &[cookie(&second)],
            ""
        )
        .await
        .status,
        401
    );
    assert_eq!(
        send(
            &case.state,
            "GET",
            "/api/v2/browser/session",
            &[cookie(&first)],
            ""
        )
        .await
        .status,
        200
    );
    assert_eq!(
        send(
            &case.state,
            "DELETE",
            &path,
            &[cookie(&first), origin(), csrf.clone()],
            ""
        )
        .await
        .status,
        404
    );
    let unknown = format!("/api/v2/browser/devices/{}", Uuid::new_v4());
    assert_eq!(
        send(
            &case.state,
            "DELETE",
            &unknown,
            &[cookie(&first), origin(), csrf.clone()],
            ""
        )
        .await
        .status,
        404
    );
    // Revoking this browser's own device signs it out here.
    let own = send(
        &case.state,
        "DELETE",
        &format!("/api/v2/browser/devices/{mine}"),
        &[cookie(&first), origin(), csrf],
        "",
    )
    .await;
    assert_eq!(own.status, 204);
    assert_eq!(max_age(&own.cookie().unwrap()), 0);
    assert_eq!(
        send(
            &case.state,
            "GET",
            "/api/v2/browser/session",
            &[cookie(&first)],
            ""
        )
        .await
        .status,
        401
    );
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn signing_out_of_a_remembered_device_ends_it() {
    let case = case().await;
    let (remembered, csrf, _) = login(&case, Some(true)).await;
    let (plain, _, _) = login(&case, None).await;
    let out = send(
        &case.state,
        "DELETE",
        "/api/v2/browser/session",
        &[
            cookie(&remembered),
            origin(),
            format!("x-orkestr-csrf: {csrf}"),
        ],
        "",
    )
    .await;
    assert_eq!(out.status, 204);
    assert_eq!(
        send(
            &case.state,
            "GET",
            "/api/v2/browser/session",
            &[cookie(&remembered)],
            ""
        )
        .await
        .status,
        401
    );
    let list = send(
        &case.state,
        "GET",
        "/api/v2/browser/devices",
        &[cookie(&plain)],
        "",
    )
    .await
    .json();
    assert_eq!(list["devices"], serde_json::json!([]));
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[test]
fn device_labels_come_from_browser_family_and_platform_only() {
    let label = |agent: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(header::USER_AGENT, agent.parse().unwrap());
        label(&headers)
    };
    assert_eq!(label(FIREFOX), "Firefox on Linux");
    assert_eq!(label("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 Version/18.0 Mobile/15E148 Safari/604.1"), "Safari on iPhone");
    assert_eq!(
        label(
            "Mozilla/5.0 (Windows NT 10.0) AppleWebKit/537.36 Chrome/140.0 Safari/537.36 Edg/140.0"
        ),
        "Edge on Windows"
    );
    assert_eq!(
        label(
            "Mozilla/5.0 (Linux; Android 15) AppleWebKit/537.36 Chrome/140.0 Mobile Safari/537.36"
        ),
        "Chrome on Android"
    );
    assert_eq!(label("curl/8"), "Browser");
    assert_eq!(super::label(&HeaderMap::new()), "Browser");
}

#[tokio::test]
async fn a_password_change_ends_every_remembered_device() {
    let mut case = case().await;
    // As in owner_password's own tests: this installation may rotate passwords.
    case.state = case.state.clone().with_password_rotation_ready();
    let (first, csrf, _) = login(&case, Some(true)).await;
    let (second, _, _) = login(&case, Some(true)).await;
    let body = serde_json::json!({
        "username": "synthetic-owner",
        "current_password": PASSWORD,
        "new_password": "synthetic-password-1111",
    })
    .to_string();
    let changed = send(
        &case.state,
        "POST",
        "/api/v2/browser/password",
        &[cookie(&first), origin(), format!("x-orkestr-csrf: {csrf}")],
        &body,
    )
    .await;
    assert!(changed.status < 300, "{} {}", changed.status, changed.body);
    for value in [&first, &second] {
        assert_eq!(
            send(
                &case.state,
                "GET",
                "/api/v2/browser/session",
                &[cookie(value)],
                ""
            )
            .await
            .status,
            401
        );
        assert_eq!(
            send(
                &case.state,
                "GET",
                "/api/v2/browser/devices",
                &[cookie(value)],
                ""
            )
            .await
            .status,
            401
        );
    }
    std::fs::remove_dir_all(&case.root).unwrap();
}

#[tokio::test]
async fn health_advertises_browser_devices() {
    let case = case().await;
    let health = send(&case.state, "GET", "/api/v2/health", &[], "")
        .await
        .json();
    assert!(health["features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "browser_devices_v1"));
    std::fs::remove_dir_all(&case.root).unwrap();
}
