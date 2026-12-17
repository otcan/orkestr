use super::{
    outcomes::{finish, follow_up, set_limits, status, submit},
    *,
};

#[tokio::test]
async fn continuous_respects_owner_hourly_and_daily_caps_across_ordinary_and_goal_wakes() {
    for (limits, expected) in [
        (
            LedgerSystemLimits {
                per_hour: 1,
                per_day: 4,
                max_hops: 3,
            },
            "hourly_limit",
        ),
        (
            LedgerSystemLimits {
                per_hour: 4,
                per_day: 1,
                max_hops: 3,
            },
            "daily_limit",
        ),
    ] {
        let lab = Lab::new().await;
        let (goal, task) = setup(&lab, 24).await;
        set_limits(&lab, limits).await;
        let other = lab.task("ordinary").await;
        lab.agent("ordinary-wait", wait(other, now_ms() + 60_000))
            .await
            .unwrap();
        sqlx::query("UPDATE ledger_system_continuations SET due_ms=1")
            .execute(&lab.store().pool)
            .await
            .unwrap();
        follow_up(&lab, "ordinary-wake").await;
        let result = submit(&lab, "result", evidence(&lab, goal, task, "fresh").await).await;
        lab.agent("next", next(&result)).await.unwrap();
        finish(&lab, "await-goal-wake").await;
        let sup = lab
            .store()
            .authorize_timer_supervisor(lab.case.token())
            .await
            .unwrap();
        let tick = sup.advance_ledger_system(true, &[]).await.unwrap();
        assert_eq!((tick.admitted, tick.deferred), (0, 1));
        assert_eq!(status(&lab).await.hold.as_deref(), Some(expected));
        assert!(lab.detail(task).await.requests.is_empty());
        sqlx::query("UPDATE ledger_system_continuations SET admitted_ms=1 WHERE state='admitted'")
            .execute(&lab.store().pool)
            .await
            .unwrap();
        sqlx::query("UPDATE ledger_system_continuations SET retry_ms=NULL WHERE state='scheduled'")
            .execute(&lab.store().pool)
            .await
            .unwrap();
        assert_eq!(
            sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
            1
        );
        sup.retire_timer_supervisor().await.unwrap();
        lab.finish().await;
    }
}

#[tokio::test]
async fn continuous_hop_limit_stops_visibly_without_opening_a_settings_or_direction_card() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 24).await;
    set_limits(
        &lab,
        LedgerSystemLimits {
            max_hops: 1,
            ..LedgerSystemLimits::DEFAULT
        },
    )
    .await;
    for key in ["first", "second"] {
        let result = submit(&lab, key, verified_evidence(&lab, goal, task, key).await).await;
        lab.agent(&format!("{key}-next"), next(&result))
            .await
            .unwrap();
        if key == "first" {
            follow_up(&lab, key).await;
        } else {
            finish(&lab, key).await;
        }
    }
    let sup = lab
        .store()
        .authorize_timer_supervisor(lab.case.token())
        .await
        .unwrap();
    let tick = sup.advance_ledger_system(true, &[]).await.unwrap();
    assert_eq!((tick.admitted, tick.closed), (0, 1));
    let goal_status = status(&lab).await;
    assert_eq!(
        goal_status.hold.as_deref(),
        Some("continuous_conversation_hop_limit")
    );
    assert!(goal_status
        .status_line
        .unwrap()
        .contains("consecutive-run limit"));
    assert!(lab.detail(task).await.requests.is_empty());
    assert_eq!(
        sup.advance_ledger_system(true, &[]).await.unwrap().admitted,
        0
    );
    sup.retire_timer_supervisor().await.unwrap();
    lab.finish().await;
}
