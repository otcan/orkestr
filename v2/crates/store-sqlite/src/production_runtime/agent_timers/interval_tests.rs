//! The recurring floor (owner decision 2026-12-03): an agent timer may run
//! every 10 minutes, never more often.
use super::*;
use crate::history_import::timers::agent::runs_too_close;
use orkestr_v2_contracts::AGENT_TIMER_MIN_INTERVAL_MS;

#[test]
fn the_floor_is_ten_minutes_inclusive() {
    assert_eq!(AGENT_TIMER_MIN_INTERVAL_MS, 10 * 60_000);
    let t = 1_767_225_600_000;
    // 9:59 apart is refused, 10:00 apart is allowed.
    assert!(runs_too_close(&[t, t + 9 * 60_000 + 59_000]));
    assert!(!runs_too_close(&[t, t + 10 * 60_000]));
    assert!(runs_too_close(&[t, t + 599_999]));
    // Any one close pair refuses the whole preview.
    assert!(runs_too_close(&[t, t + 3_600_000, t + 4_199_999]));
    assert!(!runs_too_close(&[t, t + 600_000, t + 1_200_000]));
    assert!(!runs_too_close(&[]));
    assert!(!runs_too_close(&[t]));
}

#[tokio::test]
async fn calendar_rules_at_the_ten_minute_floor() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    asking_turn(&f, &c, "turn").await;
    // 9 minutes apart, inside the hour or across it (:51 -> :00).
    for (key, minutes) in [("nine", vec![0, 9]), ("wrap", vec![0, 51])] {
        assert_eq!(
            f.store
                .create_agent_timer(&g, &c, &daily(key, minutes, 0, 1439))
                .await,
            refused("agent_timer_too_frequent")
        );
    }
    // Exactly 10 minutes apart: every 10 minutes, and :50 -> :00 across the hour.
    for (key, minutes) in [("ten", vec![0, 10, 20, 30, 40, 50]), ("edge", vec![0, 50])] {
        assert!(
            f.store
                .create_agent_timer(&g, &c, &daily(key, minutes, 0, 1439))
                .await
                .unwrap()
                .changed
        );
    }
}
