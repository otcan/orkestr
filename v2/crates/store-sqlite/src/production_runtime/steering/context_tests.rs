use super::tests::{request, running};
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn context_steering_keeps_durable_offset_and_ack_across_legacy_frame_boundary() {
    let (f, authority) = running().await;
    let browser = format!("browser:{}", Uuid::new_v4().simple());
    f.store.save_session(&browser, &f.owner).await.unwrap();
    f.store
        .ledger_enroll(&browser, &f.owner, &f.conversation, true)
        .await
        .unwrap();
    f.store
        .issue_agent_timer_grant(&browser, &f.owner, &f.conversation)
        .await
        .unwrap();
    let mut input = request(&f, &authority, "context-frame").await;
    input.text = format!("{}{}", "\u{1}".repeat(8_500), "x".repeat(7_884));
    assert_eq!(input.text.len(), 16_384);
    assert!(input.is_valid());
    assert!(serde_json::to_string(&input.text).unwrap().len() < 65_536 - 1_024);
    let (_, reservation) = f
        .handle
        .steer_execution_authenticated(&f.token, &f.conversation, &input, Some(&authority))
        .await
        .unwrap();
    let SteeringConsumption::Deliver(mut delivery) = f
        .handle
        .consume_codex_steering(reservation.unwrap())
        .await
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(delivery.text(), input.text);
    assert_eq!(
        delivery.work_context().state,
        orkestr_v2_contracts::ledger::WorkContextState::Available
    );
    // Simulate a context-bearing frame; native envelope validation is tested separately.
    let frame_len = 70_000;
    let mut offset = 0;
    while offset < frame_len {
        let offered = (frame_len - offset).min(16_384);
        assert_eq!(
            f.handle
                .with_codex_steering_fence(&mut delivery, offset, offered, || Ok::<_, ()>(offered))
                .unwrap(),
            Ok(offered)
        );
        offset += offered;
    }
    f.handle
        .acknowledge_codex_steering(*delivery, frame_len, true)
        .await
        .unwrap();
    let written: i64 = sqlx::query_scalar("SELECT written_bytes FROM production_steering")
        .fetch_one(&f.store.pool)
        .await
        .unwrap();
    assert_eq!(written, frame_len as i64);
}
