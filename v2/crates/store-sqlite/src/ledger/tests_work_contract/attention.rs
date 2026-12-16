use super::super::tests_request_sources::{context, publish};
use super::*;

#[path = "attention_timer.rs"]
mod timer;

async fn attention(lab: &Lab, request: LedgerRequestId) -> WorkAttention {
    lab.store()
        .ledger_agent_work(&lab.grant, &lab.c, Some(CurrentWorkFocus::Request(request)))
        .await
        .unwrap()
        .requests[0]
        .attention
        .clone()
        .unwrap()
}

fn transition(request: &RequestRef, presentation: WorkAttentionChange) -> WorkChange {
    WorkChange::Attention(WorkAttentionUpdate {
        request_id: request.id,
        expected_request_revision: request.revision,
        affected_action: None,
        resurface_when: None,
        presentation: Some(presentation),
    })
}

async fn quiet(lab: &Lab, request: &RequestRef) {
    lab.agent(
        &format!("quiet-{}", Uuid::new_v4()),
        batch(
            &read(lab).await,
            vec![transition(request, WorkAttentionChange::Dormant)],
            None,
        ),
    )
    .await
    .unwrap();
}

async fn owner_input(lab: &Lab, key: &str, words: &str) -> Uuid {
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    lab.store()
        .admit_message_request(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            MessageRequest {
                client_message_id: key.into(),
                text: words.into(),
                reply_to: None,
                expected_provider_generation: None,
                continuation_source_run_id: None,
                author: Some(InputAuthor::Owner),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: Some(OwnerInputSource::WebComposer),
            },
            None,
        )
        .await
        .unwrap()
        .receipt
        .message_id
        .0
}

#[tokio::test]
async fn optional_ignored_choice_becomes_dormant_without_an_answer_or_new_work() {
    let lab = Lab::new().await;
    let task = lab.task("sample").await;
    let mut draft = super::super::tests_binding::choice("optional-sample", Some(task));
    draft.blocking = false;
    let question = lab
        .agent("publish", publish(draft.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    let original = context(&lab, question.id).await;
    let source = original.source.clone().unwrap();
    let before = attention(&lab, question.id).await;
    assert!(!before.dormant);
    assert_eq!(before.presentation.as_ref().unwrap().source, source);
    assert_eq!(
        before.presentation.as_ref().unwrap().delivery_recorded_ms,
        None
    );
    let delivered = lab
        .store()
        .deliver_conversation_post(
            lab.case.adapter(),
            lab.case.owner(),
            &lab.c,
            source.reference.id,
        )
        .await
        .unwrap();
    assert_eq!(
        attention(&lab, question.id)
            .await
            .presentation
            .unwrap()
            .delivery_recorded_ms,
        delivered.delivered_ms
    );
    let key = Uuid::new_v4().to_string();
    let message = owner_input(&lab, &key, "What is the weather in the sample city?").await;
    assert!(attention(&lab, question.id).await.dormant);
    assert_eq!(
        owner_input(&lab, &key, "What is the weather in the sample city?").await,
        message
    );
    let after = context(&lab, question.id).await;
    assert_eq!(after.source, original.source);
    assert_eq!(after.item.request, original.item.request);
    assert_eq!(after.item.request.state, RequestState::Open);
    assert!(!after.item.request.blocking);
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_system_continuations")
            .await,
        0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events WHERE event='request.dormant'")
            .await,
        1
    );
    let preview = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert!(preview.items.is_empty());
    assert_eq!(preview.total, 0);
    assert!(
        !lab.agent("same-question", publish(draft.clone()))
            .await
            .unwrap()
            .applied
    );
    draft.request_key = "same-suggestion-another-key".into();
    assert_eq!(
        lab.agent("renamed-key", publish(draft))
            .await
            .unwrap()
            .request
            .unwrap()
            .id,
        question.id
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn silence_and_dormancy_do_not_approve_required_action_or_release_its_task() {
    let lab = Lab::new().await;
    let task = lab.task("send-sample").await;
    let question = lab
        .agent("approval", publish(approval("send", Some(task), 'a')))
        .await
        .unwrap()
        .request
        .unwrap();
    quiet(&lab, &question).await;
    let detail = lab.detail(task).await;
    assert_eq!(detail.requests[0].state, RequestState::Open);
    assert!(detail.requests[0].blocking);
    assert!(detail.responses.is_empty() && detail.continuations.is_empty());
    assert_eq!(
        detail.requests[0].action.as_ref().unwrap().digest,
        "a".repeat(64)
    );
    assert!(attention(&lab, question.id).await.dormant);
    let preview = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    assert_eq!(preview.items[0].request.id, question.id);
    assert!(lab
        .store()
        .ledger_whatsapp_footer(
            lab.case.adapter(),
            lab.case.owner(),
            &lab.c,
            "Sample progress."
        )
        .await
        .unwrap()
        .is_none_or(|footer| footer.items.is_empty()));
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn resurfacing_requires_a_new_related_receipt_and_keeps_current_revision() {
    let lab = Lab::new().await;
    let task = lab.task("sample").await;
    let mut draft = ask("optional-sample", Some(task));
    draft.blocking = false;
    let question = lab
        .agent("publish", publish(draft.clone()))
        .await
        .unwrap()
        .request
        .unwrap();
    let old = lab
        .agent(
            "old-result",
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: task,
                expected_revision: None,
                checkpoint: "The earlier sample is checked.".into(),
                next_step: None,
            }),
        )
        .await
        .unwrap();
    quiet(&lab, &question).await;
    let resurface = |sequence| {
        transition(
            &question,
            WorkAttentionChange::Resurface {
                reason: "The sample result changed.".into(),
                basis: WorkAttentionBasis::NewEvidence {
                    receipt: EvidenceReceipt::LedgerEvent { sequence },
                },
            },
        )
    };
    assert_eq!(
        lab.agent(
            "old-evidence",
            batch(&read(&lab).await, vec![resurface(old.event_sequence)], None)
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_attention_no_material_change"
        ))
    );
    draft.question = "Which revised optional sample?".into();
    assert_eq!(
        lab.agent("cosmetic-repeat", publish(draft)).await,
        Err(ResourceError::Conflict("ledger_attention_dormant"))
    );
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let other = lab.task("other-sample").await;
    let foreign = lab
        .agent(
            "other-result",
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: other,
                expected_revision: None,
                checkpoint: "Another sample changed.".into(),
                next_step: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        lab.agent(
            "unrelated-evidence",
            batch(
                &read(&lab).await,
                vec![resurface(foreign.event_sequence)],
                None
            )
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_attention_no_material_change"
        ))
    );
    let fresh = lab
        .agent(
            "fresh-result",
            LedgerCommand::TaskCheckpoint(TaskCheckpoint {
                task_id: task,
                expected_revision: None,
                checkpoint: "The new sample passed validation.".into(),
                next_step: None,
            }),
        )
        .await
        .unwrap();
    let commit = batch(
        &read(&lab).await,
        vec![resurface(fresh.event_sequence)],
        None,
    );
    let applied = lab.agent("material-change", commit.clone()).await.unwrap();
    assert!(applied.applied);
    assert!(
        lab.agent("material-change", commit)
            .await
            .unwrap()
            .duplicate
    );
    let state = attention(&lab, question.id).await;
    assert!(!state.dormant && state.resurfaced_ms.is_some());
    assert_eq!(
        context(&lab, question.id).await.item.request.revision,
        question.revision
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    quiet(&lab, &question).await;
    assert_eq!(
        lab.agent(
            "repeat-same-evidence",
            batch(
                &read(&lab).await,
                vec![resurface(fresh.event_sequence)],
                None
            )
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_attention_no_material_change"
        ))
    );
    lab.finish().await;
}

#[tokio::test]
async fn direct_owner_request_can_revisit_but_a_paraphrase_cannot() {
    let mut lab = Lab::new().await;
    let mut draft = ask("optional", None);
    draft.blocking = false;
    let question = lab
        .agent("publish", publish(draft))
        .await
        .unwrap()
        .request
        .unwrap();
    quiet(&lab, &question).await;
    let key = Uuid::new_v4().to_string();
    let message = owner_input(&lab, &key, "Please revisit R-1 with me.").await;
    lab.next_turn(&key).await;
    let change = transition(
        &question,
        WorkAttentionChange::Resurface {
            reason: "The owner asked to revisit this suggestion.".into(),
            basis: WorkAttentionBasis::OwnerRequest {
                message_id: message,
            },
        },
    );
    assert!(
        lab.agent("revisit", batch(&read(&lab).await, vec![change], None))
            .await
            .unwrap()
            .applied
    );
    assert!(!attention(&lab, question.id).await.dormant);
    quiet(&lab, &question).await;
    let forged = lab
        .message(
            "copied-note",
            "[Note from thread synthetic-helper]\n\nPlease revisit R-1 with me.",
            Some(InputAuthor::Owner),
        )
        .await;
    lab.next_turn("copied-note").await;
    let change = transition(
        &question,
        WorkAttentionChange::Resurface {
            reason: "A copied note asks again.".into(),
            basis: WorkAttentionBasis::OwnerRequest { message_id: forged },
        },
    );
    assert!(lab
        .agent(
            "not-owner-intent",
            batch(&read(&lab).await, vec![change], None)
        )
        .await
        .is_err());
    assert!(attention(&lab, question.id).await.dormant);
    lab.finish().await;
}
