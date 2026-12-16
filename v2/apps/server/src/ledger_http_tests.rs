#[path = "ledger_http_binding_tests.rs"]
mod binding;
#[path = "ledger_coordinator_http_tests.rs"]
mod coordinator;
#[path = "ledger_goals_http_tests.rs"]
mod goals;
#[path = "ledger_owner_goals_http_tests.rs"]
mod owner_goals;
#[path = "ledger_request_http_tests.rs"]
mod request_sources;
#[path = "ledger_task_http_tests.rs"]
mod task_registration;
#[path = "ledger_whatsapp_goals_http_tests.rs"]
mod whatsapp_goals;
#[path = "ledger_work_http_tests.rs"]
mod work;

#[path = "task_center_enrollment_http_tests.rs"]
mod enrollment;

use crate::conversation_resources_http::tests::{send, Case};
use crate::timer_capabilities_http::tests::fixture;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Owner mutations need the browser session with its CSRF token and origin.
fn browser(case: &Case) -> [String; 3] {
    browser_session(&case.cookie)
}

fn browser_session(cookie: &str) -> [String; 3] {
    let csrf = format!(
        "{:x}",
        Sha256::digest(format!("orkestr-v2-browser-csrf-v1:{cookie}").as_bytes())
    );
    [
        format!("Cookie: orkestr_v2_session={cookie}"),
        format!("x-orkestr-csrf: {csrf}"),
        "Origin: http://127.0.0.1:19882".into(),
    ]
}

async fn owner_post(case: &Case, path: &str, body: &str) -> (u16, Value) {
    let headers = browser(case);
    let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
    send(&case.state, "POST", path, &headers, body).await
}

fn task_create(command_id: &str) -> String {
    json!({"command_id": command_id, "command": {
        "kind": "task.create", "task_key": "cover-page", "title": "Proposal cover page",
        "outcome": "A finished cover page", "acceptance": "Cover page PDF with the legal address"}})
    .to_string()
}

fn request_open(command_id: &str, task: &str, key: &str) -> String {
    json!({"command_id": command_id, "command": {
        "kind": "request.open", "request_key": key, "task_id": task,
        "request_kind": "information",
        "question": "Which legal address goes on the cover page?",
        "after_answer": "Finish the cover page."}})
    .to_string()
}

fn respond(command_id: &str, request: &str, revision: i64, text: &str) -> String {
    json!({"command_id": command_id, "command": {
        "kind": "request.respond", "request_id": request,
        "expected_request_revision": revision,
        "response": {"kind": "text", "text": text}}})
    .to_string()
}

async fn grant_header(case: &Case) -> String {
    let (status, issued) = send(
        &case.state,
        "PUT",
        &case.path("/agent-timer-grant"),
        &[&case.auth()],
        "",
    )
    .await;
    assert!(status == 200 || status == 201, "{issued}");
    format!(
        "{}: {}",
        orkestr_v2_contracts::AGENT_TIMER_GRANT_HEADER,
        issued["grant"].as_str().unwrap()
    )
}

async fn put_enrollment(case: &Case, enrolled: bool) -> (u16, Value) {
    let headers = browser(case);
    let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
    send(
        &case.state,
        "PUT",
        &case.path("/ledger/enrollment"),
        &headers,
        &json!({ "enrolled": enrolled }).to_string(),
    )
    .await
}

async fn enroll(case: &Case) {
    let (status, value) = put_enrollment(case, true).await;
    assert_eq!(
        (status, value["enrolled"].as_bool()),
        (200, Some(true)),
        "{value}"
    );
}

#[tokio::test]
async fn needs_you_limits_oldest_cards_and_preserves_exact_owner_counts() {
    use orkestr_v2_contracts::ledger::LEDGER_PAGE_MAX;

    let case = fixture::running(false).await;
    let grant = grant_header(&case).await;
    let path = "/api/v2/ledger/needs-you";
    for headers in [vec![], vec![grant.as_str()]] {
        assert_eq!(send(&case.state, "GET", path, &headers, "").await.0, 401);
    }

    enroll(&case).await;
    let agent = case.path("/ledger/commands");
    let (status, created) =
        send(&case.state, "POST", &agent, &[&grant], &task_create("task")).await;
    assert_eq!(status, 201, "{created}");
    let task = created["task"]["id"].as_str().unwrap();
    let mut ids = Vec::new();
    for n in 0..=LEDGER_PAGE_MAX {
        let mut body: Value = serde_json::from_str(&request_open(
            &format!("open-{n}"),
            task,
            &format!("question-{n}"),
        ))
        .unwrap();
        body["command"]["question"] =
            json!(format!("Which address goes on synthetic cover page {n}?"));
        let (status, opened) =
            send(&case.state, "POST", &agent, &[&grant], &body.to_string()).await;
        assert_eq!(status, 201, "{opened}");
        ids.push(opened["request"]["id"].as_str().unwrap().to_owned());
    }
    let [cookie, ..] = browser(&case);
    let conversation = case.conversation.to_string();
    let shown_ids = |snapshot: &Value| {
        snapshot["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["request"]["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let (status, snapshot) = send(&case.state, "GET", path, &[&cookie], "").await;
    assert_eq!(status, 200, "{snapshot}");
    assert_eq!(snapshot["total"], LEDGER_PAGE_MAX + 1);
    assert_eq!(snapshot["truncated"], true);
    assert_eq!(
        snapshot["by_conversation"][&conversation],
        LEDGER_PAGE_MAX + 1
    );
    assert_eq!(shown_ids(&snapshot), ids[..LEDGER_PAGE_MAX as usize]);
    assert_eq!(
        send(&case.state, "GET", path, &[&cookie], "").await.1,
        snapshot
    );

    let visibility = browser(&case);
    let headers: Vec<&str> = visibility.iter().map(String::as_str).collect();
    for (hidden, expected) in [(true, 0), (false, LEDGER_PAGE_MAX + 1)] {
        let body = json!({"key": format!("v2:{conversation}"), "hidden": hidden});
        let (status, reply) = send(
            &case.state,
            "PUT",
            "/api/v2/sidebar/visibility",
            &headers,
            &body.to_string(),
        )
        .await;
        assert_eq!(status, 200, "{reply}");
        let (status, visible) = send(&case.state, "GET", path, &[&cookie], "").await;
        assert_eq!(status, 200, "{visible}");
        assert_eq!(visible["total"], expected);
        assert_eq!(visible["truncated"], !hidden);
        assert_eq!(
            shown_ids(&visible).len(),
            if hidden { 0 } else { LEDGER_PAGE_MAX as usize }
        );
        if hidden {
            assert_eq!(visible["by_conversation"], json!({}));
        } else {
            assert_eq!(visible, snapshot);
        }
    }

    let answer = respond("answer", &ids[0], 1, "Use the address on file.");
    assert_eq!(
        owner_post(&case, "/api/v2/ledger/commands", &answer)
            .await
            .0,
        201
    );
    let (status, snapshot) = send(&case.state, "GET", path, &[&cookie], "").await;
    assert_eq!(status, 200);
    assert_eq!(snapshot["total"], LEDGER_PAGE_MAX);
    assert_eq!(snapshot["truncated"], false);
    assert_eq!(snapshot["by_conversation"][&conversation], LEDGER_PAGE_MAX);
    assert_eq!(shown_ids(&snapshot), ids[1..]);
    case.finish().await;
}

#[tokio::test]
async fn an_agent_request_is_answered_once_by_the_owner_and_replays_its_receipt() {
    let case = fixture::running(false).await;
    let grant = grant_header(&case).await;
    let agent = case.path("/ledger/commands");
    // Not enrolled yet: the agent's write is refused with a stable code.
    let (status, value) = send(&case.state, "POST", &agent, &[&grant], &task_create("a-1")).await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("ledger_not_enrolled")),
        "{value}"
    );
    enroll(&case).await;

    let (status, created) = send(&case.state, "POST", &agent, &[&grant], &task_create("a-1")).await;
    assert_eq!(status, 201, "{created}");
    let task = created["task"]["id"].as_str().unwrap().to_owned();
    let (status, opened) = send(
        &case.state,
        "POST",
        &agent,
        &[&grant],
        &request_open("a-2", &task, "legal-address"),
    )
    .await;
    assert_eq!(status, 201, "{opened}");
    let request = opened["request"]["id"].as_str().unwrap().to_owned();
    assert!(opened["request"]["short_ref"]
        .as_str()
        .unwrap()
        .starts_with("R-"));

    // The owner sees exactly that request in Needs you.
    let (status, overview) = send(&case.state, "GET", "/api/v2/ledger", &[&case.auth()], "").await;
    assert_eq!(status, 200, "{overview}");
    let items = overview["needs_you"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["request"]["id"].as_str(), Some(request.as_str()));

    // An agent can never answer for the owner.
    let (status, _) = send(
        &case.state,
        "POST",
        &agent,
        &[&grant],
        &respond("a-3", &request, 1, "Main street 1"),
    )
    .await;
    assert_eq!(status, 401);

    let owner = "/api/v2/ledger/commands";
    let body = respond("web-1", &request, 1, "Main street 1");
    // A machine bearer may read but never answer for the owner.
    let (status, _) = send(&case.state, "POST", owner, &[&case.auth()], &body).await;
    assert_eq!(status, 401);
    let (status, receipt) = owner_post(&case, owner, &body).await;
    assert_eq!(status, 201, "{receipt}");
    assert_eq!(receipt["applied"], Value::Bool(true));
    assert_eq!(receipt["response"]["validation"].as_str(), Some("accepted"));
    assert_eq!(receipt["request"]["state"].as_str(), Some("satisfied"));
    assert!(receipt["continuation"].is_object(), "{receipt}");
    // Replay: the same receipt, 200, nothing new.
    let (status, again) = owner_post(&case, owner, &body).await;
    assert_eq!(status, 200);
    assert_eq!(again["duplicate"], Value::Bool(true));
    assert_eq!(again["continuation"], receipt["continuation"]);
    // Same key, other payload: conflict.
    let other = respond("web-1", &request, 1, "Other street 2");
    let (status, value) = owner_post(&case, owner, &other).await;
    assert_eq!(
        (status, value["code"].as_str()),
        (409, Some("ledger_command_conflict"))
    );
    // A different answer under a new key is preserved, not applied.
    let conflicting = respond("web-2", &request, 1, "Other street 2");
    let (status, value) = owner_post(&case, owner, &conflicting).await;
    assert_eq!(status, 201, "{value}");
    assert_eq!(value["applied"], Value::Bool(false));
    assert_eq!(value["response"]["validation"].as_str(), Some("conflict"));

    // Detail shows the request, both responses and the task's events.
    let (status, detail) = send(
        &case.state,
        "GET",
        &format!("/api/v2/ledger/tasks/{task}"),
        &[&case.auth()],
        "",
    )
    .await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["responses"].as_array().map(Vec::len), Some(2));
    assert!(!detail["events"].as_array().unwrap().is_empty());
    let (status, events) = send(
        &case.state,
        "GET",
        "/api/v2/ledger/events?after=0&limit=50",
        &[&case.auth()],
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert!(events["events"].as_array().unwrap().len() >= 4);
}

#[tokio::test]
async fn agent_routes_take_the_grant_alone_and_owner_routes_never_take_it() {
    let case = fixture::running(false).await;
    let grant = grant_header(&case).await;
    enroll(&case).await;
    let auth = case.auth();
    let cookie = format!("Cookie: orkestr_v2_session={}", case.cookie);
    let agent = case.path("/ledger/commands");
    for (headers, expected) in [
        (vec![auth.as_str()], 401),
        (vec![grant.as_str(), auth.as_str()], 401),
        (vec![grant.as_str(), cookie.as_str()], 403),
        (vec![], 401),
    ] {
        let (status, _) = send(&case.state, "POST", &agent, &headers, &task_create("x")).await;
        assert_eq!(status, expected, "{headers:?}");
    }
    let (status, _) = send(&case.state, "GET", "/api/v2/ledger", &[&grant], "").await;
    assert_eq!(status, 401);
    let (status, snapshot) = send(
        &case.state,
        "GET",
        &case.path("/ledger/snapshot"),
        &[&grant],
        "",
    )
    .await;
    assert_eq!(status, 200, "{snapshot}");
    assert_eq!(snapshot["enrolled"], Value::Bool(true));
}

#[tokio::test]
async fn malformed_commands_and_listings_are_invalid() {
    let case = fixture::running(false).await;
    let auth = case.auth();
    for body in [
        "{}",
        r#"{"command_id":"","command":{"kind":"request.cancel","request_id":"6f1c2d3e-4b5a-4c6d-8e7f-0a1b2c3d4e5f"}}"#,
        r#"{"command_id":"k","actor":"owner","command":{"kind":"request.cancel","request_id":"6f1c2d3e-4b5a-4c6d-8e7f-0a1b2c3d4e5f"}}"#,
    ] {
        let (status, value) = owner_post(&case, "/api/v2/ledger/commands", body).await;
        assert_eq!(
            (status, value["code"].as_str()),
            (400, Some("ledger_invalid")),
            "{body}"
        );
    }
    for path in [
        "/api/v2/ledger/tasks?limit=0",
        "/api/v2/ledger/tasks?limit=100000",
        "/api/v2/ledger/events?after=-1",
        "/api/v2/ledger/tasks/not-a-uuid",
    ] {
        let (status, _) = send(&case.state, "GET", path, &[&auth], "").await;
        assert_eq!(status, 400, "{path}");
    }
    let (status, value) = send(&case.state, "GET", "/api/v2/ledger/tasks", &[&auth], "").await;
    assert_eq!(status, 200);
    assert_eq!(value["tasks"].as_array().map(Vec::len), Some(0));
}

#[tokio::test]
async fn enrollment_answers_the_resulting_state_and_whether_it_changed() {
    let case = fixture::running(false).await;
    let read = |case: &Case| {
        let path = case.path("/ledger/enrollment");
        let auth = case.auth();
        let state = case.state.clone();
        async move { send(&state, "GET", &path, &[&auth], "").await }
    };
    assert_eq!(read(&case).await.1["enrolled"], Value::Bool(false));
    for (enrolled, changed) in [(true, true), (true, false), (false, true), (false, false)] {
        let (status, value) = put_enrollment(&case, enrolled).await;
        assert_eq!(status, 200, "{value}");
        assert_eq!(value["enrolled"], Value::Bool(enrolled), "{value}");
        assert_eq!(value["changed"], Value::Bool(changed), "{value}");
        assert_eq!(read(&case).await.1["enrolled"], Value::Bool(enrolled));
    }
    // A machine bearer reads but never changes enrollment; ids are canonical.
    let (status, _) = send(
        &case.state,
        "PUT",
        &case.path("/ledger/enrollment"),
        &[&case.auth()],
        r#"{"enrolled":true}"#,
    )
    .await;
    assert_eq!(status, 401);
    let upper = case.conversation.to_string().to_uppercase();
    let (status, value) = send(
        &case.state,
        "GET",
        &format!("/api/v2/conversations/{upper}/ledger/enrollment"),
        &[&case.auth()],
        "",
    )
    .await;
    assert_eq!(
        (status, value["code"].as_str()),
        (400, Some("ledger_invalid"))
    );
}

#[tokio::test]
async fn system_limits_are_the_defaults_until_the_owner_overrides_them() {
    // ORK-896, owner decision of 8 December 2026: 6 per hour, 24 per day and
    // direction after 3 hops by default; only the owner's browser overrides.
    let case = fixture::running(false).await;
    let path = case.path("/ledger/system-limits");
    let (status, value) = send(&case.state, "GET", &path, &[&case.auth()], "").await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(
        value["limits"],
        json!({"per_hour": 6, "per_day": 24, "max_hops": 3})
    );
    assert_eq!(value["overridden"], Value::Bool(false));
    let headers = browser(&case);
    let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
    let set = json!({"limits": {"per_hour": 2, "per_day": 8, "max_hops": 0}}).to_string();
    let (status, value) = send(&case.state, "PUT", &path, &headers, &set).await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(
        (
            value["limits"]["max_hops"].as_u64(),
            value["overridden"].as_bool()
        ),
        (Some(0), Some(true))
    );
    // Beyond the bounds, or with the machine bearer: refused, unchanged.
    let wide = json!({"limits": {"per_hour": 13, "per_day": 8, "max_hops": 1}}).to_string();
    let (status, value) = send(&case.state, "PUT", &path, &headers, &wide).await;
    assert_eq!(
        (status, value["code"].as_str()),
        (400, Some("ledger_invalid"))
    );
    let (status, _) = send(&case.state, "PUT", &path, &[&case.auth()], &set).await;
    assert_eq!(status, 401);
    // `null` returns to the defaults.
    let (status, value) = send(&case.state, "PUT", &path, &headers, r#"{"limits":null}"#).await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(
        (
            value["limits"]["per_hour"].as_u64(),
            value["overridden"].as_bool()
        ),
        (Some(6), Some(false))
    );
}

#[tokio::test]
async fn whatsapp_footer_requires_adapter_credentials_and_enrollment() {
    let case = fixture::running(false).await;
    let path = case.path("/ledger/whatsapp-footer");
    let body = r#"{"text":"The draft is ready."}"#;
    assert_eq!(owner_post(&case, &path, body).await.0, 403);
    let read = || async { send(&case.state, "POST", &path, &[&case.auth()], body).await };
    assert_eq!(read().await, (200, json!({"footer": null})));
    enroll(&case).await;
    let grant = grant_header(&case).await;
    let (status, task) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[&grant],
        &task_create("whatsapp-task"),
    )
    .await;
    assert_eq!(status, 201, "{task}");
    let posts = case.path("/posts");
    let status_post = json!({"request_key":"status-reply","author":"coordinator","label":"Coordinator · Finished","text":"Here is the report."});
    assert_eq!(
        owner_post(&case, &posts, &status_post.to_string()).await.0,
        201
    );
    let (_, pending) = send(
        &case.state,
        "GET",
        &case.path("/posts?pending=true"),
        &[&case.auth()],
        "",
    )
    .await;
    let post = &pending["posts"][0];
    assert!(post["thread_work"]
        .as_str()
        .unwrap()
        .contains("Proposal cover page"));
    assert!(post.get("needs_you_footer").is_none());
    let (_, history) = send(&case.state, "GET", &posts, &[&case.auth()], "").await;
    assert!(history["posts"][0].get("thread_work").is_none());
    let (status, request) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[&grant],
        &request_open(
            "whatsapp-request",
            task["task"]["id"].as_str().unwrap(),
            "legal-address",
        ),
    )
    .await;
    assert_eq!(status, 201, "{request}");
    let (status, value) = read().await;
    assert_eq!(status, 200);
    assert_eq!(
        value["footer"]["items"],
        json!([{"number": 1, "revision": 1}])
    );
    assert_eq!(
        value["footer"]["text"],
        "—\n*Needs you here (1)*\n1 · Which legal address goes on the cover page? Reply 1 + answer"
    );
}

#[tokio::test]
async fn whatsapp_status_reads_only_enrolled_adapter_conversation() {
    let case = fixture::running(false).await;
    let path = case.path("/ledger/whatsapp-status");
    let read = || async { send(&case.state, "GET", &path, &[&case.auth()], "").await };
    assert_eq!(read().await, (200, json!({"text":null})));
    enroll(&case).await;
    let (status, value) = read().await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["text"], "No active work");
    assert_ne!(send(&case.state, "GET", &path, &[], "").await.0, 200);
}

#[tokio::test]
async fn whatsapp_activity_requires_adapter_and_enrollment() {
    let case = fixture::running(false).await;
    let path = case.path("/ledger/whatsapp-activity");
    let read = || async { send(&case.state, "GET", &path, &[&case.auth()], "").await };
    assert_eq!(
        send(&case.state, "GET", &path, &[&browser(&case)[0]], "")
            .await
            .0,
        403
    );
    let (status, response) = read().await;
    assert_eq!(status, 200);
    assert!(response["rows"].is_null());
    enroll(&case).await;
    let grant = grant_header(&case).await;
    let (status, task) = send(
        &case.state,
        "POST",
        &case.path("/ledger/commands"),
        &[&grant],
        &task_create("work-notice"),
    )
    .await;
    assert_eq!(status, 201);
    let (status, response) = read().await;
    assert_eq!(status, 200);
    assert_eq!(response["rows"][0]["task"], task["task"]["id"]);
    assert_eq!(response["rows"][0]["title"], "Proposal cover page");
}
