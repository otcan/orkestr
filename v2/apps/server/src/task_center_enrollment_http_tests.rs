use super::*;

#[tokio::test]
async fn task_center_policy_is_browser_only_and_keeps_legacy_enrollment() {
    let case = fixture::running(false).await;
    let path = format!(
        "/api/v2/task-center/enrollment-policy?conversation={}",
        case.conversation
    );
    let auth = case.auth();
    let (status, _) = send(&case.state, "GET", &path, &[&auth], "").await;
    assert_eq!(status, 401);
    let headers = browser(&case);
    let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
    let body = json!({
        "conversation": case.conversation,
        "enrolled": false,
        "footer_mode": "off",
    })
    .to_string();
    let (status, _) = send(&case.state, "PUT", &path, &headers[..1], &body).await;
    assert_eq!(status, 403, "CSRF must be checked");
    let (status, result) = send(&case.state, "PUT", &path, &headers, &body).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["opted_out"], true);
    assert_eq!(result["enrolled"], false);
    assert_eq!(result["footer_mode"], "off");
    assert_eq!(
        put_enrollment(&case, true).await,
        (200, json!({"enrolled": true, "changed": true}))
    );
    let (status, policy) = send(&case.state, "GET", &path, &headers, "").await;
    assert_eq!((status, &policy["enrolled"]), (200, &json!(false)));
    let (_, legacy) = send(
        &case.state,
        "GET",
        &case.path("/ledger/enrollment"),
        &[&auth],
        "",
    )
    .await;
    assert_eq!(legacy, json!({"enrolled": true}));
}

#[tokio::test]
async fn task_center_preview_never_changes_enrollment_and_apply_defaults_off() {
    let case = fixture::running(false).await;
    let (status, response) = owner_post(&case, "/api/v2/task-center/enrollment-plan", "{}").await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["coverage"]["pending"], 0);
    assert!(response["plan_token"].is_null());
    let body = json!({"plan": {}, "conversations": [case.conversation], "plan_token": "fixture"})
        .to_string();
    let (status, info) = owner_post(&case, "/api/v2/task-center/enrollment-apply", &body).await;
    assert_eq!(status, 409, "{info}");
    assert_eq!(info["code"], "enrollment_apply_disabled");
}
