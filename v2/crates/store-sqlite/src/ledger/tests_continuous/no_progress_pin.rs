use super::{
    outcomes::{finish, follow_up, owner_text, status, submit},
    *,
};

#[tokio::test]
async fn reported_checkpoints_hold_until_a_verified_deliverable() {
    let lab = Lab::new().await;
    let (goal, task) = setup(&lab, 5).await;

    let first = evidence(&lab, goal, task, "first-checkpoint").await;
    let first = submit(&lab, "first-result", first).await;
    let first_pass = status(&lab).await.latest.unwrap();
    assert_eq!(first_pass.no_progress_passes, 1);
    assert_eq!(first_pass.verified_outcome_change, Some(false));
    lab.agent("first-next", next(&first)).await.unwrap();
    follow_up(&lab, "first-to-second-pass").await;

    let second = evidence(&lab, goal, task, "second-checkpoint").await;
    let second_evidence_id = second.evidence_id;
    let second = submit(&lab, "second-result", second).await;
    let held = status(&lab).await;
    assert_eq!(held.hold.as_deref(), Some(CONTINUOUS_NO_PROGRESS));
    let second_pass = held.latest.unwrap();
    assert_eq!(second_pass.evidence_id, second_evidence_id);
    assert_ne!(second_pass.outcome_metric, first_pass.outcome_metric);
    assert_eq!(second_pass.no_progress_passes, 2);
    assert_eq!(second_pass.verified_outcome_change, Some(false));
    let decision = lab.agent("second-next", next(&second)).await.unwrap();
    assert_eq!(decision.note.as_deref(), Some(CONTINUOUS_NO_PROGRESS));
    assert!(decision.system_continuation.is_none());
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations WHERE state='scheduled'")
            .await,
        0
    );

    finish(&lab, "second-pass").await;
    owner_text(&lab, "Record the completed synthetic report.", true).await;
    lab.case.run_queued_turn(&lab.c, "verified-pass").await;
    let verified = verified_evidence(&lab, goal, task, "report").await;
    let verified = submit(&lab, "verified-result", verified).await;
    let resumed = status(&lab).await;
    assert!(resumed.hold.is_none());
    let verified_pass = resumed.latest.unwrap();
    assert_eq!(verified_pass.no_progress_passes, 0);
    assert_eq!(verified_pass.verified_outcome_change, Some(true));
    let decision = lab.agent("verified-next", next(&verified)).await.unwrap();
    assert!(decision.system_continuation.is_some());
    lab.finish().await;
}
