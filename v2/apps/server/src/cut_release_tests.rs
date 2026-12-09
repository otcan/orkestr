use super::*;

const NOW: i64 = 1_800_000_000_000;
const HOUR: i64 = 60 * 60 * 1000;

fn cut(forced: bool, cut_ms: i64) -> CutCandidate {
    CutCandidate {
        boundary_event_id: "boundary".into(),
        conversation_id: "conversation".into(),
        run_id: "run".into(),
        forced,
        cut_ms,
    }
}

fn record(source: char, expires_at_ms: i64) -> RecordedCut {
    RecordedCut {
        release_source: source.to_string().repeat(40),
        expires_at_ms,
    }
}

#[test]
fn the_deployed_release_accepts_its_recorded_cut_however_slow_the_train_was() {
    let deployed = "a".repeat(40);
    // Cut three hours before this process started; the record has expired,
    // so no resume can come and nothing waits.
    let slow = cut(false, NOW - 3 * HOUR);
    let expired = record('a', NOW - 2 * HOUR);
    assert_eq!(
        accept(&slow, Some(&expired), Some(&deployed), &[], NOW),
        Some(Accepted {
            resume_until_ms: NOW - 2 * HOUR,
            block_until_ms: NOW + RESUME_WAIT_MS,
            until_ms: NOW - 2 * HOUR + SLACK_MS,
        })
    );
    // A fresh record: its resume is awaited, at most RESUME_WAIT_MS.
    let fresh = record('a', NOW + HOUR);
    assert_eq!(
        accept(
            &cut(false, NOW - 60_000),
            Some(&fresh),
            Some(&deployed),
            &[],
            NOW
        ),
        Some(Accepted {
            resume_until_ms: NOW + RESUME_WAIT_MS,
            block_until_ms: NOW + RESUME_WAIT_MS,
            until_ms: NOW + HOUR + SLACK_MS,
        })
    );
    // A crash restart of the same build long after the release: nothing.
    let stale = record('a', NOW - SLACK_MS - 1);
    assert_eq!(
        accept(
            &cut(false, NOW - SLACK_MS - HOUR),
            Some(&stale),
            Some(&deployed),
            &[],
            NOW
        ),
        None
    );
}

#[test]
fn another_releases_cut_or_an_unrecorded_one_is_not_this_updates() {
    let deployed = "a".repeat(40);
    let older = record('b', NOW + HOUR);
    assert_eq!(
        accept(
            &cut(false, NOW - 60_000),
            Some(&older),
            Some(&deployed),
            &[],
            NOW
        ),
        None
    );
    // No record (an operator key that looks like a release's, an old train):
    // never, not even inside a drain.
    let drain = DrainEpisode {
        since_ms: NOW - HOUR,
        until_ms: NOW,
    };
    assert_eq!(
        accept(
            &cut(false, NOW - 60_000),
            None,
            Some(&deployed),
            &[drain],
            NOW
        ),
        None
    );
    // An unknown build source accepts nothing by source.
    assert_eq!(
        accept(&cut(false, NOW - 60_000), Some(&older), None, &[], NOW),
        None
    );
}

#[test]
fn a_cut_under_the_drain_it_was_made_in_is_accepted_whatever_the_source() {
    // An aborted train (drain removed in-process), or the drain the previous
    // process was stopped in (a rollback, a crash during the drain).
    let drain = DrainEpisode {
        since_ms: NOW - 10 * 60_000,
        until_ms: NOW - 60_000,
    };
    let other = record('b', NOW + HOUR);
    let inside = cut(false, NOW - 5 * 60_000);
    assert_eq!(
        accept(&inside, Some(&other), None, &[drain], NOW),
        Some(Accepted {
            resume_until_ms: NOW + RESUME_WAIT_MS,
            block_until_ms: NOW + RESUME_WAIT_MS,
            until_ms: NOW + HOUR + SLACK_MS,
        })
    );
    let before = cut(false, NOW - 11 * 60_000);
    assert_eq!(accept(&before, Some(&other), None, &[drain], NOW), None);
    let after = cut(false, NOW - 30_000);
    assert_eq!(accept(&after, Some(&other), None, &[drain], NOW), None);
}

#[test]
fn a_forced_release_counts_only_under_its_drain_and_awaits_no_resume() {
    let drain = DrainEpisode {
        since_ms: NOW - 10 * 60_000,
        until_ms: NOW,
    };
    let deployed = "a".repeat(40);
    assert_eq!(
        accept(
            &cut(true, NOW - 60_000),
            None,
            Some(&deployed),
            &[drain],
            NOW
        ),
        Some(Accepted {
            resume_until_ms: 0,
            block_until_ms: NOW + RESUME_WAIT_MS,
            until_ms: NOW + SLACK_MS,
        })
    );
    // A crash restart outside any drain: nothing.
    assert_eq!(
        accept(&cut(true, NOW - 60_000), None, Some(&deployed), &[], NOW),
        None
    );
}

#[test]
fn a_refused_restore_backs_off_up_to_ten_minutes() {
    assert_eq!(retry_after_ms(1), 5_000);
    assert_eq!(retry_after_ms(2), 10_000);
    assert_eq!(retry_after_ms(3), 20_000);
    assert_eq!(retry_after_ms(8), 600_000);
    assert_eq!(retry_after_ms(40), 600_000);
}

#[tokio::test]
async fn the_ledger_pass_sees_the_accepted_cuts_until_they_are_dropped() {
    let releases = CutReleases::default();
    assert!(releases.accepted_cuts().is_empty());
    let live = Accepted {
        resume_until_ms: NOW + 60_000,
        block_until_ms: NOW + RESUME_WAIT_MS,
        until_ms: NOW + HOUR,
    };
    releases.accept_for_tests("live", live);
    releases.accept_for_tests(
        "late",
        Accepted {
            until_ms: NOW - 1,
            ..live
        },
    );
    let mut cuts = releases.accepted_cuts();
    cuts.sort();
    assert_eq!(cuts, ["late", "live"]);
    let root = std::env::temp_dir().join(format!("cut-release-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    // A cut past its deadline is dropped, and so is one that holds nothing
    // any more: neither defers a system continuation after this pass.
    assert_eq!(releases.pass(&store, NOW).await, 0);
    assert!(releases.accepted_cuts().is_empty());
    store.close().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_timer_controller_hands_the_accepted_cuts_to_the_ledger_pass() {
    const MACHINE: &str = "abababababababababababababababababababababababababababababababab";
    let root = std::env::temp_dir().join(format!("cut-release-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    store
        .setup("synthetic-owner", "synthetic-hash")
        .await
        .unwrap();
    let owner = store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    store.save_session(MACHINE, &owner).await.unwrap();
    let state = crate::AppState::new(
        store.clone(),
        "b".repeat(64),
        "http://127.0.0.1:19881".into(),
    )
    .unwrap();
    state.cut_releases.accept_for_tests(
        "accepted",
        Accepted {
            resume_until_ms: NOW,
            block_until_ms: NOW,
            until_ms: NOW + HOUR,
        },
    );
    // The controller start_timers builds for a supervisor lifecycle: each
    // tick's ledger pass gets the cuts this process accepted.
    let supervisor = store.authorize_timer_supervisor(MACHINE).await.unwrap();
    let mut controller = state.durable_controller()(supervisor);
    let seen = Arc::default();
    controller.test_ledger_cuts = Some(Arc::clone(&seen));
    controller.tick().await.unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![vec!["accepted".to_owned()]]);
    store.close().await;
    let _ = std::fs::remove_dir_all(&root);
}
