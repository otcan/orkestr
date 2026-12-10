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
