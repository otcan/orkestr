//! Browser answers recheck canonical source retention inside the write.
use super::*;
use crate::ledger::tests_request_sources::{context, publish};

async fn sourced(lab: &Lab, task: LedgerTaskId, kind: RequestSourceKind) -> RequestThreadContext {
    let draft = ask("synthetic-source-answer", Some(task));
    let command = if kind == RequestSourceKind::Post {
        publish(draft)
    } else {
        lab.case
            .finish_turn_with_parts(&lab.c, "source-update", &[&draft.question])
            .await;
        let updates = lab
            .store()
            .run_updates_authenticated(lab.case.browser(), &lab.c, 0, 20)
            .await
            .unwrap();
        let reference = RequestSourceRef {
            kind,
            id: updates
                .updates
                .last()
                .unwrap()
                .payload_id
                .to_string()
                .parse()
                .unwrap(),
        };
        lab.case.running_turn(&lab.c, "adopt-update").await;
        LedgerCommand::RequestPublish(RequestPublish {
            request: draft,
            source: Some(reference),
        })
    };
    let opened = lab
        .agent("publish-source-question", command)
        .await
        .unwrap()
        .request
        .unwrap();
    context(lab, opened.id).await
}

#[tokio::test]
async fn canonical_post_and_update_answers_accept_unchanged_sources() {
    for kind in [RequestSourceKind::Post, RequestSourceKind::Update] {
        let lab = Lab::new().await;
        let task = lab.task("unchanged-source").await;
        let current = sourced(&lab, task, kind).await;
        assert_eq!(current.source.as_ref().unwrap().reference.kind, kind);
        assert!(current.source_text.is_some());
        assert!(current.item.question_anchor.is_none());
        let request = &current.item.request;
        let receipt = lab
            .owner(
                "answer-source",
                respond(request.id, request.revision, text("Synthetic value")),
            )
            .await
            .unwrap();
        assert_eq!(
            receipt.response.unwrap().validation,
            ResponseValidation::Accepted
        );
        assert_eq!(
            context(&lab, request.id).await.item.request.state,
            RequestState::Satisfied
        );
        lab.finish().await;
    }
}

#[tokio::test]
async fn canonical_post_rejects_context_mutation_and_preserves_valid_answer() {
    let lab = Lab::new().await;
    let task = lab.task("immutable-post").await;
    let current = sourced(&lab, task, RequestSourceKind::Post).await;
    let request = &current.item.request;
    let source = current.source.as_ref().unwrap();
    let error = sqlx::query("UPDATE conversation_posts SET text=? WHERE id=?")
        .bind(format!("{}\nChanged synthetic context", request.question))
        .bind(source.reference.id.to_string())
        .execute(&lab.store().pool)
        .await
        .unwrap_err();
    assert!(error
        .as_database_error()
        .is_some_and(|error| error.message() == "conversation post identity is fixed"));
    let retained = context(&lab, request.id).await;
    assert_eq!(
        retained, current,
        "the production trigger preserves the source and request"
    );
    let receipt = lab
        .owner(
            "answer-immutable-post",
            respond(request.id, request.revision, text("Synthetic value")),
        )
        .await
        .unwrap();
    assert_eq!(
        receipt.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    lab.finish().await;
}

#[tokio::test]
async fn canonical_post_and_update_answers_refuse_missing_sources() {
    for kind in [RequestSourceKind::Post, RequestSourceKind::Update] {
        let lab = Lab::new().await;
        let task = lab.task("removed-source").await;
        let current = sourced(&lab, task, kind).await;
        let request = &current.item.request;
        let source = current.source.as_ref().unwrap();
        let task_revision = lab.detail(task).await.task.revision;
        match kind {
            RequestSourceKind::Post => {
                sqlx::query("DELETE FROM conversation_posts WHERE id=?")
                    .bind(source.reference.id.to_string())
                    .execute(&lab.store().pool)
                    .await
                    .unwrap();
            }
            RequestSourceKind::Update => {
                // Provider updates are appended as new payloads, not edited.
                // Their supported content change is this retention removal.
                lab.store()
                    .remove_provider_payload(
                        lab.case.owner(),
                        &lab.c,
                        &orkestr_v2_contracts::PayloadId(source.reference.id),
                    )
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let refreshed = context(&lab, request.id).await;
        assert_eq!(
            refreshed.source, current.source,
            "retention keeps the immutable source obligation"
        );
        assert!(refreshed.source_text.is_none());
        assert_eq!(
            lab.owner(
                "answer-source",
                respond(request.id, request.revision, text("Synthetic value"))
            )
            .await,
            Err(ResourceError::Conflict(
                "ledger_request_response_source_unverified"
            ))
        );
        let detail = lab.detail(task).await;
        assert_eq!(detail.task.revision, task_revision);
        assert_eq!(detail.requests[0].revision, request.revision);
        assert_eq!(detail.requests[0].state, RequestState::Open);
        assert!(detail.responses.is_empty() && detail.continuations.is_empty());
        assert_eq!(
            lab.count("SELECT count(*) FROM ledger_request_sources")
                .await,
            1
        );
        lab.finish().await;
    }
}
