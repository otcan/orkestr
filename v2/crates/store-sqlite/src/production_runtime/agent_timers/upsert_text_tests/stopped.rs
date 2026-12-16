use super::*;
use crate::history_import::timers::{
    authority::DurableTimerEnable, TimerControl, TimerControlRequest, TimerEnableRequest,
};
use orkestr_v2_contracts::{
    ledger::{LedgerCommand, LedgerCommandEnvelope, TaskCheckpoint, TaskCreate},
    ExecutionControlRequest,
};

async fn stop(f: &Case, c: &ConversationId, busy: ProviderAdmission) {
    let status = f
        .handle
        .execution_run_status_authenticated(&f.token, c, &busy.run.run_id)
        .await
        .unwrap()
        .unwrap();
    let (_, stop) = f
        .handle
        .stop_execution_control_authenticated_holding(
            &f.token,
            c,
            &ExecutionControlRequest {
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
}

async fn terminal_stop(f: &Case, namespace: Uuid) {
    let timer = f
        .store
        .dormant_timer_receipt(&f.token, &f.owner, namespace)
        .await
        .unwrap();
    f.store
        .control_dormant_timer(
            &f.token,
            &f.owner,
            &TimerControlRequest {
                namespace,
                expected_revision: timer.revision,
                request_key: format!("owner-control-{}", timer.revision),
                action: TimerControl::Stop,
            },
        )
        .await
        .unwrap();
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
    stop(&f, &c, busy).await;

    let later = owner_turn(&f, &c, "unrelated-question").await;
    let timers = f.store.agent_timers(&g, &c).await.unwrap();
    assert_eq!(timers.timers[0].state, "exhausted");
    let due = now_ms() + DAY;
    let replacement = upsert("replace", " watcher ", due, "Updated check.");
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    let cancelled = f
        .store
        .control_agent_timer(
            &g,
            &c,
            watcher,
            &control("cancel", AgentTimerOperation::Cancel, None),
        )
        .await
        .unwrap();
    assert!(cancelled.changed);
    assert_eq!(cancelled.timer.state, "disabled");
    assert_eq!(
        f.store.create_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    assert_eq!(agent_rows(&f, &c).await, 1);
    assert!(generation(&f, watcher).await > original);
    assert_eq!(updates(&f, watcher).await, 0);

    let disabled = f
        .store
        .dormant_timer_receipt(&f.token, &f.owner, watcher)
        .await
        .unwrap();
    f.store
        .enable_durable_timer(
            &f.token,
            &f.owner,
            &DurableTimerEnable {
                timer: TimerEnableRequest {
                    namespace: watcher,
                    expected_revision: disabled.revision,
                    request_key: "owner-enable-after-stop".into(),
                    conversation_id: c.clone(),
                },
                instruction: "Explicit owner instruction to resume the check.".into(),
            },
        )
        .await
        .unwrap();
    let resumed = f
        .store
        .upsert_agent_timer(&g, &c, &replacement)
        .await
        .unwrap();
    assert!(resumed.changed);
    assert_eq!(resumed.timer.namespace, watcher);
    assert_eq!(resumed.timer.next_due_ms, Some(due));
    finish(&f, &c, &later, "Done.", "unrelated-question").await;
}

#[tokio::test]
async fn terminal_stop_matches_renames_and_unicode_within_the_same_conversation() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let (_, turn) = asking_turn(&f, &c, "terminal").await;
    let due = now_ms() + DAY;
    let original = f
        .store
        .create_agent_timer(
            &g,
            &c,
            &upsert("initial", "Straße Café", due, "Check the café report."),
        )
        .await
        .unwrap();
    let namespace = original.timer.namespace;
    terminal_stop(&f, namespace).await;
    assert_eq!(
        f.store.agent_timers(&g, &c).await.unwrap().timers[0].state,
        "stopped"
    );

    let renamed = upsert(
        "renamed",
        "Fresh title",
        due + 60_000,
        "CHECK THE CAFE REPORT.",
    );
    let unicode = upsert(
        "unicode",
        "STRASSE CAFE",
        due + 120_000,
        "Rewritten instruction.",
    );
    let punctuation = upsert(
        "punctuation",
        "strasse:–café!",
        due + 180_000,
        "Different text.",
    );
    let same_schedule = upsert("same-schedule", "New title", due, "Entirely new text.");
    for request in [&renamed, &unicode, &punctuation, &same_schedule] {
        assert_eq!(
            f.store.create_agent_timer(&g, &c, request).await,
            refused("agent_timer_owner_stopped"),
            "{}",
            request.label
        );
    }
    assert_eq!(agent_rows(&f, &c).await, 1);
    finish(&f, &c, &turn, "Done.", "terminal").await;

    let next = owner_turn(&f, &c, "independent-work").await;
    let independent = upsert(
        "independent",
        "Independent review",
        due,
        "Review different work.",
    );
    assert!(
        f.store
            .create_agent_timer(&g, &c, &independent)
            .await
            .unwrap()
            .changed
    );
    finish(&f, &c, &next, "Done.", "independent-work").await;

    let other = conversation(&f, "other-timer-conversation").await;
    let other_grant = grant(&f, &other).await;
    let (_, other_turn) = asking_turn(&f, &other, "other-turn").await;
    let cross = upsert("cross", "Straße Café", due, "Check the report.");
    let created = f
        .store
        .upsert_agent_timer(&other_grant, &other, &cross)
        .await
        .unwrap();
    assert!(created.changed);
    assert_ne!(created.timer.namespace, namespace);
    finish(&f, &other, &other_turn, "Done.", "other-turn").await;
}

#[tokio::test]
async fn an_agent_cannot_control_an_owner_created_stopped_timer() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let namespace = owner_timer(&f, &c, "owner-stopped").await;
    terminal_stop(&f, namespace).await;
    let (_, turn) = asking_turn(&f, &c, "owner-timer").await;
    for op in [
        AgentTimerOperation::Cancel,
        AgentTimerOperation::Pause,
        AgentTimerOperation::Resume,
        AgentTimerOperation::SkipNext,
    ] {
        assert_eq!(
            f.store
                .control_agent_timer(&g, &c, namespace, &control(op.text(), op, None))
                .await,
            refused("agent_timer_owner_stopped")
        );
    }
    let timer = f.store.agent_timers(&g, &c).await.unwrap().timers.remove(0);
    assert_eq!(timer.state, "stopped");
    assert!(!timer.created_by_agent);
    finish(&f, &c, &turn, "Done.", "owner-timer").await;
}

#[tokio::test]
async fn an_unrelated_stop_allows_timer_cleanup_without_renewing_scheduler_authority() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let original = generation(&f, watcher).await;
    let busy = owner_turn(&f, &c, "unrelated-work").await;
    stop(&f, &c, busy).await;

    let later = owner_turn(&f, &c, "after-unrelated-stop").await;
    let due = now_ms() + DAY;
    let moved = f
        .store
        .upsert_agent_timer(
            &g,
            &c,
            &upsert("edit", "Watcher", due, "Updated watcher instruction."),
        )
        .await
        .unwrap();
    assert!(moved.changed);
    assert_eq!(moved.timer.namespace, watcher);
    assert_eq!(moved.timer.next_due_ms, Some(due));
    assert_eq!(generation(&f, watcher).await, original);
    let detail = f
        .store
        .dormant_timer_detail(&f.token, &f.owner, watcher)
        .await
        .unwrap();
    assert!(!detail.durable_authority);
    let cancel = control("cancel", AgentTimerOperation::Cancel, None);
    assert!(
        f.store
            .control_agent_timer(&g, &c, watcher, &cancel)
            .await
            .unwrap()
            .changed
    );
    finish(&f, &c, &later, "Done.", "after-unrelated-stop").await;
}

#[tokio::test]
async fn agent_upsert_and_control_replay_their_original_views_after_owner_stop() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let watcher = armed_watcher(&f, &c, &g).await;
    let turn = owner_turn(&f, &c, "apply").await;
    let due = now_ms() + DAY;
    let edit = upsert("edit", "Watcher", due, "Updated.");
    let edited = f.store.upsert_agent_timer(&g, &c, &edit).await.unwrap();
    assert!(edited.changed);
    let pause = control("pause", AgentTimerOperation::Pause, Some(due - DAY / 2));
    let paused = f
        .store
        .control_agent_timer(&g, &c, watcher, &pause)
        .await
        .unwrap();
    assert!(paused.changed);
    let resume = control("resume", AgentTimerOperation::Resume, None);
    assert!(
        f.store
            .control_agent_timer(&g, &c, watcher, &resume)
            .await
            .unwrap()
            .changed
    );
    finish(&f, &c, &turn, "Done.", "apply").await;
    fire(&f, watcher, 1).await;
    let busy = next_turn(&f, &c, "replay-firing").await;
    stop(&f, &c, busy).await;
    let after = owner_turn(&f, &c, "replay").await;

    let replayed_edit = f.store.upsert_agent_timer(&g, &c, &edit).await.unwrap();
    assert_eq!(
        replayed_edit,
        AgentTimerReceipt {
            changed: false,
            ..edited
        }
    );
    let replayed_pause = f
        .store
        .control_agent_timer(&g, &c, watcher, &pause)
        .await
        .unwrap();
    assert_eq!(
        replayed_pause,
        AgentTimerReceipt {
            changed: false,
            ..paused
        }
    );
    assert_eq!(
        f.store.agent_timers(&g, &c).await.unwrap().timers[0].state,
        "exhausted"
    );

    assert_eq!(
        f.store
            .upsert_agent_timer(
                &g,
                &c,
                &upsert("edit", "Watcher", due, "Different payload.")
            )
            .await,
        Ok(replayed_edit)
    );
    let changed_pause = control("pause", AgentTimerOperation::Pause, Some(due - DAY / 3));
    assert_eq!(
        f.store
            .control_agent_timer(&g, &c, watcher, &changed_pause)
            .await,
        Ok(replayed_pause)
    );
    let fresh_pause = control(
        "fresh-pause",
        AgentTimerOperation::Pause,
        Some(due - DAY / 3),
    );
    assert_eq!(
        f.store
            .control_agent_timer(&g, &c, watcher, &fresh_pause)
            .await,
        refused("agent_timer_owner_stopped")
    );
    finish(&f, &c, &after, "Done.", "replay").await;
}

#[tokio::test]
async fn stopped_ledger_work_fences_a_timer_with_a_new_label_schedule_and_instruction() {
    let f = setup().await;
    let c = f.conversation.clone();
    let g = grant(&f, &c).await;
    let browser = format!("browser:{}", Uuid::new_v4().simple());
    f.store.save_session(&browser, &f.owner).await.unwrap();
    f.store
        .ledger_enroll(&browser, &f.owner, &c, true)
        .await
        .unwrap();

    let (_, turn) = asking_turn(&f, &c, "task-start").await;
    let receipt = f
        .store
        .ledger_agent_command(
            &g,
            &c,
            &LedgerCommandEnvelope {
                command_id: "task-start".into(),
                command: LedgerCommand::TaskCreate(TaskCreate {
                    task_key: "report".into(),
                    title: "Synthetic report".into(),
                    outcome: "Publish a report.".into(),
                    acceptance: "All tables are present.".into(),
                    priority: None,
                    deadline_ms: None,
                    deadline_timezone: None,
                    parent_task_id: None,
                    lifecycle: None,
                    registration: None,
                }),
            },
        )
        .await
        .unwrap();
    let task = receipt.task.unwrap().id;
    let due = now_ms() + DAY;
    let watcher = f
        .store
        .create_agent_timer(
            &g,
            &c,
            &upsert("report", "Report check", due, "Check the report."),
        )
        .await
        .unwrap()
        .timer
        .namespace;
    finish(&f, &c, &turn, "Set.", "task-start").await;

    let checkpoint = |command: &str, text: &str| LedgerCommandEnvelope {
        command_id: command.into(),
        command: LedgerCommand::TaskCheckpoint(TaskCheckpoint {
            task_id: task,
            expected_revision: None,
            checkpoint: text.into(),
            next_step: None,
        }),
    };
    let stopped = owner_turn(&f, &c, "report-in-progress").await;
    f.store
        .ledger_agent_command(
            &g,
            &c,
            &checkpoint("report-in-progress", "Checking the tables."),
        )
        .await
        .unwrap();
    stop(&f, &c, stopped).await;

    let later = owner_turn(&f, &c, "report-revisited").await;
    f.store
        .ledger_agent_command(
            &g,
            &c,
            &checkpoint("report-revisited", "Revisiting the report."),
        )
        .await
        .unwrap();
    let replacement = upsert(
        "replacement",
        "Validate tables",
        due + 60_000,
        "Ensure every table is present.",
    );
    assert_eq!(
        f.store.upsert_agent_timer(&g, &c, &replacement).await,
        refused("agent_timer_owner_stopped")
    );
    assert_eq!(
        f.store.agent_timers(&g, &c).await.unwrap().timers[0].namespace,
        watcher
    );
    finish(&f, &c, &later, "Done.", "report-revisited").await;
}
