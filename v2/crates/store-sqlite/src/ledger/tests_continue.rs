//! A web answer becomes one owner input plus one Core-owned window intent in
//! the answer's own transaction (ORK-886): atomicity, replay, compatible
//! duplicates, a superseded or refused source, and a restart.
use super::tests_fixture::*;
use super::*;
use crate::production_runtime::ledger_fixture::{LedgerCase, LedgerTurn};
use orkestr_v2_contracts::InputAuthor;

/// The owner's browser session (owner mutations come from the web UI).
pub(super) struct Web(String);
impl Web {
    pub async fn new(lab: &Lab) -> Self {
        let token = format!("browser:{}", "cd".repeat(32));
        lab.store()
            .save_session(&token, lab.case.owner())
            .await
            .unwrap();
        Self(token)
    }
    pub async fn command(
        &self,
        lab: &Lab,
        id: &str,
        command: LedgerCommand,
    ) -> Result<LedgerReceipt> {
        lab.store()
            .ledger_owner_command(&self.0, lab.case.owner(), &env(id, command))
            .await
    }
}

/// An enrolled conversation whose running first turn the test can finish.
pub(super) async fn lab_with_turn() -> (Lab, LedgerTurn, Web) {
    let case = LedgerCase::new().await;
    let c = case.conversation("Ledger").await;
    let grant = case.grant(&c).await;
    let turn = case.started_turn(&c, "turn-1").await;
    let lab = Lab {
        case,
        c,
        grant,
        run: turn.run(),
    };
    let web = Web::new(&lab).await;
    assert!(lab
        .store()
        .ledger_enroll(&web.0, lab.case.owner(), &lab.c, true)
        .await
        .unwrap());
    (lab, turn, web)
}

pub(super) const LEDGER_INPUTS: &str =
    "SELECT count(*) FROM messages WHERE substr(request_key,1,7)='ledger:'";
pub(super) const WINDOW_INTENTS: &str = "SELECT count(*) FROM execution_window_queue WHERE substr(request_key,1,20)='source-continuation:' AND state='queued'";

#[tokio::test]
async fn a_web_answer_admits_one_owner_input_and_its_window_intent_atomically() {
    let lab = Lab::new().await;
    let web = Web::new(&lab).await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = || respond(r.id, 1, text("Main street 1"));
    // A failure after the admission (storing the receipt) leaves nothing.
    sqlx::query("CREATE TRIGGER test_receipt_fails BEFORE INSERT ON ledger_command_receipts BEGIN SELECT RAISE(ABORT,'forced'); END")
        .execute(&lab.store().pool).await.unwrap();
    assert_eq!(
        web.command(&lab, "w1", answer()).await,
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
    let answered = web.command(&lab, "w1", answer()).await.unwrap();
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
        "[Task ledger · answer to R-1 (revision 1) · T-1 Task report]\nQuestion: Which value for address?\nAnswer: Main street 1\nAfter this answer: Continue the report."
    );
    // One Core-owned window intent for that input, queued for the dispatcher.
    let (intent, state, event): (String, String, String) = sqlx::query_as("SELECT q.request_key,q.state,q.event_id FROM execution_window_queue q JOIN events e ON e.id=q.event_id WHERE q.message_id=?")
        .bind(message.to_string()).fetch_one(&lab.store().pool).await.unwrap();
    assert_eq!(
        (intent, state.as_str()),
        (format!("source-continuation:{event}"), "queued")
    );
    let detail = lab.detail(task).await;
    assert_eq!(detail.task.display, DisplayState::Working);
    assert_eq!(detail.continuations[0].message_id, Some(message));
    // A replay returns the stored receipt, already queued, and adds nothing.
    let replay = web.command(&lab, "w1", answer()).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(replay.continuation, answered.continuation);
    // A compatible repeat under a new command id is applied once only.
    let again = web.command(&lab, "w2", answer()).await.unwrap();
    assert!(!again.applied);
    assert_eq!(
        again.response.unwrap().validation,
        ResponseValidation::Duplicate
    );
    assert_eq!(again.continuation, answered.continuation);
    assert_eq!(lab.count(LEDGER_INPUTS).await, 1);
    assert_eq!(lab.count(WINDOW_INTENTS).await, 1);
    let queued = "SELECT count(*) FROM ledger_events WHERE event='continuation.queued'";
    assert_eq!(lab.count(queued).await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_superseded_source_keeps_the_answer_and_holds_the_continuation() {
    let (lab, first, web) = lab_with_turn().await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    // The asking turn ends and a later, unrelated turn takes the session.
    lab.case.finish_turn(&lab.c, &first, "turn-1").await;
    lab.message("later", "Something else", Some(InputAuthor::Owner))
        .await;
    lab.case.next_turn(&lab.c, "turn-2").await;
    let answered = web
        .command(&lab, "w1", respond(r.id, 1, text("Main street 1")))
        .await
        .unwrap();
    assert!(answered.applied);
    assert_eq!(answered.request.unwrap().state, RequestState::Satisfied);
    let k = answered.continuation.unwrap();
    assert_eq!(
        (k.state, k.hold, k.message_id),
        (
            ContinuationState::Held,
            Some(ContinuationHold::SourceSuperseded),
            None
        )
    );
    assert_eq!(lab.count(LEDGER_INPUTS).await, 0);
    assert_eq!(lab.count(WINDOW_INTENTS).await, 0);
    let detail = lab.detail(task).await;
    assert_eq!(detail.task.display, DisplayState::NeedsRecovery);
    assert_eq!(detail.responses.len(), 1);
    lab.finish().await;
}

#[tokio::test]
async fn a_restricted_conversation_holds_the_continuation_and_rolls_back_the_input() {
    let lab = Lab::new().await;
    let web = Web::new(&lab).await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    sqlx::query("INSERT INTO restricted_threads(conversation_id,owner_id,enabled,revision,policy_json,session_id,updated_at_ms) VALUES(?,?,1,1,'{}','synthetic-restricted',0)")
        .bind(lab.c.to_string()).bind(lab.case.owner().to_string())
        .execute(&lab.store().pool).await.unwrap();
    let answered = web
        .command(&lab, "w1", respond(r.id, 1, text("Main street 1")))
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
    lab.finish().await;
}

#[tokio::test]
async fn a_restart_keeps_the_queued_input_and_its_window_intent() {
    let lab = Lab::new().await;
    let web = Web::new(&lab).await;
    let task = lab.task("report").await;
    let r = lab.open("ask-1", ask("address", Some(task))).await;
    let answer = env("w1", respond(r.id, 1, text("Main street 1")));
    let first = lab
        .store()
        .ledger_owner_command(&web.0, lab.case.owner(), &answer)
        .await
        .unwrap();
    let message = first.continuation.clone().unwrap().message_id.unwrap();
    lab.store().close().await;
    let reopened = Store::open(&lab.case.database()).await.unwrap();
    let (state, inbox): (String, String) = sqlx::query_as("SELECT q.state,i.state FROM execution_window_queue q JOIN reasoning_inbox i ON i.event_id=q.event_id WHERE q.message_id=?")
        .bind(message.to_string()).fetch_one(&reopened.pool).await.unwrap();
    assert_eq!((state.as_str(), inbox.as_str()), ("queued", "queued"));
    let detail = reopened
        .ledger_task_detail(&web.0, lab.case.owner(), &task)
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
        .ledger_owner_command(&web.0, lab.case.owner(), &answer)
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
    let lab = Lab::new().await;
    let web = Web::new(&lab).await;
    let r = lab.open("appr-1", approval("publish", None, 'b')).await;
    let declined = ResponseValue::Approval {
        decision: ApprovalDecision::Decline,
        action_digest: "b".repeat(64),
        note: Some("Wait for the new price".into()),
    };
    let answered = web
        .command(&lab, "a1", respond(r.id, 1, declined))
        .await
        .unwrap();
    let k = answered.continuation.unwrap();
    assert_eq!(k.state, ContinuationState::Queued);
    let body: String = sqlx::query_scalar("SELECT text FROM messages WHERE id=?")
        .bind(k.message_id.unwrap().to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        body,
        "[Task ledger · answer to R-1 (revision 1)]\nQuestion: Which value for publish?\nAnswer: Declined: Send version 3 to the synthetic buyer (digest bbbbbbbbbbbb)\nNote: Wait for the new price\nAfter this answer: Continue the report."
    );
    // The agent cannot bind that input to another request as a new answer.
    let other = lab.open("appr-2", approval("send", None, 'c')).await;
    let approve = ResponseValue::Approval {
        decision: ApprovalDecision::Approve,
        action_digest: "c".repeat(64),
        note: None,
    };
    assert_eq!(
        lab.agent("b1", bind(other.id, 1, approve, k.message_id.unwrap()))
            .await,
        Err(ResourceError::Conflict("ledger_source_is_answer"))
    );
    lab.finish().await;
}
