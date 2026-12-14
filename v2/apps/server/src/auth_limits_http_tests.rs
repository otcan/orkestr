use super::*;
use argon2::{password_hash::SaltString, Algorithm, Argon2, Params, PasswordHasher, Version};
use axum::{body::Body, http::Request};
use serde_json::{json, Value};
use tower::ServiceExt;

const A: &str = "127.0.0.1:10001";
const B: &str = "192.0.2.2:10002";
const C: &str = "192.0.2.3:10003";
const HOST: &str = "example.test";
const ORIGIN: &str = "https://example.test";
const BOOTSTRAP: &str = "synthetic-bootstrap-auth-limits-only";
const PASSWORD: &str = "synthetic-owner-password";
const SERVICE_TOKEN: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SETUP: &str = "/api/v2/setup";
const BROWSER: &str = "/api/v2/browser/session";
const MACHINE: &str = "/api/v2/machine/session";
const SERVICE: &str = "/api/v2/machine/service-session";

struct Fixture {
    root: std::path::PathBuf,
    store: Store,
    app: Router,
}

impl Fixture {
    async fn new(configured: bool, probe_cap: u32) -> Self {
        Self::with_budgets(configured, probe_cap, AuthBudgets::default()).await
    }

    async fn with_budgets(configured: bool, probe_cap: u32, budgets: AuthBudgets) -> Self {
        let root = std::env::temp_dir().join(format!("auth-limits-http-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
        if configured {
            let salt = SaltString::encode_b64(b"synthetic-auth-limits-salt").unwrap();
            let hash = Argon2::new(
                Algorithm::Argon2id,
                Version::V0x13,
                Params::new(32, 1, 1, None).unwrap(),
            )
            .hash_password(PASSWORD.as_bytes(), &salt)
            .unwrap()
            .to_string();
            store.setup("owner", &hash).await.unwrap();
            let owner = store.credentials("owner").await.unwrap().unwrap().0;
            let session = "browser:synthetic-service-issuer";
            store.save_session(session, &owner).await.unwrap();
            store
                .create_service_credential(session, &hash, "synthetic consumer", SERVICE_TOKEN)
                .await
                .unwrap()
                .unwrap();
        }
        let rule = |limit| Rule {
            attempts: limit,
            failures: limit,
            attempt_window: Duration::from_secs(10),
            failure_window: Duration::from_secs(10),
        };
        let limits = |rules| {
            Arc::new(AuthLimits {
                rules,
                ..AuthLimits::default()
            })
        };
        let mut state = AppState::new(store.clone(), BOOTSTRAP.into(), ORIGIN.into()).unwrap();
        state.auth_limits = AuthBudgets {
            setup_probe: limits(Rules {
                client: rule(1),
                source: rule(2),
                server: rule(probe_cap),
            }),
            password: limits(Rules {
                client: Rule {
                    attempts: 8,
                    ..rule(4)
                },
                source: Rule {
                    attempts: 3,
                    ..rule(2)
                },
                server: rule(8),
            }),
            service: limits(Rules {
                client: rule(2),
                source: rule(2),
                server: rule(3),
            }),
            ..budgets
        };
        Self {
            root,
            store,
            app: router(state),
        }
    }

    async fn request(
        &self,
        peer: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Response {
        let mut request = Request::builder()
            .method(if body.is_some() { "POST" } else { "GET" })
            .uri(path)
            .extension(ConnectInfo(peer.parse::<SocketAddr>().unwrap()))
            .header(header::HOST, HOST)
            .header(header::CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let body = body.map_or_else(Body::empty, |value| Body::from(value.to_string()));
        self.app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap()
    }

    async fn close(self) {
        self.store.close().await;
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

fn owner_password(password: &str) -> Option<Value> {
    Some(json!({"username": "owner", "password": password}))
}

fn service_token(token: &str) -> Option<Value> {
    Some(json!({"service_token": token}))
}

async fn limited(response: Response, seconds: u64) {
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        response.headers().get(header::RETRY_AFTER).unwrap(),
        seconds.to_string().as_str()
    );
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(body.as_object().unwrap().len(), 4);
}

#[tokio::test]
async fn setup_probes_and_password_failures_leave_other_authentication_capacity() {
    let fixture = Fixture::new(true, 3).await;
    for headers in [&[][..], &[("x-orkestr-bootstrap", "synthetic-invalid")][..]] {
        assert_eq!(
            fixture.request(A, SETUP, headers, None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    limited(
        fixture
            .request(A, SETUP, &[("x-forwarded-for", "192.0.2.99")], None)
            .await,
        10,
    )
    .await;
    let bootstrap = [("x-orkestr-bootstrap", BOOTSTRAP)];
    assert_eq!(
        fixture.request(B, SETUP, &bootstrap, None).await.status(),
        StatusCode::OK
    );
    limited(fixture.request(B, SETUP, &bootstrap, None).await, 10).await;
    assert_eq!(
        fixture
            .request(A, SETUP, &[], owner_password(PASSWORD))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let browser = [("origin", ORIGIN)];
    for _ in 0..2 {
        let wrong = owner_password("synthetic-wrong-password");
        assert_eq!(
            fixture.request(A, BROWSER, &browser, wrong).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    limited(
        fixture
            .request(A, BROWSER, &browser, owner_password(PASSWORD))
            .await,
        10,
    )
    .await;
    let reply = fixture
        .request(B, BROWSER, &browser, owner_password(PASSWORD))
        .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert!(reply.headers().contains_key(header::SET_COOKIE));
    let reply = fixture
        .request(B, MACHINE, &[], owner_password(PASSWORD))
        .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert!(!reply.headers().contains_key(header::SET_COOKIE));
    let reply = fixture
        .request(A, SERVICE, &[], service_token(SERVICE_TOKEN))
        .await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert!(reply.headers().contains_key(header::SET_COOKIE));
    fixture.close().await;
}

#[tokio::test]
async fn only_the_previously_verified_source_can_sign_in_during_the_account_limit() {
    let budgets = AuthBudgets::configured(|name| match name {
        "ORKESTR_TRUST_PROXY_HEADERS" => Some("1".into()),
        "ORKESTR_TRUSTED_PROXY_IPS" => Some("127.0.0.1".into()),
        _ => None,
    });
    let fixture = Fixture::with_budgets(true, 3, budgets).await;
    let browser = [("origin", ORIGIN)];
    let response = fixture
        .request(B, BROWSER, &browser, owner_password(PASSWORD))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    for client in 3..=6 {
        let peer = format!("192.0.2.{client}:10000");
        let reply = fixture
            .request(
                &peer,
                MACHINE,
                &[],
                owner_password("synthetic-wrong-password"),
            )
            .await;
        assert_eq!(reply.status(), StatusCode::UNAUTHORIZED);
    }
    let spoofed = [("origin", ORIGIN), ("x-forwarded-for", "192.0.2.2")];
    let response = fixture
        .request(
            "192.0.2.7:10000",
            BROWSER,
            &spoofed,
            owner_password(PASSWORD),
        )
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let response = fixture
        .request(B, MACHINE, &[], owner_password("synthetic-wrong-password"))
        .await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let response = fixture
        .request(B, BROWSER, &browser, owner_password(PASSWORD))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let response = fixture
        .request(B, BROWSER, &browser, owner_password(PASSWORD))
        .await;
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    fixture.close().await;
}

#[tokio::test]
async fn service_lookup_cap_reserves_work_for_another_source_and_precedes_storage() {
    let fixture = Fixture::new(true, 3).await;
    let unknown = format!("{:064x}", 1);
    for _ in 0..2 {
        assert_eq!(
            fixture
                .request(B, SERVICE, &[], service_token(&unknown))
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
    }
    limited(
        fixture
            .request(B, SERVICE, &[], service_token(SERVICE_TOKEN))
            .await,
        10,
    )
    .await;
    assert_eq!(
        fixture
            .request(C, SERVICE, &[], service_token(SERVICE_TOKEN))
            .await
            .status(),
        StatusCode::OK
    );
    fixture.store.close().await;
    limited(
        fixture
            .request(C, SERVICE, &[], service_token(SERVICE_TOKEN))
            .await,
        10,
    )
    .await;
    fixture.close().await;
}

#[tokio::test]
async fn loopback_service_lookups_use_the_global_cap_without_a_source_cap() {
    let fixture = Fixture::new(true, 3).await;
    let unknown = format!("{:064x}", 1);
    for _ in 0..2 {
        let response = fixture
            .request(A, SERVICE, &[], service_token(&unknown))
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }
    // The local source has reached the injected cap for remote sources.
    // The valid local exchange can use the remaining global slot.
    let response = fixture
        .request(A, SERVICE, &[], service_token(SERVICE_TOKEN))
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    fixture.store.close().await;
    limited(
        fixture
            .request("[::1]:10001", SERVICE, &[], service_token(SERVICE_TOKEN))
            .await,
        10,
    )
    .await;
    fixture.close().await;
}

#[tokio::test]
async fn retry_after_counts_down_to_the_window_reset_without_charging_denials() {
    let fixture = Fixture::new(false, 3).await;
    tokio::time::pause();
    for _ in 0..2 {
        assert_eq!(
            fixture.request(A, SETUP, &[], None).await.status(),
            StatusCode::UNAUTHORIZED
        );
    }
    limited(fixture.request(A, SETUP, &[], None).await, 10).await;
    tokio::time::advance(Duration::from_millis(1250)).await;
    limited(fixture.request(A, SETUP, &[], None).await, 9).await;
    tokio::time::advance(Duration::from_millis(8750)).await;
    assert_eq!(
        fixture.request(A, SETUP, &[], None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    fixture.close().await;
}

#[tokio::test]
async fn default_loopback_proxy_uses_last_forwarded_entry_and_ignores_untrusted_headers() {
    let budgets = AuthBudgets::configured(|_| None);
    let fixture = Fixture::with_budgets(false, 6, budgets).await;
    tokio::time::pause();
    for (peer, forwarded, status) in [
        (B, "203.0.113.1", StatusCode::UNAUTHORIZED),
        (B, "203.0.113.2", StatusCode::UNAUTHORIZED),
        (B, "203.0.113.3", StatusCode::TOO_MANY_REQUESTS),
        (A, "203.0.113.1, 192.0.2.9", StatusCode::UNAUTHORIZED),
        (A, "203.0.113.2, 192.0.2.9", StatusCode::UNAUTHORIZED),
        (
            "[::1]:10001",
            "203.0.113.3, 192.0.2.9",
            StatusCode::TOO_MANY_REQUESTS,
        ),
        (
            "[::1]:10001",
            "203.0.113.3, 192.0.2.10",
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let response = fixture
            .request(peer, SETUP, &[("x-forwarded-for", forwarded)], None)
            .await;
        assert_eq!(response.status(), status);
    }
    fixture.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "audit race fixture requires owner approval"]
async fn parallel_setup_requests_share_the_atomic_aggregate_cap() {
    let fixture = Arc::new(Fixture::new(false, 1).await);
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let request = |peer| {
        let fixture = fixture.clone();
        let barrier = barrier.clone();
        tokio::spawn(async move {
            barrier.wait().await;
            fixture.request(peer, SETUP, &[], None).await.status()
        })
    };
    let (a, b) = tokio::join!(request(A), request(B));
    let mut statuses = [a.unwrap().as_u16(), b.unwrap().as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [401, 429]);
    Arc::try_unwrap(fixture).ok().unwrap().close().await;
}
