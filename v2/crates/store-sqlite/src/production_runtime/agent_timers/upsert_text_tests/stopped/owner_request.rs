use super::*;
use orkestr_v2_contracts::{
    MessageId, MessageRevisionKind, MessageRevisionRequest, MessageRevisionSource,
};

pub(super) async fn write_input(
    f: &Case,
    c: &ConversationId,
    key: &str,
    text: &str,
    author: InputAuthor,
) -> MessageId {
    f.store
        .admit_attributed(
            &f.owner,
            c,
            &MessageInput {
                client_message_id: key.into(),
                text: text.into(),
            },
            None,
            None,
            None,
            Some(author),
        )
        .await
        .unwrap()
        .receipt
        .message_id
}

#[tokio::test]
async fn routed_fenced_and_revised_owner_inputs_cannot_lift_terminal_stop() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let due = next_due(&f, watcher).await;
    terminal_stop(&f, watcher).await;
    let replace = upsert("replace-watcher", "Watcher", due, "Check.");
    for (key, source_sql) in [
        (
            "adapter",
            "INSERT INTO message_request_sources(message_id,owner_id,session_kind,credential_hash,owner_input_source)
             SELECT message_id,owner_id,'service_browser','synthetic','whatsapp_adapter' FROM production_runs WHERE id=?",
        ),
        (
            "fenced",
            "INSERT INTO source_admission_fences(message_id,expected_provider_generation,source_run_id,source_native_session_id,source_provider,source_binding_generation)
             SELECT message_id,0,id,'synthetic','codex',1 FROM production_runs WHERE id=?",
        ),
    ] {
        write_input(&f, &c, key, "Please restart Watcher.", InputAuthor::Owner).await;
        let turn = next_turn(&f, &c, key).await;
        sqlx::query(source_sql)
            .bind(turn.run.run_id.to_string())
            .execute(&f.store.pool)
            .await
            .unwrap();
        assert_eq!(
            f.store.upsert_agent_timer(&g, &c, &replace).await,
            refused("agent_timer_owner_stopped"),
            "{key}"
        );
        finish(&f, &c, &turn, "Done.", key).await;
    }

    let key = Uuid::new_v4().to_string();
    let message = write_input(&f, &c, &key, "Please restart Watcher.", InputAuthor::Owner).await;
    let turn = next_turn(&f, &c, "revised").await;
    let browser = format!("browser:{}", Uuid::new_v4().simple());
    f.store.save_session(&browser, &f.owner).await.unwrap();
    f.store
        .revise_owner_message(
            &browser,
            &f.owner,
            &c,
            &message,
            &MessageRevisionRequest {
                request_key: "withdraw".into(),
                kind: MessageRevisionKind::Delete,
                text: None,
                source: MessageRevisionSource::Web,
                expected_revision: Some(0),
                part: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &replace).await,
        refused("agent_timer_owner_stopped")
    );
    finish(&f, &c, &turn, "Done.", "revised").await;
}

#[tokio::test]
async fn new_owner_instruction_renews_a_timer_held_by_stop() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let (_, initial) = asking_turn(&f, &c, "daily-start").await;
    let due = now_ms() + DAY;
    let request = upsert("set-daily", "Daily check", due, "Check the daily report.");
    let original = f.store.create_agent_timer(&g, &c, &request).await.unwrap();
    let namespace = original.timer.namespace;
    let old_generation = generation(&f, namespace).await;
    finish(&f, &c, &initial, "Set.", "daily-start").await;
    fire(&f, namespace, 1).await;
    let firing = next_turn(&f, &c, "daily-firing").await;
    stop(&f, &c, firing).await;

    let replacement = upsert("retry-daily", "Daily check", due, "Check the daily report.");
    for (key, text, author) in [
        (
            "other-timer",
            "Restart the weekly check.",
            InputAuthor::Owner,
        ),
        (
            "daily-query",
            "What is the status of the daily check?",
            InputAuthor::Owner,
        ),
        (
            "daily-member",
            "Do the daily check again.",
            InputAuthor::Member,
        ),
        (
            "daily-agent",
            "Could you restart the daily check?",
            InputAuthor::V1Agent,
        ),
        (
            "daily-relay",
            "Could you restart the daily check?",
            InputAuthor::V1Owner,
        ),
        (
            "ledger:daily-restart",
            "Could you restart the daily check?",
            InputAuthor::Owner,
        ),
    ] {
        write_input(&f, &c, key, text, author).await;
        let turn = next_turn(&f, &c, key).await;
        assert_eq!(
            f.store.upsert_agent_timer(&g, &c, &replacement).await,
            refused("agent_timer_owner_stopped"),
        );
        finish(&f, &c, &turn, "Done.", key).await;
    }

    write_input(
        &f,
        &c,
        "daily-restart",
        "Could you please\nrestart the daily check again?",
        InputAuthor::Owner,
    )
    .await;
    let turn = next_turn(&f, &c, "daily-restart").await;
    let resumed = f
        .store
        .upsert_agent_timer(&g, &c, &replacement)
        .await
        .unwrap();
    assert!(resumed.changed);
    assert_eq!(resumed.timer.namespace, namespace);
    assert_eq!(resumed.timer.next_due_ms, Some(due));
    let old_claims: Vec<i64> = sqlx::query_scalar(
        "SELECT cancelled FROM dormant_timer_claims WHERE namespace=? AND generation=?",
    )
    .bind(namespace.to_string())
    .bind(old_generation)
    .fetch_all(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(old_claims, [1]);
    assert!(generation(&f, namespace).await > old_generation);
    let detail = f
        .store
        .dormant_timer_detail(&f.token, &f.owner, namespace)
        .await
        .unwrap();
    assert!(detail.durable_authority);
    finish(&f, &c, &turn, "Done.", "daily-restart").await;
}

#[tokio::test]
async fn a_legacy_terminal_stop_still_requires_a_fresh_owner_request() {
    for stop_event in [false, true] {
        let f = setup().await;
        let c = f.conversation.clone();
        let g = grant(&f, &c).await;
        let watcher = armed_watcher(&f, &c, &g).await;
        let due = next_due(&f, watcher).await;
        if stop_event {
            fire(&f, watcher, 1).await;
            let firing = next_turn(&f, &c, "firing-before-terminal-stop").await;
            stop(&f, &c, firing).await;
        }
        terminal_stop(&f, watcher).await;
        let legacy =
            sqlx::query("DELETE FROM ledger_command_receipts WHERE scope=? AND kind='timer.stop'")
                .bind(format!("timer-control:{watcher}"))
                .execute(&f.store.pool)
                .await
                .unwrap();
        assert_eq!(legacy.rows_affected(), 1);

        let replacement = upsert("legacy-replacement", "Watcher", due, "Check.");
        let unrelated = owner_turn(&f, &c, "unrelated-after-legacy-stop").await;
        assert_eq!(
            f.store.upsert_agent_timer(&g, &c, &replacement).await,
            refused("agent_timer_owner_stopped")
        );
        finish(&f, &c, &unrelated, "Done.", "unrelated-after-legacy-stop").await;
        write_input(
            &f,
            &c,
            "legacy-restart",
            "Restart Watcher.",
            InputAuthor::Owner,
        )
        .await;
        let restart = next_turn(&f, &c, "legacy-restart").await;
        let replaced = f
            .store
            .upsert_agent_timer(&g, &c, &replacement)
            .await
            .unwrap();
        assert!(replaced.changed);
        assert_ne!(replaced.timer.namespace, watcher);
        finish(&f, &c, &restart, "Done.", "legacy-restart").await;
    }
}

#[tokio::test]
async fn owner_can_request_a_replacement_for_a_terminal_stopped_timer() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let original = armed_watcher(&f, &c, &g).await;
    let due = next_due(&f, original).await;
    let replacement = upsert("restart-watcher", "Watcher", due, "Check.");

    write_input(
        &f,
        &c,
        "before-stop",
        "Restart Watcher.",
        InputAuthor::Owner,
    )
    .await;
    terminal_stop(&f, original).await;
    let stale = next_turn(&f, &c, "before-stop").await;
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    finish(&f, &c, &stale, "Done.", "before-stop").await;

    let web_key = Uuid::new_v4().to_string();
    write_input(
        &f,
        &c,
        &web_key,
        &format!("Would you restart timer {original}?"),
        InputAuthor::Owner,
    )
    .await;
    let restart = next_turn(&f, &c, "after-stop").await;
    let restarted = f
        .store
        .upsert_agent_timer(&g, &c, &replacement)
        .await
        .unwrap();
    assert!(restarted.changed);
    assert_ne!(restarted.timer.namespace, original);
    assert_eq!(restarted.timer.state, "enabled");
    assert_eq!(
        f.store
            .dormant_timer_receipt(&f.token, &f.owner, original)
            .await
            .unwrap()
            .state,
        TimerState::Stopped
    );
    finish(&f, &c, &restart, "Done.", "after-stop").await;

    let later = owner_turn(&f, &c, "after-restart").await;
    let edit = upsert("watcher-schedule", "Watcher", due + 60_000, "Check.");
    let edited = f.store.upsert_agent_timer(&g, &c, &edit).await.unwrap();
    assert_eq!(edited.timer.namespace, restarted.timer.namespace);
    assert!(edited.changed);
    finish(&f, &c, &later, "Done.", "after-restart").await;
}
