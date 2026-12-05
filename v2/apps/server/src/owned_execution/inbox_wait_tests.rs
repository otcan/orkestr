use super::*;
use orkestr_v2_application::{runtime::RuntimeStore, IntakeStore};
use orkestr_v2_contracts::MessageInput;
use orkestr_v2_store_sqlite::{ChangeFeed, InboxPoll};

#[tokio::test]
async fn committed_input_wakes_an_idle_claim_before_its_next_retry() {
    let root = std::env::temp_dir().join(format!("inbox-wake-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    let conv = store.setup("owner", "synthetic-hash").await.unwrap();
    let owner = store.credentials("owner").await.unwrap().unwrap().0;
    let binding = store
        .ensure_role_bindings(&owner, &conv)
        .await
        .unwrap()
        .deep;
    let mut wait = InboxWait::new(&store, &conv);
    let other = orkestr_v2_contracts::ConversationId(uuid::Uuid::new_v4());
    let unrelated = store.changes().subscribe_inbox(&other);
    let poll = || store.poll_inbox(&owner, &conv, &binding.session_id, Duration::from_secs(60));
    assert!(matches!(poll().await.unwrap(), InboxPoll::Empty));
    // Let the idle delay grow before delivering the first input.
    while wait.next_idle_retry() < MAX_RETRY {}

    let input = store
        .admit(
            &owner,
            &conv,
            &MessageInput {
                client_message_id: "wake:1".into(),
                text: "synthetic wake input".into(),
            },
        )
        .await
        .unwrap()
        .receipt;
    assert!(
        !unrelated.has_changed().unwrap(),
        "another conversation must stay idle"
    );
    time::pause();
    let start = Instant::now();
    assert!(wait.wake_or_retry(start + MAX_RETRY).await);
    assert_eq!(start.elapsed(), Duration::ZERO);
    time::resume();
    let InboxPoll::Claimed(claim) = poll().await.unwrap() else {
        panic!("new input was not claimed on the wake");
    };
    assert_eq!(claim.event_id, input.event_id);
    assert_eq!(wait.next_idle_retry(), INITIAL_RETRY);
    store.close().await;
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test(start_paused = true)]
async fn fifty_idle_windows_back_off_to_one_claim_attempt_every_four_seconds() {
    let feed = ChangeFeed::default();
    let mut windows = tokio::task::JoinSet::new();
    for _ in 0..50 {
        let conversation = orkestr_v2_contracts::ConversationId(uuid::Uuid::new_v4());
        let changes = feed.subscribe_inbox(&conversation);
        windows.spawn(async move {
            let mut wait = InboxWait {
                changes,
                idle_retry: INITIAL_RETRY,
            };
            let start = Instant::now();
            let mut attempts = 0;
            while start.elapsed() < Duration::from_secs(60) {
                attempts += 1;
                let delay = wait.next_idle_retry();
                assert!(!wait.wake_or_retry(Instant::now() + delay).await);
            }
            attempts
        });
    }
    let mut attempts = 0;
    while let Some(window) = windows.join_next().await {
        attempts += window.unwrap();
    }
    assert_eq!(attempts, 1_000);
}
