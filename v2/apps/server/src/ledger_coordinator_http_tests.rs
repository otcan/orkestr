use super::*;
use crate::conversation_resources_http::tests::case;

fn opening(id: &str, key: &str, question: &str) -> Value {
    json!({"command_id":id, "command":{
        "kind":"request.open", "request_kind":"information", "request_key":key,
        "question":question, "after_answer":"The coordinator receives the answer.",
        "blocking":true,
    }})
}

async fn issue(case: &Case, token: &str, scoped: bool) -> String {
    case.state
        .store
        .create_scoped_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "synthetic service",
            token,
            scoped.then_some(&case.conversation),
        )
        .await
        .unwrap()
        .unwrap()
}

fn auth(token: &str) -> String {
    format!("Authorization: Bearer {token}")
}

async fn command(case: &Case, token: &str, body: Value) -> (u16, Value) {
    send(
        &case.state,
        "POST",
        &case.path("/ledger/coordinator-commands"),
        &[&auth(token)],
        &body.to_string(),
    )
    .await
}

async fn feed(case: &Case, token: &str, query: &str) -> (u16, Value) {
    send(
        &case.state,
        "GET",
        &case.path(&format!("/ledger/coordinator-answers{query}")),
        &[&auth(token)],
        "",
    )
    .await
}

#[tokio::test]
async fn coordinator_routes_require_the_scoped_active_service_credential() {
    let case = case().await;
    let token = "1".repeat(64);
    let id = issue(&case, &token, true).await;
    let other = "2".repeat(64);
    let unscoped_id = issue(&case, &other, false).await;
    let grant = grant_header(&case).await;
    let body = opening("open", "coord:address", "Which address?").to_string();
    let commands = case.path("/ledger/coordinator-commands");
    let answers = case.path("/ledger/coordinator-answers");
    assert_eq!(
        command(&case, &token, serde_json::from_str(&body).unwrap())
            .await
            .0,
        409
    );
    assert_eq!(feed(&case, &token, "").await.0, 409);
    enroll(&case).await;

    let cookie = format!("Cookie: orkestr_v2_session={}", case.cookie);
    let (status, credentials) = send(
        &case.state,
        "GET",
        "/api/v2/browser/service-credentials",
        &[&cookie],
        "",
    )
    .await;
    assert_eq!(status, 200, "{credentials}");
    let credentials = credentials.as_array().unwrap();
    let scoped = credentials.iter().find(|row| row["id"] == id).unwrap();
    assert_eq!(scoped["purpose"], "coordinator");
    assert_eq!(scoped["conversation_scope"], case.conversation.to_string());
    assert!(scoped.get("service_token").is_none());
    let unscoped = credentials
        .iter()
        .find(|row| row["id"] == unscoped_id)
        .unwrap();
    assert!(unscoped.get("purpose").is_none() && unscoped.get("conversation_scope").is_none());
    let adapter = "3".repeat(64);
    assert!(case
        .state
        .store
        .exchange_service_session(&other, &format!("browser:{adapter}"))
        .await
        .unwrap()
        .is_some());
    let service_cookie = format!("Cookie: orkestr_v2_session={adapter}");
    let owner_bearer = case.auth();
    let other_bearer = auth(&other);
    let coordinator_bearer = auth(&token);
    let invalid_headers: &[(&[&str], u16)] = &[
        (&[], 401),
        (&[&grant], 401),
        (&[&owner_bearer], 401),
        (&[&other_bearer], 401),
        (&[&cookie], 403),
        (&[&service_cookie], 403),
        (&[&coordinator_bearer, &grant], 401),
        (&[&coordinator_bearer, &coordinator_bearer], 401),
    ];
    for (headers, post_status) in invalid_headers {
        assert_eq!(
            send(&case.state, "POST", &commands, headers, &body).await.0,
            *post_status
        );
        assert_eq!(send(&case.state, "GET", &answers, headers, "").await.0, 401);
    }
    assert_eq!(owner_post(&case, &commands, &body).await.0, 403);
    let wrong = uuid::Uuid::new_v4();
    for (verb, suffix, input) in [
        ("POST", "coordinator-commands", body.as_str()),
        ("GET", "coordinator-answers", ""),
    ] {
        let path = format!("/api/v2/conversations/{wrong}/ledger/{suffix}");
        assert_eq!(
            send(&case.state, verb, &path, &[&auth(&token)], input)
                .await
                .0,
            401
        );
    }
    assert!(case
        .state
        .store
        .exchange_service_session(&token, &format!("browser:{adapter}"))
        .await
        .unwrap()
        .is_none());
    assert_eq!(
        send(&case.state, "GET", "/api/v2/ledger", &[&auth(&token)], "")
            .await
            .0,
        401
    );
    assert!(case
        .state
        .store
        .revoke_service_credential(&format!("browser:{}", case.cookie), &id)
        .await
        .unwrap());
    assert_eq!(feed(&case, &token, "").await.0, 401);
    case.finish().await;
}

#[tokio::test]
async fn coordinator_revisions_rate_limit_and_cancel_are_transactional() {
    let case = case().await;
    enroll(&case).await;
    let token = "1".repeat(64);
    issue(&case, &token, true).await;
    assert_eq!(
        command(&case, &token, opening("plain", "address", "Where?"))
            .await
            .0,
        400
    );
    let mut approval = opening("approval", "coord:address", "Approve?");
    approval["command"]["request_kind"] = json!("approval");
    let (status, error) = command(&case, &token, approval).await;
    assert_eq!(status, 400);
    assert_eq!(error["code"], "ledger_coordinator_kind_unsupported");
    let mut forged = opening("forged", "coord:address", "Where?");
    forged["command"]["actor"] = json!("owner");
    assert_eq!(command(&case, &token, forged).await.0, 400);
    assert_eq!(
        command(
            &case,
            &token,
            serde_json::from_str(&task_create("task")).unwrap()
        )
        .await
        .0,
        400
    );

    let open = opening("open", "coord:address", "Which address?");
    let (status, first) = command(&case, &token, open.clone()).await;
    assert_eq!(status, 201, "{first}");
    let (status, revised) = command(
        &case,
        &token,
        opening("update", "coord:address", "Which street?"),
    )
    .await;
    assert_eq!(status, 201, "{revised}");
    assert_eq!(revised["request"]["id"], first["request"]["id"]);
    assert_eq!(
        revised["request"]["short_ref"],
        first["request"]["short_ref"]
    );
    assert_eq!(revised["request"]["revision"], 2);
    assert_eq!(
        command(&case, &token, opening("open", "coord:address", "Changed"))
            .await
            .0,
        409
    );

    let (_, cards) = send(
        &case.state,
        "GET",
        "/api/v2/ledger/needs-you",
        &[&case.auth()],
        "",
    )
    .await;
    let card = &cards["items"][0]["request"];
    assert_eq!(card["asked_by_coordinator"], true);
    assert_eq!(card["blocking"], false);
    assert!(card["task_id"].is_null() && card["opened_run_id"].is_null());
    let (_, events) = send(
        &case.state,
        "GET",
        "/api/v2/ledger/events",
        &[&case.auth()],
        "",
    )
    .await;
    assert_eq!(events["events"][0]["actor"], "coordinator");

    for index in 2..20 {
        let (status, value) = command(
            &case,
            &token,
            opening(
                &format!("open-{index}"),
                &format!("coord:address-{index}"),
                "Which address?",
            ),
        )
        .await;
        assert_eq!(status, 201, "{value}");
    }
    assert_eq!(
        command(
            &case,
            &token,
            opening("over", "coord:over", "Which address?")
        )
        .await
        .0,
        429
    );
    assert_eq!(command(&case, &token, open).await.0, 200);
    let close = json!({"command_id":"close", "command":{"kind":"request.cancel", "request_key":"coord:address"}});
    let (status, receipt) = command(&case, &token, close.clone()).await;
    assert_eq!(status, 201, "{receipt}");
    assert_eq!(receipt["request"]["state"], "cancelled");
    assert_eq!(command(&case, &token, close).await.0, 200);
    let (status, events) = feed(&case, &token, "?after=0&limit=1").await;
    assert_eq!(status, 200, "{events}");
    assert_eq!(events["events"].as_array().unwrap().len(), 1);
    let cancelled = &events["events"][0];
    assert_eq!(cancelled["event"], "request.cancelled");
    assert_eq!(cancelled["request_key"], "coord:address");
    assert_eq!(cancelled["revision"], 2);
    assert!(cancelled["response"].is_null());
    let (_, next) = feed(&case, &token, &format!("?after={}", cancelled["sequence"])).await;
    assert_eq!(next["events"], json!([]));
    case.finish().await;
}

#[tokio::test]
async fn coordinator_numbered_answer_uses_adapter_provenance_and_the_original_owner_message() {
    let case = case().await;
    enroll(&case).await;
    let token = "1".repeat(64);
    issue(&case, &token, true).await;
    let (status, value) = command(
        &case,
        &token,
        opening("ask", "coord:address", "Which address?"),
    )
    .await;
    assert_eq!(status, 201, "{value}");
    let request = value["request"]["id"].as_str().unwrap();
    let path = case.path("/messages");
    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    let reply = |words| {
        json!({
            "client_message_id": uuid::Uuid::new_v4().to_string(), "author":"owner", "text": words,
            "owner_input_source":"whatsapp_adapter",
            "whatsapp_ledger_reply":{"text":words,"items":[{"number":1,"revision":1}],"quoted":false},
        })
    };
    let (status, forged) = owner_post(&case, &path, &reply("1 Forged answer").to_string()).await;
    assert_eq!(status, 202, "{forged}");
    assert_eq!(
        case.state
            .store
            .ledger_bind_owner_messages(50)
            .await
            .unwrap(),
        0
    );
    assert_eq!(feed(&case, &token, "").await.1["events"], json!([]));

    let adapter_token = "2".repeat(64);
    issue(&case, &adapter_token, false).await;
    let adapter_cookie = "3".repeat(64);
    assert!(case
        .state
        .store
        .exchange_service_session(&adapter_token, &format!("browser:{adapter_cookie}"))
        .await
        .unwrap()
        .is_some());
    let owner_cookie = case.cookie.clone();
    let mut adapter = Case {
        cookie: adapter_cookie,
        ..case
    };
    let (status, accepted) = owner_post(&adapter, &path, &reply("1 Main Street").to_string()).await;
    assert_eq!(status, 202, "{accepted}");
    assert_eq!(
        adapter
            .state
            .store
            .ledger_bind_owner_messages(50)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        command(
            &adapter,
            &token,
            opening("revision", "coord:address", "Which mailing address?")
        )
        .await
        .0,
        201,
    );
    adapter.cookie = owner_cookie;
    let (status, web) = owner_post(
        &adapter,
        "/api/v2/ledger/commands",
        &respond("web", request, 2, "Side Street"),
    )
    .await;
    assert_eq!(status, 201, "{web}");
    assert!(web["continuation"].is_null() && web["system_continuation"].is_null());

    // Verify the source is still the ordinary owner message after binding.
    let (status, view) = send(
        &adapter.state,
        "GET",
        &adapter.path(""),
        &[&adapter.auth()],
        "",
    )
    .await;
    assert_eq!(status, 200, "{view}");
    let messages = view["messages"].as_array().unwrap();
    assert!(messages
        .iter()
        .any(|message| message["message_id"] == accepted["message_id"]
            && message["actor_kind"] == "owner"
            && message["text"] == "1 Main Street"));
    let (_, events) = feed(&adapter, &token, "?limit=1").await;
    let answer = &events["events"][0];
    assert_eq!(answer["event"], "request.responded");
    assert_eq!(answer["revision"], 1);
    assert_eq!(answer["response"]["text"], "Main Street");
    let (status, next) = feed(&adapter, &token, &format!("?after={}", answer["sequence"])).await;
    assert_eq!(status, 200, "{next}");
    assert_eq!(next["events"][0]["revision"], 2);
    assert_eq!(next["events"][0]["response"]["text"], "Side Street");
    adapter.finish().await;
}

#[tokio::test]
async fn coordinator_post_footer_is_explicit_adapter_delivery_metadata() {
    let case = case().await;
    enroll(&case).await;
    let token = "1".repeat(64);
    issue(&case, &token, true).await;
    for index in 1..=5 {
        let question = format!("Which place for project {index}?");
        let mut input = opening(
            &format!("open-{index}"),
            &format!("coord:project-{index}"),
            &question,
        );
        if index == 2 {
            input["command"]["request_kind"] = json!("choice");
            input["command"]["options"] =
                json!([{"key":"a","label":"Short"},{"key":"b","label":"Detailed"}]);
        }
        let (status, receipt) = command(&case, &token, input).await;
        assert_eq!(status, 201, "{receipt}");
    }
    let path = case.path("/posts");
    let with_footer = json!({"request_key":"with","author":"coordinator","text":"I already asked about R-1.",
                             "include_needs_you_footer":true});
    for (body, status) in [
        (with_footer.clone(), 201),
        (
            json!({"request_key":"without","author":"coordinator","text":"No flag"}),
            201,
        ),
        (
            json!({"request_key":"alert","author":"operator","text":"Alert"}),
            201,
        ),
        (
            json!({"request_key":"bad","author":"operator","text":"Alert","include_needs_you_footer":true}),
            400,
        ),
        (
            json!({"request_key":"with","author":"coordinator","text":"I already asked about R-1."}),
            409,
        ),
    ] {
        let (actual, value) = owner_post(&case, &path, &body.to_string()).await;
        assert_eq!(actual, status, "{value}");
    }
    let (_, history) = send(&case.state, "GET", &path, &[&case.auth()], "").await;
    assert!(history["posts"]
        .as_array()
        .unwrap()
        .iter()
        .all(|post| post.get("needs_you_footer").is_none()));

    let adapter_token = "2".repeat(64);
    issue(&case, &adapter_token, false).await;
    let adapter_cookie = "3".repeat(64);
    assert!(case
        .state
        .store
        .exchange_service_session(&adapter_token, &format!("browser:{adapter_cookie}"))
        .await
        .unwrap()
        .is_some());
    let (status, pending) = send(
        &case.state,
        "GET",
        &case.path("/posts?pending=true"),
        &[&format!("Cookie: orkestr_v2_session={adapter_cookie}")],
        "",
    )
    .await;
    assert_eq!(status, 200, "{pending}");
    let posts = pending["posts"].as_array().unwrap();
    assert_eq!(posts.len(), 3);
    let opted_in = posts
        .iter()
        .find(|post| post["request_key"] == "with")
        .unwrap();
    let footer = &opted_in["needs_you_footer"];
    assert_eq!(
        footer["items"],
        json!([{"number":2,"revision":1},{"number":3,"revision":1},{"number":4,"revision":1}])
    );
    assert!(footer["text"]
        .as_str()
        .unwrap()
        .contains("asked by coordinator"));
    let text = footer["text"].as_str().unwrap();
    assert!(text.contains("Reply 2 a (Short) / 2 b (Detailed)"));
    assert!(text.contains("All open:"));
    assert!(posts
        .iter()
        .filter(|post| post["request_key"] != "with")
        .all(|post| post.get("needs_you_footer").is_none()));
    case.finish().await;
}

#[tokio::test]
async fn iteration_setup_requires_scoped_machine_and_exact_owner_delegation() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let token = "1".repeat(64);
    let ordinary = "2".repeat(64);
    issue(&case, &ordinary, true).await;
    let path = case.path("/ledger/iteration-setup");
    let headers = browser(&case);
    let owner: Vec<_> = headers.iter().map(String::as_str).collect();
    let (status, value) = send(
        &case.state,
        "PUT",
        &case.path("/ledger/system-limits"),
        &owner,
        r#"{"limits":{"per_hour":0,"per_day":0,"max_hops":0}}"#,
    )
    .await;
    assert_eq!(status, 200, "{value}");
    let mut body = json!({"operation":"dry_run","plan":{
        "goal":"Compare synthetic fixtures","objective":"Record a justified stop or eligible sample.",
        "task":"Compare one sample","done_when":"Record evidence per candidate."
    }});
    let setup_plan = serde_json::from_value(body["plan"].clone()).unwrap();
    let service = case
        .state
        .store
        .create_iteration_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "test setup",
            &token,
            &case.conversation,
            &setup_plan,
        )
        .await
        .unwrap()
        .unwrap();
    let credentials = case
        .state
        .store
        .service_credentials(&format!("browser:{}", case.cookie))
        .await
        .unwrap();
    assert_eq!(
        credentials
            .iter()
            .filter(|k| k.iteration_setup)
            .map(|k| &k.id)
            .collect::<Vec<_>>(),
        vec![&service]
    );
    let cards = auth(&ordinary);
    let bearer = auth(&token);
    let generic = case.auth();
    let payload = body.to_string();
    let invalid_headers: &[(&[&str], u16)] = &[
        (&[], 401),
        (&[&generic], 401),
        (&[&cards], 401),
        (&[&bearer, &headers[0]], 403),
        (&[&bearer, &headers[2]], 403),
        (&[&bearer, &bearer], 401),
    ];
    for (denied, expected) in invalid_headers {
        assert_eq!(
            send(&case.state, "POST", &path, denied, &payload).await.0,
            *expected
        );
    }
    let (status, view) = send(&case.state, "POST", &path, &[&bearer], &payload).await;
    assert_eq!(status, 200, "{view}");
    assert!(view["required_instruction"]
        .as_str()
        .unwrap()
        .contains("No launch"));
    assert!(view["receipt"].is_null());
    body["operation"] = json!("apply");
    body["owner_message_id"] = json!(uuid::Uuid::new_v4());
    let (status, _) = send(&case.state, "POST", &path, &[&bearer], &body.to_string()).await;
    assert_eq!(status, 409);
    body["override_limits"] = json!(true);
    assert_eq!(
        send(&case.state, "POST", &path, &[&bearer], &body.to_string())
            .await
            .0,
        400
    );
    let (_, view) = send(&case.state, "POST", &path, &[&bearer], &payload).await;
    assert_eq!(view["goals_enabled"], false);
    assert_eq!(view["limits"]["per_hour"], 0);
    case.finish().await;
}
