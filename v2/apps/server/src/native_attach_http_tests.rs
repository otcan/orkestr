//! The owner read of a native-attach hold and the health feature without a
//! window controller.
use super::*;
use crate::held_inputs::tests::fixture::{headers, state, Temporary, AUTHORITY, COOKIE};
use crate::native_attach::fixture::Holds;
use orkestr_v2_store_sqlite::Store;
use serde_json::{json, Value};

async fn fixture() -> (Temporary, AppState, ConversationId) {
    let root =
        Temporary(std::env::temp_dir().join(format!("native-attach-http-{}", Uuid::new_v4())));
    std::fs::create_dir(&root.0).unwrap();
    let store = Store::open(&root.0.join("core.sqlite3")).await.unwrap();
    let conversation = store
        .setup("synthetic-owner", "synthetic-hash")
        .await
        .unwrap();
    let owner = store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    store
        .save_session(&format!("browser:{COOKIE}"), &owner)
        .await
        .unwrap();
    (root, state(store), conversation)
}

async fn body(result: Result<Response, Error>) -> (StatusCode, Value) {
    let response = result.unwrap_or_else(IntoResponse::into_response);
    let code = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (code, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn read(state: &AppState, id: &str, h: HeaderMap) -> (StatusCode, Value) {
    body(status(State(state.clone()), h, Path(id.to_owned())).await).await
}

#[tokio::test]
async fn the_owner_reads_a_hold_only_where_holds_are_configured() {
    let (_root, mut state, conversation) = fixture().await;
    let id = conversation.to_string();
    let owner = || headers(Some(COOKIE), AUTHORITY);
    let (code, value) = read(&state, &id, owner()).await;
    assert_eq!(
        (code, value["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("native_attach_unconfigured"))
    );
    assert_eq!(features(&state, &["base"]), vec!["base"]);
    let holds = Holds::new();
    state.native_attach = Some(holds.holds.clone());
    assert_eq!(
        features(&state, &["base"]),
        vec!["base", "native_attach_hold_v1"]
    );
    let (code, value) = read(&state, &id, owner()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(
        value,
        json!({"conversation_id": id, "held": false, "provider": null,
            "native_session_id": null, "session_id": null, "acquired_at_ms": null,
            "expires_at_ms": null, "max_age_deadline_ms": null, "native_idle": true})
    );
    holds.hold(&conversation);
    let (code, value) = read(&state, &id, owner()).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(value["held"], json!(true));
    assert_eq!(value["provider"], json!("codex"));
    assert_eq!(
        value["native_session_id"],
        json!(Uuid::from_u128(0xa71e).to_string())
    );
    assert_eq!(
        value["session_id"],
        json!(Uuid::from_u128(0x5e55_1011).to_string())
    );
    let acquired = value["acquired_at_ms"].as_i64().unwrap();
    assert!(value["expires_at_ms"].as_i64().unwrap() > acquired);
    assert_eq!(
        value["max_age_deadline_ms"].as_i64(),
        Some(acquired + crate::native_attach::MAX_HOLD_AGE_MS)
    );
    // The hold names a session Core has never issued.
    assert_eq!(value["native_idle"], json!(false));
    // Owner session required; the identifier must be a conversation.
    let (code, _) = read(&state, &id, headers(None, AUTHORITY)).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let (code, _) = read(&state, "not-a-conversation", owner()).await;
    assert_eq!(code, StatusCode::BAD_REQUEST);
    holds.release(&conversation);
    let (_, value) = read(&state, &id, owner()).await;
    assert_eq!(value["held"], json!(false));
}

#[tokio::test]
async fn health_and_the_router_serve_holds_only_when_configured() {
    use crate::conversation_resources_http::tests::{case, send};
    let case = case().await;
    let mut state = case.state.clone();
    let advertised = |health: &Value| {
        health["features"]
            .as_array()
            .unwrap()
            .iter()
            .any(|feature| feature == "native_attach_hold_v1")
    };
    let (code, health) = send(&state, "GET", "/api/v2/health", &[], "").await;
    assert_eq!(code, 200);
    assert!(!advertised(&health));
    let holds = Holds::new();
    state.native_attach = Some(holds.holds.clone());
    let (code, health) = send(&state, "GET", "/api/v2/health", &[], "").await;
    assert_eq!(code, 200);
    assert!(advertised(&health));
    let cookie = format!("Cookie: orkestr_v2_session={}", case.cookie);
    let path = case.path("/native-attach");
    let (code, value) = send(&state, "GET", &path, &[&cookie], "").await;
    assert_eq!((code, value["held"].clone()), (200, json!(false)));
    case.finish().await;
}
