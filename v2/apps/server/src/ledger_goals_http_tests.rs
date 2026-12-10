use super::*;
use uuid::Uuid;

#[tokio::test]
async fn goal_routes_share_owner_visibility_and_the_authenticated_agent_snapshot() {
    let case = fixture::running(false).await;
    let grant = grant_header(&case).await;
    let headers = browser(&case);
    let owner: Vec<_> = headers.iter().map(String::as_str).collect();
    let path = format!(
        "/api/v2/task-center/goals?conversation={}",
        case.conversation
    );
    let setting = r#"{"goals_enabled":true}"#;
    let commands = case.path("/ledger/commands");
    let id = Uuid::new_v4();
    let update = json!({"command_id":"goal-1","command":{
        "kind":"goal.update","goal_id":id,"title":"Review synthetic lead coverage"
    }})
    .to_string();
    for denied in [vec![], vec![grant.as_str()]] {
        assert_eq!(send(&case.state, "GET", &path, &denied, "").await.0, 401);
        assert_eq!(
            send(&case.state, "PUT", &path, &denied, setting).await.0,
            401
        );
    }
    assert_eq!(
        send(&case.state, "GET", &path, &owner, "").await.1,
        json!({"goals_enabled":false,"goals":[],"total":0})
    );
    let (status, err) = send(&case.state, "PUT", &path, &owner, setting).await;
    assert_eq!(status, 409);
    assert_eq!(err["code"], "ledger_not_enrolled");
    enroll(&case).await;
    let (status, err) = send(&case.state, "POST", &commands, &[&grant], &update).await;
    assert_eq!(status, 409);
    assert_eq!(err["code"], "ledger_goals_disabled");
    let (status, err) = send(&case.state, "PUT", &path, &[owner[0], owner[2]], setting).await;
    assert_eq!(status, 403);
    assert_eq!(err["code"], "csrf_rejected");
    assert_eq!(
        send(&case.state, "PUT", &path, &owner, setting).await.0,
        200
    );
    assert_eq!(
        send(&case.state, "POST", &commands, &[&grant], &update)
            .await
            .0,
        201
    );
    let snapshot = send(
        &case.state,
        "GET",
        &case.path("/ledger/snapshot"),
        &[&grant],
        "",
    )
    .await;
    let goals = send(&case.state, "GET", &path, &owner, "").await;
    assert_eq!(snapshot.0, 200);
    assert_eq!(goals.0, 200);
    assert_eq!(goals.1["total"], 1);
    assert_eq!(goals.1["goals"][0]["id"], id.to_string());
    assert_eq!(goals.1["goals"][0]["status"], "unknown");
    assert_eq!(goals.1["goals"], snapshot.1["goals"]);
    let counters = "/api/v2/task-center/counters";
    let before = send(&case.state, "GET", counters, &owner, "").await.1;
    let unchanged = json!({"command_id":"goal-no-op","command":{
        "kind":"goal.update","goal_id":id
    }})
    .to_string();
    let (status, no_op) = send(&case.state, "POST", &commands, &[&grant], &unchanged).await;
    assert_eq!(status, 201);
    assert_eq!(no_op["applied"], false);
    assert_eq!(no_op["note"], "unchanged");
    assert!(no_op["request"].is_null() && no_op["continuation"].is_null());
    assert_eq!(
        send(&case.state, "GET", counters, &owner, "").await.1,
        before
    );

    let proposal = json!({"command_id":"proposal","command":{
        "kind":"goal.propose","goal_id":id,"objective":"Review two synthetic source files",
        "next_recommendation":"Compare the synthetic result."
    }})
    .to_string();
    let (status, opened) = send(&case.state, "POST", &commands, &[&grant], &proposal).await;
    assert_eq!(status, 201, "{opened}");
    let request_id = opened["request"]["id"].as_str().unwrap();
    let pending = send(&case.state, "GET", &path, &owner, "").await.1;
    assert!(pending["goals"][0]["objective"].is_null());
    assert_eq!(pending["goals"][0]["pending_decision"]["id"], request_id);
    let answer = json!({"command_id":"answer","command":{
        "kind":"request.respond","request_id":request_id,"expected_request_revision":1,
        "response":{"kind":"choice","option":"approve"}
    }})
    .to_string();
    let (status, answered) = owner_post(&case, "/api/v2/ledger/commands", &answer).await;
    assert_eq!(status, 201, "{answered}");
    assert!(answered["continuation"].is_null());
    let resolved = send(&case.state, "GET", &path, &owner, "").await.1;
    assert_eq!(
        resolved["goals"][0]["objective"],
        "Review two synthetic source files"
    );
    assert!(resolved["goals"][0]["pending_decision"].is_null());
    let missing = format!("/api/v2/task-center/goals?conversation={}", Uuid::new_v4());
    assert_eq!(send(&case.state, "GET", &missing, &owner, "").await.0, 404);
    case.finish().await;
}

#[tokio::test]
async fn task_center_goals_all_orders_open_decisions_and_pages_with_exact_totals() {
    const PATH: &str = "/api/v2/task-center/goals/all";
    let case = fixture::running(false).await;
    enroll(&case).await;
    let grant = grant_header(&case).await;
    let headers = browser(&case);
    let owner: Vec<_> = headers.iter().map(String::as_str).collect();
    let setting_path = format!(
        "/api/v2/task-center/goals?conversation={}",
        case.conversation
    );
    assert_eq!(
        send(
            &case.state,
            "PUT",
            &setting_path,
            &owner,
            r#"{"goals_enabled":true}"#
        )
        .await
        .0,
        200
    );

    let commands = case.path("/ledger/commands");
    let goal_id = |index| Uuid::from_u128(index).to_string();
    for (index, status) in ["unknown", "done", "paused", "failed", "active", "done"]
        .into_iter()
        .enumerate()
    {
        let id = goal_id(index as u128 + 1);
        let body = json!({"command_id": format!("goal-{index}"), "command": {
            "kind": "goal.update", "goal_id": id, "title": format!("Synthetic result {index}"),
            "status": status, "progress": "Verified a sample"
        }})
        .to_string();
        let (status, response) = send(&case.state, "POST", &commands, &[&grant], &body).await;
        assert_eq!(status, 201, "{response}");
    }
    let proposal = json!({"command_id":"proposal","command":{
        "kind":"goal.propose","goal_id":goal_id(6),"objective":"Review two synthetic source files",
        "next_recommendation":"Compare the synthetic result."
    }})
    .to_string();
    let (status, response) = send(&case.state, "POST", &commands, &[&grant], &proposal).await;
    assert_eq!(status, 201, "{response}");
    let request = &response["request"];

    let (status, first) = send(&case.state, "GET", &format!("{PATH}?limit=2"), &owner, "").await;
    assert_eq!(status, 200, "{first}");
    let ids = |page: &Value| {
        page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["goal"]["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(&first), [goal_id(6), goal_id(5)]);
    assert_eq!(first["total"], 6);
    assert_eq!(first["truncated"], true);
    let row = &first["rows"][0];
    assert_eq!(row["conversation"]["id"], case.conversation.to_string());
    assert!(row["conversation"]["title"]
        .as_str()
        .is_some_and(|s| !s.is_empty()));
    assert_eq!(row["goal"]["pending_decision"]["id"], request["id"]);
    assert_eq!(
        row["goal"]["next_recommendation"],
        "Compare the synthetic result."
    );

    let cursor = first["next_cursor"].as_str().unwrap();
    let (status, rest) = send(
        &case.state,
        "GET",
        &format!("{PATH}?cursor={cursor}"),
        &owner,
        "",
    )
    .await;
    assert_eq!(status, 200, "{rest}");
    assert_eq!(ids(&rest), [goal_id(3), goal_id(4), goal_id(2), goal_id(1)]);
    assert_eq!(rest["total"], 6);
    assert_eq!(rest["truncated"], false);
    assert!(rest["next_cursor"].is_null());
    let counters = send(
        &case.state,
        "GET",
        "/api/v2/task-center/counters",
        &owner,
        "",
    )
    .await
    .1;
    assert_eq!(counters["needs_you"], 1);

    let answer = json!({"command_id":"answer","command":{
        "kind":"request.respond","request_id":request["id"],"expected_request_revision":request["revision"],
        "response":{"kind":"choice","option":"decline"}
    }})
    .to_string();
    let (status, response) = owner_post(&case, "/api/v2/ledger/commands", &answer).await;
    assert_eq!(status, 201, "{response}");
    let (status, resolved) = send(&case.state, "GET", PATH, &owner, "").await;
    assert_eq!(status, 200, "{resolved}");
    assert_eq!(
        ids(&resolved),
        [
            goal_id(5),
            goal_id(3),
            goal_id(4),
            goal_id(2),
            goal_id(6),
            goal_id(1)
        ]
    );
    assert!(resolved["rows"][4]["goal"]["pending_decision"].is_null());

    let visibility = json!({"key": format!("v2:{}", case.conversation), "hidden": true});
    let (status, response) = send(
        &case.state,
        "PUT",
        "/api/v2/sidebar/visibility",
        &owner,
        &visibility.to_string(),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    let (status, hidden) = send(&case.state, "GET", PATH, &owner, "").await;
    assert_eq!(status, 200, "{hidden}");
    assert_eq!(
        hidden,
        json!({"rows":[],"next_cursor":null,"total":0,"truncated":false})
    );
    case.finish().await;
}
