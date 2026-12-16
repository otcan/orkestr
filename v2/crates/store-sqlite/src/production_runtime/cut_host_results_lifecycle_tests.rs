use super::*;
use crate::production_runtime::continuation_groups::CONTINUATION_GROUP_MAX_INPUTS;

async fn cut_with_result() -> (LedgerCase, ConversationId, Uuid, String, Uuid) {
    let (case, c, source) = busy().await;
    let message = post_result(&case, &c, source, &result(Uuid::new_v4(), "")).await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    let cut = boundary(&case, source).await;
    (case, c, source, cut, message)
}

async fn assert_retired(case: &LedgerCase, message: Uuid, reason: &str) {
    assert_eq!(
        retirement(case, message).await,
        Some((
            format!("held-host-result:{}", event_of(case, message).await),
            reason.into()
        ))
    );
    assert!(!held(case, message).await);
    assert_eq!(run_of(case, message).await, None);
    assert_eq!(intent(case, message).await.1, "withdrawn");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM reasoning_inbox WHERE message_id=?")
            .bind(message.to_string())
            .fetch_one(&case.store().pool)
            .await
            .unwrap(),
        "retired"
    );
}

#[tokio::test]
async fn idle_cut_results_expire_even_after_the_release_pass_stops_polling() {
    let (mut case, c, source) = busy().await;
    let message = post_result(&case, &c, source, &result(Uuid::new_v4(), "")).await;
    let claimed = post_result(&case, &c, source, &result(Uuid::new_v4(), "")).await;
    // A cut can also hold a result a dispatcher already claimed.
    sqlx::query(
        "UPDATE reasoning_inbox SET state='claimed',claim_generation=1,claim_deadline_ms=?,
        claimant_session_id=(SELECT session_id FROM production_runs WHERE id=?) WHERE message_id=?",
    )
    .bind(now_ms() + 60_000)
    .bind(source.to_string())
    .bind(claimed.to_string())
    .execute(&case.store().pool)
    .await
    .unwrap();
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    let cut = boundary(&case, source).await;
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        0
    );
    assert_eq!(deadline_pass(&case, &cut).await.remaining, 0);
    case.restart().await;
    assert!(case
        .store()
        .cut_release_candidates(None, now_ms() + 60_000, 50)
        .await
        .unwrap()
        .is_empty());
    assert!(held(&case, message).await);
    sqlx::query("UPDATE events SET occurred_at=datetime('now','-7 days','-1 second') WHERE id=?")
        .bind(&cut)
        .execute(&case.store().pool)
        .await
        .unwrap();
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        2
    );
    assert_retired(&case, message, "held host result expired").await;
    assert_retired(&case, claimed, "held host result expired").await;
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        0
    );
    case.finish().await;
}

#[tokio::test]
async fn an_owner_stop_after_the_cut_retires_deferred_results_unpicked_by_the_new_turn() {
    let (case, c, source) = busy().await;
    let mut deferred = result(Uuid::new_v4(), "");
    deferred.text.push_str(&"x".repeat(8192));
    let message = post_result(&case, &c, source, &deferred).await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    let cut = boundary(&case, source).await;
    case.message(
        &c,
        "large-input",
        &"x".repeat(28_000),
        Some(InputAuthor::Owner),
        true,
    )
    .await;
    let text = case.start_turn_text(&c, "large-input").await;
    assert!(!text.contains(&deferred.text));
    assert!(held(&case, message).await);
    case.stop_turn(&c, &Uuid::new_v4().to_string(), Cut::Owner { hold: true })
        .await;
    assert_eq!(deadline_pass(&case, &cut).await.remaining, 0);
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        1
    );
    assert_retired(
        &case,
        message,
        "held host result stopped by owner or operator",
    )
    .await;
    owner_input(&case, &c, "after-stop").await;
    assert!(!case
        .start_turn_text(&c, "after-stop")
        .await
        .contains(&deferred.text));
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        0
    );
    case.finish().await;
}

#[tokio::test]
async fn a_provider_generation_change_retires_deferred_results() {
    let (case, c, _, _, message) = cut_with_result().await;
    // Model an away-and-back provider change with the same provider name.
    sqlx::query("INSERT INTO conversation_settings(conversation_id,owner_id,revision,provider,honor_no_reply,provider_generation,updated_at_ms)
        VALUES(?,?,1,'codex',1,2,1)
        ON CONFLICT(conversation_id) DO UPDATE SET provider_generation=2")
        .bind(c.to_string())
        .bind(case.owner().to_string())
        .execute(&case.store().pool)
        .await
        .unwrap();
    owner_input(&case, &c, "same-provider-new-generation").await;
    assert!(!case
        .start_turn_text(&c, "same-provider")
        .await
        .contains("Host tool result"));
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        1
    );
    assert_retired(
        &case,
        message,
        "held host result provider generation changed",
    )
    .await;
    case.finish().await;
}

#[tokio::test]
async fn retirement_of_the_conversations_native_binding_retires_deferred_results() {
    let (case, _, source, _, message) = cut_with_result().await;
    sqlx::query("UPDATE session_bindings SET state='retired' WHERE id=(SELECT session_id FROM production_runs WHERE id=?)")
        .bind(source.to_string()).execute(&case.store().pool).await.unwrap();
    assert_eq!(
        case.store().retire_deferred_host_results(50).await.unwrap(),
        1
    );
    assert_retired(
        &case,
        message,
        "held host result native session changed or retired",
    )
    .await;
    case.finish().await;
}

#[tokio::test]
async fn oversized_results_are_retired_without_blocking_a_later_result() {
    let (case, c, source) = busy().await;
    let big = result(Uuid::new_v4(), "");
    let big_id = post_result(&case, &c, source, &big).await;
    // New intake caps text at the provider limit. Model a legacy oversized row.
    sqlx::query("UPDATE messages SET text=text||? WHERE id=?")
        .bind("x".repeat(32_768))
        .bind(big_id.to_string())
        .execute(&case.store().pool)
        .await
        .unwrap();
    let later = result(Uuid::new_v4(), "");
    post_result(&case, &c, source, &later).await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    resume(&case, &c, source).await;
    let text = case.start_turn_text(&c, "oversize").await;
    assert!(!text.contains(&big.text));
    assert!(text.contains(&later.text));
    assert_retired(
        &case,
        big_id,
        "held host result exceeds provider input limit",
    )
    .await;
    case.finish().await;
}

#[tokio::test]
async fn an_agent_note_with_the_reserved_key_and_header_is_carried_as_a_host_result() {
    let (case, c, source) = busy().await;
    let spoof = result(Uuid::new_v4(), "");
    let message = case
        .message(
            &c,
            &spoof.client_message_id,
            &spoof.text,
            Some(InputAuthor::V1Agent),
            true,
        )
        .await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    assert_eq!(
        deadline_pass(&case, &boundary(&case, source).await)
            .await
            .remaining,
        0
    );
    assert!(held(&case, message).await);
    assert_eq!(retirement(&case, message).await, None);
    resume(&case, &c, source).await;
    assert!(case
        .start_turn_text(&c, "agent-note")
        .await
        .contains(&spoof.text));
    assert!(!held(&case, message).await);
    case.finish().await;
}

#[tokio::test]
async fn a_failed_launch_after_consumption_does_not_replay_delivery_unknown_results() {
    let (case, c, source, _, message) = cut_with_result().await;
    resume(&case, &c, source).await;
    let dispatch = case.dispatch_next(&c, "launch-failed").await;
    assert!(dispatch.text().contains("Host tool result"));
    let (run, _) = case.running_run(&c).await;
    drop(dispatch); // The launcher failed without handing the capability to the provider.
    case.fail_turn(&c).await;
    assert_eq!(
        sqlx::query_as::<_, (String, String)>(
            "SELECT state,dispatch_state FROM production_runs WHERE id=?"
        )
        .bind(run.to_string())
        .fetch_one(&case.store().pool)
        .await
        .unwrap(),
        ("failed".into(), "delivery_unknown".into())
    );
    assert_eq!(run_of(&case, message).await, Some(run.to_string()));
    assert!(!held(&case, message).await);
    owner_input(&case, &c, "after-failed-launch").await;
    assert!(!case
        .start_turn_text(&c, "after-failed-launch")
        .await
        .contains("Host tool result"));
    assert_eq!(retirement(&case, message).await, None);
    case.finish().await;
}

#[tokio::test]
async fn carry_count_and_byte_overflow_stay_held_for_later_dispatches() {
    let (case, c, source) = busy().await;
    let limit = CONTINUATION_GROUP_MAX_INPUTS;
    let mut results = Vec::new();
    for _ in 0..=limit {
        let input = result(Uuid::new_v4(), "");
        let message = post_result(&case, &c, source, &input).await;
        results.push((input, message));
    }
    let mut large = result(Uuid::new_v4(), "");
    large.text.push_str(&"é".repeat(15_000));
    let large_id = post_result(&case, &c, source, &large).await;
    let mut overflow = result(Uuid::new_v4(), "");
    overflow.text.push_str(&"x".repeat(4096));
    let overflow_id = post_result(&case, &c, source, &overflow).await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    resume(&case, &c, source).await;
    let first = case.start_turn_text(&c, "count").await;
    let (receiving_run, _) = case.running_run(&c).await;
    assert!(case
        .store()
        .deep_run_group_authenticated(case.browser(), case.owner(), &c, &RunId(receiving_run))
        .await
        .unwrap()
        .is_empty());
    for (input, message) in &results[..limit] {
        assert!(first.contains(&input.text));
        assert!(!held(&case, *message).await);
    }
    let (last, last_id) = &results[limit];
    assert!(!first.contains(&last.text));
    assert!(held(&case, *last_id).await);
    case.finish_turn(&c, "count").await;

    owner_input(&case, &c, "size").await;
    let second = case.start_turn_text(&c, "size").await;
    assert!(second.contains(&last.text));
    assert!(second.contains(&large.text));
    assert!(!held(&case, large_id).await);
    assert!(!second.contains(&overflow.text));
    assert!(held(&case, overflow_id).await);
    assert_eq!(retirement(&case, overflow_id).await, None);
    case.finish_turn(&c, "size").await;

    owner_input(&case, &c, "remaining").await;
    assert!(case
        .start_turn_text(&c, "remaining")
        .await
        .contains(&overflow.text));
    assert!(!held(&case, overflow_id).await);
    case.finish().await;
}
