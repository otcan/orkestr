use super::*;

async fn write_input(f: &Case, c: &ConversationId, key: &str, text: &str, author: InputAuthor) {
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
        .unwrap();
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
            "Could you do the daily check again?",
            InputAuthor::Owner,
        ),
        (
            "daily-member",
            "Do the daily check again.",
            InputAuthor::Member,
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
        "Do the daily check again.",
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
    let detail = f
        .store
        .dormant_timer_detail(&f.token, &f.owner, namespace)
        .await
        .unwrap();
    assert!(detail.durable_authority);
    finish(&f, &c, &turn, "Done.", "daily-restart").await;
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

    write_input(&f, &c, "after-stop", "Restart Watcher.", InputAuthor::Owner).await;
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
