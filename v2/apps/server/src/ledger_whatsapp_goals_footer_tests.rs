use super::*;

async fn agent(case: &Case, grant: &str, body: Value) -> Value {
    let (status, receipt) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[grant],
        &body.to_string(),
    )
    .await;
    assert_eq!(status, 201, "{receipt}");
    receipt
}

#[tokio::test]
async fn whatsapp_goals_footer_counts_open_local_requests_and_goal_directions_once() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let (_, _, session) = adapter(&case, &case.cookie).await;
    let blank = read(&case, &session).await;
    assert_eq!(
        blank["footer"],
        json!({
            "main_goal":null,"extra_goals":0,"open_decisions":0,"decision_refs":[],"open_tasks":0
        })
    );
    assert_eq!(blank["goals"], json!([]));
    assert_eq!(blank["goals_enabled"], false);
    assert_eq!(blank["summary"], blank["footer"]);

    let (_, created) = write(
        &case,
        &session,
        "add",
        json!({
            "kind":"add","title":"Publish sample evidence","done_when":"Catalogue lists a sample"
        }),
    )
    .await;
    let id = &created["goal"]["id"];
    let human = browser(&case);
    let setting_path = format!(
        "/api/v2/task-center/goals?conversation={}",
        case.conversation
    );
    assert_eq!(
        send(
            &case.state,
            "PUT",
            &setting_path,
            &headers(&human),
            r#"{"goals_enabled":true}"#
        )
        .await
        .0,
        200
    );
    let grant = grant_header(&case).await;
    agent(&case, &grant, json!({"command_id":"progress","command":{
        "kind":"goal.update","goal_id":id,"progress":"Found one sample","next_step":"Check the catalog"
    }})).await;
    let proposal = agent(
        &case,
        &grant,
        json!({"command_id":"proposal","command":{
            "kind":"goal.propose","goal_id":id,"objective":"List a verified sample",
            "next_recommendation":"Check the second source"
        }}),
    )
    .await;
    let task: Value = serde_json::from_str(&task_create("task")).unwrap();
    let task = agent(&case, &grant, task).await;
    let task_id = task["task"]["id"].as_str().unwrap();
    let (status, ordinary) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[&grant],
        &request_open("ordinary", task_id, "ordinary"),
    )
    .await;
    assert_eq!(status, 201, "{ordinary}");
    let mut expired: Value =
        serde_json::from_str(&request_open("expired", task_id, "expired")).unwrap();
    expired["command"]["question"] = json!("Which address goes on the expired sample?");
    expired["command"]["expires_ms"] = json!(1);
    agent(&case, &grant, expired).await;
    let mut closed: Value =
        serde_json::from_str(&request_open("closed", task_id, "closed")).unwrap();
    closed["command"]["question"] = json!("Which address goes on the withdrawn sample?");
    let closed = agent(&case, &grant, closed).await;
    let cancel = json!({"command_id":"cancel","command":{"kind":"request.cancel",
        "request_id":closed["request"]["id"]}});
    assert_eq!(
        owner_post(&case, "/api/v2/ledger/commands", &cancel.to_string())
            .await
            .0,
        201
    );

    let other = another_conversation(&case).await;
    let secret = "1".repeat(64);
    case.state
        .store
        .create_scoped_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "sample coordinator",
            &secret,
            Some(&other),
        )
        .await
        .unwrap()
        .unwrap();
    let other_card = json!({"command_id":"other","command":{
        "kind":"request.open","request_key":"coord:other","request_kind":"information",
        "question":"Which sample?","after_answer":"Use the sample."}});
    let (status, reply) = send(
        &case.state,
        "POST",
        &format!("/api/v2/conversations/{other}/ledger/coordinator-commands"),
        &[&bearer(&secret)],
        &other_card.to_string(),
    )
    .await;
    assert_eq!(status, 201, "{reply}");

    let before = read(&case, &session).await;
    let proposal_ref = &proposal["request"]["short_ref"];
    let ordinary_ref = &ordinary["request"]["short_ref"];
    assert_eq!(before["goals_enabled"], true);
    assert_eq!(before["goals"][0]["decision_ref"], *proposal_ref);
    assert_eq!(before["goals"][0]["decision_needed"], true);
    assert_eq!(before["goals"][0]["next_step"], "Check the second source");
    assert_eq!(before["goals"][0]["progress_text"], "Found one sample");
    assert_eq!(before["goals"][0]["done_when"], "Catalogue lists a sample");
    assert_eq!(
        before["footer"],
        json!({
            "main_goal":{"n":1,"title":"Publish sample evidence","progress_text":"Found one sample"},
            "extra_goals":0,"open_decisions":2,"decision_refs":[proposal_ref, ordinary_ref],"open_tasks":1
        })
    );
    assert_eq!(before["summary"], before["footer"]);
    assert_eq!(read(&case, &session).await, before);

    write(
        &case,
        &session,
        "edit",
        json!({"kind":"edit","goal_id":id,"done_when":"Catalogue cites a verified sample"}),
    )
    .await;
    let after = read(&case, &session).await;
    assert_eq!(after["footer"]["decision_refs"], json!([ordinary_ref]));
    assert_eq!(after["footer"]["open_decisions"], 1);
    assert_eq!(after["goals"][0]["decision_needed"], false);
    assert_eq!(after["goals"][0]["decision_ref"], Value::Null);
    assert_eq!(
        after["goals"][0]["done_when"],
        "Catalogue cites a verified sample"
    );
    assert_eq!(after["goals"][0]["progress"], "Found one sample");
    assert_eq!(after["goals"][0]["next_step"], "Check the catalog");
    case.finish().await;
}

#[tokio::test]
async fn whatsapp_goals_concurrent_delivery_applies_one_command_for_the_source() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let (_, _, session) = adapter(&case, &case.cookie).await;
    let source = input(
        &case,
        &case.path("/messages"),
        &session,
        "owner",
        "/goal add sample",
    )
    .await;
    let add = json!({"kind":"add","title":"Sample","done_when":"Public sample"});
    let first = command("first", &source, add.clone());
    let second = command("second", &source, add);
    let (a, b) = tokio::join!(
        post(&case, &session, &first),
        post(&case, &session, &second)
    );
    let (written, replay) = if a.0 == 201 { (a, b) } else { (b, a) };
    assert_eq!((written.0, replay.0), (201, 200), "{written:?} {replay:?}");
    assert_eq!(written.1["goal"], replay.1["goal"]);
    assert_eq!(written.1["command_id"], replay.1["command_id"]);
    assert_eq!(replay.1["duplicate"], true);
    assert_eq!(
        read(&case, &session).await["goals"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    case.finish().await;
}

#[tokio::test]
async fn whatsapp_goals_footer_matches_open_tasks_and_their_reordered_goal_numbers() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let other = another_conversation(&case).await;
    let (_, _, session) = adapter(&case, &case.cookie).await;
    write(
        &case,
        &session,
        "first",
        json!({
            "kind":"add", "title":"First goal", "done_when":"First result published"
        }),
    )
    .await;
    let (_, second) = write(
        &case,
        &session,
        "second",
        json!({
            "kind":"add", "title":"Second goal", "done_when":"Second result published"
        }),
    )
    .await;

    let owner_route = "/api/v2/ledger/commands";
    for (key, conversation, goal_id, next) in [
        (
            "linked",
            &case.conversation,
            second["goal"]["id"].clone(),
            Some("waiting"),
        ),
        ("unlinked", &case.conversation, Value::Null, None),
        ("completed", &case.conversation, Value::Null, Some("done")),
        ("dropped", &case.conversation, Value::Null, Some("dropped")),
        ("elsewhere", &other, Value::Null, None),
    ] {
        let create = json!({"command_id":key,"command":{
            "kind":"task.owner_create","conversation_id":conversation,"title":key,
            "done_when":"Sample recorded","goal_id":goal_id
        }});
        let (status, made) = owner_post(&case, owner_route, &create.to_string()).await;
        assert_eq!(status, 201, "{made}");
        if let Some(next) = next {
            let edit = json!({"command_id":format!("{key}-edit"),"command":{
                "kind":"task.owner_edit","task_id":made["task"]["id"],
                "expected_revision":made["task"]["revision"],"status":next
            }});
            let (status, changed) = owner_post(&case, owner_route, &edit.to_string()).await;
            assert_eq!(status, 201, "{changed}");
        }
    }

    let route = case.path("/ledger/whatsapp/tasks");
    for expected in [2, 1] {
        let (status, tasks) = send(&case.state, "GET", &route, &headers(&session), "").await;
        assert_eq!(status, 200, "{tasks}");
        assert_eq!(tasks["open_count"], 2);
        let rows = tasks["tasks"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["title"], "linked");
        assert_eq!(rows[0]["goal_n"], expected);
        assert!(rows[1]["goal_n"].is_null());
        let goals = read(&case, &session).await;
        assert_eq!(goals["summary"]["open_tasks"], tasks["open_count"]);
        assert_eq!(
            goals["goals"][expected as usize - 1]["id"],
            second["goal"]["id"]
        );
        if expected == 2 {
            write(
                &case,
                &session,
                "move",
                json!({"kind":"make_main","goal_n":2}),
            )
            .await;
        }
    }
    case.finish().await;
}
