use super::super::tests_request_sources::{context, publish};
use super::*;

async fn effects(lab: &Lab) -> [i64; 5] {
    [
        lab.count("SELECT count(*) FROM ledger_requests").await,
        lab.count("SELECT count(*) FROM ledger_responses").await,
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        lab.count("SELECT count(*) FROM conversation_posts").await,
        lab.count("SELECT count(*) FROM messages").await,
    ]
}

#[tokio::test]
async fn exact_accepted_action_survives_task_organization_without_repeating_its_effect() {
    let lab = Lab::new().await;
    let original_task = lab.task("send-sample").await;
    let original = approval("send-sample", Some(original_task), 'a');
    let question = lab
        .agent("question", publish(original.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    let answer = lab
        .owner(
            "owner-approval",
            respond(
                question.id,
                question.revision,
                ResponseValue::Approval {
                    decision: ApprovalDecision::Approve,
                    action_digest: "a".repeat(64),
                    note: None,
                },
            ),
        )
        .await
        .unwrap();
    lab.agent("completed-effect", complete(original_task))
        .await
        .unwrap();
    let organized = lab.task("organize-completed-report").await;
    let mut same_action = original;
    same_action.request_key = "another-tool-name".into();
    same_action.task_id = Some(organized);
    same_action.question = "May the reorganized task use the existing send decision?".into();
    let before = effects(&lab).await;
    let reused = lab
        .agent("reuse-exact-action", publish(same_action.clone()))
        .await
        .unwrap();
    assert!(!reused.applied);
    assert_eq!(
        reused.note.as_deref(),
        Some("existing_exact_action_decision")
    );
    assert_eq!(reused.request.as_ref().unwrap().id, question.id);
    assert_eq!(reused.response, answer.response);
    assert!(reused.continuation.is_none());
    assert!(
        lab.agent("reuse-exact-action", publish(same_action.clone()))
            .await
            .unwrap()
            .duplicate
    );
    same_action.request_key = "third-tool-name".into();
    let again = lab
        .agent("reuse-again", publish(same_action))
        .await
        .unwrap();
    assert_eq!(again.request.as_ref().unwrap().id, question.id);
    assert_eq!(again.response, answer.response);
    assert_eq!(effects(&lab).await, before);
    assert_eq!(
        lab.detail(original_task).await.task.lifecycle,
        TaskLifecycle::Completed
    );
    assert!(lab.detail(organized).await.requests.is_empty());
    lab.finish().await;
}

#[tokio::test]
async fn reused_decision_cannot_expand_destination_amount_version_or_scope() {
    let lab = Lab::new().await;
    let original = approval("original", None, 'a');
    let question = lab
        .agent("question", publish(original.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    lab.owner(
        "approve-original",
        respond(
            question.id,
            1,
            ResponseValue::Approval {
                decision: ApprovalDecision::Approve,
                action_digest: "a".repeat(64),
                note: None,
            },
        ),
    )
    .await
    .unwrap();
    for (index, summary) in [
        "Send version 3 to another synthetic buyer",
        "Pay 20 synthetic units to the synthetic buyer",
        "Send version 4 to the synthetic buyer",
        "Send every report to the synthetic buyer",
    ]
    .into_iter()
    .enumerate()
    {
        let mut changed = original.clone();
        changed.request_key = format!("changed-{index}");
        // Even a caller incorrectly retaining the old digest cannot borrow
        // the prior decision when the action's exact scope text differs.
        changed.action.as_mut().unwrap().summary = summary.into();
        let result = lab
            .agent(&format!("different-scope-{index}"), publish(changed))
            .await
            .unwrap();
        assert_ne!(result.request.as_ref().unwrap().id, question.id);
        assert_eq!(result.request.unwrap().state, RequestState::Open);
        assert!(result.response.is_none() && result.continuation.is_none());
    }
    let mut changed = original;
    changed.request_key = "changed-digest".into();
    changed.action.as_mut().unwrap().digest = "b".repeat(64);
    let result = lab
        .agent("different-digest", publish(changed))
        .await
        .unwrap();
    assert_ne!(result.request.as_ref().unwrap().id, question.id);
    assert_eq!(result.request.unwrap().state, RequestState::Open);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 1);
    lab.finish().await;
}

#[tokio::test]
async fn identical_open_and_declined_requests_keep_their_identity() {
    let lab = Lab::new().await;
    let original = approval("send-sample", None, 'a');
    let question = lab
        .agent("question", publish(original.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    let mut repeat = original;
    repeat.request_key = "renamed-question".into();
    let before = effects(&lab).await;
    let repeated = lab
        .agent("repeat-open", publish(repeat.clone()))
        .await
        .unwrap();
    assert_eq!(repeated.request.as_ref().unwrap().id, question.id);
    assert!(!repeated.applied && repeated.response.is_none());
    assert_eq!(effects(&lab).await, before);
    let declined = lab
        .owner(
            "decline",
            respond(
                question.id,
                1,
                ResponseValue::Approval {
                    decision: ApprovalDecision::Decline,
                    action_digest: "a".repeat(64),
                    note: None,
                },
            ),
        )
        .await
        .unwrap();
    let before = effects(&lab).await;
    let repeated = lab.agent("repeat-declined", publish(repeat)).await.unwrap();
    assert_eq!(repeated.response, declined.response);
    assert_eq!(repeated.request.unwrap().state, RequestState::Declined);
    assert!(repeated.continuation.is_none());
    assert_eq!(effects(&lab).await, before);
    assert_eq!(
        context(&lab, question.id).await.item.request.state,
        RequestState::Declined
    );
    lab.finish().await;
}
