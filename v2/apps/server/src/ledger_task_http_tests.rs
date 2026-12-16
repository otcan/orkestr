use super::*;
use orkestr_v2_contracts::task_center::{ConversationTaskPage, TaskCenterState};

const COMMANDS: &str = "/api/v2/ledger/commands";

#[tokio::test]
async fn task_registration_routes_require_owner_csrf_and_return_linked_rows() {
    let case = fixture::running(false).await;
    enroll(&case).await;
    let input = owner_post(
        &case,
        &case.path("/messages"),
        &json!({
            "client_message_id": uuid::Uuid::new_v4().to_string(),
            "owner_input_source": "web_composer", "author": "owner",
            "text": "Please review the sample."
        })
        .to_string(),
    )
    .await;
    assert_eq!(input.0, 202, "{}", input.1);
    let message = &input.1["message_id"];
    let command = json!({"command_id": "web-task", "command": {
        "kind": "task.owner_create", "conversation_id": case.conversation,
        "title": "Review the sample", "done_when": "Pass or fail recorded",
        "due_ms": 1900000000000_i64, "source_message_ids": [message],
    }})
    .to_string();
    let cookie = browser(&case);
    assert_eq!(
        send(
            &case.state,
            "POST",
            COMMANDS,
            &[&cookie[0], &cookie[2]],
            &command
        )
        .await
        .0,
        403
    );
    let grant = grant_header(&case).await;
    assert_eq!(
        send(
            &case.state,
            "POST",
            &case.path("/ledger/commands"),
            &[&grant],
            &command
        )
        .await
        .0,
        401
    );
    let (status, made) = owner_post(&case, COMMANDS, &command).await;
    assert_eq!(status, 201, "{made}");
    assert_eq!(made["task"]["short_ref"], "T-1");
    assert_eq!(owner_post(&case, COMMANDS, &command).await.0, 200);

    let groups = format!("/api/v2/ledger/conversations/{}/tasks", case.conversation);
    let (status, value) = send(&case.state, "GET", &groups, &[&cookie[0]], "").await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["groups"][0]["title"], "No goal");
    assert_eq!(
        value["groups"][0]["tasks"][0]["linked_message_ids"],
        json!([message])
    );
    let lookup = format!(
        "/api/v2/ledger/conversations/{}/tasks-for-messages",
        case.conversation
    );
    let (status, value) = owner_post(
        &case,
        &lookup,
        &json!({"message_ids": [message]}).to_string(),
    )
    .await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["messages"][0]["tasks"][0]["t_ref"], "T-1");

    let edit = json!({"command_id": "edit-task", "command": {
        "kind": "task.owner_edit", "task_id": made["task"]["id"], "expected_revision": made["task"]["revision"],
        "due_ms": null, "status": "dropped",
    }}).to_string();
    let (status, value) = owner_post(&case, COMMANDS, &edit).await;
    assert_eq!(status, 201, "{value}");
    assert_eq!(value["task"]["lifecycle"], "cancelled");
    let (_, value) = send(&case.state, "GET", &groups, &[&cookie[0]], "").await;
    assert_eq!(
        value["groups"][0]["tasks"][0]["due_ms"],
        serde_json::Value::Null
    );
    let revision = value["groups"][0]["tasks"][0]["revision"].clone();
    let update = |id, title| {
        json!({"command_id": id, "command": {
            "kind": "task.owner_edit", "task_id": made["task"]["id"], "expected_revision": revision,
            "title": title,
        }})
        .to_string()
    };
    let first = update("rename-first", "First update");
    let second = update("rename-second", "Second update");
    let (a, b) = tokio::join!(
        owner_post(&case, COMMANDS, &first),
        owner_post(&case, COMMANDS, &second)
    );
    let mut statuses = [a.0, b.0];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{a:?} {b:?}");
    let missing = format!(
        "/api/v2/ledger/conversations/{}/tasks",
        uuid::Uuid::new_v4()
    );
    assert_eq!(
        send(&case.state, "GET", &missing, &[&cookie[0]], "")
            .await
            .0,
        404
    );
}

#[tokio::test]
async fn whatsapp_task_registration_routes_require_service_browser_and_bound_owner_message() {
    let case = fixture::running(false).await;
    let create = json!({"command_id": "new", "command": {
        "kind": "task.owner_create", "conversation_id": case.conversation,
        "title": "Review the sample", "done_when": "Pass or fail recorded", "due_ms": 1,
    }})
    .to_string();
    let (status, made) = owner_post(&case, COMMANDS, &create).await;
    assert_eq!(status, 201, "{made}");
    let pause = json!({"command_id": "waiting", "command": {
        "kind": "task.owner_edit", "task_id": made["task"]["id"],
        "expected_revision": made["task"]["revision"], "status": "waiting",
    }})
    .to_string();
    assert_eq!(owner_post(&case, COMMANDS, &pause).await.0, 201);
    let create = json!({"command_id": "dependent", "command": {
        "kind": "task.owner_create", "conversation_id": case.conversation,
        "title": "Check the result", "done_when": "Review recorded", "start_now": true,
    }})
    .to_string();
    let (status, dependent) = owner_post(&case, COMMANDS, &create).await;
    assert_eq!(status, 201, "{dependent}");
    let wait = json!({"command_id": "record-wait", "command": {
        "kind": "work.fields.update",
        "subject": { "kind": "task", "id": dependent["task"]["id"] },
        "expected_revision": dependent["task"]["revision"],
        "wait": { "kind": "conditions", "conditions": [{
            "condition": "Review arrives", "reason": "Waiting for the review",
            "actor": { "kind": "external", "label": "Sample reviewer" }
        }] }
    }})
    .to_string();
    let (status, value) = owner_post(&case, COMMANDS, &wait).await;
    assert_eq!(status, 201, "{value}");
    let path = case.path("/ledger/whatsapp/tasks");
    let cookie = browser(&case);
    let groups = format!("/api/v2/ledger/conversations/{}/tasks", case.conversation);
    let (status, web) = send(&case.state, "GET", &groups, &[&cookie[0]], "").await;
    assert_eq!(status, 200, "{web}");
    let web: ConversationTaskPage = serde_json::from_value(web).unwrap();
    assert!(web.next_cursor.is_none());
    let web_waiting = web
        .groups
        .iter()
        .flat_map(|group| &group.tasks)
        .filter(|row| row.state == TaskCenterState::Waiting)
        .count();
    assert_eq!(web_waiting, 0);
    assert_eq!(
        send(&case.state, "GET", &path, &[&cookie[0]], "").await.0,
        403
    );
    assert_eq!(
        send(&case.state, "GET", &path, &[&case.auth()], "").await.0,
        403
    );
    let sources = format!("{path}/sources");
    let command_id = uuid::Uuid::new_v4();
    let registration = json!({"command_id": command_id, "kind": "done", "task_n": 1}).to_string();
    let (status, error) = owner_post(&case, &sources, &registration).await;
    assert_eq!(status, 403, "{error}");
    assert_eq!(error["code"], "adapter_required");
    let service_token = "a".repeat(64);
    let adapter_cookie = "b".repeat(64);
    let store = &case.state.store;
    assert!(store
        .create_service_credential(
            &format!("browser:{}", case.cookie),
            "synthetic-hash",
            "sample adapter",
            &service_token,
        )
        .await
        .unwrap()
        .is_some());
    assert!(store
        .exchange_service_session(&service_token, &format!("browser:{adapter_cookie}"))
        .await
        .unwrap()
        .is_some());
    let adapter = Case {
        cookie: adapter_cookie,
        ..case
    };
    let cookie = browser(&adapter);
    let (status, value) = send(&adapter.state, "GET", &path, &[&cookie[0]], "").await;
    assert_eq!(status, 200, "{value}");
    assert_eq!(value["open_count"], 2);
    assert_eq!(value["waiting_count"], web_waiting);
    assert_eq!(value["stalled_count"], 0);
    assert_eq!(value["due_count"], 1);
    assert_eq!(value["tasks"][0]["t_number"], 1);
    assert_eq!(value["tasks"][0]["state"], "due");
    assert_eq!(value["idle_count"], 2);
    assert!(value["tasks"][0].get("waiting_reason").is_none());
    assert_eq!(value["tasks"][1]["state"], "idle");
    assert_eq!(
        value["tasks"][1]["status_label"],
        "Idle · no next action recorded"
    );
    assert!(value["tasks"][1].get("resume_condition").is_none());
    let (status, source) = owner_post(&adapter, &sources, &registration).await;
    assert_eq!(status, 201, "{source}");
    assert_eq!(
        owner_post(&adapter, &sources, &registration).await,
        (200, source.clone())
    );
    let commands = format!("{path}/commands");
    let unregistered = json!({"command_id": command_id, "source_message_id": uuid::Uuid::new_v4(),
        "kind": "done", "task_n": 1})
    .to_string();
    let (status, error) = owner_post(&adapter, &commands, &unregistered).await;
    assert_eq!(status, 409, "{error}");
    assert_eq!(error["code"], "ledger_source_not_owner");
    let command = json!({"command_id": command_id, "source_message_id": source["message_id"],
        "kind": "done", "task_n": 1})
    .to_string();
    let (status, value) = owner_post(&adapter, &commands, &command).await;
    assert_eq!(status, 201, "{value}");
    assert_eq!(value["task"]["lifecycle"], "completed");
    let (status, replay) = owner_post(&adapter, &commands, &command).await;
    assert_eq!(status, 200);
    assert_eq!(replay["task"], value["task"]);
    assert_eq!(replay["duplicate"], true);

    let command_id = uuid::Uuid::new_v4();
    let registration =
        json!({"command_id": command_id, "kind": "drop", "task_n": 9999}).to_string();
    let (status, source) = owner_post(&adapter, &sources, &registration).await;
    assert_eq!(status, 201, "{source}");
    let missing = json!({"command_id": command_id, "source_message_id": source["message_id"],
        "kind": "drop", "task_n": 9999})
    .to_string();
    let (status, error) = owner_post(&adapter, &commands, &missing).await;
    assert_eq!(status, 404, "{error}");
    assert_eq!(error["code"], "ledger_not_found");
}
