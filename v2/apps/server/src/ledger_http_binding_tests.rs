use super::*;

#[tokio::test]
async fn ledger_binding_uses_the_adapter_service_session_and_ignores_browser_hints() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let grant = grant_header(&case).await;
    let agent = case.path("/ledger/commands");
    let (status, created) = send(&case.state, "POST", &agent, &[&grant], &task_create("a-1")).await;
    assert_eq!(status, 201, "{created}");
    let task = created["task"]["id"].as_str().unwrap();
    let (status, opened) = send(
        &case.state,
        "POST",
        &agent,
        &[&grant],
        &request_open("a-2", task, "address"),
    )
    .await;
    assert_eq!(status, 201, "{opened}");
    let reference = opened["request"]["short_ref"].as_str().unwrap();
    let path = case.path("/messages");
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    for hint in [None, Some("web_composer"), Some("whatsapp_adapter")] {
        for words in [
            format!("{reference}: Main street 1"),
            "1 Main street 1".into(),
            "Main street 1".into(),
        ] {
            let mut input = json!({
                "client_message_id": uuid::Uuid::new_v4().to_string(), "author": "owner",
                "text": words, "reply_to": {"text": reference, "message_id": "synthetic-quote", "is_own_reply": true},
                "whatsapp_ledger_reply": {"text": words, "items": [{"number": 1, "revision": 1}], "quoted": true},
            });
            if let Some(hint) = hint {
                input["owner_input_source"] = json!(hint);
            }
            let (status, value) = owner_post(&case, &path, &input.to_string()).await;
            assert_eq!(status, 202, "{value}");
        }
    }
    assert_eq!(
        case.state
            .store
            .ledger_bind_owner_messages(50)
            .await
            .unwrap(),
        0
    );

    let service_token = "a".repeat(64);
    let adapter_cookie = "b".repeat(64);
    let store = &case.state.store;
    assert!(store
        .create_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "test adapter",
            &service_token
        )
        .await
        .unwrap()
        .is_some());
    assert!(store
        .exchange_service_session(&service_token, &format!("browser:{adapter_cookie}"))
        .await
        .unwrap()
        .is_some());
    let case = Case {
        cookie: adapter_cookie,
        ..case
    };
    let (status, adapter) = owner_post(&case, &path, &json!({
        "client_message_id": uuid::Uuid::new_v4().to_string(), "author": "owner",
        "text": "1 Main street 1",
        "whatsapp_ledger_reply": {"text": "1 Main street 1", "items": [{"number": 1, "revision": 1}], "quoted": false},
    }).to_string()).await;
    assert_eq!(status, 202, "{adapter}");
    assert_eq!(
        case.state
            .store
            .ledger_bind_owner_messages(50)
            .await
            .unwrap(),
        1
    );
    let (status, detail) = send(
        &case.state,
        "GET",
        &format!("/api/v2/ledger/tasks/{task}"),
        &[&case.auth()],
        "",
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["responses"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        detail["responses"][0]["source_message_id"],
        adapter["message_id"]
    );
    assert_eq!(detail["responses"][0]["channel"], "whatsapp");
    case.finish().await;
}
