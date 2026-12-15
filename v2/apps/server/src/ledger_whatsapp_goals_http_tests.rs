use super::*;
use orkestr_v2_contracts::{
    ledger::whatsapp_goals::WhatsappGoalCommandEnvelope, ConversationId, ConversationInput, OwnerId,
};
use orkestr_v2_store_sqlite::ResourceError;
use uuid::Uuid;

#[path = "ledger_whatsapp_goals_commands_tests.rs"]
mod commands;
#[path = "ledger_whatsapp_goals_footer_tests.rs"]
mod footer;

const GOALS: &str = "/ledger/whatsapp/goals";
const COMMANDS: &str = "/ledger/whatsapp/goals/commands";

fn headers(values: &[String]) -> Vec<&str> {
    values.iter().map(String::as_str).collect()
}

fn bearer(secret: &str) -> String {
    format!("Authorization: Bearer {secret}")
}

async fn adapter(case: &Case, browser_cookie: &str) -> (String, String, [String; 3]) {
    let store = &case.state.store;
    let secret = Uuid::new_v4().simple().to_string().repeat(2);
    let id = store
        .create_service_credential(
            &format!("browser:{browser_cookie}"),
            "synthetic-hash",
            "sample adapter",
            &secret,
        )
        .await
        .unwrap()
        .unwrap();
    let service_cookie = Uuid::new_v4().simple().to_string().repeat(2);
    store
        .exchange_service_session(&secret, &format!("browser:{service_cookie}"))
        .await
        .unwrap()
        .unwrap();
    (id, secret, browser_session(&service_cookie))
}

async fn input(case: &Case, path: &str, session: &[String], author: &str, text: &str) -> Value {
    let (status, reply) = send(
        &case.state,
        "POST",
        path,
        &headers(session),
        &json!({
            "client_message_id": Uuid::new_v4(),
            "author": author,
            "text": text,
            "owner_input_source": "whatsapp_adapter"
        })
        .to_string(),
    )
    .await;
    assert_eq!(status, 202, "{reply}");
    reply["message_id"].clone()
}

fn command(key: &str, source: &Value, command: Value) -> String {
    json!({"command_id":key,"source_message_id":source,"command":command}).to_string()
}

async fn read(case: &Case, session: &[String]) -> Value {
    let (status, view) = send(&case.state, "GET", &case.path(GOALS), &headers(session), "").await;
    assert_eq!(status, 200, "{view}");
    view
}

async fn post(case: &Case, session: &[String], body: &str) -> (u16, Value) {
    send(
        &case.state,
        "POST",
        &case.path(COMMANDS),
        &headers(session),
        body,
    )
    .await
}

async fn write(case: &Case, session: &[String], key: &str, mutation: Value) -> (String, Value) {
    let source = input(
        case,
        &case.path("/messages"),
        session,
        "owner",
        "/goal example",
    )
    .await;
    let body = command(key, &source, mutation);
    let (status, receipt) = post(case, session, &body).await;
    assert_eq!(status, 201, "{receipt}");
    (body, receipt)
}

async fn another_conversation(case: &Case) -> ConversationId {
    let (other, _) = case
        .state
        .store
        .create_conversation_authenticated(
            &case.bearer,
            &ConversationInput {
                name: "Another sample conversation".into(),
                client_request_id: "another-conversation".into(),
            },
        )
        .await
        .unwrap();
    let owner = case
        .state
        .store
        .authenticate(&case.bearer)
        .await
        .unwrap()
        .unwrap();
    case.state
        .store
        .ledger_enroll(
            &format!("browser:{}", case.cookie),
            &owner,
            &other.conversation_id,
            true,
        )
        .await
        .unwrap();
    other.conversation_id
}

fn assert_error(result: (u16, Value), status: u16, code: &str) {
    assert_eq!(
        (result.0, result.1["code"].as_str()),
        (status, Some(code)),
        "{}",
        result.1
    );
}

#[tokio::test]
async fn whatsapp_goals_routes_require_adapter_and_same_conversation_owner_intake() {
    let case = fixture::running(false).await;
    let (adapter_id, raw_adapter, session) = adapter(&case, &case.cookie).await;
    let human = browser(&case);
    let grant = grant_header(&case).await;
    let store = &case.state.store;
    let browser_key = format!("browser:{}", case.cookie);
    let coord = "1".repeat(64);
    let alerts = "2".repeat(64);
    store
        .create_scoped_service_credential(
            &browser_key,
            "synthetic-hash",
            "sample coordinator",
            &coord,
            Some(&case.conversation),
        )
        .await
        .unwrap()
        .unwrap();
    store
        .create_alerts_service_credential(&browser_key, "synthetic-hash", "sample alerts", &alerts)
        .await
        .unwrap()
        .unwrap();

    let goal = json!({"kind":"add","title":"Sample release","done_when":"Public changelog"});
    let attempted = command("add", &json!(Uuid::new_v4()), goal.clone());
    for (method, path, body) in [
        ("GET", case.path(GOALS), ""),
        ("POST", case.path(COMMANDS), attempted.as_str()),
    ] {
        for denied in [
            vec![],
            vec![grant.clone()],
            vec![bearer(&coord)],
            vec![bearer(&alerts)],
            vec![bearer(&raw_adapter)],
        ] {
            assert_error(
                send(&case.state, method, &path, &headers(&denied), body).await,
                401,
                "unauthorized",
            );
        }
        let machine = [case.auth()];
        for denied in [&human[..], &machine[..]] {
            assert_error(
                send(&case.state, method, &path, &headers(denied), body).await,
                403,
                "adapter_required",
            );
        }
        assert_error(
            send(&case.state, method, &path, &headers(&session), body).await,
            409,
            "ledger_not_enrolled",
        );
    }

    enroll(&case).await;
    let other = another_conversation(&case).await;
    let other_source = input(
        &case,
        &format!("/api/v2/conversations/{other}/messages"),
        &session,
        "owner",
        "/goal other",
    )
    .await;
    let web = input(&case, &case.path("/messages"), &human, "owner", "/goal web").await;
    let relayed = input(
        &case,
        &case.path("/messages"),
        &session,
        "v1_agent",
        "/goal relay",
    )
    .await;
    let note = input(
        &case,
        &case.path("/messages"),
        &session,
        "owner",
        "[Note from thread Sample] /goal note",
    )
    .await;
    for denied in [
        command("web", &web, goal.clone()),
        command("other", &other_source, goal.clone()),
        command("relay", &relayed, goal.clone()),
        command("note", &note, goal.clone()),
        attempted,
    ] {
        assert_error(
            post(&case, &session, &denied).await,
            409,
            "ledger_source_not_owner",
        );
    }
    let own_message = input(
        &case,
        &case.path("/messages"),
        &session,
        "owner",
        "/goal add",
    )
    .await;
    let body = command("authorized", &own_message, goal);
    let unknown = format!("/api/v2/conversations/{}", Uuid::new_v4());
    assert_error(
        send(
            &case.state,
            "GET",
            &format!("{unknown}{GOALS}"),
            &headers(&session),
            "",
        )
        .await,
        404,
        "ledger_not_found",
    );
    assert_error(
        send(
            &case.state,
            "POST",
            &format!("{unknown}{COMMANDS}"),
            &headers(&session),
            &body,
        )
        .await,
        404,
        "ledger_not_found",
    );

    // Core's fixture schema permits exactly one local owner. Exercise the
    // transaction-time owner check directly with a mismatched owner ID.
    let wrong_owner = OwnerId(Uuid::new_v4());
    let credential = session[0].replace("Cookie: orkestr_v2_session=", "browser:");
    let envelope: WhatsappGoalCommandEnvelope = serde_json::from_str(&body).unwrap();
    assert_eq!(
        store
            .ledger_whatsapp_goals(&credential, &wrong_owner, &case.conversation)
            .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        store
            .ledger_whatsapp_goal_command(&credential, &wrong_owner, &case.conversation, &envelope)
            .await,
        Err(ResourceError::Unauthorized)
    );
    let owner = store.authenticate(&case.bearer).await.unwrap().unwrap();
    assert!(store
        .set_sidebar_hidden(
            &browser_key,
            &owner,
            &orkestr_v2_contracts::SidebarKey::V2(case.conversation.clone()),
            true,
            None
        )
        .await
        .unwrap());
    assert_eq!(read(&case, &session).await["goals"], json!([]));
    assert_eq!(post(&case, &session, &body).await.0, 201);
    assert_eq!(post(&case, &session, &body).await.0, 200);

    store
        .revoke_service_credential(&browser_key, &adapter_id)
        .await
        .unwrap();
    assert_error(post(&case, &session, &body).await, 401, "unauthorized");
    case.finish().await;
}
