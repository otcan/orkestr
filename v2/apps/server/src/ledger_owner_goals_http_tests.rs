use super::*;
use uuid::Uuid;

#[tokio::test]
async fn owner_goal_authoring_is_scoped_bounded_idempotent_and_authoritative() {
    let case = fixture::running(false).await;
    let headers = browser(&case);
    let owner: Vec<_> = headers.iter().map(String::as_str).collect();
    let grant = grant_header(&case).await;
    let conversation = case.conversation.to_string();
    let path = format!("/api/v2/task-center/goals?conversation={conversation}");
    let listing = "/api/v2/task-center/threads?without_goals=true";
    let rules = json!({
        "title":"Publish <sample> coverage",
        "objective":"Two verified reports appear in the sample catalog.",
        "status":"active","progress":"One report verified","next_step":"Review the second report"
    });
    let mut body = rules.clone();
    body["command_id"] = json!("create");
    let payload = body.to_string();
    let bearer = case.auth();
    for denied in [vec![], vec![grant.as_str()], vec![bearer.as_str()]] {
        assert_eq!(
            send(&case.state, "POST", &path, &denied, &payload).await.0,
            401
        );
    }
    assert_eq!(
        send(&case.state, "POST", &path, &[owner[0], owner[2]], &payload)
            .await
            .0,
        403
    );
    let (status, error) = send(&case.state, "POST", &path, &owner, &payload).await;
    assert_eq!(
        (status, error["code"].as_str()),
        (409, Some("ledger_not_enrolled"))
    );
    enroll(&case).await;
    let blank = send(&case.state, "GET", listing, &owner, "").await.1;
    assert_eq!(blank["total"], 1);
    assert_eq!(blank["rows"][0]["conversation"]["id"], conversation);
    for (field, invalid) in [
        ("title", json!("é".repeat(101))),
        ("objective", json!("x".repeat(2001))),
        ("progress", json!("x".repeat(501))),
        ("next_step", json!("x".repeat(501))),
        ("status", json!("failed")),
    ] {
        let mut bad = body.clone();
        bad[field] = invalid;
        let (status, response) = send(&case.state, "POST", &path, &owner, &bad.to_string()).await;
        assert_eq!(status, 400, "{field}: {response}");
    }

    let (status, created) = send(&case.state, "POST", &path, &owner, &payload).await;
    assert_eq!(status, 201, "{created}");
    assert_eq!(created["kind"], "goal.set");
    assert_eq!(created["goal"]["revision"], 1);
    assert_eq!(
        send(&case.state, "GET", listing, &owner, "").await.1["total"],
        0
    );
    let (status, replay) = send(&case.state, "POST", &path, &owner, &payload).await;
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["goal"], created["goal"]);
    assert_eq!(replay["duplicate"], true);

    let id = created["goal"]["id"].as_str().unwrap();
    let edit_path = format!("/api/v2/task-center/goals/{id}");
    let mut edit = body.clone();
    edit["title"] = json!("Publish verified sample coverage");
    edit["objective"] = json!("Two verified reports and their receipts appear in the catalog.");
    edit["status"] = json!("paused");
    edit["command_id"] = json!("edit");
    edit.as_object_mut().unwrap().remove("progress");
    edit.as_object_mut().unwrap().remove("next_step");
    let (status, response) = send(&case.state, "PUT", &edit_path, &owner, &edit.to_string()).await;
    assert_eq!(
        (status, response["code"].as_str()),
        (400, Some("task_center_invalid"))
    );
    edit["expected_revision"] = json!(1);
    let (status, response) = send(
        &case.state,
        "PUT",
        "/api/v2/task-center/goals/not-a-uuid",
        &owner,
        &edit.to_string(),
    )
    .await;
    assert_eq!(
        (status, response["code"].as_str()),
        (400, Some("task_center_invalid"))
    );
    let (status, edited) = send(&case.state, "PUT", &edit_path, &owner, &edit.to_string()).await;
    assert_eq!(status, 200, "{edited}");
    assert_eq!(edited["goal"]["revision"], 2);
    let (status, replay) = send(&case.state, "PUT", &edit_path, &owner, &edit.to_string()).await;
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["goal"], edited["goal"]);
    assert_eq!(replay["duplicate"], true);
    let mut conflict = edit.clone();
    conflict["title"] = json!("Different content with the same command");
    let (status, response) = send(
        &case.state,
        "PUT",
        &edit_path,
        &owner,
        &conflict.to_string(),
    )
    .await;
    assert_eq!(
        (status, response["code"].as_str()),
        (409, Some("ledger_command_conflict"))
    );
    conflict["command_id"] = json!("stale-edit");
    let (status, response) = send(
        &case.state,
        "PUT",
        &edit_path,
        &owner,
        &conflict.to_string(),
    )
    .await;
    assert_eq!(
        (status, response["code"].as_str()),
        (409, Some("ledger_revision_conflict"))
    );
    let missing = format!("/api/v2/task-center/goals/{}", Uuid::new_v4());
    edit["command_id"] = json!("missing-goal");
    assert_eq!(
        send(&case.state, "PUT", &missing, &owner, &edit.to_string())
            .await
            .0,
        404
    );

    let (status, page) = send(&case.state, "GET", &path, &owner, "").await;
    assert_eq!(status, 200, "{page}");
    assert_eq!(page["goals_enabled"], false);
    assert_eq!(page["total"], 1);
    assert_eq!(page["goals"][0]["owner_authored"], true);
    assert_eq!(page["goals"][0]["last_actor"], "owner");
    assert_eq!(page["goals"][0]["owner"], "owner");
    assert_eq!(page["goals"][0]["progress"], rules["progress"]);
    assert_eq!(page["goals"][0]["next_recommendation"], rules["next_step"]);

    let commands = case.path("/ledger/commands");
    let attempted_set = json!({"command_id":"agent-set","command":{
        "kind":"goal.set","target":{"kind":"edit","goal_id":id,"expected_revision":2},
        "fields":rules
    }});
    assert_eq!(
        send(
            &case.state,
            "POST",
            &commands,
            &[&grant],
            &attempted_set.to_string()
        )
        .await
        .0,
        401
    );
    let update = |idempotency, fields: Value| {
        let mut command = fields;
        command["kind"] = json!("goal.update");
        command["goal_id"] = json!(id);
        json!({"command_id": idempotency, "command": command}).to_string()
    };
    let progress = update(
        "progress",
        json!({"progress":"Two reports verified","next_step":"Check receipts"}),
    );
    let (status, response) = send(&case.state, "POST", &commands, &[&grant], &progress).await;
    assert_eq!(
        (status, response["code"].as_str()),
        (409, Some("ledger_goals_disabled"))
    );
    assert_eq!(
        send(
            &case.state,
            "PUT",
            &path,
            &owner,
            r#"{"goals_enabled":true}"#
        )
        .await
        .0,
        200
    );
    let changed = update(
        "agent-title",
        json!({"title":"Unverified replacement","status":"done"}),
    );
    let (status, response) = send(&case.state, "POST", &commands, &[&grant], &changed).await;
    assert_eq!(
        (status, response["code"].as_str()),
        (409, Some("ledger_goal_owner_authored"))
    );
    let objective = update("agent-objective", json!({"objective":"Unverified scope"}));
    assert_eq!(
        send(&case.state, "POST", &commands, &[&grant], &objective)
            .await
            .0,
        400
    );
    assert_eq!(
        send(&case.state, "POST", &commands, &[&grant], &progress)
            .await
            .0,
        201
    );
    let row = &send(&case.state, "GET", &path, &owner, "").await.1["goals"][0];
    assert_eq!(row["title"], edit["title"]);
    assert_eq!(row["objective"], edit["objective"]);
    assert_eq!(row["status"], "paused");
    assert_eq!(row["owner_authored"], true);
    assert_eq!(row["owner"], "owner");
    assert_eq!(row["last_actor"], "agent");
    assert_eq!(row["progress"], "Two reports verified");
    assert_eq!(row["next_recommendation"], "Check receipts");
    let history = format!("/api/v2/task-center/goals/{id}/history");
    assert_eq!(
        send(&case.state, "GET", &history, &[&grant], "").await.0,
        401
    );
    let (status, timeline) = send(&case.state, "GET", &history, &owner, "").await;
    assert_eq!(status, 200, "{timeline}");
    assert_eq!(timeline["events"][0]["actor"], "agent");
    assert_eq!(timeline["events"][1]["event"], "goal.set");
    assert_eq!(timeline["events"][1]["actor"], "owner");
    assert_eq!(timeline["events"][2]["revision"], 1);

    let found = send(
        &case.state,
        "GET",
        "/api/v2/task-center/threads?goals=with_goals&search=verified",
        &owner,
        "",
    )
    .await;
    assert_eq!(found.0, 200, "{}", found.1);
    assert_eq!(found.1["total"], 1);
    assert_eq!(found.1["rows"][0]["goals"][0]["priority"], 1);
    let rejected = update("agent-order", json!({"priority": 1}));
    assert_eq!(
        send(&case.state, "POST", &commands, &[&grant], &rejected)
            .await
            .0,
        400
    );
    let generic = "/api/v2/ledger/commands";
    let mut generic_edit = attempted_set;
    generic_edit["command_id"] = json!("generic-goal-set");
    generic_edit["command"]["target"]["expected_revision"] = json!(3);
    let body = generic_edit.to_string();
    assert_eq!(
        send(&case.state, "POST", generic, &[&bearer], &body)
            .await
            .0,
        401
    );
    let (status, receipt) = send(&case.state, "POST", generic, &owner, &body).await;
    assert_eq!(status, 201, "{receipt}");
    assert_eq!(receipt["goal"]["revision"], 4);
    let service = "d".repeat(64);
    let adapter = "e".repeat(64);
    let store = &case.state.store;
    store
        .create_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "test adapter",
            &service,
        )
        .await
        .unwrap()
        .unwrap();
    store
        .exchange_service_session(&service, &format!("browser:{adapter}"))
        .await
        .unwrap()
        .unwrap();
    let adapter = Case {
        cookie: adapter,
        ..case
    };
    assert_eq!(owner_post(&adapter, generic, &body).await.0, 401);
    adapter.finish().await;
}

#[tokio::test]
async fn sidebar_includes_goal_previews_only_when_requested_by_browser() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let headers = browser(&case);
    let owner: Vec<_> = headers.iter().map(String::as_str).collect();
    let conversation = case.conversation.to_string();
    let goals = format!("/api/v2/task-center/goals?conversation={conversation}");
    let body = r#"{"command_id":"sidebar-goal","title":"Publish sample reports","objective":"Two verified reports appear in the catalog.","status":"active"}"#;
    let (status, receipt) = send(&case.state, "POST", &goals, &owner, body).await;
    assert_eq!(status, 201, "{receipt}");

    let (status, ordinary) = send(&case.state, "GET", "/api/v2/sidebar", &owner, "").await;
    assert_eq!(status, 200, "{ordinary}");
    assert!(ordinary.get("main_goals").is_none());
    let path = "/api/v2/sidebar?include_goals=true";
    let (status, with_goals) = send(&case.state, "GET", path, &owner, "").await;
    assert_eq!(status, 200, "{with_goals}");
    assert_eq!(
        with_goals["main_goals"][conversation]["title"],
        "Publish sample reports"
    );

    let auth = case.auth();
    let (status, machine) = send(&case.state, "GET", path, &[&auth], "").await;
    assert_eq!(status, 200, "{machine}");
    assert!(machine.get("main_goals").is_none());
    case.finish().await;
}
