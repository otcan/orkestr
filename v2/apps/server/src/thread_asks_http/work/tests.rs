use super::*;
use crate::conversation_resources_http::tests::{case, send};
use orkestr_v2_application::IntakeStore;

#[tokio::test]
async fn thread_work_routes_require_the_scoped_machine_grant_and_validate_bounds() {
    let case = case().await;
    let owner = case
        .state
        .store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    let target = case
        .state
        .store
        .create_project(
            &owner,
            &ProjectInput {
                client_request_id: "brief-target".into(),
                name: "Permitted target".into(),
            },
        )
        .await
        .unwrap()
        .project
        .conversation_id;
    let issued = case
        .state
        .store
        .issue_thread_ask_grant(
            &case.bearer,
            &owner,
            &case.conversation,
            &ThreadAskGrantRequest {
                targets: Some(vec![target.clone()]),
            },
        )
        .await
        .unwrap();
    let grant = format!("{THREAD_ASK_GRANT_HEADER}: {}", issued.grant);
    let auth = case.auth();
    let paths = [
        case.path("/thread-asks/directory"),
        case.path(&format!("/thread-asks/targets/{target}/work")),
        case.path(&format!("/thread-asks/{}/handoff", Uuid::new_v4())),
    ];
    for path in &paths {
        assert_eq!(send(&case.state, "GET", path, &[&auth], "").await.0, 401);
        assert_eq!(
            send(&case.state, "GET", path, &[&grant, &auth], "").await.0,
            401
        );
        assert_eq!(
            send(
                &case.state,
                "GET",
                path,
                &[&grant, "Origin: http://127.0.0.1:19882"],
                ""
            )
            .await
            .0,
            401
        );
    }
    let (status, page) = send(&case.state, "GET", &paths[0], &[&grant], "").await;
    assert_eq!(status, 200);
    assert_eq!(
        page["threads"][0]["conversation_id"].as_str(),
        Some(target.to_string().as_str())
    );
    assert!(page["next_after"].is_null());
    let (status, brief) = send(&case.state, "GET", &paths[1], &[&grant], "").await;
    assert_eq!(status, 200);
    assert_eq!(brief["name"].as_str(), Some("Permitted target"));
    assert_eq!(brief["tasks"].as_array().unwrap().len(), 0);
    for query in [
        "?limit=0",
        "?limit=51",
        "?after=not-a-uuid",
        "?owner_id=forged",
    ] {
        assert_eq!(
            send(
                &case.state,
                "GET",
                &format!("{}{query}", paths[0]),
                &[&grant],
                ""
            )
            .await
            .0,
            400
        );
    }
    let response = serde_json::json!({"request_key":"decide", "expected_revision":1,
        "response":{"decision":"decline","reason":"No matching capability"}})
    .to_string();
    assert_eq!(
        send(&case.state, "POST", &paths[2], &[&auth], &response)
            .await
            .0,
        401
    );
    assert_eq!(
        send(&case.state, "POST", &paths[2], &[&grant], &response)
            .await
            .0,
        404
    );
    assert_eq!(
        send(
            &case.state,
            "POST",
            &paths[2],
            &[&grant],
            r#"{"expected_revision":1,"approve":true}"#
        )
        .await
        .0,
        400
    );
    case.state
        .store
        .revoke_thread_ask_grant(&case.bearer, &owner, &case.conversation)
        .await
        .unwrap();
    assert_eq!(
        send(&case.state, "GET", &paths[0], &[&grant], "").await.0,
        401
    );
    case.finish().await;
}
