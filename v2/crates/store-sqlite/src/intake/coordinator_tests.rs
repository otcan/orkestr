use super::*;
use crate::production_runtime::ledger_fixture::LedgerCase;
use orkestr_v2_contracts::ledger::{WhatsappLedgerItem, WhatsappLedgerReply};
use orkestr_v2_contracts::{MessageRequest, OwnerInputSource};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

fn seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn request(key: &str, text: &str) -> MessageRequest {
    serde_json::from_value(json!({
        "client_message_id": key, "text": text, "author": "owner"
    }))
    .unwrap()
}

fn web_request(key: &str, text: &str) -> MessageRequest {
    let mut input = request(key, text);
    input.owner_input_source = Some(OwnerInputSource::WebComposer);
    input
}

async fn post(
    case: &LedgerCase,
    store: &Store,
    credential: &str,
    conversation: &ConversationId,
    request: MessageRequest,
) -> Admission {
    store
        .admit_message_request(credential, case.owner(), conversation, request, None)
        .await
        .unwrap()
}

async fn disposition(store: &Store, receipt: &Receipt) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT i.state,r.reason FROM reasoning_inbox i
         LEFT JOIN owner_input_retirements r ON r.event_id=i.event_id WHERE i.event_id=?",
    )
    .bind(receipt.event_id.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap()
}

fn pin(case: &LedgerCase, session: Uuid) -> (Store, PathBuf) {
    let pin_dir = case.database().with_file_name("pin");
    fs::create_dir(&pin_dir).unwrap();
    let uid = fs::metadata(&pin_dir).unwrap().uid();
    let path = pin_dir.join("coordinator-pin.json");
    fs::write(
        &path,
        json!({
            "conversation_id": case.home(), "session": session, "display": "Coordinator · Example",
            "heartbeat_uid": uid
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    (
        case.store()
            .clone()
            .with_coordinator_fixture(path.clone(), uid),
        path,
    )
}

fn heartbeat_path(case: &LedgerCase) -> PathBuf {
    case.database().with_file_name("coordinator-attached.json")
}

fn beat(case: &LedgerCase, session: Uuid, now: u64, expiry: u64) {
    let path = heartbeat_path(case);
    fs::write(
        &path,
        json!({
            "session": session, "refreshed_at": now, "live_until": expiry
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
}

#[tokio::test]
async fn coordinator_retires_web_and_whatsapp_without_losing_accepted_history() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, _) = pin(&case, session);
    let now = seconds();
    beat(&case, session, now, now + 120);
    let web = web_request(&Uuid::new_v4().to_string(), "typed on the web");
    let wa = request("adapter-owner", "typed on WhatsApp");
    let expected = Some(InputDisposition::CoordinatorAttached);
    let mut receipts = Vec::new();
    for (credential, input, source) in [
        (case.browser(), web.clone(), "web_composer"),
        (case.adapter(), wa.clone(), "whatsapp_adapter"),
    ] {
        let admission = post(&case, &store, credential, case.home(), input).await;
        assert_eq!(admission.receipt.disposition, expected);
        assert_eq!(
            disposition(&store, &admission.receipt).await,
            ("retired".into(), Some("coordinator_attached".into()))
        );
        let recorded: String = sqlx::query_scalar(
            "SELECT owner_input_source FROM message_request_sources WHERE message_id=?",
        )
        .bind(admission.receipt.message_id.to_string())
        .fetch_one(&store.pool)
        .await
        .unwrap();
        assert_eq!(recorded, source);
        receipts.push(admission.receipt);
    }

    // Same predicates as the coordinator watcher, with no inbox-state filter.
    let accepted: Vec<(i64, String, String)> = sqlx::query_as(
        "SELECT m.sequence,e.occurred_at,m.text FROM messages m JOIN events e ON e.message_id=m.id
         AND e.kind='message_accepted' WHERE m.conversation_id=? AND m.actor_kind='owner'
         AND m.sequence>? ORDER BY m.sequence",
    )
    .bind(case.home().to_string())
    .bind(0)
    .fetch_all(&store.pool)
    .await
    .unwrap();
    assert_eq!(
        accepted
            .iter()
            .map(|(seq, _, text)| (*seq, text.as_str()))
            .collect::<Vec<_>>(),
        [
            (receipts[0].sequence, web.text.as_str()),
            (receipts[1].sequence, wa.text.as_str())
        ]
    );
    let page = store
        .snapshot(case.owner(), case.home(), 0, 100)
        .await
        .unwrap();
    assert!(page
        .messages
        .iter()
        .all(|message| message.origin.as_deref() == Some("coordinator_attached")));
    assert_eq!(page.messages.len(), 2);

    for response in &receipts {
        let request = json!({
            "request_key": "old-client-window", "input_message_id": response.message_id,
            "input_event_id": response.event_id,
            "input_request_key": if response == &receipts[0] { &web.client_message_id } else { &wa.client_message_id },
            "expected_generation": 0, "window_id": null, "predecessor_window_id": null
        });
        assert!(matches!(
            store
                .admit_execution_window_authenticated(
                    case.browser(),
                    case.home(),
                    &serde_json::from_value(request).unwrap()
                )
                .await,
            Err(orkestr_v2_application::runtime::RuntimeStoreError::Fenced)
        ));
    }
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs")
        .fetch_one(&store.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0);

    std::fs::remove_file(heartbeat_path(&case)).unwrap();
    for ((credential, input), original) in [(case.browser(), web), (case.adapter(), wa)]
        .into_iter()
        .zip(receipts)
    {
        let replay = post(&case, &store, credential, case.home(), input).await;
        assert!(replay.duplicate);
        assert_eq!(replay.receipt, original);
    }
    case.finish().await;
}

#[tokio::test]
async fn needs_you_requires_scoped_answers_from_coordinator_routed_chat() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, _) = pin(&case, session);
    let now = seconds();
    beat(&case, session, now, now + 120);
    let blocking = Uuid::new_v4().to_string();
    let optional = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO ledger_requests(id,owner_id,conversation_id,number,request_key,kind,question,
           after_answer,blocking,state,revision,delivery,created_ms,updated_ms)
         VALUES(?1,?3,?4,1,'sample-address','information','Which address?','Continue the sample.',
           1,'open',1,'web_only',?5,?5),
          (?2,?3,?4,2,'sample-title','information','Which title?','Continue the sample.',
           0,'open',1,'web_only',?5,?5)",
    )
    .bind(&blocking)
    .bind(&optional)
    .bind(case.owner().to_string())
    .bind(case.home().to_string())
    .bind(now as i64 * 1000 - 1)
    .execute(&store.pool)
    .await
    .unwrap();

    let note = request(
        "sample-peer-note",
        "[WhatsApp: Example]\n\nName: [Peer note pn-example]\n\nStatus update",
    );
    assert_eq!(
        post(&case, &store, case.adapter(), case.home(), note)
            .await
            .receipt
            .disposition,
        None
    );
    let snapshot = store
        .ledger_needs_you(case.browser(), case.owner())
        .await
        .unwrap();
    assert_eq!((snapshot.items.len(), snapshot.total), (2, 2));

    let reply = request("sample-owner-chat", "Use the sample address.");
    assert_eq!(
        post(&case, &store, case.adapter(), case.home(), reply)
            .await
            .receipt
            .disposition,
        Some(InputDisposition::CoordinatorAttached)
    );
    let snapshot = store
        .ledger_needs_you(case.browser(), case.owner())
        .await
        .unwrap();
    assert_eq!((snapshot.items.len(), snapshot.total), (2, 2));

    let words = "2 Use the sample title.";
    let mut scoped = request("sample-scoped-chat", words);
    scoped.whatsapp_ledger_reply = Some(WhatsappLedgerReply {
        text: words.into(),
        items: vec![WhatsappLedgerItem {
            number: 2,
            revision: 1,
        }],
        quoted: false,
    });
    assert_eq!(
        post(&case, &store, case.adapter(), case.home(), scoped)
            .await
            .receipt
            .disposition,
        Some(InputDisposition::CoordinatorAttached)
    );
    let snapshot = store
        .ledger_needs_you(case.browser(), case.owner())
        .await
        .unwrap();
    assert_eq!((snapshot.items.len(), snapshot.total), (1, 1));
    assert_eq!(snapshot.items[0].request.id.to_string(), blocking);
    case.finish().await;
}

#[tokio::test]
async fn coordinator_retires_web_replies_with_the_stored_quote() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, _) = pin(&case, session);
    let now = seconds();
    beat(&case, session, now, now + 120);
    let original = post(
        &case,
        &store,
        case.adapter(),
        case.home(),
        request("original", "Original question"),
    )
    .await
    .receipt
    .message_id
    .to_string();
    let mut reply = web_request(&Uuid::new_v4().to_string(), "Browser reply");
    reply.reply_to = Some(serde_json::from_value(json!({"message_id": original})).unwrap());
    let admission = post(&case, &store, case.browser(), case.home(), reply.clone()).await;
    assert_eq!(
        admission.receipt.disposition,
        Some(InputDisposition::CoordinatorAttached)
    );
    assert_eq!(
        disposition(&store, &admission.receipt).await,
        ("retired".into(), Some("coordinator_attached".into()))
    );
    let page = store
        .snapshot(case.owner(), case.home(), 0, 100)
        .await
        .unwrap();
    let message = page.messages.last().unwrap();
    assert_eq!(message.origin.as_deref(), Some("coordinator_attached"));
    assert_eq!(
        message.text,
        format!("[Replying to your message: \"Original question\"] [quoted message id: {original}]\n\nBrowser reply")
    );
    let quote = message.reply_to.as_ref().unwrap();
    assert_eq!(quote.message_id.as_deref(), Some(original.as_str()));
    assert_eq!(quote.author.as_deref(), Some("owner"));
    assert_eq!(quote.text, "Original question");

    std::fs::remove_file(heartbeat_path(&case)).unwrap();
    let replay = post(&case, &store, case.browser(), case.home(), reply).await;
    assert!(replay.duplicate);
    assert_eq!(replay.receipt, admission.receipt);
    case.finish().await;
}

#[tokio::test]
async fn coordinator_fails_open_for_overlong_heartbeats() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, _) = pin(&case, session);
    let now = seconds();
    for (key, refreshed_at, live_until) in [
        ("far-future", now, u64::MAX),
        ("overlong-lease", now - 600, now + 120),
    ] {
        beat(&case, session, refreshed_at, live_until);
        assert_eq!(store.coordinator_label(case.home()).await, None, "{key}");
        let admission = post(
            &case,
            &store,
            case.adapter(),
            case.home(),
            request(key, "normally queued"),
        )
        .await;
        assert_eq!(admission.receipt.disposition, None, "{key}");
        assert_eq!(
            disposition(&store, &admission.receipt).await,
            ("queued".into(), None),
            "{key}"
        );
    }

    let now = seconds();
    beat(&case, session, now, now + 600);
    assert_eq!(
        store.coordinator_label(case.home()).await.as_deref(),
        Some("Coordinator · Example")
    );
    case.finish().await;
}

#[tokio::test]
async fn coordinator_excludes_notes_timers_results_continuations_and_agents() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, _) = pin(&case, session);
    let now = seconds();
    beat(&case, session, now, now + 120);
    let web_key = Uuid::new_v4().to_string();
    let mut agent = request("agent", "a relayed agent's text");
    agent.author = Some(InputAuthor::V1Agent);
    let mut untyped_timer = request("adapter-timer", "[Orkestr timer] synthetic");
    untyped_timer.author = None;
    let mut automatic = request("automatic", "automatic result");
    automatic.expected_provider_generation = Some(0);
    let mut bearer_hint = request(&Uuid::new_v4().to_string(), "an API client");
    bearer_hint.owner_input_source = Some(OwnerInputSource::WebComposer);
    let mut browser_hint = request(&Uuid::new_v4().to_string(), "a browser helper");
    browser_hint.owner_input_source = Some(OwnerInputSource::WhatsappAdapter);
    let legacy_adapter = request(&Uuid::new_v4().to_string(), "a password-backed relay");
    for (credential, input) in [
        (
            case.adapter(),
            request(
                "operator-note",
                "[Operator note (not typed by Example)]\n\nStatus update",
            ),
        ),
        (
            case.adapter(),
            request(
                "peer-note",
                "[WhatsApp: Example]\n\nName: [Peer note pn-example]\n\nStatus update",
            ),
        ),
        (
            case.browser(),
            web_request(
                &web_key,
                "[Note from thread Example (abcd), not typed by Example]\n\nUpdate",
            ),
        ),
        (
            case.adapter(),
            request(
                "host-result",
                "Host tool result for operation example\n\nDone",
            ),
        ),
        (
            case.adapter(),
            request(
                "mixed-burst",
                "[2 messages arrived together and are delivered as one turn.]\n\nOwner: hello\n\n[Peer note pn-example]\n\nUpdate",
            ),
        ),
        (case.adapter(), request("timer:claim", "Timer occurrence")),
        (case.adapter(), untyped_timer),
        (
            case.adapter(),
            request("ledger:continuation", "ledger answer continuation"),
        ),
        (
            case.adapter(),
            request("ledger-system:continuation", "ledger system continuation"),
        ),
        (case.adapter(), automatic),
        (case.adapter(), agent),
        (case.token(), bearer_hint),
        (case.browser(), browser_hint),
        (case.browser(), legacy_adapter),
    ] {
        let key = input.client_message_id.clone();
        let admission = post(&case, &store, credential, case.home(), input).await;
        assert_eq!(admission.receipt.disposition, None, "{key}");
        assert_eq!(
            disposition(&store, &admission.receipt).await,
            ("queued".into(), None),
            "{key}"
        );
    }
    case.finish().await;
}

#[tokio::test]
async fn coordinator_fails_open_and_keeps_the_first_intake_decision() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, config) = pin(&case, session);
    let heartbeat = heartbeat_path(&case);
    let now = seconds();
    let check = |input| post(&case, &store, case.adapter(), case.home(), input);
    let missing = request("missing", "normally queued");
    let initial = check(missing.clone()).await;
    assert_eq!(
        disposition(&store, &initial.receipt).await,
        ("queued".into(), None)
    );
    std::fs::create_dir(&heartbeat).unwrap();
    assert_eq!(
        check(request("non-file", "normally queued"))
            .await
            .receipt
            .disposition,
        None
    );
    std::fs::remove_dir(&heartbeat).unwrap();
    std::fs::write(&heartbeat, "{malformed").unwrap();
    assert_eq!(
        check(request("malformed", "normally queued"))
            .await
            .receipt
            .disposition,
        None
    );
    beat(&case, session, now, now);
    assert_eq!(
        check(request("expired", "normally queued"))
            .await
            .receipt
            .disposition,
        None
    );
    beat(&case, Uuid::new_v4(), now, now + 120);
    assert_eq!(
        check(request("wrong-session", "normally queued"))
            .await
            .receipt
            .disposition,
        None
    );
    beat(&case, session, now, now + 120);
    let replay = check(missing).await;
    assert!(replay.duplicate);
    assert_eq!(replay.receipt, initial.receipt);
    let other = case.conversation("Unpinned").await;
    assert_eq!(
        post(
            &case,
            &store,
            case.adapter(),
            &other,
            request("other", "normally queued")
        )
        .await
        .receipt
        .disposition,
        None
    );
    assert_eq!(
        post(
            &case,
            case.store(),
            case.adapter(),
            case.home(),
            request("unconfigured", "normally queued")
        )
        .await
        .receipt
        .disposition,
        None
    );
    let check_pin = async |key| {
        let admission = check(request(key, "normally queued")).await;
        assert_eq!(admission.receipt.disposition, None, "{key}");
        assert_eq!(
            disposition(&store, &admission.receipt).await,
            ("queued".into(), None),
            "{key}"
        );
    };
    let saved_pin = config.with_file_name("saved-pin.json");
    std::fs::rename(&config, &saved_pin).unwrap();
    check_pin("no-pin").await;
    std::fs::create_dir(&config).unwrap();
    check_pin("pin-is-directory").await;
    std::fs::remove_dir(&config).unwrap();
    std::os::unix::fs::symlink(&saved_pin, &config).unwrap();
    check_pin("pin-is-symlink-to-valid-pin").await;
    std::fs::remove_file(&config).unwrap();
    std::fs::remove_file(saved_pin).unwrap();
    std::fs::remove_dir(config.parent().unwrap()).unwrap();
    check_pin("no-pin-directory").await;
    case.finish().await;
}

#[tokio::test]
async fn terminal_routes_to_live_coordinator_without_granting_ledger_provenance() {
    let case = LedgerCase::new().await;
    let session = Uuid::new_v4();
    let (store, _) = pin(&case, session);
    let now = seconds();
    beat(&case, session, now, now + 120);
    let cli = |text| request(&format!("cli-attach-{}", Uuid::new_v4()), text);
    let input = cli("check my progress");
    let first = post(&case, &store, case.browser(), case.home(), input.clone()).await;
    assert_eq!(
        first.receipt.disposition,
        Some(InputDisposition::CoordinatorAttached)
    );
    assert_eq!(
        disposition(&store, &first.receipt).await,
        ("retired".into(), Some("coordinator_attached".into()))
    );
    let source: Option<String> = sqlx::query_scalar(
        "SELECT owner_input_source FROM message_request_sources WHERE message_id=?",
    )
    .bind(first.receipt.message_id.to_string())
    .fetch_one(&store.pool)
    .await
    .unwrap();
    assert!(source.is_none());
    for (credential, other) in [
        (case.token(), cli("generic API")),
        (
            case.browser(),
            request("cli-attach-not-a-uuid", "generic API"),
        ),
        (
            case.browser(),
            cli("[Operator note (not typed by Example)]\n\nExample"),
        ),
    ] {
        let saved = post(&case, &store, credential, case.home(), other).await;
        assert!(saved.receipt.disposition.is_none());
    }
    beat(&case, session, now - 90, now - 20);
    let replay = post(&case, &store, case.browser(), case.home(), input).await;
    assert_eq!(replay.receipt.message_id, first.receipt.message_id);
    assert_eq!(replay.receipt.disposition, first.receipt.disposition);
    let fallback = post(&case, &store, case.browser(), case.home(), cli("new work")).await;
    assert!(fallback.receipt.disposition.is_none());
    case.finish().await;
}
