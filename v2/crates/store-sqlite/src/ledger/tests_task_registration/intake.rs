use super::*;
use orkestr_v2_contracts::{MessageRequest, OwnerInputSource, ReplyTo};

async fn post(
    lab: &Lab,
    credential: &str,
    key: &str,
    text: &str,
    author: InputAuthor,
    source: Option<OwnerInputSource>,
    reply_to: Option<ReplyTo>,
) -> Uuid {
    lab.store()
        .admit_message_request(
            credential,
            lab.case.owner(),
            &lab.c,
            MessageRequest {
                client_message_id: key.into(),
                text: text.into(),
                reply_to,
                expected_provider_generation: None,
                continuation_source_run_id: None,
                author: Some(author),
                retry_of: None,
                whatsapp_ledger_reply: None,
                owner_input_source: source,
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
async fn task_registration_intake_uses_own_words_once_and_only_after_enrollment() {
    let lab = Lab::new().await;
    let a = lab.case.adapter();
    let owner = InputAuthor::Owner;
    let message = post(
        &lab,
        a,
        "owner-task",
        " [WhatsApp: Sample]\n\n  tAsK: Verify the fixture\nSuccess is recorded.",
        owner,
        None,
        None,
    )
    .await;
    assert_eq!(
        post(
            &lab,
            a,
            "owner-task",
            " [WhatsApp: Sample]\n\n  tAsK: Verify the fixture\nSuccess is recorded.",
            owner,
            None,
            None
        )
        .await,
        message
    );
    let web = lab.case.browser();
    post(
        &lab,
        web,
        &Uuid::new_v4().to_string(),
        "[Replying to Orkestr message: \"A sample quote\"]\n\n /TASK Log the check",
        owner,
        Some(OwnerInputSource::WebComposer),
        Some(ReplyTo {
            message_id: Some("example-web-reply".into()),
            author: None,
            sent_at: None,
            text: "A sample quote".into(),
            is_own_reply: true,
            unavailable: false,
        }),
    )
    .await;
    for (key, text, author) in [
        ("member", "Task: forged", InputAuthor::Member),
        ("relayed-agent", "Task: forged", InputAuthor::V1Agent),
        ("quoted-markdown", "> Task: quoted only", owner),
        (
            "quoted-adapter",
            "[WhatsApp: Sample]\n\n[Replying to Owner: \"Task: quoted only\"]\n\nThanks",
            owner,
        ),
        ("prefix-near-match", "/tasks verify", owner),
    ] {
        post(&lab, a, key, text, author, None, None).await;
    }
    let quote = ReplyTo {
        message_id: None,
        author: None,
        sent_at: None,
        text: "Task: quoted only".into(),
        is_own_reply: false,
        unavailable: false,
    };
    post(
        &lab,
        a,
        "quoted-context",
        "Thanks",
        owner,
        None,
        Some(quote),
    )
    .await;
    let other = lab.case.conversation("Unenrolled-fixture").await;
    lab.case
        .message(&other, "unrolled", "Task: ineligible", Some(owner), true)
        .await;
    lab.store().ledger_bind_owner_messages(100).await.unwrap();
    assert_eq!(lab.count("SELECT count(*) FROM ledger_tasks").await, 2);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_message_links WHERE origin='intake'")
            .await,
        2
    );
    let (title, acceptance): (String, String) =
        sqlx::query_as("SELECT title,acceptance FROM ledger_tasks WHERE number=1")
            .fetch_one(&lab.store().pool)
            .await
            .unwrap();
    assert_eq!(title, "Verify the fixture");
    assert_eq!(acceptance, "Verify the fixture\nSuccess is recorded.");
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_undo_uses_core_intake_and_is_idempotent() {
    let lab = Lab::new().await;
    let goal_id = goal(&lab, &lab.c, "Registration goal").await;
    let mut create = create("automatic");
    create.title = "Verify the fixture".into();
    create.registration = Some(TaskAutoRegistration {
        source_message_id: None,
        goal_id: Some(goal_id),
    });
    let receipt = lab
        .agent("auto", LedgerCommand::TaskCreate(create.clone()))
        .await
        .unwrap();
    let task = receipt.task.unwrap();
    let confirmation = receipt.registration_confirmation.unwrap();
    assert_eq!(
        confirmation,
        "Task T-1 registered: Verify the fixture -> Goal 1. Reply 'Not a task' to undo."
    );
    assert!(
        !lab.agent("auto-second-id", LedgerCommand::TaskCreate(create))
            .await
            .unwrap()
            .applied
    );
    let undo = LedgerCommand::TaskNotATask(TaskNotATask {
        task_id: task.id,
        expected_revision: task.revision,
        source_message_id: None,
    });
    assert!(matches!(
        lab.agent("forged-undo", undo.clone()).await,
        Err(ResourceError::Conflict("ledger_source_not_task_undo"))
    ));
    let quote = ReplyTo {
        message_id: Some("example-reply".into()),
        author: None,
        sent_at: None,
        text: confirmation,
        is_own_reply: true,
        unavailable: false,
    };
    let a = lab.case.adapter();
    let owner = InputAuthor::Owner;
    let first = post(
        &lab,
        a,
        "undo-one",
        "Not a task",
        owner,
        None,
        Some(quote.clone()),
    )
    .await;
    assert_eq!(
        post(
            &lab,
            a,
            "undo-one",
            "Not a task",
            owner,
            None,
            Some(quote.clone())
        )
        .await,
        first
    );
    post(&lab, a, "undo-two", "Not a task", owner, None, Some(quote)).await;
    assert!(!lab.owner("web-undo-after", undo).await.unwrap().applied);
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_tasks WHERE lifecycle='cancelled'")
            .await,
        1
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_message_links")
            .await,
        0
    );
    assert_eq!(
        lab.count("SELECT count(*) FROM ledger_task_goal_links")
            .await,
        0
    );
    assert_eq!(
        lab.count(
            "SELECT count(*) FROM ledger_events WHERE event='task.not_a_task' AND actor='owner'"
        )
        .await,
        1
    );
    lab.finish().await;
}

#[tokio::test]
async fn task_registration_unquoted_undo_uses_previous_accepted_reply() {
    let lab = Lab::new().await;
    let mut command = create("automatic");
    command.registration = Some(TaskAutoRegistration {
        source_message_id: None,
        goal_id: None,
    });
    let receipt = lab
        .agent("register", LedgerCommand::TaskCreate(command))
        .await
        .unwrap();
    let task = receipt.task.unwrap();
    let reply = receipt.registration_confirmation.unwrap();
    lab.case
        .finish_turn_with_reply(&lab.c, "turn-1", &reply)
        .await;
    lab.case
        .message(
            &lab.c,
            "unquoted-undo",
            "Not a task",
            Some(InputAuthor::Owner),
            true,
        )
        .await;
    assert_eq!(
        lab.detail(task.id).await.task.lifecycle,
        TaskLifecycle::Cancelled
    );
    lab.finish().await;
}
