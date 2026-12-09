//! Only a Deep turn of a conversation enrolled in the task ledger learns the
//! ledger tool (ORK-887). Core reads the enrollment in the dispatch
//! transaction, so unenrolling removes the note from the next turn.
use super::tests_fixture::*;
use orkestr_v2_contracts::InputAuthor;

#[tokio::test]
async fn the_dispatch_reads_enrollment_for_each_deep_turn() {
    let lab = Lab::new().await;
    lab.case.finish_turn(&lab.c, "turn-1").await;
    lab.message("m-2", "Next step", Some(InputAuthor::Owner))
        .await;
    assert!(lab.case.start_turn_enrolled(&lab.c, "turn-2").await);
    // Unenrolled: the next turn no longer learns the tool.
    lab.case.finish_turn(&lab.c, "turn-2").await;
    assert!(lab
        .store()
        .ledger_enroll(lab.case.browser(), lab.case.owner(), &lab.c, false)
        .await
        .unwrap());
    lab.message("m-3", "Another step", Some(InputAuthor::Owner))
        .await;
    assert!(!lab.case.start_turn_enrolled(&lab.c, "turn-3").await);
    // A conversation that was never enrolled.
    let other = lab.case.conversation("Other").await;
    lab.case
        .message(&other, "o-1", "Hello", Some(InputAuthor::Owner), true)
        .await;
    assert!(!lab.case.start_turn_enrolled(&other, "other-1").await);
    lab.finish().await;
}
