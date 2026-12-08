//! A web answer becomes one owner input plus one Core-owned window intent in
//! the answer's own transaction (ORK-886): atomicity, replay, compatible
//! duplicates, a superseded or refused source, and a restart.
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::InputAuthor;

pub(super) const LEDGER_INPUTS: &str =
    "SELECT count(*) FROM messages WHERE substr(request_key,1,7)='ledger:'";
/// Ledger inputs the WhatsApp binding pass would still consider.
pub(super) const UNLINKED_INPUTS: &str = "SELECT count(*) FROM messages m WHERE substr(m.request_key,1,7)='ledger:' AND NOT EXISTS(SELECT 1 FROM ledger_message_links l WHERE l.owner_id=m.owner_id AND l.message_id=m.id)";
pub(super) const WINDOW_INTENTS: &str = "SELECT count(*) FROM execution_window_queue WHERE substr(request_key,1,20)='source-continuation:' AND state='queued'";

#[tokio::test]
async fn a_web_answer_admits_one_owner_input_and_its_window_intent_atomically() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = || respond(r.id, 1, text("Main street 1"));
    // A failure after the admission (storing the receipt) leaves nothing.
    sqlx::query("CREATE TRIGGER test_receipt_fails BEFORE INSERT ON ledger_command_receipts BEGIN SELECT RAISE(ABORT,'forced'); END")
        .execute(&lab.store().pool).await.unwrap();
    assert_eq!(
        lab.owner("w1", answer()).await,
        Err(ResourceError::Unavailable)
    );
    assert_eq!(lab.count(LEDGER_INPUTS).await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM execution_window_queue")
            .await,
        0
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(lab.detail(task).await.requests[0].state, RequestState::Open);
    sqlx::query("DROP TRIGGER test_receipt_fails")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let answered = lab.owner("w1", answer()).await.unwrap();
    assert!(answered.applied);
    let k = answered.continuation.clone().unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    let message = k.message_id.unwrap();
    // One owner-authored input from the browser, fenced to the asking run.
    let (key, body, author, source, fenced): (String, String, String, String, String) = sqlx::query_as("SELECT m.request_key,m.text,a.author,s.session_kind,f.source_run_id FROM messages m JOIN message_authors a ON a.message_id=m.id JOIN message_request_sources s ON s.message_id=m.id JOIN source_admission_fences f ON f.message_id=m.id WHERE m.id=?")
        .bind(message.to_string()).fetch_one(&lab.store().pool).await.unwrap();
    assert_eq!(key, format!("ledger:{}", k.id.0));
    assert_eq!((author.as_str(), source.as_str()), ("owner", "browser"));
    assert_eq!(fenced, lab.run.to_string());
    assert_eq!(
        body,
        "[Task ledger] Answer to R-1 (revision 1): Main street 1"
    );
    // One Core-owned window intent for that input, queued for the dispatcher.
    let (intent, state, event): (String, String, String) = sqlx::query_as("SELECT q.request_key,q.state,q.event_id FROM execution_window_queue q JOIN events e ON e.id=q.event_id WHERE q.message_id=?")
        .bind(message.to_string()).fetch_one(&lab.store().pool).await.unwrap();
    assert_eq!(
        (intent, state.as_str()),
        (format!("source-continuation:{event}"), "queued")
    );
    // Already considered: the WhatsApp binding pass never binds it again.
    let (binding, request, response): (String, String, String) = sqlx::query_as(
        "SELECT binding,request_id,response_id FROM ledger_message_links WHERE message_id=?",
    )
    .bind(message.to_string())
    .fetch_one(&lab.store().pool)
    .await
    .unwrap();
    assert_eq!(
        (binding.as_str(), request, response),
        (
            "explicit_ref",
            r.id.to_string(),
            answered.response.as_ref().unwrap().id.to_string()
        )
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.task.display, DisplayState::Working);
    assert_eq!(detail.continuations[0].message_id, Some(message));
    // A replay returns the stored receipt, already queued, and adds nothing.
    let replay = lab.owner("w1", answer()).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(replay.continuation, answered.continuation);
    // A compatible repeat under a new command id is applied once only.
    let again = lab.owner("w2", answer()).await.unwrap();
    assert!(!again.applied);
    assert_eq!(
        again.response.unwrap().validation,
        ResponseValidation::Duplicate
    );
    assert_eq!(again.continuation, answered.continuation);
    assert_eq!(lab.count(LEDGER_INPUTS).await, 1);
    assert_eq!(lab.count(UNLINKED_INPUTS).await, 0);
    assert_eq!(lab.count(WINDOW_INTENTS).await, 1);
    let queued = "SELECT count(*) FROM ledger_events WHERE event='continuation.queued'";
    assert_eq!(lab.count(queued).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_later_turn_on_the_same_session_carries_the_answer_and_a_handoff_holds_it() {
    let mut lab = Lab::new().await;
    let report = lab.task("report").await;
    let memo = lab.task("memo").await;
    let r1 = lab.open("ask-1", ask("address", Some(report))).await;
    let r2 = lab.open("ask-2", ask("tone", Some(memo))).await;
    // The asking turn ends and a later turn takes the same native session.
    lab.message("later", "Something else", Some(InputAuthor::Owner))
        .await;
    lab.next_turn("turn-2").await;
    let answered = lab
        .owner("w1", respond(r1.id, 1, text("Main street 1")))
        .await
        .unwrap();
    let k = answered.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    // Fenced to the session's current run, not the finished asking run.
    let fenced: String =
        sqlx::query_scalar("SELECT source_run_id FROM source_admission_fences WHERE message_id=?")
            .bind(k.message_id.unwrap().to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(fenced, lab.run.to_string());
    // A real handoff: the current Deep run is on another native session.
    sqlx::query(
        "UPDATE production_runs SET native_session_id='synthetic-handoff-native' WHERE id=?",
    )
    .bind(lab.run.to_string())
    .execute(&lab.store().pool)
    .await
    .unwrap();
    let held = lab
        .owner("w2", respond(r2.id, 1, text("Friendly")))
        .await
        .unwrap();
    assert!(held.applied);
    assert_eq!(held.request.unwrap().state, RequestState::Satisfied);
    let k = held.continuation.unwrap();
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (
            ContinuationState::Held,
            Some(ContinuationHold::SourceSuperseded),
            None
        )
    );
    assert_eq!(lab.count(LEDGER_INPUTS).await, 1);
    let detail = lab.detail(memo).await;
    assert_eq!(detail.task.display, DisplayState::NeedsRecovery);
    assert_eq!(detail.responses.len(), 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_restricted_conversation_holds_the_continuation_and_rolls_back_the_input() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    sqlx::query("INSERT INTO restricted_threads(conversation_id,owner_id,enabled,revision,policy_json,session_id,updated_at_ms) VALUES(?,?,1,1,'{}','synthetic-restricted',0)")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
    let answered = lab
        .owner("w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(answered.applied);
    let k = answered.continuation.unwrap();
    assert_eq!(
        (k.state, k.hold),
        (
            ContinuationState::Held,
            Some(ContinuationHold::ConversationUnavailable)
        )
    );
    assert_eq!(lab.count(LEDGER_INPUTS).await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM execution_window_queue")
            .await,
        0
    );
    // The owner's resume of the running task is his retry.
    sqlx::query("UPDATE restricted_threads SET enabled=0")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let retried = lab
        .owner("r1", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert_eq!(
        (retried.applied, retried.note.as_deref()),
        (true, Some("retried"))
    );
    let k = retried.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    assert_eq!(lab.count(WINDOW_INTENTS).await, 1);
    // Nothing left to retry.
    let idle = lab
        .owner("r2", control(task, TaskControlOp::Resume, None))
        .await
        .unwrap();
    assert_eq!(
        (idle.applied, idle.note.as_deref()),
        (false, Some("not_paused"))
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_restart_keeps_the_queued_input_and_its_window_intent() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = env("w1", respond(r.id, 1, text("Main street 1")));
    let first = lab
        .store()
        .ledger_owner_command(lab.case.browser(), lab.case.owner(), &answer)
        .await
        .unwrap();
    let message = first.continuation.clone().unwrap().message_id.unwrap();
    lab.store().close().await;
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    let (state, inbox): (String, String) = sqlx::query_as("SELECT q.state,i.state FROM execution_window_queue q JOIN reasoning_inbox i ON i.event_id=q.event_id WHERE q.message_id=?")
        .bind(message.to_string()).fetch_one(&reopened.pool).await.unwrap();
    assert_eq!((state.as_str(), inbox.as_str()), ("queued", "queued"));
    let detail = reopened
        .ledger_task_detail(lab.case.browser(), lab.case.owner(), &task)
        .await
        .unwrap();
    assert_eq!(
        (
            detail.continuations[0].state,
            detail.continuations[0].message_id
        ),
        (ContinuationState::Queued, Some(message))
    );
    let replay = reopened
        .ledger_owner_command(lab.case.browser(), lab.case.owner(), &answer)
        .await
        .unwrap();
    assert!(replay.duplicate);
    assert_eq!(replay.continuation, first.continuation);
    // Nothing to observe until a run admits the input.
    assert_eq!(reopened.ledger_observe(50).await, Ok(0));
    reopened.close().await;
    lab.finish().await;
}

#[tokio::test]
async fn a_thread_scoped_approval_input_names_the_exact_action() {
    let mut lab = Lab::new().await;
    let r = lab.open("appr-1", approval("publish", None, 'b')).await;
    let declined = ResponseValue::Approval {
        decision: ApprovalDecision::Decline,
        action_digest: "b".repeat(64),
        note: Some("Wait for the new price".into()),
    };
    let answered = lab.owner("a1", respond(r.id, 1, declined)).await.unwrap();
    let k = answered.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    let body: String = sqlx::query_scalar("SELECT text FROM messages WHERE id=?")
        .bind(k.message_id.unwrap().to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        body,
        "[Task ledger] Answer to R-1 (revision 1): Declined (digest bbbbbbbbbbbb)\nNote: Wait for the new price"
    );
    // In the next turn, whose input it is, the agent cannot bind that input
    // to another request as a new answer.
    lab.next_turn("turn-2").await;
    assert_eq!(Some(lab.input), k.message_id);
    let other = lab.open("ask-2", ask("colour", None)).await;
    assert_eq!(
        lab.agent("b1", bind(other.id, 1, text("Blue"), lab.input))
            .await,
        Err(ResourceError::Conflict("ledger_source_is_answer"))
    );
    // Nor relay it as the owner's control instruction.
    let task = lab.task("memo").await;
    assert_eq!(
        lab.agent("c1", control(task, TaskControlOp::Cancel, Some(lab.input)))
            .await,
        Err(ResourceError::Conflict("ledger_source_is_answer"))
    );
    lab.finish().await;
}
