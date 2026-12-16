//! ORK-756: a timer's own turn (or any turn while one of its runs is
//! unfinished) can change the text of its next firing, without fencing that
//! run, without moving the planned occurrence and without duplicating runs.
use super::super::super::observation_tests::input;
use super::super::super::thread_asks::tests::{finish, owner_input};
use super::*;

async fn fire(f: &Case, namespace: Uuid, due_ms: i64) {
    sqlx::query("UPDATE dormant_timers SET next_due_ms=? WHERE namespace=?")
        .bind(due_ms)
        .bind(namespace.to_string())
        .execute(&f.store.pool)
        .await
        .unwrap();
    let issuer = f.handle.authorize_timer_scheduler(namespace).await.unwrap();
    f.handle
        .admit_authorized_timer_turn(&issuer, namespace, false)
        .await
        .unwrap();
}
/// The text every firing received, oldest first.
async fn fired_texts(f: &Case, namespace: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT m.text FROM dormant_timer_inputs i JOIN messages m ON m.id=i.message_id WHERE i.namespace=? ORDER BY i.scope_sequence")
        .bind(namespace.to_string())
        .fetch_all(&f.store.pool)
        .await
        .unwrap()
}
async fn held_inputs(f: &Case, namespace: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM ordinary_input_holds h JOIN dormant_timer_inputs i ON i.event_id=h.event_id WHERE i.namespace=?")
        .bind(namespace.to_string())
        .fetch_one(&f.store.pool)
        .await
        .unwrap()
}
async fn updates(f: &Case, namespace: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM agent_timer_instruction_updates WHERE namespace=?")
        .bind(namespace.to_string())
        .fetch_one(&f.store.pool)
        .await
        .unwrap()
}
async fn next_due(f: &Case, namespace: Uuid) -> i64 {
    sqlx::query_scalar("SELECT next_due_ms FROM dormant_timers WHERE namespace=?")
        .bind(namespace.to_string())
        .fetch_one(&f.store.pool)
        .await
        .unwrap()
}
/// A later owner turn of `c`; `asking_turn` only starts the first one.
async fn owner_turn(f: &Case, c: &ConversationId, key: &str) -> ProviderAdmission {
    owner_input(f, c, key).await;
    next_turn(f, c, key).await
}
async fn armed_watcher(f: &Case, c: &ConversationId, g: &str) -> Uuid {
    let (_, owner_turn) = asking_turn(f, c, "turn").await;
    let watcher = f
        .store
        .upsert_agent_timer(g, c, &upsert("w0", "Watcher", now_ms() + DAY, "Check."))
        .await
        .unwrap()
        .timer
        .namespace;
    finish(f, c, &owner_turn, "Set.", "turn").await;
    watcher
}

#[tokio::test]
async fn a_timer_turn_changes_its_own_text_for_the_next_firing_only() {
    let f = setup().await;
    let c = conversation(&f, "text-next-firing").await;
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let gen = generation(&f, watcher).await;
    // The watcher fires; its own turn is running.
    fire(&f, watcher, 1).await;
    let timer_turn = next_turn(&f, &c, "timer-turn").await;
    assert_eq!(
        f.store.agent_timers(&g, &c).await.unwrap().timers[0].state,
        "exhausted"
    );
    // New text from the running turn: accepted, on the same timer and
    // generation, armed again, and that running turn is not fenced.
    let moved = f
        .store
        .upsert_agent_timer(
            &g,
            &c,
            &upsert("w1", "Watcher", now_ms() + DAY, "Next check."),
        )
        .await
        .unwrap();
    assert!(moved.changed);
    assert_eq!(moved.timer.namespace, watcher);
    assert_eq!(moved.timer.state, "enabled");
    assert_eq!(generation(&f, watcher).await, gen);
    assert_eq!(agent_rows(&f, &c).await, 1);
    assert_eq!(updates(&f, watcher).await, 1);
    assert_eq!(held_inputs(&f, watcher).await, 0, "the run is not fenced");
    // The owner's detail view shows the text the next firing will use.
    let shown = f
        .store
        .dormant_timer_detail(&f.token, &f.owner, watcher)
        .await
        .unwrap();
    assert!(shown.instruction.unwrap().ends_with("\n\nNext check."));
    // A lost-response retry of the same key applies nothing twice.
    let replay = f
        .store
        .upsert_agent_timer(
            &g,
            &c,
            &upsert("w1", "Watcher", now_ms() + DAY, "Next check."),
        )
        .await
        .unwrap();
    assert!(!replay.changed);
    assert_eq!(updates(&f, watcher).await, 1);
    finish(&f, &c, &timer_turn, "Checked.", "timer-turn").await;

    // The turn that was running kept its text; the next firing has the new
    // one; each firing ran exactly once.
    fire(&f, watcher, 2).await;
    let texts = fired_texts(&f, watcher).await;
    assert_eq!(texts.len(), 2, "one input per firing: {texts:?}");
    assert!(texts[0].ends_with("\n\nCheck."), "{}", texts[0]);
    assert!(texts[1].ends_with("\n\nNext check."), "{}", texts[1]);
    assert!(texts[1].contains("written by the agent"), "{}", texts[1]);
    let claims: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dormant_timer_claims WHERE namespace=? AND cancelled=0",
    )
    .bind(watcher.to_string())
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(claims, 2);
    assert_eq!(held_inputs(&f, watcher).await, 0);
    let next = next_turn(&f, &c, "timer-turn-2").await;
    finish(&f, &c, &next, "Done.", "timer-turn-2").await;
}

#[tokio::test]
async fn the_newest_text_wins_and_a_repeat_of_it_is_a_no_op() {
    let f = setup().await;
    let c = conversation(&f, "text-newest").await;
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    fire(&f, watcher, 1).await;
    let timer_turn = next_turn(&f, &c, "timer-turn").await;
    let due = now_ms() + DAY;
    for (key, text) in [("w1", "First follow-up."), ("w2", "Second follow-up.")] {
        assert!(
            f.store
                .upsert_agent_timer(&g, &c, &upsert(key, "Watcher", due, text))
                .await
                .unwrap()
                .changed
        );
    }
    assert_eq!(updates(&f, watcher).await, 2);
    // Same text and schedule under a fresh key: nothing changes.
    let same = f
        .store
        .upsert_agent_timer(&g, &c, &upsert("w3", "Watcher", due, "Second follow-up."))
        .await
        .unwrap();
    assert!(!same.changed);
    assert_eq!(updates(&f, watcher).await, 2);
    finish(&f, &c, &timer_turn, "Checked.", "timer-turn").await;
    fire(&f, watcher, 2).await;
    let texts = fired_texts(&f, watcher).await;
    assert!(texts[1].ends_with("\n\nSecond follow-up."), "{}", texts[1]);
}

#[tokio::test]
async fn a_text_change_retires_the_queued_version_and_schedules_one_replacement() {
    let f = setup().await;
    let c = conversation(&f, "text-keeps-due").await;
    let g = grant(&f, &c).await;
    let (_, set) = asking_turn(&f, &c, "set").await;
    let rule = daily("daily-0", vec![0], 480, 1140);
    let recurring = AgentTimerCreate {
        label: "Daily".into(),
        text: "Old daily text.".into(),
        ..rule.clone()
    };
    let watcher = f
        .store
        .upsert_agent_timer(&g, &c, &recurring)
        .await
        .unwrap()
        .timer
        .namespace;
    finish(&f, &c, &set, "Set.", "set").await;
    // An owner turn is running; the timer fires and its input is queued.
    let running = owner_turn(&f, &c, "busy").await;
    fire(&f, watcher, 1).await;
    let planned = next_due(&f, watcher).await;
    let gen = generation(&f, watcher).await;
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM dormant_timers WHERE namespace=?")
        .bind(watcher.to_string())
        .fetch_one(&f.store.pool)
        .await
        .unwrap();
    let changed_text = AgentTimerCreate {
        request_key: "daily-1".into(),
        text: "New daily text.".into(),
        ..recurring.clone()
    };
    let moved = f
        .store
        .upsert_agent_timer(&g, &c, &changed_text)
        .await
        .unwrap();
    assert!(moved.changed);
    assert_eq!(moved.timer.state, "enabled");
    assert!(
        next_due(&f, watcher).await < planned,
        "the queued occurrence gets a current replacement"
    );
    assert_eq!(generation(&f, watcher).await, gen);
    let new_revision: i64 =
        sqlx::query_scalar("SELECT revision FROM dormant_timers WHERE namespace=?")
            .bind(watcher.to_string())
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    assert_eq!(new_revision, revision + 1, "a change bumps the revision");
    assert_eq!(held_inputs(&f, watcher).await, 1);
    let issuer = f.handle.authorize_timer_scheduler(watcher).await.unwrap();
    let replacement = f
        .handle
        .admit_authorized_timer_turn(&issuer, watcher, false)
        .await
        .unwrap();
    assert!(!replacement.duplicate);
    assert_eq!(
        next_due(&f, watcher).await,
        planned,
        "the calendar cadence is preserved"
    );
    let replay = f
        .store
        .upsert_agent_timer(&g, &c, &changed_text)
        .await
        .unwrap();
    assert!(!replay.changed);
    assert_eq!(held_inputs(&f, watcher).await, 1);
    finish(&f, &c, &running, "Done.", "busy").await;
    let queued = next_turn(&f, &c, "queued-run").await;
    finish(&f, &c, &queued, "Done.", "queued-run").await;
    let texts = fired_texts(&f, watcher).await;
    assert_eq!(texts.len(), 2, "one retained old input and one replacement");
    assert!(texts[0].ends_with("\n\nOld daily text."), "{}", texts[0]);
    assert!(texts[1].ends_with("\n\nNew daily text."), "{}", texts[1]);
    let runnable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM dormant_timer_claims WHERE namespace=? AND cancelled=0",
    )
    .bind(watcher.to_string())
    .fetch_one(&f.store.pool)
    .await
    .unwrap();
    assert_eq!(runnable, 1);
}

#[tokio::test]
async fn a_later_generation_never_uses_a_recorded_text() {
    let f = setup().await;
    let c = conversation(&f, "text-generation").await;
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let first = generation(&f, watcher).await;
    fire(&f, watcher, 1).await;
    let timer_turn = next_turn(&f, &c, "timer-turn").await;
    f.store
        .upsert_agent_timer(
            &g,
            &c,
            &upsert("w1", "Watcher", now_ms() + DAY, "Recorded."),
        )
        .await
        .unwrap();
    finish(&f, &c, &timer_turn, "Checked.", "timer-turn").await;
    // No run left: another new text takes the ordinary new-generation path.
    let running = owner_turn(&f, &c, "next").await;
    f.store
        .upsert_agent_timer(
            &g,
            &c,
            &upsert("w2", "Watcher", now_ms() + DAY, "Fresh grant."),
        )
        .await
        .unwrap();
    assert!(generation(&f, watcher).await > first);
    assert_eq!(updates(&f, watcher).await, 1);
    finish(&f, &c, &running, "Done.", "next").await;
    fire(&f, watcher, 2).await;
    let texts = fired_texts(&f, watcher).await;
    assert!(texts[1].ends_with("\n\nFresh grant."), "{}", texts[1]);
}

/// ORK-795 (2026-11-11): a runtime Stop holds the fired input
/// behind the stopped turn. That firing never runs, so it is not unfinished:
/// it used to make every later reschedule `agent_timer_busy` for good.
/// Editing the schedule and its text keeps the old firing held.
#[tokio::test]
async fn a_firing_held_by_a_runtime_stop_does_not_block_a_new_generation() {
    let f = setup().await;
    let c = conversation(&f, "text-stop").await;
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let first = generation(&f, watcher).await;
    let stopped = owner_turn(&f, &c, "stopped").await;
    fire(&f, watcher, 1).await;
    // The runtime Stop ends that turn and holds the fired input behind it.
    let cancel = f
        .handle
        .request_cancel(&f.owner, &stopped.run.run_id, "stop")
        .await
        .unwrap();
    let control = ProviderAdmission {
        run: cancel.new_fenced_admission,
        binding: stopped.binding.clone(),
    };
    f.handle
        .append_provider_event(
            &f.owner,
            &control,
            &input(&control, 1, ProviderEvent::Stopped),
        )
        .await
        .unwrap();
    assert_eq!(
        held_inputs(&f, watcher).await,
        1,
        "the Stop holds the firing"
    );
    let held: String =
        sqlx::query_scalar("SELECT message_id FROM dormant_timer_inputs WHERE namespace=?")
            .bind(watcher.to_string())
            .fetch_one(&f.store.pool)
            .await
            .unwrap();
    // A later turn moves the timer: a new generation with the new text.
    let later = owner_turn(&f, &c, "later").await;
    let moved = f
        .store
        .upsert_agent_timer(&g, &c, &upsert("w1", "Watcher", now_ms() + DAY, "New."))
        .await
        .unwrap();
    assert!(moved.changed);
    assert_eq!(moved.timer.namespace, watcher);
    assert_eq!(moved.timer.state, "enabled");
    assert!(generation(&f, watcher).await > first);
    assert_eq!(
        updates(&f, watcher).await,
        0,
        "a new generation, not a text"
    );
    assert_eq!(agent_rows(&f, &c).await, 1);
    finish(&f, &c, &later, "Done.", "later").await;
    // The next firing carries the new text and runs; the stopped one never does.
    fire(&f, watcher, 2).await;
    let texts = fired_texts(&f, watcher).await;
    assert_eq!(texts.len(), 2, "one input per firing: {texts:?}");
    assert!(texts[1].ends_with("\n\nNew."), "{}", texts[1]);
    let next = next_turn(&f, &c, "new-firing").await;
    finish(&f, &c, &next, "Done.", "new-firing").await;
    let runs: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs WHERE message_id=?")
        .bind(&held)
        .fetch_one(&f.store.pool)
        .await
        .unwrap();
    assert_eq!(runs, 0, "a stopped firing is never re-run");
    assert_eq!(held_inputs(&f, watcher).await, 1);
}

#[tokio::test]
async fn owner_stop_fences_agent_timer_replacement_even_with_a_new_key() {
    let f = setup().await;
    let c = conversation(&f, "owner-stop-edit").await;
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let original = generation(&f, watcher).await;
    fire(&f, watcher, 1).await;
    let busy = next_turn(&f, &c, "watcher-firing").await;
    let status = f
        .handle
        .execution_run_status_authenticated(&f.token, &c, &busy.run.run_id)
        .await
        .unwrap()
        .unwrap();
    let (_, stop) = f
        .handle
        .stop_execution_control_authenticated_holding(
            &f.token,
            &c,
            &orkestr_v2_contracts::ExecutionControlRequest {
                run_id: busy.run.run_id,
                expected_revision: status.revision,
                expected_control_revision: status.control_revision,
                request_key: "owner-stop".into(),
            },
            true,
        )
        .await
        .unwrap();
    let stopped = ProviderAdmission {
        run: stop.new_fenced_admission,
        binding: busy.binding,
    };
    f.handle
        .append_provider_event(
            &f.owner,
            &stopped,
            &input(&stopped, 1, ProviderEvent::Stopped),
        )
        .await
        .unwrap();

    let later = owner_turn(&f, &c, "unrelated-question").await;
    let replacement = upsert("replace", " watcher ", now_ms() + DAY, "Updated check.");
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    assert!(
        f.store
            .control_agent_timer(
                &g,
                &c,
                watcher,
                &control("cancel", AgentTimerOperation::Cancel, None),
            )
            .await
            .unwrap()
            .changed
    );
    assert_eq!(
        f.store.create_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    assert_eq!(agent_rows(&f, &c).await, 1);
    assert!(generation(&f, watcher).await > original);
    assert_eq!(updates(&f, watcher).await, 0);
    let independent = upsert(
        "independent",
        "Independent review",
        now_ms() + DAY,
        "Review.",
    );
    assert!(
        f.store
            .create_agent_timer(&g, &c, &independent)
            .await
            .unwrap()
            .changed
    );
    finish(&f, &c, &later, "Done.", "unrelated-question").await;
}

#[path = "upsert_text_tests/superseded.rs"]
mod superseded;
