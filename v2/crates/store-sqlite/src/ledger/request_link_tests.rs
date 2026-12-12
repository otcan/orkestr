use super::*;
use crate::ledger::tests_fixture::{approval, create, env, respond, Lab};

#[tokio::test]
async fn request_link_repairs_exact_existing_approval_without_answering_it() {
    let lab = Lab::new().await;
    let task = lab.task("synthetic-linked-task").await;
    let alternative = lab.task("synthetic-alternative").await;
    let draft = approval("synthetic-existing-approval", None, 'a');
    let opened = lab.open("open-unlinked-approval", draft.clone()).await;
    let mut command = RequestLinkTask {
        request_id: opened.id,
        expected_request_revision: opened.revision,
        task_id: task,
        expected_task_revision: lab.detail(task).await.task.revision,
        expected_action_digest: draft.action.as_ref().map(|action| action.digest.clone()),
        source: None,
    };
    assert_eq!(
        lab.agent(
            "agent-cannot-link",
            LedgerCommand::RequestLinkTask(command.clone())
        )
        .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        lab.store()
            .ledger_owner_command(
                lab.case.token(),
                lab.case.owner(),
                &env(
                    "machine-cannot-link",
                    LedgerCommand::RequestLinkTask(command.clone())
                ),
            )
            .await,
        Err(ResourceError::Unauthorized)
    );
    assert_eq!(
        lab.owner("no-source", LedgerCommand::RequestLinkTask(command.clone()))
            .await,
        Err(ResourceError::Conflict(
            "ledger_request_link_source_unverified"
        ))
    );
    let text = format!("{} {}", opened.short_ref, draft.question);
    lab.case
        .finish_turn_with_parts(&lab.c, "question-source", &[&text])
        .await;
    let snapshot = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    let original = &snapshot.items[0];
    command.source = original.question_anchor.clone();
    assert!(command.source.is_some());
    for (key, attempt, error) in [
        (
            "old-request",
            RequestLinkTask {
                expected_request_revision: opened.revision + 1,
                ..command.clone()
            },
            "ledger_revision_conflict",
        ),
        (
            "old-task",
            RequestLinkTask {
                expected_task_revision: command.expected_task_revision + 1,
                ..command.clone()
            },
            "ledger_revision_conflict",
        ),
        (
            "old-action",
            RequestLinkTask {
                expected_action_digest: Some("b".repeat(64)),
                ..command.clone()
            },
            "ledger_request_link_action_changed",
        ),
        (
            "other-source",
            RequestLinkTask {
                source: command.source.clone().map(|source| QuestionAnchor {
                    acceptance_sequence: source.acceptance_sequence + 1,
                    ..source
                }),
                ..command.clone()
            },
            "ledger_request_link_source_unverified",
        ),
    ] {
        assert_eq!(
            lab.owner(key, LedgerCommand::RequestLinkTask(attempt))
                .await,
            Err(ResourceError::Conflict(error))
        );
    }

    let receipt = lab
        .owner("link", LedgerCommand::RequestLinkTask(command.clone()))
        .await
        .unwrap();
    assert!(receipt.applied);
    let linked_ref = RequestRef {
        revision: opened.revision + 1,
        ..opened.clone()
    };
    assert_eq!(receipt.request.as_ref(), Some(&linked_ref));
    assert!(receipt.response.is_none() && receipt.continuation.is_none());
    let replay = lab
        .owner("link", LedgerCommand::RequestLinkTask(command.clone()))
        .await
        .unwrap();
    assert!(replay.duplicate && replay.applied);
    assert_eq!(receipt.event_sequence, replay.event_sequence);
    assert_eq!(replay.request, receipt.request);
    let snapshot = lab
        .store()
        .ledger_needs_you(lab.case.browser(), lab.case.owner())
        .await
        .unwrap();
    let linked = &snapshot.items[0];
    assert_eq!(linked.question_anchor, original.question_anchor);
    let detail = lab.detail(task).await;
    let revision_event = detail
        .events
        .iter()
        .find(|event| {
            event.event == "request.revised" && event.command_id.as_deref() == Some("link")
        })
        .unwrap();
    assert_eq!(revision_event.entity_revision, linked_ref.revision);
    assert!(revision_event.occurred_ms >= original.request.updated_ms);
    let mut expected = original.request.clone();
    expected.task_id = Some(task);
    expected.revision = linked_ref.revision;
    expected.updated_ms = revision_event.occurred_ms;
    assert_eq!(linked.request, expected);
    assert_eq!(detail.task.revision, command.expected_task_revision);
    assert_eq!(detail.requests, [expected]);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_events WHERE event='request.revised' AND command_id='link'")
            .await,
        1
    );
    assert_eq!(lab.count("SELECT count(*) FROM ledger_responses").await, 0);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        0
    );
    command.task_id = alternative;
    command.expected_task_revision = lab.detail(alternative).await.task.revision;
    command.expected_request_revision = linked_ref.revision;
    assert_eq!(
        lab.owner("relink", LedgerCommand::RequestLinkTask(command))
            .await,
        Err(ResourceError::Conflict("ledger_request_task_changed"))
    );

    let approval = ResponseValue::Approval {
        decision: ApprovalDecision::Approve,
        action_digest: draft.action.unwrap().digest,
        note: None,
    };
    let old = lab
        .owner(
            "approve-previous-revision",
            respond(opened.id, opened.revision, approval.clone()),
        )
        .await
        .unwrap();
    assert_eq!(old.response.unwrap().validation, ResponseValidation::Stale);
    assert_eq!(old.note.as_deref(), Some("request_revised"));
    assert!(old.continuation.is_none());
    assert_eq!(lab.detail(task).await.requests[0].state, RequestState::Open);

    let current = lab
        .owner(
            "approve-linked-revision",
            respond(opened.id, linked_ref.revision, approval.clone()),
        )
        .await
        .unwrap();
    assert_eq!(
        current.response.unwrap().validation,
        ResponseValidation::Accepted
    );
    let detail = lab.detail(task).await;
    let request = &detail.requests[0];
    assert_eq!(request.state, RequestState::Satisfied);
    assert_eq!(request.opened_run_id, original.request.opened_run_id);
    let answer = request.answer.as_ref().unwrap();
    assert_eq!(answer.request_revision, linked_ref.revision);
    assert_eq!(answer.value, approval);
    assert_eq!(detail.continuations.len(), 1);
    assert_eq!(detail.continuations[0].task_id, Some(task));
    assert_eq!(detail.continuations[0].request_id, Some(opened.id));
    lab.finish().await;
}

#[tokio::test]
async fn request_link_refuses_another_thread_even_with_an_owned_task() {
    let lab = Lab::new().await;
    let other = lab
        .case
        .conversation("another-synthetic-conversation")
        .await;
    let grant = lab.case.grant(&other).await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    lab.case.running_turn(&other, "other-turn").await;
    let task = lab
        .store()
        .ledger_agent_command(
            &grant,
            &other,
            &env(
                "other-task",
                LedgerCommand::TaskCreate(create("synthetic-other")),
            ),
        )
        .await
        .unwrap()
        .task
        .unwrap();
    let request = lab
        .open("existing", approval("owned-but-other-thread", None, 'a'))
        .await;
    assert_eq!(
        lab.owner(
            "different-thread",
            LedgerCommand::RequestLinkTask(RequestLinkTask {
                request_id: request.id,
                expected_request_revision: request.revision,
                task_id: task.id,
                expected_task_revision: task.revision,
                expected_action_digest: Some("a".repeat(64)),
                source: None,
            })
        )
        .await,
        Err(ResourceError::NotFound)
    );
    lab.finish().await;
}
