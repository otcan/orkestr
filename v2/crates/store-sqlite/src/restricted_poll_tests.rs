use super::*;
use crate::conversation_resources::tests_settings::Case;
use std::time::Duration;

#[tokio::test]
async fn approval_poll_uses_the_pending_index() {
    let case = Case::new().await;
    let plan = sqlx::query(&format!("EXPLAIN QUERY PLAN {PENDING_APPROVALS_AFTER}"))
        .bind(i64::MIN)
        .bind("")
        .bind(now_ms())
        .bind(20)
        .fetch_all(&case.store.pool)
        .await
        .unwrap();
    let details: Vec<String> = plan.iter().map(|row| row.get("detail")).collect();
    assert!(
        details
            .iter()
            .any(|detail| detail.contains("USING INDEX restricted_approvals_pending_scan")),
        "{details:?}"
    );
    assert!(
        !details.iter().any(|detail| detail.contains("TEMP B-TREE")),
        "{details:?}"
    );
    case.finish().await;
}

async fn live_approval(case: &Case) -> String {
    let session = case
        .store
        .update_restricted_thread(
            &case.token,
            &case.owner,
            &case.conversation,
            &RestrictedThreadUpdate {
                expected_revision: 0,
                enabled: true,
                policy: serde_json::from_value(
                    serde_json::json!({"workspace": "/srv/ws", "endpoint": "stub"}),
                )
                .unwrap(),
            },
        )
        .await
        .unwrap()
        .session_id
        .unwrap();
    let audit = case
        .store
        .restricted_audit_begin(
            &case.conversation,
            &session,
            "send_message",
            "{}",
            RestrictedDecision::Ask,
            RestrictedDecider::Policy,
            None,
        )
        .await
        .unwrap();
    case.store
        .restricted_approval_create(
            &case.conversation,
            &session,
            audit,
            "send_message",
            "Synthetic action",
            None,
            600_000,
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn approval_expiring_at_poll_time_is_filtered_out_without_waiting_for_a_writer() {
    let case = Case::new().await;
    let expired = live_approval(&case).await;
    let now = now_ms();
    sqlx::query("UPDATE restricted_approvals SET expires_at_ms=? WHERE id=?")
        .bind(now)
        .bind(&expired)
        .execute(&case.store.pool)
        .await
        .unwrap();

    let writer = case.store.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let pending = tokio::time::timeout(
        Duration::from_secs(2),
        case.store.pending_approvals_after_at(None, 20, now),
    )
    .await
    .expect("the poll must finish while the writer holds its lock")
    .unwrap();
    assert!(pending.is_empty());
    writer.rollback().await.unwrap();
    assert!(!case
        .store
        .restricted_approval_pending(&expired)
        .await
        .unwrap());
    assert!(case
        .store
        .owner_pending_approvals(&case.owner, 20)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        case.count("SELECT count(*) FROM restricted_approvals WHERE state='pending'")
            .await,
        1
    );
    assert_eq!(
        case.store
            .restricted_approval_status(&expired)
            .await
            .unwrap()
            .state,
        RestrictedApprovalState::Expired
    );
    case.finish().await;
}

#[tokio::test]
async fn approval_poll_and_needs_you_return_a_live_approval() {
    let case = Case::new().await;
    let live = live_approval(&case).await;
    let pending = case.store.pending_approvals_after(None, 20).await.unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, live);
    assert!(case.store.restricted_approval_pending(&live).await.unwrap());
    assert_eq!(
        case.store
            .owner_pending_approvals(&case.owner, 20)
            .await
            .unwrap(),
        pending
    );
    case.finish().await;
}
