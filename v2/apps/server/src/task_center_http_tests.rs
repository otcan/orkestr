use crate::conversation_resources_http::tests::{case, send};

#[tokio::test]
async fn task_center_reads_accept_only_the_interactive_owner_cookie() {
    let case = case().await;
    let cookie = format!("Cookie: orkestr_v2_session={}", case.cookie);
    let auth = case.auth();
    let store = &case.state.store;
    let service = "a".repeat(64);
    let adapter = "b".repeat(64);
    let adapter_cookie = format!("Cookie: orkestr_v2_session={adapter}");
    store
        .create_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "fixture",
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
    let grant = format!(
        "{}: {}",
        orkestr_v2_contracts::AGENT_TIMER_GRANT_HEADER,
        "c".repeat(64)
    );
    for suffix in ["counters", "tasks", "threads", "goals/all", "signals"] {
        let path = format!("/api/v2/task-center/{suffix}");
        for headers in [
            vec![],
            vec![auth.as_str()],
            vec![adapter_cookie.as_str()],
            vec![grant.as_str()],
        ] {
            let (status, body) = send(&case.state, "GET", &path, &headers, "").await;
            assert_eq!(status, 401, "{path}: {body}");
        }
        let (status, body) = send(&case.state, "GET", &path, &[&cookie], "").await;
        assert_eq!(status, 200, "{path}: {body}");
        if suffix == "counters" {
            assert_eq!(body["exact"], true);
            assert!(body["snapshot_revision"]
                .as_str()
                .is_some_and(|value| value.len() == 64));
        } else if suffix == "signals" {
            assert_eq!(body["total"], 0);
            assert_eq!(body["rows"], serde_json::json!([]));
        }
    }

    for suffix in [
        "tasks?limit=0",
        "tasks?limit=201",
        "tasks?status=wrong",
        "goals/all?limit=0",
        "goals/all?limit=201",
        "goals/all?conversation=unexpected",
        "signals?limit=201",
        "signals?conversation=wrong",
    ] {
        let path = format!("/api/v2/task-center/{suffix}");
        let (status, body) = send(&case.state, "GET", &path, &[&cookie], "").await;
        assert_eq!(status, 400, "{path}: {body}");
    }
    let (status, body) = send(
        &case.state,
        "GET",
        "/api/v2/task-center/threads?cursor=bad",
        &[&cookie],
        "",
    )
    .await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["code"], "task_center_cursor_stale");
    for path in [
        "/api/v2/task-center/commands".into(),
        case.path("/task-center/tasks"),
        case.path("/task-center/commands"),
    ] {
        let (status, _) = send(&case.state, "GET", &path, &[&grant], "").await;
        assert_eq!(status, 404, "{path}");
    }
    case.finish().await;
}

#[tokio::test]
async fn task_center_work_requires_an_owner_browser_and_one_subject() {
    let case = case().await;
    let cookie = format!("Cookie: orkestr_v2_session={}", case.cookie);
    let id = "32ef4fa3-d560-4952-838c-5f94d20e9e9d";
    for (query, expected) in [
        ("".to_owned(), 400),
        (format!("?task={id}&goal={id}"), 400),
        ("?goal=wrong".to_owned(), 400),
        (format!("?goal={id}"), 404),
    ] {
        let path = format!("/api/v2/task-center/work{query}");
        let (status, body) = send(&case.state, "GET", &path, &[&cookie], "").await;
        assert_eq!(status, expected, "{path}: {body}");
        let (status, _) = send(&case.state, "GET", &path, &[&case.auth()], "").await;
        assert_eq!(status, 401, "{path}");
    }
    case.finish().await;
}
