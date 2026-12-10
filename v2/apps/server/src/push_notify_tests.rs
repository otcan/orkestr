//! The "needs you" journey with a synthetic push transport (a local service
//! behind the sender's injected resolver and connector), never a real push
//! service or phone: work blocked -> one push -> the owner sees the pending
//! item -> approves -> work may resume. Real phone delivery is a separate,
//! manual check.
use super::*;
use crate::push_send::tests::{probe, service, LOOPBACK};
use orkestr_v2_contracts::{
    ConversationId, ConversationInput, OwnerId, RestrictedApprovalDecision,
    RestrictedApprovalScope, RestrictedApprovalState, RestrictedDecider, RestrictedDecision,
    RestrictedPolicy, RestrictedThreadUpdate,
};
use orkestr_v2_store_sqlite::{
    browser_devices::DevicePolicy, push_subscriptions::PushSubscription,
};

#[path = "push_notify_regression_tests.rs"]
mod regressions;

const HASH: &str = "synthetic-hash";
const T0: i64 = 1_900_000_000_000;
const SECOND: i64 = 1000;
const CREATED: &str = "HTTP/1.1 201 Created\r\n\r\n";
const UNAVAILABLE: &str = "HTTP/1.1 503 Service Unavailable\r\n\r\n";

struct Journey {
    root: std::path::PathBuf,
    store: Store,
    owner: OwnerId,
    token: String,
    conversation: ConversationId,
    session: String,
    push: Push,
}

async fn journey() -> Journey {
    let root = std::env::temp_dir().join(format!("push-notify-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    store.setup("synthetic-owner", HASH).await.unwrap();
    let owner = store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    // A remembered phone that opted in to notifications.
    let token = format!("browser:{}", uuid::Uuid::new_v4().simple());
    store
        .save_verified_device_session(&token, &owner, HASH, "Phone", DevicePolicy::default())
        .await
        .unwrap()
        .unwrap();
    assert!(store
        .set_push_subscription(
            &owner,
            &token,
            &PushSubscription {
                endpoint: format!("https://{}/send/needs-you", crate::push_send::tests::HOST),
                p256dh: "synthetic-p256dh".into(),
                auth: "synthetic-auth".into(),
            },
        )
        .await
        .unwrap());
    // A restricted conversation whose actions may need the owner's approval.
    let (summary, _) = store
        .create_conversation_authenticated(
            &token,
            &ConversationInput {
                client_request_id: "needs-you-journey".into(),
                name: "Restricted errands".into(),
            },
        )
        .await
        .unwrap();
    let conversation = summary.conversation_id;
    let workspace = root.join("workspace");
    fs::create_dir(&workspace).unwrap();
    let policy: RestrictedPolicy = serde_json::from_value(serde_json::json!({
        "workspace": workspace.to_str().unwrap(),
        "endpoint": "synthetic",
    }))
    .unwrap();
    store
        .update_restricted_thread(
            &token,
            &owner,
            &conversation,
            &RestrictedThreadUpdate {
                expected_revision: 0,
                enabled: true,
                policy,
            },
        )
        .await
        .unwrap();
    // The runner's view of the thread carries its approval session.
    let session = store
        .restricted_enabled_threads()
        .await
        .unwrap()
        .into_iter()
        .find(|thread| thread.conversation_id == conversation)
        .unwrap()
        .session_id;
    let push = Push::configure(&root, Some("on"), Some(crate::push_send::tests::HOST))
        .unwrap()
        .unwrap();
    Journey {
        root,
        store,
        owner,
        token,
        conversation,
        session,
        push,
    }
}

impl Journey {
    /// The restricted runner stops and asks: work is blocked on this row.
    async fn block(&self, action: &str) -> String {
        let audit = self
            .store
            .restricted_audit_begin(
                &self.conversation,
                &self.session,
                action,
                "{}",
                RestrictedDecision::Ask,
                RestrictedDecider::Policy,
                None,
            )
            .await
            .unwrap();
        self.store
            .restricted_approval_create(
                &self.conversation,
                &self.session,
                audit,
                action,
                "Synthetic action",
                None,
                600_000,
            )
            .await
            .unwrap()
    }
    async fn decide(&self, id: &str, approve: bool) {
        self.store
            .decide_restricted_approval(
                &self.token,
                &self.owner,
                &self.conversation,
                id,
                &RestrictedApprovalDecision {
                    approve,
                    scope: RestrictedApprovalScope::Once,
                },
            )
            .await
            .unwrap();
    }
    async fn subscribe(&self) {
        assert!(self
            .store
            .set_push_subscription(
                &self.owner,
                &self.token,
                &PushSubscription {
                    endpoint: format!("https://{}/send/needs-you", crate::push_send::tests::HOST),
                    p256dh: "synthetic-p256dh".into(),
                    auth: "synthetic-auth".into(),
                },
            )
            .await
            .unwrap());
    }
    /// Move an approval's creation time (a late insert or a clock step back).
    async fn created_at(&self, id: &str, at: i64) {
        let pool = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(self.root.join("core.sqlite3")),
        )
        .await
        .unwrap();
        sqlx::query("UPDATE restricted_approvals SET created_at_ms=? WHERE id=?")
            .bind(at)
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }
    async fn created(&self, id: &str) -> i64 {
        self.store
            .pending_approvals_after(None, 100)
            .await
            .unwrap()
            .into_iter()
            .find(|approval| approval.id == id)
            .unwrap()
            .created_at_ms
    }
    fn done(self) {
        fs::remove_dir_all(self.root).unwrap();
    }
}

fn notifier(j: &Journey, port: u16) -> Notifier {
    Notifier::new(probe(vec![LOOPBACK], port, true).sender, &j.root)
}
fn sent(seen: &std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> usize {
    seen.lock().unwrap().len()
}

#[tokio::test]
async fn an_approval_is_retried_until_accepted_and_never_replayed() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(UNAVAILABLE), Some(CREATED), Some(CREATED)]).await;
    let first = notifier(&j, port);
    // Work is blocked: the owner must approve.
    let id = j.block("send_message").await;
    let round = first.round(&j.push, &j.store, T0).await.unwrap();
    assert_eq!(round.retrying, [(id.clone(), Unsent::Failed)]);
    assert!(
        round.accepted.is_empty(),
        "a failed send is not reported as an alert"
    );
    assert_eq!(
        first.entry(&id),
        Some(Entry::Waiting {
            attempts: 1,
            next_ms: T0 + OWNER_QUIET_MS,
            last: Some(Unsent::Failed)
        })
    );
    // The usual first retry would be due, but the quiet period survives a restart.
    let restarted = notifier(&j, port);
    assert_eq!(
        restarted
            .round(&j.push, &j.store, T0 + 31 * SECOND)
            .await
            .unwrap(),
        Round::default()
    );
    assert_eq!(sent(&seen), 1);
    // The retry is accepted once the quiet period ends.
    let round = restarted
        .round(&j.push, &j.store, T0 + OWNER_QUIET_MS)
        .await
        .unwrap();
    assert_eq!(round.accepted, std::slice::from_ref(&id));
    assert_eq!(sent(&seen), 2);
    let head = seen.lock().unwrap()[1].clone();
    assert!(head.contains("Content-Length: 0"), "payload-free");
    assert!(!head.contains("Synthetic action") && !head.contains(&j.conversation.to_string()));
    // A restart (new notifier, same home) never replays an accepted alert.
    let restarted = notifier(&j, port);
    assert_eq!(
        restarted
            .round(&j.push, &j.store, T0 + 600 * SECOND)
            .await
            .unwrap(),
        Round::default()
    );
    assert_eq!(sent(&seen), 2);
    // Back in the app (signed in): the pending item names its conversation.
    let pending = j.store.owner_pending_approvals(&j.owner, 10).await.unwrap();
    assert_eq!(
        (pending[0].id.as_str(), &pending[0].conversation_id),
        (id.as_str(), &j.conversation)
    );
    // The owner approves; the blocked runner sees it and continues.
    j.decide(&id, true).await;
    assert_eq!(
        j.store.restricted_approval_status(&id).await.unwrap().state,
        RestrictedApprovalState::Approved
    );
    assert_eq!(
        restarted
            .round(&j.push, &j.store, T0 + 700 * SECOND)
            .await
            .unwrap(),
        Round::default()
    );
    assert_eq!(
        restarted.entry(&id),
        None,
        "a resolved approval leaves the state"
    );
    assert_eq!(sent(&seen), 2);
    j.done();
}

#[tokio::test]
async fn without_a_device_the_approval_waits_until_one_opts_in() {
    let j = journey().await;
    assert!(j
        .store
        .delete_push_subscription(&j.owner, &j.token)
        .await
        .unwrap());
    let (port, seen) = service(vec![Some(CREATED)]).await;
    let n = notifier(&j, port);
    let id = j.block("x").await;
    let round = n.round(&j.push, &j.store, T0).await.unwrap();
    assert_eq!(round.retrying, [(id.clone(), Unsent::NoTarget)]);
    assert_eq!(sent(&seen), 0);
    j.subscribe().await;
    let round = n
        .round(&j.push, &j.store, T0 + OWNER_QUIET_MS)
        .await
        .unwrap();
    assert_eq!(round.accepted, [id]);
    assert_eq!(sent(&seen), 1);
    j.done();
}

#[tokio::test]
async fn an_unavailable_server_key_is_retried() {
    let j = journey().await;
    // A key file readable by others is refused, so the key is unavailable.
    let key = j.root.join(crate::push_vapid::KEY_FILE);
    fs::write(&key, b"not a key").unwrap();
    let (port, seen) = service(vec![Some(CREATED)]).await;
    let n = notifier(&j, port);
    let id = j.block("x").await;
    let round = n.round(&j.push, &j.store, T0).await.unwrap();
    assert_eq!(round.retrying, [(id.clone(), Unsent::KeyUnavailable)]);
    assert_eq!(sent(&seen), 0);
    fs::remove_file(&key).unwrap();
    let round = n
        .round(&j.push, &j.store, T0 + OWNER_QUIET_MS)
        .await
        .unwrap();
    assert_eq!(round.accepted, [id]);
    assert_eq!(sent(&seen), 1);
    j.done();
}

#[tokio::test]
async fn a_second_approval_in_the_quiet_period_is_deferred_not_dropped() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED), Some(CREATED)]).await;
    let n = notifier(&j, port);
    let a = j.block("a").await;
    assert_eq!(
        n.round(&j.push, &j.store, T0).await.unwrap().accepted,
        std::slice::from_ref(&a)
    );
    // The owner acts on the first alert; a second approval arrives soon after.
    j.decide(&a, true).await;
    let b = j.block("b").await;
    let round = n.round(&j.push, &j.store, T0 + 10 * SECOND).await.unwrap();
    assert_eq!(round.deferred, std::slice::from_ref(&b));
    assert_eq!(
        n.round(&j.push, &j.store, T0 + 59 * SECOND).await.unwrap(),
        Round::default()
    );
    assert_eq!(sent(&seen), 1);
    // After the quiet period it is alerted.
    assert_eq!(
        n.round(&j.push, &j.store, T0 + 61 * SECOND)
            .await
            .unwrap()
            .accepted,
        [b]
    );
    assert_eq!(sent(&seen), 2);
    // One that the owner resolves during the quiet period is never sent.
    let c = j.block("c").await;
    assert_eq!(
        n.round(&j.push, &j.store, T0 + 70 * SECOND)
            .await
            .unwrap()
            .deferred,
        std::slice::from_ref(&c)
    );
    j.decide(&c, false).await;
    assert_eq!(
        n.round(&j.push, &j.store, T0 + 130 * SECOND).await.unwrap(),
        Round::default()
    );
    assert_eq!(sent(&seen), 2);
    j.done();
}

#[tokio::test]
async fn an_approval_resolved_before_its_retry_is_not_sent_again() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(UNAVAILABLE), Some(CREATED)]).await;
    let n = notifier(&j, port);
    let id = j.block("x").await;
    assert_eq!(
        n.round(&j.push, &j.store, T0).await.unwrap().retrying.len(),
        1
    );
    j.decide(&id, false).await;
    assert_eq!(
        n.round(&j.push, &j.store, T0 + OWNER_QUIET_MS)
            .await
            .unwrap(),
        Round::default()
    );
    assert_eq!(sent(&seen), 1);
    assert_eq!(n.entry(&id), None);
    j.done();
}

#[tokio::test]
async fn late_backdated_and_equal_timestamp_approvals_are_not_skipped() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED), Some(CREATED), Some(CREATED)]).await;
    let n = notifier(&j, port);
    let a = j.block("a").await;
    assert_eq!(
        n.round(&j.push, &j.store, T0).await.unwrap().accepted,
        std::slice::from_ref(&a)
    );
    let first = j.created(&a).await;
    // Inserted later but stamped earlier (a clock step back).
    let b = j.block("b").await;
    j.created_at(&b, first - 5 * SECOND).await;
    assert_eq!(
        n.round(&j.push, &j.store, T0 + 61 * SECOND)
            .await
            .unwrap()
            .accepted,
        [b]
    );
    // Inserted later with exactly the same timestamp.
    let c = j.block("c").await;
    j.created_at(&c, first).await;
    assert_eq!(
        n.round(&j.push, &j.store, T0 + 122 * SECOND)
            .await
            .unwrap()
            .accepted,
        [c]
    );
    assert_eq!(sent(&seen), 3);
    j.done();
}

#[tokio::test]
async fn the_notifier_gives_up_after_the_last_attempt() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(UNAVAILABLE); MAX_ATTEMPTS as usize]).await;
    let n = notifier(&j, port);
    let id = j.block("x").await;
    let mut now = T0;
    for attempt in 1..=MAX_ATTEMPTS {
        let round = n.round(&j.push, &j.store, now).await.unwrap();
        if attempt < MAX_ATTEMPTS {
            assert_eq!(
                round.retrying,
                [(id.clone(), Unsent::Failed)],
                "attempt {attempt}"
            );
        } else {
            assert_eq!(round.gave_up, std::slice::from_ref(&id));
        }
        now += 3_600 * SECOND;
    }
    assert_eq!(
        n.entry(&id),
        Some(Entry::GaveUp {
            last: Some(Unsent::Failed)
        })
    );
    assert_eq!(
        n.round(&j.push, &j.store, now).await.unwrap(),
        Round::default()
    );
    assert_eq!(sent(&seen), MAX_ATTEMPTS as usize);
    // Still visible in the app.
    assert_eq!(
        j.store
            .owner_pending_approvals(&j.owner, 10)
            .await
            .unwrap()
            .len(),
        1
    );
    j.done();
}

#[tokio::test]
async fn paging_reaches_every_approval_and_never_realerts_one_shifted_between_pages() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED); 4]).await;
    // Two per page, one page per round: progress resumes where it stopped.
    let n = notifier(&j, port).with_paging(2, 1);
    let mut ids = Vec::new();
    for action in ["a1", "a2", "a3", "a4", "a5"] {
        ids.push(j.block(action).await);
    }
    let mut now = T0;
    let mut accepted = Vec::new();
    for _ in 0..3 {
        accepted.extend(n.round(&j.push, &j.store, now).await.unwrap().accepted);
        now += 61 * SECOND;
    }
    accepted.sort();
    let mut expected = ids.clone();
    expected.sort();
    assert_eq!(accepted, expected, "every page was reached");
    assert_eq!(sent(&seen), 3);
    // The scan wraps; accepted approvals stay accepted although each round
    // sees only one page.
    for _ in 0..3 {
        assert_eq!(
            n.round(&j.push, &j.store, now).await.unwrap(),
            Round::default()
        );
        now += 61 * SECOND;
    }
    // A backdated insert pushes a1 onto the next page: only b is alerted.
    let first = j.created(&ids[0]).await;
    let b = j.block("b").await;
    j.created_at(&b, first - 5 * SECOND).await;
    let mut later = Vec::new();
    for _ in 0..4 {
        later.extend(n.round(&j.push, &j.store, now).await.unwrap().accepted);
        now += 61 * SECOND;
    }
    assert_eq!(later, [b]);
    assert_eq!(sent(&seen), 4);
    for id in &ids {
        assert!(
            matches!(n.entry(id), Some(Entry::Accepted { .. })),
            "{id} kept as accepted"
        );
    }
    j.done();
}

#[tokio::test]
async fn more_than_one_full_page_is_alerted_in_one_round() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED)]).await;
    let n = notifier(&j, port);
    for index in 0..(BATCH + 5) {
        j.block(&format!("bulk-{index}")).await;
    }
    let round = n.round(&j.push, &j.store, T0).await.unwrap();
    assert_eq!(round.accepted.len() as i64, BATCH + 5);
    assert_eq!(sent(&seen), 1, "one push covers the owner's approvals");
    j.done();
}

#[tokio::test]
async fn a_persisted_spent_budget_is_given_up_without_sending() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED)]).await;
    let id = j.block("x").await;
    fs::write(
        j.root.join(STATE_FILE),
        serde_json::json!({
            "approvals": {id.clone(): {"state": "waiting", "attempts": MAX_ATTEMPTS, "next_ms": 0, "last": "failed"}},
            "owners": {},
        })
        .to_string(),
    )
    .unwrap();
    let n = notifier(&j, port);
    let round = n.round(&j.push, &j.store, T0).await.unwrap();
    assert_eq!(round.gave_up, std::slice::from_ref(&id));
    assert_eq!(sent(&seen), 0);
    assert_eq!(
        n.entry(&id),
        Some(Entry::GaveUp {
            last: Some(Unsent::Failed)
        })
    );
    j.done();
}

#[tokio::test]
async fn store_errors_while_sending_use_up_the_budget() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED)]).await;
    let n = notifier(&j, port);
    let id = j.block("x").await;
    let pool = sqlx::SqlitePool::connect_with(
        sqlx::sqlite::SqliteConnectOptions::new().filename(j.root.join("core.sqlite3")),
    )
    .await
    .unwrap();
    // The device list cannot be read: every send attempt fails in the store.
    sqlx::query("ALTER TABLE push_subscriptions RENAME TO push_subscriptions_away")
        .execute(&pool)
        .await
        .unwrap();
    let mut now = T0;
    for attempt in 1..=MAX_ATTEMPTS {
        assert!(
            n.round(&j.push, &j.store, now).await.is_err(),
            "attempt {attempt}"
        );
        now += 3_600 * SECOND;
    }
    assert_eq!(
        n.entry(&id),
        Some(Entry::Waiting {
            attempts: MAX_ATTEMPTS,
            next_ms: now - 3_600 * SECOND + BACKOFF_MS[5],
            last: Some(Unsent::Unavailable)
        })
    );
    sqlx::query("ALTER TABLE push_subscriptions_away RENAME TO push_subscriptions")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let round = n.round(&j.push, &j.store, now).await.unwrap();
    assert_eq!(round.gave_up, [id]);
    assert_eq!(sent(&seen), 0, "the budget ended the retries");
    j.done();
}

#[tokio::test]
async fn an_unreadable_state_stops_the_notifier_instead_of_forgetting() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED)]).await;
    j.block("x").await;
    let path = j.root.join(STATE_FILE);
    fs::write(&path, b"{not json").unwrap();
    let n = notifier(&j, port);
    assert_eq!(
        n.round(&j.push, &j.store, T0).await,
        Err("push notifier: state is invalid")
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        b"{not json",
        "never reinitialized"
    );
    assert_eq!(sent(&seen), 0);
    j.done();
}
