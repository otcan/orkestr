use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;
use orkestr_v2_contracts::{
    ledger::*, ThreadHandoffDecision, ThreadHandoffRequest, ThreadHandoffRespond,
    ThreadHandoffState,
};

mod directory;
mod refusals;
mod visibility;

struct Fixture {
    case: LedgerCase,
    source: ConversationId,
    target: ConversationId,
    source_grant: String,
    target_grant: String,
    source_ledger: String,
    target_ledger: String,
    task: TaskRef,
}

fn envelope(key: &str, command: LedgerCommand) -> LedgerCommandEnvelope {
    LedgerCommandEnvelope {
        command_id: key.into(),
        command,
    }
}

async fn create_task(case: &LedgerCase, c: &ConversationId, grant: &str, key: &str) -> TaskRef {
    case.store()
        .ledger_agent_command(
            grant,
            c,
            &envelope(
                key,
                LedgerCommand::TaskCreate(TaskCreate {
                    task_key: key.into(),
                    title: format!("Task {key}"),
                    outcome: "Produce a synthetic report".into(),
                    acceptance: "The report contains the requested result".into(),
                    priority: None,
                    deadline_ms: None,
                    deadline_timezone: None,
                    parent_task_id: None,
                    lifecycle: None,
                    registration: None,
                }),
            ),
        )
        .await
        .unwrap()
        .task
        .unwrap()
}

impl Fixture {
    async fn new() -> Self {
        let case = LedgerCase::new().await;
        let source = case.conversation("research-source").await;
        let target = case.conversation("research-receiver").await;
        for c in [&source, &target] {
            case.store()
                .ledger_enroll(case.browser(), case.owner(), c, true)
                .await
                .unwrap();
        }
        let source_grant = case
            .store()
            .issue_thread_ask_grant(
                case.token(),
                case.owner(),
                &source,
                &ThreadAskGrantRequest {
                    targets: Some(vec![target.clone()]),
                },
            )
            .await
            .unwrap()
            .grant;
        // Receiver acknowledgment does not need permission to send a reverse ask.
        let target_grant = case
            .store()
            .issue_thread_ask_grant(
                case.token(),
                case.owner(),
                &target,
                &ThreadAskGrantRequest {
                    targets: Some(vec![case.home().clone()]),
                },
            )
            .await
            .unwrap()
            .grant;
        let source_ledger = case.grant(&source).await;
        let target_ledger = case.grant(&target).await;
        case.running_turn(&source, "source-owner-instruction").await;
        let task = create_task(&case, &source, &source_ledger, "source-report").await;
        Self {
            case,
            source,
            target,
            source_grant,
            target_grant,
            source_ledger,
            target_ledger,
            task,
        }
    }

    fn request(&self) -> ThreadAskRequest {
        ThreadAskRequest {
            request_key: "handoff-report".into(),
            target_conversation_id: self.target.clone(),
            text: "Please take responsibility for the scoped report.".into(),
            handoff: Some(ThreadHandoffRequest {
                source_task_id: self.task.id,
                expected_source_task_revision: self.task.revision,
                desired_result: "A concise report with the evidence references".into(),
                evidence_ids: vec![],
            }),
        }
    }

    async fn propose(&self) -> ThreadAskReceipt {
        self.case
            .store()
            .create_thread_ask(&self.source_grant, &self.source, &self.request(), true)
            .await
            .unwrap()
    }

    async fn receive(&self) -> TaskRef {
        self.case
            .run_queued_turn(&self.target, "receiver-handoff")
            .await;
        create_task(
            &self.case,
            &self.target,
            &self.target_ledger,
            "receiver-report",
        )
        .await
    }

    fn accept(&self, task: &TaskRef) -> ThreadHandoffRespond {
        ThreadHandoffRespond {
            request_key: "accept-report".into(),
            expected_revision: 1,
            response: ThreadHandoffDecision::Accept {
                task_id: task.id,
                expected_task_revision: task.revision,
            },
        }
    }

    async fn counts(&self) -> (i64, i64, i64) {
        sqlx::query_as("SELECT (SELECT count(*) FROM messages),(SELECT count(*) FROM ledger_tasks),(SELECT count(*) FROM thread_asks)")
            .fetch_one(&self.case.store().pool).await.unwrap()
    }

    async fn dependencies(&self) -> WorkDependencies {
        self.case
            .store()
            .task_center_work(
                self.case.browser(),
                self.case.owner(),
                WorkSubject::Task { id: self.task.id },
            )
            .await
            .unwrap()
            .dependencies
    }
}

#[tokio::test]
async fn a_thread_answer_never_accepts_task_responsibility() {
    let f = Fixture::new().await;
    let ask = f.propose().await;
    let pending = ask.ask.handoff.unwrap();
    assert_eq!(pending.state, ThreadHandoffState::Proposed);
    assert_eq!(pending.responsible_conversation_id, f.source);
    f.receive().await;
    f.case
        .finish_turn_with_parts(&f.target, "prose-answer", &["I accept and will handle it."])
        .await;
    let answered = f
        .case
        .store()
        .thread_ask_status(&f.source_grant, &f.source, ask.ask.ask_id)
        .await
        .unwrap();
    assert_eq!(answered.state, ThreadAskState::Answered);
    assert_eq!(
        answered.handoff.unwrap().state,
        ThreadHandoffState::Proposed
    );
    assert!(answered
        .status_text
        .contains("Responsibility remains with the source"));
    let rows = f.dependencies().await.rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, "proposed");
    assert!(!rows[0].inferred);
    assert_eq!(
        rows[0].actor,
        ResponsibleParty::Thread {
            conversation_id: f.source.clone()
        }
    );
    f.case.finish().await;
}

#[tokio::test]
async fn explicit_receiver_acceptance_replays_once_and_tracks_the_canonical_task() {
    let f = Fixture::new().await;
    let ask = f.propose().await;
    let repeated = f.propose().await;
    assert!(!repeated.created);
    assert_eq!(repeated.ask.ask_id, ask.ask.ask_id);
    let receiver = f.receive().await;
    let before = f.counts().await;
    let request = f.accept(&receiver);
    let accepted = f
        .case
        .store()
        .respond_thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id, &request)
        .await
        .unwrap();
    assert_eq!(accepted.state, ThreadHandoffState::Accepted);
    assert_eq!(accepted.responsible_conversation_id, f.target);
    assert_eq!(accepted.receiver_task_id, Some(receiver.id));
    assert_eq!(
        accepted.completion_wake,
        orkestr_v2_contracts::ThreadHandoffCompletionWake::None
    );
    let again = f
        .case
        .store()
        .respond_thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id, &request)
        .await
        .unwrap();
    assert_eq!(accepted, again);
    assert_eq!(f.counts().await, before);
    let rows = f.dependencies().await.rows;
    assert_eq!(rows[0].state, "accepted");
    assert_eq!(
        rows[0].actor,
        ResponsibleParty::Thread {
            conversation_id: f.target.clone()
        }
    );
    let wrong = ThreadHandoffRespond {
        request_key: "different-decision".into(),
        ..request.clone()
    };
    assert_eq!(
        f.case
            .store()
            .respond_thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id, &wrong)
            .await,
        Err(ResourceError::Conflict("thread_handoff_decision_fixed"))
    );
    f.case
        .store()
        .ledger_agent_command(
            &f.target_ledger,
            &f.target,
            &envelope(
                "complete-receiver",
                LedgerCommand::TaskComplete(TaskComplete {
                    task_id: receiver.id,
                    expected_revision: Some(receiver.revision),
                    summary: "Synthetic report delivered".into(),
                    evidence: vec![Evidence {
                        kind: EvidenceKind::Test,
                        reference: "synthetic://handoff-result".into(),
                        sha256: None,
                        validation: "Synthetic report assertion passed".into(),
                    }],
                }),
            ),
        )
        .await
        .unwrap();
    assert_eq!(f.dependencies().await.rows[0].state, "fulfilled");
    let automatic_wakes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM ledger_system_continuations WHERE conversation_id=?",
    )
    .bind(f.source.to_string())
    .fetch_one(&f.case.store().pool)
    .await
    .unwrap();
    assert_eq!(
        automatic_wakes, 0,
        "receiver completion does not invent a source event wake"
    );
    let source = f
        .case
        .store()
        .ledger_task_detail(f.case.browser(), f.case.owner(), &f.task.id)
        .await
        .unwrap();
    assert_eq!(source.task.lifecycle, TaskLifecycle::Active);
    // A later source turn reuses the same logical handoff, rather than sending it twice.
    f.case.finish_turn(&f.source, "source-first-finished").await;
    f.case.running_turn(&f.source, "source-second").await;
    assert!(!f.propose().await.created);
    f.case.finish().await;
}

#[tokio::test]
async fn a_declined_handoff_allows_a_fresh_target_and_keeps_exact_replays() {
    let f = Fixture::new().await;
    let first = f.propose().await;
    f.case
        .run_queued_turn(&f.target, "receiver-declines-for-retarget")
        .await;
    f.case
        .store()
        .respond_thread_handoff(
            &f.target_grant,
            &f.target,
            first.ask.ask_id,
            &ThreadHandoffRespond {
                request_key: "decline-retarget".into(),
                expected_revision: 1,
                response: ThreadHandoffDecision::Decline {
                    reason: "Use the specialist thread".into(),
                },
            },
        )
        .await
        .unwrap();
    let other = f.case.conversation("alternative-research-receiver").await;
    f.case
        .store()
        .ledger_enroll(f.case.browser(), f.case.owner(), &other, true)
        .await
        .unwrap();
    let grant = f
        .case
        .store()
        .issue_thread_ask_grant(
            f.case.token(),
            f.case.owner(),
            &f.source,
            &ThreadAskGrantRequest {
                targets: Some(vec![f.target.clone(), other.clone()]),
            },
        )
        .await
        .unwrap()
        .grant;
    let request = ThreadAskRequest {
        request_key: "handoff-alternative".into(),
        target_conversation_id: other,
        ..f.request()
    };
    let second = f
        .case
        .store()
        .create_thread_ask(&grant, &f.source, &request, true)
        .await
        .unwrap();
    assert!(second.created);
    assert_ne!(second.ask.ask_id, first.ask.ask_id);
    let retry = f
        .case
        .store()
        .create_thread_ask(&grant, &f.source, &request, true)
        .await
        .unwrap();
    assert!(!retry.created);
    assert_eq!(retry.ask.ask_id, second.ask.ask_id);
    let original = f
        .case
        .store()
        .create_thread_ask(&grant, &f.source, &f.request(), true)
        .await
        .unwrap();
    assert!(!original.created);
    assert_eq!(original.ask.ask_id, first.ask.ask_id);
    assert_eq!(
        original.ask.handoff.unwrap().state,
        ThreadHandoffState::Declined
    );
    let conflicting = ThreadAskRequest {
        request_key: "different-active-handoff".into(),
        text: "A changed proposal".into(),
        ..f.request()
    };
    assert_eq!(
        f.case
            .store()
            .create_thread_ask(&grant, &f.source, &conflicting, true)
            .await,
        Err(ResourceError::Conflict("thread_handoff_already_proposed"))
    );
    f.case.finish().await;
}

#[tokio::test]
async fn declining_a_handoff_leaves_the_source_responsible_without_extra_work() {
    let f = Fixture::new().await;
    let ask = f.propose().await;
    f.case.run_queued_turn(&f.target, "receiver-declines").await;
    let before = f.counts().await;
    let request = ThreadHandoffRespond {
        request_key: "decline-report".into(),
        expected_revision: 1,
        response: ThreadHandoffDecision::Decline {
            reason: "This thread has no matching capability".into(),
        },
    };
    let declined = f
        .case
        .store()
        .respond_thread_handoff(&f.target_grant, &f.target, ask.ask.ask_id, &request)
        .await
        .unwrap();
    assert_eq!(declined.state, ThreadHandoffState::Declined);
    assert_eq!(declined.responsible_conversation_id, f.source);
    assert!(declined.receiver_task_id.is_none());
    assert_eq!(f.counts().await, before);
    assert_eq!(f.dependencies().await.rows[0].state, "declined");
    f.case.finish().await;
}
