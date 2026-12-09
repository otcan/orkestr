//! ORK-896: a task ledger system continuation joined a busy window and was
//! still waiting when that window ended in a turn reconciliation. Like a
//! timer occurrence it has no sender, so it is queued again exactly once
//! under its retry key; an owner message released the same way is not.
use super::*;
use orkestr_v2_contracts::{EventId, MessageInput};

/// An admitted system continuation of `w`'s conversation (its ledger rows
/// as the supervisor pass writes them), joined to the busy window.
async fn joined(w: &Window) -> ExecutionWindowRequest {
    let f = &w.f;
    let (owner, conversation) = (f.owner.to_string(), f.conversation.to_string());
    let id = Uuid::new_v4().to_string();
    let key = format!("ledger-system:{id}");
    let receipt = f
        .store
        .admit(
            &f.owner,
            &f.conversation,
            &MessageInput {
                client_message_id: key.clone(),
                text: "[Automatic continuation by the system, not an owner message] T-1".into(),
            },
        )
        .await
        .unwrap()
        .receipt;
    let task = Uuid::new_v4().to_string();
    let dependency = Uuid::new_v4().to_string();
    for (sql, binds) in [
        ("INSERT INTO ledger_tasks(id,owner_id,conversation_id,number,task_key,title,outcome,acceptance,lifecycle,control,priority,revision,created_by,created_ms,updated_ms,eligibility_epoch) VALUES(?1,?2,?3,1,'retry','Retry','o','a','active','enabled',1,1,'agent',1,1,1)", vec![&task, &owner, &conversation]),
        ("INSERT INTO ledger_dependencies(id,owner_id,conversation_id,task_id,dependency_key,kind,description,until_ms,timezone,state,satisfied_by,satisfied_ms,created_ms,updated_ms) VALUES(?1,?2,?3,?4,'wait','scheduled_time','wait',1,'UTC','satisfied','system',1,1,1)", vec![&dependency, &owner, &conversation, &task]),
        ("INSERT INTO ledger_system_continuations(id,owner_id,conversation_id,task_id,task_epoch,cause,dependency_id,hop,stop_cut,due_ms,state,message_id,admitted_ms,created_by,created_ms,updated_ms) VALUES(?1,?2,?3,?4,1,'wait_elapsed',?5,0,0,1,'admitted',?6,1,'agent',1,1)", vec![&id, &owner, &conversation, &task, &dependency]),
    ] {
        let mut query = sqlx::query(sql);
        for value in binds {
            query = query.bind(value.as_str());
        }
        if sql.contains("?6") {
            query = query.bind(receipt.message_id.to_string());
        }
        query.execute(&f.store.pool).await.unwrap();
    }
    let request = ExecutionWindowRequest {
        request_key: format!("ledger-window:{}", receipt.event_id.0),
        input_message_id: receipt.message_id,
        input_event_id: receipt.event_id,
        input_request_key: key,
        expected_generation: 1,
        window_id: Some(w.status.window_id),
        predecessor_window_id: None,
    };
    f.store
        .enqueue_execution_window_authenticated(&w.browser_credential, &f.conversation, &request)
        .await
        .unwrap();
    f.store
        .admit_execution_window_authenticated(&w.browser_credential, &f.conversation, &request)
        .await
        .unwrap();
    request
}

async fn queue(store: &Store, event: &EventId) -> (String, String, Option<String>) {
    sqlx::query_as(
        "SELECT state,request_key,window_id FROM execution_window_queue WHERE event_id=?",
    )
    .bind(event.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_released_system_continuation_is_queued_again_once() {
    let p = pending().await;
    let w = &p.w;
    let request = joined(w).await;
    let event = request.input_event_id.clone();
    assert_eq!(
        queue(&w.f.store, &event).await,
        (
            "dispatched".into(),
            request.request_key.clone(),
            Some(w.status.window_id.to_string())
        )
    );
    let fresh = restart(w, true).await;
    let receipt = reconcile(&fresh, w, Decision::AbandonUnaccepted, Actor::Startup)
        .await
        .unwrap();
    assert_eq!(receipt.released_input_event_ids, vec![event.clone()]);
    let retry = format!("ledger-window:{}:retry1", event.0);
    assert_eq!(queue(&fresh, &event).await, ("queued".into(), retry, None));
    assert_eq!(
        count(
            &fresh,
            &format!(
                "SELECT count(*) FROM production_runs WHERE event_id='{}'",
                event.0
            )
        )
        .await,
        0
    );
}
