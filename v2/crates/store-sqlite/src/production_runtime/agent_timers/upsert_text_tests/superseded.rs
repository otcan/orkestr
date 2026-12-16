//! Superseded timer input stays fenced across temporary platform cuts.
use super::*;

#[tokio::test]
async fn releasing_a_platform_hold_cannot_restore_superseded_timer_text() {
    let f = setup().await;
    let c = conversation(&f, "replace-platform-held").await;
    let g = grant(&f, &c).await;
    let (_, initial) = asking_turn(&f, &c, "initial").await;
    let recurring = AgentTimerCreate {
        label: "One scoped watcher".into(),
        text: "Old instruction.".into(),
        ..daily("initial-timer", vec![0], 0, 1439)
    };
    let watcher = f
        .store
        .upsert_agent_timer(&g, &c, &recurring)
        .await
        .unwrap()
        .timer
        .namespace;
    finish(&f, &c, &initial, "Set.", "initial").await;
    let busy = owner_turn(&f, &c, "before-cut").await;
    fire(&f, watcher, 1).await;
    // Reproduce a retained platform hold from before platform cancellation
    // stopped holding queued inputs. Current platform cuts preserve the queue.
    let cancel = f
        .handle
        .request_cancel(&f.owner, &busy.run.run_id, "isolated-runtime-shutdown")
        .await
        .unwrap();
    sqlx::query("UPDATE production_cancellations SET request_key='platform/' || request_key WHERE run_id=?")
        .bind(busy.run.run_id.to_string())
        .execute(&f.store.pool)
        .await
        .unwrap();
    let stopped = ProviderAdmission {
        run: cancel.new_fenced_admission,
        binding: busy.binding.clone(),
    };
    f.handle
        .append_provider_event(
            &f.owner,
            &stopped,
            &input(&stopped, 1, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    assert_eq!(held_inputs(&f, watcher).await, 1);
    let later = owner_turn(&f, &c, "after-cut").await;
    fire(&f, watcher, 2).await;
    let current_generation = generation(&f, watcher).await;
    let changed = AgentTimerCreate {
        request_key: "replace-text".into(),
        text: "Current instruction.".into(),
        ..recurring
    };
    f.store.upsert_agent_timer(&g, &c, &changed).await.unwrap();
    assert_eq!(generation(&f, watcher).await, current_generation);
    let retired: i64 = sqlx::query_scalar("SELECT count(*) FROM timer_input_supersessions s JOIN dormant_timer_claims c ON c.claim_id=s.claim_id WHERE c.namespace=?")
        .bind(watcher.to_string()).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(retired, 2);
    // Model the existing release of a temporary platform hold. Both claims
    // remain excluded through their independent supersession fence.
    sqlx::query("DELETE FROM production_held_inputs WHERE event_id IN (SELECT event_id FROM dormant_timer_inputs WHERE namespace=?)")
        .bind(watcher.to_string()).execute(&f.store.pool).await.unwrap();
    assert_eq!(held_inputs(&f, watcher).await, 2);
    let issuer = f.handle.authorize_timer_scheduler(watcher).await.unwrap();
    f.handle
        .admit_authorized_timer_turn(&issuer, watcher, false)
        .await
        .unwrap();
    finish(&f, &c, &later, "Edited.", "after-cut").await;
    let next = next_turn(&f, &c, "replacement").await;
    finish(&f, &c, &next, "Checked.", "replacement").await;
    let obsolete_runs: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs p JOIN dormant_timer_inputs i ON i.message_id=p.message_id JOIN timer_input_supersessions s ON s.claim_id=i.claim_id WHERE i.namespace=?")
        .bind(watcher.to_string()).fetch_one(&f.store.pool).await.unwrap();
    assert_eq!(obsolete_runs, 0);
    let texts = fired_texts(&f, watcher).await;
    assert_eq!(texts.len(), 3);
    assert!(texts[2].ends_with("\n\nCurrent instruction."));
}
