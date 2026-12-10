//! ORK-902: the holds of a release cut are released once, in order, after the
//! cut turn's resume. Every test cuts through the real guarded Stop route in
//! Hold mode, which creates the Stop boundary and its held inputs.
use super::cut_release_note::{UPDATE_NOTE, UPDATE_NOTE_TIMER};
use super::ledger_fixture::{Cut, LedgerCase};
use crate::source_context::ReleasedContinuation;
use crate::{CutPassRule, CutReleasePass};
use orkestr_v2_contracts::{
    ConversationId, EventId, ExecutionWindowRequest, InputAuthor, MessageId, MessageRequest,
    OwnerInputRetirementRequest, QueuedWindowState, QueuedWindowWithdrawal, RunId,
};
use std::collections::HashSet;
use uuid::Uuid;

fn now_ms() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}

/// A conversation whose Deep turn is busy: its run.
async fn busy() -> (LedgerCase, ConversationId, Uuid) {
    let case = LedgerCase::new().await;
    let c = case.conversation("Cut").await;
    case.running_turn(&c, "turn-1").await;
    let (run, _) = case.running_run(&c).await;
    (case, c, run)
}

fn release_key(run: Uuid) -> String {
    format!("release-0123456789ab-{run}")
}

async fn event_of(case: &LedgerCase, message: Uuid) -> String {
    sqlx::query_scalar("SELECT event_id FROM reasoning_inbox WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap()
}

/// The Stop boundary `run`'s Stop cut.
async fn boundary(case: &LedgerCase, run: Uuid) -> String {
    sqlx::query_scalar("SELECT event_id FROM production_stop_boundaries WHERE run_id=?")
        .bind(run.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap()
}

/// A message with this author (the adapter's machine session) queued behind
/// the busy turn, with the window intent the adapter queued for it.
async fn input_by(case: &LedgerCase, c: &ConversationId, key: &str, author: InputAuthor) -> Uuid {
    let message = case
        .message(c, key, &format!("Says {key}"), Some(author), true)
        .await;
    let request = ExecutionWindowRequest {
        request_key: format!("window:{key}"),
        input_message_id: MessageId(message),
        input_event_id: EventId(event_of(case, message).await.parse().unwrap()),
        input_request_key: key.into(),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    case.store()
        .enqueue_execution_window_authenticated(case.browser(), c, &request)
        .await
        .unwrap();
    message
}

async fn owner_input(case: &LedgerCase, c: &ConversationId, key: &str) -> Uuid {
    input_by(case, c, key, InputAuthor::Owner).await
}

async fn held(case: &LedgerCase, message: Uuid) -> bool {
    sqlx::query_scalar("SELECT count(*)=1 FROM production_held_inputs WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap()
}

async fn intent(case: &LedgerCase, message: Uuid) -> (String, String) {
    sqlx::query_as("SELECT request_key,state FROM execution_window_queue WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap()
}

/// The Deep run that consumed `message`, if any.
async fn run_of(case: &LedgerCase, message: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT admitted_run_id FROM reasoning_inbox WHERE message_id=?")
        .bind(message.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap()
}

async fn pass(case: &LedgerCase, cut: &str, wait: bool) -> CutReleasePass {
    case.store()
        .release_cut_holds(cut, rule(wait, false), &HashSet::new(), 50)
        .await
        .unwrap()
}

fn rule(wait_for_resume: bool, pass_blockers: bool) -> CutPassRule {
    CutPassRule {
        wait_for_resume,
        pass_blockers,
    }
}

fn messages(pass: &CutReleasePass) -> Vec<String> {
    pass.released.iter().map(|h| h.message_id.clone()).collect()
}

fn ids(inputs: &[Uuid]) -> Vec<String> {
    inputs.iter().map(Uuid::to_string).collect()
}

/// The adapter's retry of its owner input with a recorded release grant.
async fn resume(case: &LedgerCase, c: &ConversationId, run: Uuid) -> Uuid {
    let grant = ReleasedContinuation {
        source_run_id: RunId(run),
        provider_generation: 0,
    };
    case.store()
        .admit_message_request(
            case.adapter(),
            case.owner(),
            c,
            MessageRequest {
                client_message_id: "release-resume-1".into(),
                text: "Continue the turn the release interrupted.".into(),
                reply_to: None,
                expected_provider_generation: Some(0),
                continuation_source_run_id: Some(RunId(run)),
                author: Some(InputAuthor::Owner),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: None,
            },
            Some(&grant),
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

#[tokio::test]
async fn owner_retry_still_runs_after_a_released_group_member_input() {
    let (case, c, run) = busy().await;
    let member = input_by(&case, &c, "held-member", InputAuthor::Member).await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let cut = boundary(&case, run).await;
    assert!(held(&case, member).await);
    assert_eq!(messages(&pass(&case, &cut, false).await), ids(&[member]));
    case.start_turn(&c, "member-first").await;
    assert_eq!(case.running_run(&c).await.1, member);
    let resumed = resume(&case, &c, run).await;
    case.finish_turn(&c, "member-first").await;
    let (request_key, _) = intent(&case, resumed).await;
    let queued = ExecutionWindowRequest {
        request_key,
        input_message_id: MessageId(resumed),
        input_event_id: EventId(event_of(&case, resumed).await.parse().unwrap()),
        input_request_key: "release-resume-1".into(),
        expected_generation: 0,
        window_id: None,
        predecessor_window_id: None,
    };
    case.store()
        .inspect_execution_window_request_authenticated(case.browser(), &c, &queued)
        .await
        .unwrap();
    case.start_turn(&c, "owner-retry").await;
    assert_eq!(case.running_run(&c).await.1, resumed);
    case.finish().await;
}

#[tokio::test]
async fn the_cut_turns_resume_runs_first_then_the_held_inputs_once_in_order() {
    let (mut case, c, run) = busy().await;
    let inputs = [
        owner_input(&case, &c, "first").await,
        owner_input(&case, &c, "second").await,
    ];
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let cut = boundary(&case, run).await;
    // The resume is still expected: nothing is released, the inputs park.
    let parked = pass(&case, &cut, true).await;
    assert!(parked.released.is_empty() && !parked.resumed);
    assert_eq!(parked.parked.len(), 2);
    assert_eq!(parked.remaining, 2);
    for input in inputs {
        assert!(held(&case, input).await);
        assert_eq!(intent(&case, input).await.1, "queued");
    }
    // The resume runs first; the held inputs are not part of its turn.
    let resumed = resume(&case, &c, run).await;
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, resumed);
    for input in inputs {
        assert_eq!(run_of(&case, input).await, None);
    }
    // Then the held inputs are released, in arrival order, exactly once.
    let released = pass(&case, &cut, true).await;
    assert!(released.resumed);
    assert_eq!(messages(&released), ids(&inputs));
    assert!(released.released.iter().all(|h| !h.restored_intent));
    assert_eq!((released.remaining, released.parked.len()), (0, 0));
    assert!(messages(&pass(&case, &cut, true).await).is_empty());
    case.restart().await;
    assert!(messages(&pass(&case, &cut, false).await).is_empty());
    case.finish_turn(&c, "turn-2").await;
    let text = case.start_turn_text(&c, "turn-3").await;
    let (a, b) = (
        text.find("Says first").unwrap(),
        text.find("Says second").unwrap(),
    );
    assert!(a < b, "{text}");
    assert!(!text.contains(UPDATE_NOTE), "{text}");
    let turn = run_of(&case, inputs[0]).await.unwrap();
    assert_eq!(run_of(&case, inputs[1]).await, Some(turn));
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM production_runs WHERE role='deep' AND message_id IN (?,?,?)",
    )
    .bind(resumed.to_string())
    .bind(inputs[0].to_string())
    .bind(inputs[1].to_string())
    .fetch_one(&case.store().pool)
    .await
    .unwrap();
    assert_eq!(runs, 2);
    case.finish().await;
}

#[tokio::test]
async fn without_a_resume_to_wait_for_the_holds_are_released_at_once() {
    let (case, c, run) = busy().await;
    let inputs = [
        owner_input(&case, &c, "first").await,
        owner_input(&case, &c, "second").await,
        owner_input(&case, &c, "third").await,
    ];
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let cut = boundary(&case, run).await;
    let released = pass(&case, &cut, false).await;
    assert_eq!(messages(&released), ids(&inputs));
    for input in inputs {
        assert!(!held(&case, input).await);
        assert_eq!(intent(&case, input).await.1, "queued");
    }
    // One turn takes all three, in arrival order, exactly once.
    let text = case.start_turn_text(&c, "turn-2").await;
    let (a, b, d) = (
        text.find("Says first").unwrap(),
        text.find("Says second").unwrap(),
        text.find("Says third").unwrap(),
    );
    assert!(a < b && b < d, "{text}");
    assert!(!text.contains(UPDATE_NOTE));
    case.finish().await;
}

#[tokio::test]
async fn held_inputs_answered_after_a_newer_message_carry_the_update_note() {
    let (case, c, run) = busy().await;
    let older = owner_input(&case, &c, "older").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let cut = boundary(&case, run).await;
    assert!(messages(&pass(&case, &cut, true).await).is_empty());
    // A newer owner message arrives after the cut and is answered first,
    // without the note (it was never held).
    let newer = case
        .message(&c, "newer", "Says newer", Some(InputAuthor::Owner), true)
        .await;
    let text = case.start_turn_text(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, newer);
    assert!(!text.contains(UPDATE_NOTE), "{text}");
    case.finish_turn(&c, "turn-2").await;
    // That turn ends the wait for the resume.
    assert_eq!(messages(&pass(&case, &cut, true).await), ids(&[older]));
    let text = case.start_turn_text(&c, "turn-3").await;
    assert!(text.contains(UPDATE_NOTE), "{text}");
    assert!(text.ends_with("Says older"), "{text}");
    case.finish().await;
}

#[tokio::test]
async fn a_timer_occurrence_is_released_with_its_intent_restored_and_its_own_note() {
    let (case, c, run) = busy().await;
    let timer = case.timer_input(&c, "daily-check").await;
    let (key, state) = intent(&case, timer).await;
    assert!(key.starts_with("timer-window:"));
    assert_eq!(state, "queued");
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let cut = boundary(&case, run).await;
    assert!(held(&case, timer).await);
    // The dispatcher refused the held occurrence and withdrew its intent.
    case.store()
        .withdraw_queued_execution_window_authenticated(
            case.browser(),
            &c,
            &key,
            QueuedWindowWithdrawal::InputUnavailable,
        )
        .await
        .unwrap();
    // A newer owner message is answered first.
    case.message(&c, "newer", "Says newer", Some(InputAuthor::Owner), true)
        .await;
    case.start_turn(&c, "turn-2").await;
    case.finish_turn(&c, "turn-2").await;
    let released = pass(&case, &cut, true).await;
    assert_eq!(messages(&released), ids(&[timer]));
    assert!(released.released[0].restored_intent);
    assert_eq!(intent(&case, timer).await, (key, "queued".into()));
    let text = case.start_turn_text(&c, "turn-3").await;
    assert_eq!(case.running_run(&c).await.1, timer);
    assert!(text.contains(UPDATE_NOTE_TIMER), "{text}");
    assert!(!text.contains(UPDATE_NOTE), "{text}");
    case.finish().await;
}

#[tokio::test]
async fn a_resume_that_comes_after_the_wait_still_runs_once_after_the_released_input() {
    let (case, c, run) = busy().await;
    let input = owner_input(&case, &c, "held").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let cut = boundary(&case, run).await;
    // The resume did not come within the wait: the input is released.
    assert_eq!(messages(&pass(&case, &cut, false).await), ids(&[input]));
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, input);
    case.finish_turn(&c, "turn-2").await;
    // The late resume is still the cut run's one continuation (the released
    // input was covered by the run's own Stop boundary), and runs once.
    let resumed = resume(&case, &c, run).await;
    case.start_turn(&c, "turn-3").await;
    assert_eq!(case.running_run(&c).await.1, resumed);
    let runs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM production_runs WHERE message_id IN (?,?) AND role='deep'",
    )
    .bind(input.to_string())
    .bind(resumed.to_string())
    .fetch_one(&case.store().pool)
    .await
    .unwrap();
    assert_eq!(runs, 2);
    case.finish().await;
}

#[path = "cut_release_rules_tests.rs"]
mod rules;

#[path = "cut_retry_tests.rs"]
mod retry;
