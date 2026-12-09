//! ORK-902: the queue holds of the current system cut are released once after
//! the restart, in order. Every test cuts through the real guarded Stop route
//! in Hold mode, which creates the Stop boundary and its held inputs.
use super::cut_release::UPDATE_NOTE;
use super::ledger_fixture::{Cut, LedgerCase};
use crate::source_context::ReleasedContinuation;
use orkestr_v2_contracts::{
    ConversationId, EventId, ExecutionWindowRequest, InputAuthor, MessageId, MessageInput,
    OwnerInputRetirementRequest, QueuedWindowWithdrawal, RunId,
};
use uuid::Uuid;

const HOUR_MS: i64 = 60 * 60 * 1000;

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

/// An owner WhatsApp message (author owner, the adapter's machine session)
/// queued behind the busy turn, with the window intent Core queued for it.
async fn owner_input(case: &LedgerCase, c: &ConversationId, key: &str) -> Uuid {
    let message = case
        .message(
            c,
            key,
            &format!("Owner says {key}"),
            Some(InputAuthor::Owner),
            true,
        )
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

async fn release(case: &LedgerCase, started_ms: i64) -> usize {
    case.store()
        .release_current_cut_holds(started_ms, 50)
        .await
        .unwrap()
        .len()
}

#[tokio::test]
async fn a_release_cut_is_released_once_after_the_restart_in_order() {
    let (mut case, c, run) = busy().await;
    let inputs = [
        owner_input(&case, &c, "first").await,
        owner_input(&case, &c, "second").await,
        owner_input(&case, &c, "third").await,
    ];
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    for input in inputs {
        assert!(held(&case, input).await);
    }
    // The cut is this process's own (made after it started): never released.
    assert_eq!(release(&case, now_ms() - HOUR_MS).await, 0);
    case.restart().await;
    let started = now_ms();
    let released = case
        .store()
        .release_current_cut_holds(started, 50)
        .await
        .unwrap();
    assert_eq!(
        released
            .iter()
            .map(|h| h.message_id.clone())
            .collect::<Vec<_>>(),
        inputs.iter().map(Uuid::to_string).collect::<Vec<_>>()
    );
    assert!(released.iter().all(|h| !h.restored_intent));
    for input in inputs {
        assert!(!held(&case, input).await);
        assert_eq!(intent(&case, input).await.1, "queued");
    }
    case.restart().await;
    assert_eq!(release(&case, started).await, 0);
    // One turn takes all three, in arrival order, exactly once.
    let text = case.start_turn_text(&c, "turn-2").await;
    // Listed together, numbered in arrival order (a quick burst reads as one
    // split message).
    assert!(
        text.contains("3 owner messages") || text.contains("as 3 WhatsApp messages"),
        "{text}"
    );
    let (a, b, d) = (
        text.find("Owner says first").unwrap(),
        text.find("Owner says second").unwrap(),
        text.find("Owner says third").unwrap(),
    );
    assert!(a < b && b < d);
    assert!(!text.contains(UPDATE_NOTE));
    let turn = run_of(&case, inputs[0]).await.unwrap();
    for input in inputs {
        assert_eq!(run_of(&case, input).await, Some(turn.clone()));
    }
    case.finish().await;
}

#[tokio::test]
async fn inputs_held_behind_a_newer_answered_message_arrive_with_the_update_note() {
    let (case, c, run) = busy().await;
    let older = owner_input(&case, &c, "older").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    // A newer owner message arrives after the cut and is answered first.
    let newer = case
        .message(
            &c,
            "newer",
            "Owner says newer",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, newer);
    case.finish_turn(&c, "turn-2").await;
    assert_eq!(release(&case, now_ms()).await, 1);
    let text = case.start_turn_text(&c, "turn-3").await;
    assert!(text.contains(UPDATE_NOTE), "{text}");
    assert!(text.ends_with("Owner says older"), "{text}");
    assert!(run_of(&case, older).await.is_some());
    case.finish().await;
}

#[tokio::test]
async fn an_owner_stop_keeps_its_hold() {
    let (case, c, _) = busy().await;
    let input = owner_input(&case, &c, "kept").await;
    let owner_key = Uuid::new_v4().to_string();
    case.stop_turn(&c, &owner_key, Cut::Owner { hold: true })
        .await;
    assert!(held(&case, input).await);
    assert_eq!(release(&case, now_ms()).await, 0);
    assert!(held(&case, input).await);
    case.finish().await;
}

#[tokio::test]
async fn an_owner_stop_after_the_system_stop_keeps_the_hold() {
    let (case, c, run) = busy().await;
    let input = owner_input(&case, &c, "kept").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    let later = case
        .message(
            &c,
            "later",
            "Owner says later",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, later);
    let owner_key = Uuid::new_v4().to_string();
    case.stop_turn(&c, &owner_key, Cut::Owner { hold: true })
        .await;
    assert_eq!(release(&case, now_ms()).await, 0);
    assert!(held(&case, input).await);
    case.finish().await;
}

#[tokio::test]
async fn a_timer_occurrence_is_released_and_its_withdrawn_intent_restored() {
    let (case, c, run) = busy().await;
    let timer = case.timer_input(&c, "daily-check").await;
    let (key, state) = intent(&case, timer).await;
    assert!(key.starts_with("timer-window:"));
    assert_eq!(state, "queued");
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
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
    let released = case
        .store()
        .release_current_cut_holds(now_ms(), 50)
        .await
        .unwrap();
    assert_eq!(released.len(), 1);
    assert!(released[0].restored_intent);
    assert_eq!(intent(&case, timer).await, (key, "queued".into()));
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, timer);
    case.finish().await;
}

#[tokio::test]
async fn a_held_input_without_a_restorable_intent_or_retired_stays_held() {
    let (case, c, run) = busy().await;
    let withdrawn = owner_input(&case, &c, "withdrawn").await;
    let retired = owner_input(&case, &c, "retired").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    for (input, key) in [(withdrawn, "window:withdrawn"), (retired, "window:retired")] {
        case.store()
            .withdraw_queued_execution_window_authenticated(
                case.browser(),
                &c,
                key,
                QueuedWindowWithdrawal::InputUnavailable,
            )
            .await
            .unwrap();
        assert!(held(&case, input).await);
    }
    case.store()
        .retire_owner_input_for_browser(
            case.browser(),
            &c,
            &MessageId(retired),
            &OwnerInputRetirementRequest {
                request_key: "hand-retire-1".into(),
                reason: "Retired by hand".into(),
            },
        )
        .await
        .unwrap();
    // The adapter's withdrawn intent is not Core's to restore, and the
    // retired input never runs: both keep their visible hold.
    assert_eq!(release(&case, now_ms()).await, 0);
    assert!(held(&case, withdrawn).await && held(&case, retired).await);
    case.finish().await;
}

#[tokio::test]
async fn holds_of_an_older_cut_are_never_released() {
    let (case, c, run) = busy().await;
    let older = owner_input(&case, &c, "older").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    // Too long before this process started.
    assert_eq!(release(&case, now_ms() + 3 * HOUR_MS).await, 0);
    // A later system cut is the current one: only its own holds are released.
    let later = case
        .message(
            &c,
            "later",
            "Owner says later",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, later);
    let newest = owner_input(&case, &c, "newest").await;
    let (second, _) = case.running_run(&c).await;
    case.stop_turn(&c, &release_key(second), Cut::Guarded).await;
    assert!(held(&case, older).await && held(&case, newest).await);
    let released = case
        .store()
        .release_current_cut_holds(now_ms(), 50)
        .await
        .unwrap();
    assert_eq!(
        released
            .iter()
            .map(|h| h.message_id.clone())
            .collect::<Vec<_>>(),
        vec![newest.to_string()]
    );
    assert!(held(&case, older).await);
    case.finish().await;
}

#[tokio::test]
async fn the_release_resume_and_released_inputs_each_run_once() {
    let (case, c, run) = busy().await;
    let input = owner_input(&case, &c, "held").await;
    case.stop_turn(&c, &release_key(run), Cut::Guarded).await;
    // The train's resume of the cut turn (ORK-792), admitted after the cut.
    let grant = ReleasedContinuation {
        source_run_id: RunId(run),
        provider_generation: 0,
    };
    let resumed = case
        .store()
        .admit_authenticated_attributed(
            case.token(),
            case.owner(),
            &c,
            &MessageInput {
                client_message_id: "release-resume-1".into(),
                text: "Continue the turn the release interrupted.".into(),
            },
            None,
            Some(0),
            Some(&RunId(run)),
            Some(InputAuthor::V1Agent),
            Some(&grant),
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0;
    assert!(!held(&case, resumed).await);
    assert_eq!(release(&case, now_ms()).await, 1);
    // The released input was queued first and runs first; the resume still
    // runs after it, once.
    case.start_turn(&c, "turn-2").await;
    assert_eq!(case.running_run(&c).await.1, input);
    case.finish_turn(&c, "turn-2").await;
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
