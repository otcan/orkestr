//! Editing an event timer retires stale input without inventing a clock event.
use super::*;

#[tokio::test]
async fn editing_queued_event_text_waits_for_a_new_real_trigger() {
    let f = setup().await;
    let mut policy = quiet();
    policy.trigger = Some(TriggerConfig {
        sources: vec![TriggerSource::Message],
        min_interval_s: 0,
    });
    let namespace = create(&f, TimerSchedule::Event, policy, "event-edit").await;
    let horizon = next_due(&f, namespace).await;
    let issuer = f.handle.authorize_timer_scheduler(namespace).await.unwrap();
    f.store
        .record_timer_trigger(
            &f.token,
            &f.owner,
            &f.conversation,
            TriggerSource::Message,
            "before-edit",
        )
        .await
        .unwrap();
    let old = f
        .handle
        .admit_authorized_trigger_turn(&issuer, namespace, true)
        .await
        .unwrap()
        .expect("original trigger input");
    let detail = f
        .store
        .dormant_timer_detail(&f.token, &f.owner, namespace)
        .await
        .unwrap();
    f.store
        .update_calendar_timer(
            &f.token,
            &f.owner,
            namespace,
            detail.receipt.revision,
            &TimerSchedule::Event,
            Some("Current synthetic event instruction."),
        )
        .await
        .unwrap();

    assert_eq!(next_due(&f, namespace).await, horizon);
    assert!(
        due_now(&f).await.is_empty(),
        "text editing must not create a clock wake"
    );
    assert!(f
        .handle
        .admit_authorized_timer_turn(&issuer, namespace, true)
        .await
        .is_err());
    let retired: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM timer_input_supersessions s JOIN dormant_timer_claims c ON c.claim_id=s.claim_id WHERE s.claim_id=? AND c.cancelled=1",
    ).bind(old.claim.claim_id.to_string()).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(retired, 1);
    let held: i64 =
        sqlx::query_scalar("SELECT count(*) FROM ordinary_input_holds WHERE event_id=?")
            .bind(old.input.event_id.to_string())
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(held, 1, "the stale trigger input cannot be admitted");
    assert_eq!(
        f.store
            .record_timer_trigger(
                &f.token,
                &f.owner,
                &f.conversation,
                TriggerSource::Message,
                "before-edit",
            )
            .await
            .unwrap(),
        0,
        "the old trigger is not replayed"
    );
    assert!(f
        .handle
        .admit_authorized_trigger_turn(&issuer, namespace, true)
        .await
        .unwrap()
        .is_none());

    assert_eq!(
        f.store
            .record_timer_trigger(
                &f.token,
                &f.owner,
                &f.conversation,
                TriggerSource::Message,
                "after-edit",
            )
            .await
            .unwrap(),
        1
    );
    let fresh = f
        .handle
        .admit_authorized_trigger_turn(&issuer, namespace, true)
        .await
        .unwrap()
        .expect("new real trigger input");
    assert_ne!(fresh.claim.claim_id, old.claim.claim_id);
    let text: String = sqlx::query_scalar("SELECT text FROM messages WHERE id=?")
        .bind(fresh.input.message_id.to_string())
        .fetch_one(&f.store.pool)
        .await
        .unwrap();
    assert!(text.starts_with("Current synthetic event instruction."));
    assert!(text.contains("[Trigger: new inbound message event]"));
    assert_eq!(next_due(&f, namespace).await, horizon);
    assert!(due_now(&f).await.is_empty());
    finish(f).await;
}
