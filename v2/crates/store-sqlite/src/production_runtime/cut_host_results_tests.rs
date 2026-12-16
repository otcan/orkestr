use super::*;

fn result(operation: Uuid, suffix: &str) -> MessageInput {
    MessageInput {
        client_message_id: format!("automatic-host-result-{operation}{suffix}"),
        text: format!("Host tool result for operation {operation}. Internal result artifact: /example/results/{operation}.json\nRead the artifact and continue the existing task. The operation has already been attempted; do not run it again."),
    }
}

async fn post_result(
    case: &LedgerCase,
    c: &ConversationId,
    source: Uuid,
    input: &MessageInput,
) -> Uuid {
    case.store()
        .admit_authenticated_attributed(
            case.token(),
            case.owner(),
            c,
            input,
            None,
            Some(0),
            Some(&RunId(source)),
            Some(InputAuthor::V1Agent),
            None,
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

async fn deadline_pass(case: &LedgerCase, cut: &str) -> CutReleasePass {
    case.store()
        .release_cut_holds(cut, rule(false, true), &HashSet::new(), 50)
        .await
        .unwrap()
}

async fn retirement(case: &LedgerCase, message: Uuid) -> Option<(String, String)> {
    sqlx::query_as("SELECT request_key,reason FROM owner_input_retirements WHERE message_id=?")
        .bind(message.to_string())
        .fetch_optional(&case.store().pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_release_cut_carries_host_results_in_order_once_per_operation() {
    let (mut case, c, source) = busy().await;
    let first = result(Uuid::new_v4(), "");
    let first_id = post_result(&case, &c, source, &first).await;
    let duplicate = MessageInput {
        client_message_id: format!("{}-retry", first.client_message_id),
        ..first.clone()
    };
    let duplicate_id = post_result(&case, &c, source, &duplicate).await;
    let second = result(Uuid::new_v4(), "");
    let second_id = post_result(&case, &c, source, &second).await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    let cut = boundary(&case, source).await;
    assert!(case
        .store()
        .cut_release_candidates(None, now_ms() + 60_000, 50)
        .await
        .unwrap()
        .is_empty());

    // The dispatcher may already have withdrawn a fenced result's intent.
    // The withdrawn result still belongs to the interrupted chat.
    let (key, _) = intent(&case, first_id).await;
    case.store()
        .withdraw_queued_execution_window_authenticated(
            case.browser(),
            &c,
            &key,
            QueuedWindowWithdrawal::InputUnavailable,
        )
        .await
        .unwrap();
    for _ in 0..2 {
        let pass = deadline_pass(&case, &cut).await;
        assert!(pass.skipped.is_empty());
        assert_eq!(pass.remaining, 0);
        for id in [first_id, duplicate_id, second_id] {
            assert!(held(&case, id).await);
            assert_eq!(retirement(&case, id).await, None);
            assert_eq!(run_of(&case, id).await, None);
        }
    }

    case.restart().await;
    let resume_id = resume(&case, &c, source).await;
    let text = case.start_turn_text(&c, "resumed").await;
    assert_eq!(text.matches(&first.text).count(), 1);
    assert_eq!(text.matches(&second.text).count(), 1);
    assert!(
        text.find("Continue the turn the release interrupted.")
            .unwrap()
            < text.find(&first.text).unwrap()
    );
    assert!(text.find(&first.text).unwrap() < text.find(&second.text).unwrap());
    let (run, message) = case.running_run(&c).await;
    assert_eq!(message, resume_id);
    assert!(case
        .store()
        .deep_run_group_authenticated(case.browser(), case.owner(), &c, &RunId(run))
        .await
        .unwrap()
        .is_empty());
    for id in [first_id, duplicate_id, second_id] {
        assert!(!held(&case, id).await);
        assert_eq!(retirement(&case, id).await, None);
        assert_eq!(run_of(&case, id).await, Some(run.to_string()));
        assert_eq!(intent(&case, id).await.1, "withdrawn");
    }
    // An intake retry after the cut still returns the original operation's
    // message. Neither that retry nor another pass feeds the next dispatch.
    assert_eq!(post_result(&case, &c, source, &first).await, first_id);
    case.finish_turn(&c, "resumed").await;
    case.restart().await;
    // The completed receiving run is a valid source for another result.
    // This alias must be settled even though it never had a Stop hold.
    let late = MessageInput {
        client_message_id: format!("{}-late-alias", first.client_message_id),
        ..first.clone()
    };
    let late_id = post_result(&case, &c, run, &late).await;
    assert_ne!(late_id, first_id);
    assert_eq!(
        retirement(&case, late_id).await.unwrap().1,
        "host result operation already dispatched"
    );
    assert_eq!(run_of(&case, late_id).await, None);
    assert!(!held(&case, late_id).await);
    assert_eq!(
        deadline_pass(&case, &cut).await,
        CutReleasePass {
            resumed: true,
            ..CutReleasePass::default()
        }
    );
    owner_input(&case, &c, "after-resume").await;
    let text = case.start_turn_text(&c, "after-resume").await;
    assert!(!text.contains("Host tool result for operation"), "{text}");
    case.finish().await;
}

#[tokio::test]
async fn an_owner_stop_keeps_a_held_host_result_out_of_future_turns() {
    let (case, c, source) = busy().await;
    let input = result(Uuid::new_v4(), "");
    let id = post_result(&case, &c, source, &input).await;
    case.stop_turn(&c, &Uuid::new_v4().to_string(), Cut::Owner { hold: true })
        .await;
    owner_input(&case, &c, "after-owner-stop").await;
    let text = case.start_turn_text(&c, "after-owner-stop").await;
    assert!(!text.contains(&input.text), "{text}");
    assert!(held(&case, id).await);
    assert_eq!(run_of(&case, id).await, None);
    case.finish().await;
}

#[tokio::test]
async fn the_deadline_still_passes_over_owner_messages_agent_notes_and_timers() {
    let (case, c, source) = busy().await;
    // Even an owner message with the host-result key and header retains its
    // ordinary cut semantics. An agent's peer note keeps those semantics too.
    let lookalike = result(Uuid::new_v4(), "");
    let owner = case
        .message(
            &c,
            &lookalike.client_message_id,
            &lookalike.text,
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    let participant_lookalike = result(Uuid::new_v4(), "");
    let participant = case
        .message(
            &c,
            &participant_lookalike.client_message_id,
            &participant_lookalike.text,
            Some(InputAuthor::Member),
            true,
        )
        .await;
    let note = case
        .message(
            &c,
            "sample-peer-note",
            "[Peer note pn-example]\n\nStatus update",
            Some(InputAuthor::V1Agent),
            true,
        )
        .await;
    let timer = case.timer_input(&c, "sample").await;
    case.stop_turn(&c, &release_key(source), Cut::Guarded).await;
    let cut = boundary(&case, source).await;
    // Model an adapter join without its own intent, and a timer whose intent
    // could not be restored. The previous cut pass retires all three.
    let (timer_key, _) = intent(&case, timer).await;
    case.store()
        .withdraw_queued_execution_window_authenticated(
            case.browser(),
            &c,
            &timer_key,
            QueuedWindowWithdrawal::InputUnavailable,
        )
        .await
        .unwrap();
    sqlx::query("UPDATE execution_window_queue SET semantic_digest='changed' WHERE message_id=?")
        .bind(timer.to_string())
        .execute(&case.store().pool)
        .await
        .unwrap();
    let pass = deadline_pass(&case, &cut).await;
    assert_eq!(
        pass.skipped
            .iter()
            .map(|h| h.message_id.clone())
            .collect::<Vec<_>>(),
        ids(&[owner, participant, note, timer])
    );
    for id in [owner, participant, note, timer] {
        assert!(held(&case, id).await);
        assert_eq!(
            retirement(&case, id).await,
            Some((
                format!("cut-pass:{cut}:{id}"),
                "held by a release cut and passed over; not replayed".into(),
            ))
        );
    }
    resume(&case, &c, source).await;
    let text = case.start_turn_text(&c, "resumed").await;
    assert!(!text.contains("Host tool result for operation"), "{text}");
    assert!(!text.contains("Status update"), "{text}");
    case.finish().await;
}

#[path = "cut_host_results_lifecycle_tests.rs"]
mod lifecycle;
