use super::*;
use std::os::unix::fs::MetadataExt;

#[tokio::test]
async fn a_timeout_defers_other_approvals_for_the_same_owner_after_restart() {
    let j = journey().await;
    let (port, seen) = service(vec![None]).await;
    let first = j.block("first").await;
    let round = notifier(&j, port)
        .round(&j.push, &j.store, T0)
        .await
        .unwrap();
    assert_eq!(round.retrying, [(first, Unsent::Failed)]);
    assert_eq!(sent(&seen), 1, "the service received the timed-out request");

    let second = j.block("second").await;
    let restarted = notifier(&j, port);
    let round = restarted
        .round(&j.push, &j.store, T0 + 10 * SECOND)
        .await
        .unwrap();
    assert_eq!(round.deferred, [second]);
    assert_eq!(sent(&seen), 1);
    j.done();
}

#[tokio::test]
async fn idle_rounds_do_not_create_or_replace_the_state_file() {
    let j = journey().await;
    let n = notifier(&j, 0);
    let state_path = j.root.join(STATE_FILE);
    assert_eq!(
        n.round(&j.push, &j.store, T0).await.unwrap(),
        Round::default()
    );
    assert!(!state_path.exists());

    // Hold a reference to the original inode so any atomic replacement is visible.
    n.save(&State::default()).unwrap();
    let original = j.root.join("original-state");
    fs::hard_link(&state_path, &original).unwrap();
    assert_eq!(
        n.round(&j.push, &j.store, T0).await.unwrap(),
        Round::default()
    );
    assert_eq!(
        fs::metadata(state_path).unwrap().ino(),
        fs::metadata(original).unwrap().ino()
    );
    j.done();
}

#[tokio::test]
async fn a_failed_state_replace_removes_the_temporary_file() {
    let j = journey().await;
    let n = notifier(&j, 0);
    let state_path = j.root.join(STATE_FILE);
    fs::create_dir(&state_path).unwrap();
    assert_eq!(
        n.save(&State::default()),
        Err("push notifier: state cannot be saved")
    );
    assert!(state_path.is_dir());
    let temp_prefix = format!(".{STATE_FILE}.");
    assert!(fs::read_dir(&j.root).unwrap().all(|entry| {
        !entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(&temp_prefix)
    }));
    j.done();
}
