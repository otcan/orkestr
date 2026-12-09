use super::{tests_binding::link, tests_fixture::*, *};
use orkestr_v2_contracts::{InputDisposition, MessageRequest};
use serde_json::json;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[tokio::test]
async fn coordinator_binds_whatsapp_answers_before_retiring_their_inputs() {
    let lab = Lab::new().await;
    let task = lab.task("draft").await;
    let footer = lab
        .open("footer", approval("publish", Some(task), 'a'))
        .await;
    let numbered = lab.open("numbered", ask("address", Some(task))).await;
    let card = lab.open("card", ask("format", Some(task))).await;
    let web = lab.open("web", ask("language", Some(task))).await;
    let config = lab.case.database().with_file_name("coordinator-pin.json");
    let session = Uuid::new_v4();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    std::fs::write(
        &config,
        json!({
            "conversation_id": lab.c, "session": session, "display": "Coordinator · Example"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        config.with_file_name("coordinator-attached.json"),
        json!({
            "session": session, "refreshed_at": now, "live_until": now + 120
        })
        .to_string(),
    )
    .unwrap();
    let store = lab.store().clone().with_coordinator_config(Some(config));
    sqlx::query(
        "CREATE TRIGGER require_answer_before_retirement BEFORE INSERT ON owner_input_retirements
         WHEN NEW.reason='coordinator_attached' AND NOT EXISTS (
           SELECT 1 FROM ledger_responses WHERE source_message_id=NEW.message_id
         ) BEGIN SELECT RAISE(ABORT,'answer must bind before retirement'); END",
    )
    .execute(&store.pool)
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(5)).await;

    let quote = |words| {
        json!({"message_id":"example-provider-id", "text":words,
        "is_own_reply":true, "unavailable":false})
    };
    for (request, binding, body) in [
        (
            footer,
            "reply_quote",
            json!({
                "text":"yes", "reply_to":quote("The delivered footer"),
                "whatsapp_ledger_reply":{"text":"yes", "items":[{"number":1,"revision":1}],"quoted":true}
            }),
        ),
        (
            numbered,
            "explicit_ref",
            json!({
                "text":"2 Example Lane",
                "whatsapp_ledger_reply":{"text":"2 Example Lane","items":[{"number":2,"revision":1}],"quoted":false}
            }),
        ),
        (
            card,
            "reply_quote",
            json!({
                "text":"PDF", "reply_to":quote("Report · R-3 · Information needed")
            }),
        ),
    ] {
        let mut body = body;
        body["client_message_id"] = json!(format!("answer-{}", request.short_ref));
        body["author"] = json!("owner");
        let input: MessageRequest = serde_json::from_value(body).unwrap();
        let receipt = store
            .admit_message_request(lab.case.adapter(), lab.case.owner(), &lab.c, input, None)
            .await
            .unwrap()
            .receipt;
        let bound = link(&store, receipt.message_id.0).await.unwrap();
        assert_eq!(
            (bound.0.as_str(), bound.1),
            (binding, Some(request.id.to_string()))
        );
        assert!(bound.2.is_some());
        assert_eq!(
            receipt.disposition,
            Some(InputDisposition::CoordinatorAttached)
        );
    }
    let detail = lab.detail(task).await;
    assert_eq!(detail.responses.len(), 3);
    assert_eq!(
        detail
            .requests
            .iter()
            .filter(|request| request.state == RequestState::Satisfied)
            .count(),
        3
    );
    assert_eq!(store.ledger_bind_owner_messages(50).await.unwrap(), 0);

    let answer = store
        .ledger_owner_command(
            lab.case.browser(),
            lab.case.owner(),
            &env("web-answer", respond(web.id, 1, text("English"))),
        )
        .await
        .unwrap();
    let continuation = answer.continuation.unwrap();
    assert_eq!(continuation.state, ContinuationState::Queued);
    let inbox: String = sqlx::query_scalar("SELECT state FROM reasoning_inbox WHERE message_id=?")
        .bind(continuation.message_id.unwrap().to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(inbox, "queued");
    lab.finish().await;
}
