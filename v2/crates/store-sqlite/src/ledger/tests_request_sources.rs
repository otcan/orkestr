//! Thread questions have one canonical request, one durable source and no
//! navigation side effects. These cases use only synthetic conversation data.
use super::tests_binding::choice;
use super::tests_fixture::*;
use super::*;
use orkestr_v2_contracts::{ConversationPost, ConversationPostAuthor, ConversationPostRequest};

pub(super) fn publish(request: RequestOpen) -> LedgerCommand {
    LedgerCommand::RequestPublish(RequestPublish {
        request,
        source: None,
    })
}

pub(super) async fn context(lab: &Lab, id: LedgerRequestId) -> RequestThreadContext {
    lab.store()
        .ledger_request_context(lab.case.browser(), lab.case.owner(), &lab.c, id)
        .await
        .unwrap()
}

pub(super) async fn post(lab: &Lab, key: &str, text: &str) -> ConversationPost {
    lab.store()
        .create_conversation_post(
            lab.case.browser(),
            lab.case.owner(),
            &lab.c,
            &ConversationPostRequest {
                request_key: key.into(),
                author: ConversationPostAuthor::Operator,
                label: None,
                text: text.into(),
                provider: None,
                model: None,
                reasoning_effort: None,
                include_needs_you_footer: false,
            },
        )
        .await
        .unwrap()
        .post
}

#[tokio::test]
async fn request_source_publication_is_atomic_and_replays_after_a_lost_ack() {
    let lab = Lab::new().await;
    let command = publish(choice("report-format", None));
    let before = lab.count("SELECT count(*) FROM messages").await;
    sqlx::raw_sql("CREATE TRIGGER synthetic_post_failure BEFORE INSERT ON conversation_posts BEGIN SELECT RAISE(ABORT,'synthetic failure'); END;")
        .execute(&lab.store().pool).await.unwrap();
    assert!(matches!(
        lab.agent("publish-1", command.clone()).await,
        Err(ResourceError::Unavailable)
    ));
    for table in [
        "ledger_requests",
        "ledger_request_sources",
        "ledger_events",
        "ledger_command_receipts",
        "conversation_posts",
    ] {
        assert_eq!(
            lab.count(&format!("SELECT count(*) FROM {table}")).await,
            0,
            "{table}"
        );
    }
    sqlx::query("DROP TRIGGER synthetic_post_failure")
        .execute(&lab.store().pool)
        .await
        .unwrap();
    let receipt = lab.agent("publish-1", command.clone()).await.unwrap();
    let id = receipt.request.as_ref().unwrap().id;
    let replay = lab.agent("publish-1", command.clone()).await.unwrap();
    assert!(replay.duplicate);
    assert_eq!(
        LedgerReceipt {
            duplicate: false,
            ..replay
        },
        receipt
    );
    assert!(!lab.agent("publish-retry", command).await.unwrap().applied);
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_request_sources")
            .await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM messages").await,
        before,
        "a question is not an owner input"
    );
    let found = context(&lab, id).await;
    let original = found.source_text.unwrap();
    assert!(original.contains("a: Benchmark") && original.contains("b: Robustness"));
    let author: String = sqlx::query_scalar("SELECT author FROM conversation_posts")
        .fetch_one(&lab.store().pool)
        .await
        .unwrap();
    assert_eq!(author, "agent");
    assert_eq!(found.source.unwrap().request_revision, 1);
    assert!(lab.count(ROLLBACK_0123_CHECK).await > 0);
    lab.finish().await;
}

#[tokio::test]
async fn request_source_repair_keeps_answer_revision_and_message_history() {
    let lab = Lab::new().await;
    let task = lab.task("report").await;
    let request = lab.open("legacy-open", ask("address", None)).await;
    let original = post(
        &lab,
        "old-question",
        "Which value for address?\nThe report needs a shipping address.",
    )
    .await;
    lab.owner("answer", respond(request.id, 1, text("Example street 1")))
        .await
        .unwrap();
    let before = context(&lab, request.id).await.item.request;
    assert_eq!(
        before.answer.as_ref().unwrap().value,
        text("Example street 1")
    );
    let continuations_before = lab.count("SELECT count(*) FROM ledger_continuations").await;
    let repair = LedgerCommand::RequestAttachSource(RequestAttachSource {
        request_id: request.id,
        expected_request_revision: 1,
        source: RequestSourceRef {
            kind: RequestSourceKind::Post,
            id: original.id,
        },
        task_id: None,
    });
    let mut link = match repair.clone() {
        LedgerCommand::RequestAttachSource(command) => command,
        _ => unreachable!(),
    };
    link.task_id = Some(task);
    assert!(matches!(
        lab.agent(
            "task-link-must-be-explicit",
            LedgerCommand::RequestAttachSource(link)
        )
        .await,
        Err(ResourceError::Conflict(
            "ledger_request_link_requires_owner"
        ))
    ));
    assert!(lab.agent("repair", repair.clone()).await.unwrap().applied);
    assert!(!lab.agent("repair-again", repair).await.unwrap().applied);
    let after = context(&lab, request.id).await.item.request;
    assert_eq!(after, before);
    assert_eq!(after.state, RequestState::Satisfied);
    assert_eq!(after.answer, before.answer);
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_continuations").await,
        continuations_before
    );
    let mut changed = ask("address", None);
    changed.question = "Which replacement address?".into();
    assert!(matches!(
        lab.agent(
            "adopt-revised",
            LedgerCommand::RequestPublish(RequestPublish {
                request: changed,
                source: Some(RequestSourceRef {
                    kind: RequestSourceKind::Post,
                    id: original.id
                }),
            })
        )
        .await,
        Err(ResourceError::Conflict("ledger_adoption_changes_request"))
    ));
    assert_eq!(context(&lab, request.id).await.item.request, after);
    lab.agent("complete", complete(task)).await.unwrap();
    assert!(
        !lab.agent("completed-task-retry", publish(ask("address", None)))
            .await
            .unwrap()
            .applied
    );
    assert_eq!(context(&lab, request.id).await.item.request, after);
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn request_source_adopts_existing_question_and_never_resends_unlinked_requests() {
    let lab = Lab::new().await;
    let original = post(
        &lab,
        "already-asked",
        "Which value for timezone?\nUse the deployment timezone.",
    )
    .await;
    let question = ask("timezone", None);
    let command = LedgerCommand::RequestPublish(RequestPublish {
        request: question.clone(),
        source: Some(RequestSourceRef {
            kind: RequestSourceKind::Post,
            id: original.id,
        }),
    });
    let receipt = lab.agent("adopt", command.clone()).await.unwrap();
    assert!(!lab.agent("adopt-again", command).await.unwrap().applied);
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        1
    );
    assert_eq!(
        context(&lab, receipt.request.unwrap().id).await.source_text,
        Some(original.text)
    );
    let legacy = ask("legacy", None);
    lab.open("legacy", legacy.clone()).await;
    assert!(matches!(
        lab.agent("no-resend", publish(legacy)).await,
        Err(ResourceError::Conflict(
            "ledger_existing_request_needs_source"
        ))
    ));
    let unrelated = post(&lab, "unrelated", "An unrelated update.").await;
    assert!(matches!(
        lab.agent(
            "wrong-source",
            LedgerCommand::RequestPublish(RequestPublish {
                request: ask("new-question", None),
                source: Some(RequestSourceRef {
                    kind: RequestSourceKind::Post,
                    id: unrelated.id
                }),
            })
        )
        .await,
        Err(ResourceError::Conflict("ledger_question_not_in_source"))
    ));
    assert_eq!(lab.count("SELECT count(*) FROM ledger_requests").await, 2);
    lab.finish().await;
}

#[tokio::test]
async fn request_source_reads_old_question_directly_without_writes_or_cross_thread_access() {
    let lab = Lab::new().await;
    let request = lab
        .agent("publish", publish(ask("address", None)))
        .await
        .unwrap()
        .request
        .unwrap();
    let source = context(&lab, request.id).await;
    for index in 0..55 {
        post(
            &lab,
            &format!("later-{index}"),
            "Later conversation update.",
        )
        .await;
    }
    let counts = (
        lab.count("SELECT count(*) FROM messages").await,
        lab.count("SELECT count(*) FROM ledger_events").await,
        lab.count("SELECT count(*) FROM ledger_responses").await,
    );
    assert_eq!(context(&lab, request.id).await, source);
    assert_eq!(context(&lab, request.id).await, source);
    assert_eq!(
        counts,
        (
            lab.count("SELECT count(*) FROM messages").await,
            lab.count("SELECT count(*) FROM ledger_events").await,
            lab.count("SELECT count(*) FROM ledger_responses").await
        )
    );
    let other = lab.case.conversation("Other-synthetic-conversation").await;
    assert!(matches!(
        lab.store()
            .ledger_request_context(lab.case.browser(), lab.case.owner(), &other, request.id)
            .await,
        Err(ResourceError::NotFound)
    ));
    assert!(lab
        .store()
        .ledger_request_context("invalid", lab.case.owner(), &lab.c, request.id)
        .await
        .is_err());
    let foreign = RequestSourceRef {
        kind: RequestSourceKind::Post,
        id: source.source.unwrap().reference.id,
    };
    let grant = lab.case.grant(&other).await;
    lab.case.running_turn(&other, "other-turn").await;
    lab.store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &other, true)
        .await
        .unwrap();
    assert!(matches!(
        lab.store()
            .ledger_agent_command(
                &grant,
                &other,
                &env(
                    "foreign-source",
                    LedgerCommand::RequestPublish(RequestPublish {
                        request: ask("address", None),
                        source: Some(foreign),
                    })
                )
            )
            .await,
        Err(ResourceError::Conflict(
            "ledger_question_source_unavailable"
        ))
    ));
    lab.finish().await;
}

#[tokio::test]
async fn request_source_adopts_accepted_result_and_respects_removed_payloads() {
    let lab = Lab::new().await;
    let question = "Which value for address?";
    lab.case
        .finish_turn_with_parts(&lab.c, "question", &[question])
        .await;
    let page = lab
        .store()
        .accepted_results_authenticated(lab.case.browser(), &lab.c, 0, 10)
        .await
        .unwrap();
    let result = page.results.last().unwrap();
    let source = RequestSourceRef {
        kind: RequestSourceKind::Result,
        id: Uuid::parse_str(&result.completion_event_id.to_string()).unwrap(),
    };
    lab.case.running_turn(&lab.c, "adopt-turn").await;
    let request = lab
        .agent(
            "adopt-result",
            LedgerCommand::RequestPublish(RequestPublish {
                request: ask("address", None),
                source: Some(source.clone()),
            }),
        )
        .await
        .unwrap()
        .request
        .unwrap();
    let original = context(&lab, request.id).await;
    assert_eq!(original.source.unwrap().reference, source);
    assert_eq!(original.source_text.as_deref(), Some(question));
    assert_eq!(
        lab.count("SELECT count(*) FROM conversation_posts").await,
        0
    );
    lab.store()
        .remove_provider_payload(
            lab.case.owner(),
            &lab.c,
            result.payload_id.as_ref().unwrap(),
        )
        .await
        .unwrap();
    let unavailable = context(&lab, request.id).await;
    assert!(unavailable.source.is_some());
    assert!(
        unavailable.source_text.is_none(),
        "never synthesize missing original text from request fields"
    );
    assert_eq!(unavailable.item.request.state, RequestState::Open);
    lab.finish().await;
}
