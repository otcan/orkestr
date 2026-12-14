use super::*;

#[tokio::test]
async fn request_source_navigation_reads_only_the_owned_original_thread() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let grant = grant_header(&case).await;
    let command = json!({"command_id":"publish-thread-question","command":{
        "kind":"request.publish", "request":{
            "request_key":"sample-address", "request_kind":"information",
            "question":"Which sample address?", "context":"The synthetic report needs an address.",
            "after_answer":"Finish the sample report."}}})
    .to_string();
    let (status, receipt) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[&grant],
        &command,
    )
    .await;
    assert_eq!(status, 201, "{receipt}");
    let id = receipt["request"]["id"].as_str().unwrap();
    let path = case.path(&format!("/ledger/requests/{id}"));
    assert_eq!(send(&case.state, "GET", &path, &[], "").await.0, 401);
    assert_eq!(send(&case.state, "GET", &path, &[&grant], "").await.0, 401);
    let headers = browser(&case);
    let read = &[headers[0].as_str()];
    let (_, before) = send(&case.state, "GET", "/api/v2/ledger/needs-you", read, "").await;
    let (status, first) = send(&case.state, "GET", &path, read, "").await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["item"]["request"]["id"], id);
    assert_eq!(first["item"]["request"]["state"], "open");
    assert_eq!(first["source"]["reference"]["kind"], "post");
    assert!(first["source_text"]
        .as_str()
        .unwrap()
        .contains("The synthetic report needs an address."));
    assert_eq!(send(&case.state, "GET", &path, read, "").await.1, first);
    let (_, after) = send(&case.state, "GET", "/api/v2/ledger/needs-you", read, "").await;
    assert_eq!(before, after, "opening a question never changes the ledger");
    assert_eq!(owner_post(&case, &path, "{}").await.0, 405);
    let foreign = format!(
        "/api/v2/conversations/{}/ledger/requests/{id}",
        uuid::Uuid::new_v4()
    );
    assert_eq!(send(&case.state, "GET", &foreign, read, "").await.0, 404);
    let (_, replay) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[&grant],
        &command,
    )
    .await;
    assert_eq!(replay["duplicate"], true);

    // The normal authenticated composer uses the same canonical binder.
    let message_path = case.path("/messages");
    for words in ["R-1 Why?", "R-1 looks better", "R-1 yes"] {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        let input = json!({"client_message_id":uuid::Uuid::new_v4(),"text":words,
            "author":"owner","owner_input_source":"web_composer"})
        .to_string();
        assert_eq!(owner_post(&case, &message_path, &input).await.0, 202);
    }
    case.state
        .store
        .ledger_bind_owner_messages(50)
        .await
        .unwrap();
    assert_eq!(
        send(&case.state, "GET", &path, read, "").await.1["item"]["request"]["state"],
        "open"
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let input =
        json!({"client_message_id":uuid::Uuid::new_v4(),"text":"R-1@1 answer: Example street 1",
        "author":"owner","owner_input_source":"web_composer"})
        .to_string();
    assert_eq!(owner_post(&case, &message_path, &input).await.0, 202);
    assert_eq!(
        case.state
            .store
            .ledger_bind_owner_messages(50)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        send(&case.state, "GET", &path, read, "").await.1["item"]["request"]["state"],
        "satisfied"
    );
    assert_eq!(
        send(&case.state, "GET", "/api/v2/ledger/needs-you", read, "")
            .await
            .1["total"],
        0
    );
    case.finish().await;
}
