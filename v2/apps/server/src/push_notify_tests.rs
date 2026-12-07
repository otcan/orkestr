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

const HASH: &str = "synthetic-hash";
const NOW: u64 = 1_900_000_000;
const CREATED: &str = "HTTP/1.1 201 Created\r\n\r\n";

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
    fn done(self) {
        fs::remove_dir_all(self.root).unwrap();
    }
}

#[tokio::test]
async fn a_blocked_action_alerts_once_and_the_owner_finds_and_resolves_it() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED), Some(CREATED), Some(CREATED)]).await;
    let notifier = Notifier::new(probe(vec![LOOPBACK], port, true).sender, &j.root);
    let start = Instant::now();

    // Work is blocked: the owner must approve.
    let id = j.block("send_message").await;
    let round = notifier.round(&j.push, &j.store, NOW, start).await.unwrap();
    assert_eq!(round.alerted, std::slice::from_ref(&id));
    assert_eq!(seen.lock().unwrap().len(), 1, "one push to the one device");
    let head = seen.lock().unwrap()[0].clone();
    assert!(head.contains("Content-Length: 0"), "payload-free");
    assert!(!head.contains("Synthetic action") && !head.contains(&j.conversation.to_string()));

    // A retry, and a restart with a new notifier on the same home: no repeat.
    let later = start + Duration::from_secs(600);
    assert_eq!(
        notifier.round(&j.push, &j.store, NOW, later).await.unwrap(),
        Round::default()
    );
    let restarted = Notifier::new(probe(vec![LOOPBACK], port, true).sender, &j.root);
    assert_eq!(
        restarted
            .round(&j.push, &j.store, NOW, later)
            .await
            .unwrap(),
        Round::default()
    );
    assert_eq!(seen.lock().unwrap().len(), 1);

    // Back in the app (signed in): the pending item names its conversation.
    let pending = j.store.owner_pending_approvals(&j.owner, 10).await.unwrap();
    assert_eq!(pending.len(), 1);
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
    assert!(j
        .store
        .owner_pending_approvals(&j.owner, 10)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(
        restarted
            .round(&j.push, &j.store, NOW, later)
            .await
            .unwrap(),
        Round::default()
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    j.done();
}

#[tokio::test]
async fn a_resolved_approval_never_alerts_and_bursts_become_one_push() {
    let j = journey().await;
    let (port, seen) = service(vec![Some(CREATED), Some(CREATED)]).await;
    let notifier = Notifier::new(probe(vec![LOOPBACK], port, true).sender, &j.root)
        .with_quiet(Duration::from_secs(60));
    let start = Instant::now();

    // Decided before the notifier saw it: no push.
    let early = j.block("write_file").await;
    j.decide(&early, false).await;
    assert_eq!(
        notifier.round(&j.push, &j.store, NOW, start).await.unwrap(),
        Round::default()
    );
    assert!(seen.lock().unwrap().is_empty());

    // Three at once: one push, the others coalesced.
    let ids = [j.block("a").await, j.block("b").await, j.block("c").await];
    let round = notifier.round(&j.push, &j.store, NOW, start).await.unwrap();
    assert_eq!(round.alerted.len() + round.coalesced.len(), 3);
    assert_eq!(round.alerted.len(), 1);
    assert_eq!(seen.lock().unwrap().len(), 1);

    // After the quiet period a new one alerts again.
    let next = j.block("d").await;
    let round = notifier
        .round(&j.push, &j.store, NOW, start + Duration::from_secs(61))
        .await
        .unwrap();
    assert_eq!(round.alerted, [next]);
    assert_eq!(seen.lock().unwrap().len(), 2);
    for id in ids {
        assert!(
            j.store.restricted_approval_pending(&id).await.unwrap(),
            "coalesced items stay pending"
        );
    }
    j.done();
}

#[tokio::test]
async fn without_a_subscribed_device_the_cursor_still_moves_and_nothing_is_sent() {
    let j = journey().await;
    assert!(j
        .store
        .delete_push_subscription(&j.owner, &j.token)
        .await
        .unwrap());
    let (port, seen) = service(vec![Some(CREATED)]).await;
    let p = probe(vec![LOOPBACK], port, true);
    let notifier = Notifier::new(p.sender, &j.root);
    let id = j.block("x").await;
    let round = notifier
        .round(&j.push, &j.store, NOW, Instant::now())
        .await
        .unwrap();
    assert_eq!(round.alerted, [id]);
    assert_eq!(p.connected.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(seen.lock().unwrap().is_empty());
    assert!(j.root.join(CURSOR_FILE).exists());
    j.done();
}
