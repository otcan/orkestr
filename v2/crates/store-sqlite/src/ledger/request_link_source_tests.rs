//! Canonical question sources survive an owner-selected continuation scope.
use super::*;
use crate::ledger::tests_fixture::{approval, ask, Lab};
use crate::ledger::tests_request_sources::{context, publish};

fn link_command(request: &LedgerRequest, task: LedgerTaskId, revision: i64) -> RequestLinkTask {
    RequestLinkTask {
        request_id: request.id,
        expected_request_revision: request.revision,
        task_id: task,
        expected_task_revision: revision,
        expected_action_digest: request.action.as_ref().map(|action| action.digest.clone()),
        source: None,
    }
}

#[tokio::test]
async fn request_link_carries_verified_post_source_atomically_without_answering() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-post-scope").await;
    let opened = lab
        .agent("post-question", publish(approval("post-scope", None, 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    let original = context(&lab, opened.id).await;
    let command = link_command(
        &original.item.request,
        task,
        lab.detail(task).await.task.revision,
    );
    let messages = lab.count("SELECT count(*) FROM messages").await;
    sqlx::query("CREATE TRIGGER synthetic_source_carry_failure BEFORE INSERT ON ledger_request_sources WHEN NEW.request_revision=2 BEGIN SELECT RAISE(ABORT,'synthetic source failure'); END")
        .execute(&lab.store().pool).await.unwrap();
    assert_eq!(
        lab.owner("link-post", LedgerCommand::RequestLinkTask(command.clone()))
            .await,
        Err(ResourceError::Unavailable)
    );
    assert_eq!(
        context(&lab, opened.id).await.item.request,
        original.item.request
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        1
    );
    sqlx::query("DROP TRIGGER synthetic_source_carry_failure")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let receipt = lab
        .owner("link-post", LedgerCommand::RequestLinkTask(command.clone()))
        .await
        .unwrap();
    assert_eq!(receipt.request.as_ref().unwrap().revision, 2);
    assert!(
        lab.owner("link-post", LedgerCommand::RequestLinkTask(command))
            .await
            .unwrap()
            .duplicate
    );
    let linked = context(&lab, opened.id).await;
    let before = original.source.unwrap();
    let after = linked.source.unwrap();
    assert_eq!(linked.item.request.task_id, Some(task));
    assert_eq!(linked.item.request.state, RequestState::Open);
    assert_eq!(linked.item.request.action, original.item.request.action);
    assert_eq!(after.reference, before.reference);
    assert_eq!(after.text_sha256, before.text_sha256);
    assert_eq!(after.request_revision, 2);
    assert_eq!(linked.source_text, original.source_text);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        2
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    assert_eq!(lab.count("SELECT count(*) FROM messages").await, messages);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    lab.finish().await;
}

#[tokio::test]
async fn request_link_refuses_a_missing_canonical_post_even_without_a_supplied_anchor() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-missing-post").await;
    let opened = lab
        .agent("post-question", publish(ask("missing-post", None)))
        .await
        .unwrap()
        .request
        .unwrap();
    let original = context(&lab, opened.id).await;
    let command = link_command(
        &original.item.request,
        task,
        lab.detail(task).await.task.revision,
    );
    sqlx::query("DELETE FROM conversation_posts WHERE id=?")
        .bind(original.source.as_ref().unwrap().reference.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(
        lab.owner("missing-source", LedgerCommand::RequestLinkTask(command))
            .await,
        Err(ResourceError::Conflict(
            "ledger_request_link_source_unverified"
        ))
    );
    assert_eq!(
        context(&lab, opened.id).await.item.request,
        original.item.request
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn request_link_uses_the_adopted_original_result_not_the_newer_opening_run() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-adopted-scope").await;
    let draft = ask("adopted-result", None);
    let text = format!("{}\nThe report needs this value.", draft.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "original-question", &[&text])
        .await;
    let source: String =
        sqlx::query_scalar("SELECT completion_event_id FROM production_acceptances WHERE run_id=?")
            .bind(lab.run.to_string())
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    lab.message(
        "reconcile",
        "Check the report task links",
        Some(orkestr_v2_contracts::InputAuthor::Owner),
    )
    .await;
    lab.case.dispatch_next(&lab.c, "source-repair").await;
    let opened = lab
        .agent(
            "adopt-question",
            LedgerCommand::RequestPublish(RequestPublish {
                request: draft,
                source: Some(RequestSourceRef {
                    kind: RequestSourceKind::Result,
                    id: source.parse().unwrap(),
                }),
            }),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let original = context(&lab, opened.id).await;
    assert_ne!(original.item.request.opened_run_id, Some(lab.run));
    assert_eq!(
        original
            .item
            .question_anchor
            .as_ref()
            .unwrap()
            .completion_event_id
            .to_string(),
        source
    );
    let mut command = link_command(
        &original.item.request,
        task,
        lab.detail(task).await.task.revision,
    );
    command.source = original.item.question_anchor.clone();
    let mut stale = command.clone();
    stale.source.as_mut().unwrap().acceptance_sequence += 1;
    assert_eq!(
        lab.owner(
            "wrong-original-anchor",
            LedgerCommand::RequestLinkTask(stale)
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_request_link_source_unverified"
        ))
    );
    let receipt = lab
        .owner("link-original", LedgerCommand::RequestLinkTask(command))
        .await
        .unwrap();
    assert_eq!(receipt.request.unwrap().revision, 2);
    let linked = context(&lab, opened.id).await;
    assert_eq!(linked.item.question_anchor, original.item.question_anchor);
    assert_eq!(
        linked.source.as_ref().unwrap().reference,
        original.source.as_ref().unwrap().reference
    );
    assert_eq!(linked.source.as_ref().unwrap().request_revision, 2);
    assert_eq!(linked.source_text.as_deref(), Some(text.as_str()));
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        0
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    let receipt = lab
        .owner(
            "answer-adopted-result",
            LedgerCommand::RequestRespond(RequestRespond {
                request_id: linked.item.request.id,
                expected_request_revision: linked.item.request.revision,
                response: ResponseValue::Text {
                    text: "Use the synthetic value".into(),
                },
                source: linked.item.question_anchor.clone(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        receipt.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    lab.finish().await;
}
