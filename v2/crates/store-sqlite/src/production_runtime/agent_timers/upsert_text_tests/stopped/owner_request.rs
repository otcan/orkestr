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
