//! The source migration preserves existing post order and delivery evidence;
//! its inverse refuses durable questions rather than silently deleting them.
use super::tests_fixture::*;
use super::tests_request_sources::{post, publish};
use super::*;
use crate::conversation_posts::PostListing;
use orkestr_v2_contracts::{ConversationPostAuthor, ConversationPostRequest};

#[tokio::test]
async fn request_source_migration_round_trip_preserves_posts_and_checksums() {
    let lab = Lab::new().await;
    let original = post(&lab, "legacy-post", "A synthetic operator notice.").await;
    sqlx::query("UPDATE conversation_posts SET delivered_ms=created_ms+1 WHERE id=?")
        .bind(original.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let before = lab
        .store()
        .conversation_posts(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            PostListing::Latest,
            50,
        )
        .await
        .unwrap();
    let rowid: i64 = sqlx::query_scalar("SELECT rowid FROM conversation_posts WHERE id=?")
        .bind(original.id.to_string())
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    let mut tx = lab
        .store()
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    // This historical inverse must remove later unused migrations first.
    // Store preflight deliberately refuses a hole below applied migrations.
    downgrade_goal_recovery(&mut tx).await;
    downgrade_turn_dispositions(&mut tx).await;
    downgrade_request_sources(&mut tx).await;
    tx.commit().await.unwrap();
    let migrated = Store::open(&lab.case.database()).await.unwrap();
    let after = migrated
        .conversation_posts(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            PostListing::Latest,
            50,
        )
        .await
        .unwrap();
    assert_eq!(before, after);
    let after_rowid: i64 = sqlx::query_scalar("SELECT rowid FROM conversation_posts WHERE id=?")
        .bind(original.id.to_string())
        .fetch_one(&migrated.pool)
        .await
        .unwrap();
    assert_eq!(rowid, after_rowid);
    assert_eq!(lab.count(ROLLBACK_0123_CHECK).await, 0);
    migrated.close().await;
    lab.agent("publish", publish(ask("address", None)))
        .await
        .unwrap();
    assert!(lab.count(ROLLBACK_0123_CHECK).await > 0);
    for query in [
        "UPDATE ledger_request_sources SET source_id=source_id",
        "DELETE FROM ledger_request_sources",
    ] {
        assert!(sqlx::query(query).execute(&lab.store().pool).await.is_err());
    }
    lab.finish().await;
}

#[tokio::test]
async fn request_source_agent_author_is_reserved_for_canonical_publication() {
    let lab = Lab::new().await;
    let request = ConversationPostRequest {
        request_key: "forged-agent".into(),
        author: ConversationPostAuthor::Agent,
        text: "A synthetic question.".into(),
        label: None,
        provider: None,
        model: None,
        reasoning_effort: None,
        include_needs_you_footer: false,
    };
    assert!(matches!(
        lab.store()
            .create_conversation_post(lab.case.browser(), lab.case.owner(), &lab.c, &request)
            .await,
        Err(ResourceError::Invalid)
    ));
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        0
    );
    lab.finish().await;
}
