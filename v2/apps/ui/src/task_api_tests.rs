use super::*;
use orkestr_v2_contracts::{
    ledger::{
        LedgerCommandEnvelope, TaskLinkOrigin, TaskMessageLink, TaskNotATask, TaskOwnerCreate,
        TaskOwnerEdit, TaskSetGoal,
    },
    task_center::TaskListPage,
};
use std::{
    cell::RefCell,
    collections::VecDeque,
    future::Future,
    task::{Context, Poll, Waker},
};

const CONV: &str = "00000000-0000-4000-8000-000000000001";
const TASK: &str = "00000000-0000-4000-8000-000000000031";
const GOAL: &str = "00000000-0000-4000-8000-000000000002";
const MESSAGE: &str = "00000000-0000-4000-8000-000000000051";

#[derive(Default)]
struct Fixture {
    answers: RefCell<VecDeque<Value>>,
    calls: RefCell<Vec<(String, String, Value)>>,
}

impl Fixture {
    fn replies(values: impl IntoIterator<Item = Value>) -> Self {
        Self {
            answers: RefCell::new(values.into_iter().collect()),
            ..Self::default()
        }
    }
}

impl TaskClient for Fixture {
    async fn request(&self, method: &str, path: &str, body: Value) -> Result<Value, Failure> {
        self.calls
            .borrow_mut()
            .push((method.into(), path.into(), body));
        Ok(self
            .answers
            .borrow_mut()
            .pop_front()
            .expect("fixture response"))
    }
}

fn ready<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("fake transport should answer immediately"),
    }
}

fn row() -> Value {
    json!({
        "conversation": { "id": CONV, "title": "Sample thread" },
        "task_id": TASK, "task_number": 31, "state": "stalled", "request_ids": [],
        "revision": 7, "current_task": "Review samples", "status": "No recent activity",
        "completion_criteria": "Two reviews recorded", "t_ref": "T-31",
        "goal_id": GOAL, "owner_status": "active", "linked_message_ids": [MESSAGE],
        "work_fields": { "responsible": { "kind": "owner" } },
        "signals": { "raised_total": 1, "rows": [{
            "key": "sample-signal", "conversation_id": CONV, "scope": { "kind": "task", "id": TASK },
            "kind": "running_without_verified_progress", "state": "raised",
            "reason": "No recent activity", "rationale": "No progress in the sample",
            "evidence": [], "suggested_next_action": "Review the sample"
        }] }
    })
}

#[test]
fn task_center_rows_keep_read_fields_and_conversation_grouping() {
    let page: TaskListPage =
        decode(json!({ "rows": [row()], "total": 1, "truncated": false })).unwrap();
    let first = page.rows.into_iter().next().unwrap();
    assert_eq!(first.signals.rows[0].reason, "No recent activity");
    assert_eq!(
        first.work_fields.responsible,
        orkestr_v2_contracts::ledger::ResponsibleParty::Owner
    );
    let task = Task::from(first);
    assert_eq!(task.status, Status::Stalled);
    assert_eq!(task.t_ref, "T-31");
    assert_eq!(task.linked_message_ids, [MESSAGE]);

    let in_goal =
        json!({ "goal_id": GOAL, "goal_n": 1, "title": "Review complete", "tasks": [row()] });
    let fixture = Fixture::replies([
        json!({ "groups": [in_goal], "total": 1, "truncated": true, "next_cursor": "p+1&fixture" }),
        json!({ "groups": [
            in_goal,
            { "goal_id": null, "goal_n": null, "title": "No goal", "tasks": [] }
        ], "total": 1, "truncated": false }),
    ]);
    let snapshot = ready(thread(&fixture, CONV)).unwrap();
    assert_eq!(snapshot.goals[0].goal.number, 1);
    assert_eq!(snapshot.goals[0].tasks.len(), 1);
    assert!(snapshot.no_goal.is_empty());
    assert!(fixture.calls.borrow()[1]
        .1
        .ends_with("tasks?cursor=p%2B1%26fixture"));
}

#[test]
fn task_counts_use_task_center_state_for_dependency_waits_and_blocked_runs() {
    let task = |number, state, owner_status, detail| {
        let mut task = row();
        task["task_id"] = json!(format!("00000000-0000-4000-8000-{number:012}"));
        task["task_number"] = json!(number);
        task["t_ref"] = json!(format!("T-{number}"));
        task["state"] = json!(state);
        task["owner_status"] = json!(owner_status);
        task["waiting_for"] = json!(detail);
        task
    };
    let mut blocked_run = task(
        36,
        "stalled",
        "active",
        Some("Latest linked run was blocked"),
    );
    blocked_run["runtime_state"] = json!("blocked");
    let fixture = Fixture::replies([json!({
        "groups": [
            { "goal_id": GOAL, "goal_n": 1, "title": "Sample goal", "tasks": [
                task(31, "unknown", "planned", None),
                task(32, "waiting", "active", Some("Waiting for the sample review")),
                task(33, "completed", "done", None)
            ] },
            { "title": "No goal", "tasks": [
                task(34, "working", "active", None),
                task(35, "waiting", "waiting", Some("Task paused")),
                blocked_run,
                task(37, "unknown", "dropped", None)
            ] }
        ],
        "total": 7, "truncated": false,
    })]);
    let tasks = ready(thread(&fixture, CONV)).unwrap();
    assert_eq!(tasks.goals[0].tasks[1].status, Status::Active);
    assert_eq!(tasks.no_goal[2].status, Status::Stalled);
    assert_eq!(
        tasks.counts(),
        TaskCounts {
            open: 5,
            waiting: 2
        }
    );
}

#[test]
fn task_detail_accepts_the_shared_response_and_optional_plan() {
    let detail = json!({
        "task": {
            "id": TASK, "short_ref": "T-31", "conversation_id": CONV,
            "task_key": "owner:sample", "title": "Review samples", "outcome": "Review samples",
            "acceptance": "Two reviews recorded", "lifecycle": "active", "control": "enabled",
            "priority": 1, "revision": 7, "created_by": "owner", "created_ms": 10,
            "updated_ms": 42, "display": "working", "open_requests": 0
        },
        "requests": [], "responses": [], "continuations": [], "runs": [], "events": []
    });
    let meta: TaskMeta = decode(detail.clone()).unwrap();
    assert_eq!(meta.created_ms(), 10);
    assert!(meta.agent_plan.is_none());

    let mut extended = detail;
    extended["agent_plan"] = json!({
        "provider": "claude",
        "updated_ms": 42,
        "items": [{ "text": "Review the first sample", "status": "in_progress" }]
    });
    let meta: TaskMeta = decode(extended).unwrap();
    assert_eq!(
        meta.agent_plan.unwrap().steps[0].status,
        StepStatus::InProgress
    );
}

#[test]
fn message_reads_batch_ids_and_keep_compact_chips() {
    let fixture = Fixture::replies([
        json!({ "messages": [{ "message_id": MESSAGE, "tasks": [
            { "task_id": TASK, "t_ref": "T-31", "title": "Review samples" }
        ], "truncated": true }] }),
        json!({ "messages": [] }),
    ]);
    let reply = ready(for_messages(&fixture, CONV, &vec![MESSAGE.into(); 101])).unwrap();
    assert_eq!(reply[MESSAGE].0[0].t_ref, "T-31");
    assert!(reply[MESSAGE].1);
    let calls = fixture.calls.borrow();
    assert!(calls
        .iter()
        .all(|(method, path, _)| method == "POST" && path.ends_with("tasks-for-messages")));
    assert_eq!(calls[0].2["message_ids"].as_array().unwrap().len(), 100);
    assert_eq!(calls[1].2["message_ids"], json!([MESSAGE]));
}

#[test]
fn task_snapshot_stops_at_the_page_limit() {
    let fixture = Fixture::replies((1..=MAX_THREAD_TASK_PAGES).map(|page| {
        json!({ "groups": [], "total": 0, "truncated": true, "next_cursor": format!("page-{page}") })
    }));
    let error = ready(thread(&fixture, CONV)).unwrap_err();
    assert!(error.message.contains("Too many task pages"));
    assert_eq!(fixture.calls.borrow().len(), MAX_THREAD_TASK_PAGES);
}

#[test]
fn a_rejected_receipt_with_a_task_and_no_note_is_a_failure() {
    let receipt = decode(json!({
        "command_id": "web-fixture", "kind": "task.owner_edit", "applied": false,
        "duplicate": false, "event_sequence": 43,
        "task": { "id": TASK, "short_ref": "T-31", "revision": 8, "lifecycle": "active", "control": "enabled" }
    }))
    .unwrap();
    let error = applied_revision(receipt).unwrap_err();
    assert_eq!(error.status, 422);
    assert_eq!(error.message, "Task change was not applied.");
}

#[test]
fn command_payloads_preserve_cas_nulls_and_source_messages() {
    let fixture = Fixture::replies((0..6).map(|_| json!({
        "command_id": "web-fixture", "kind": "task.owner_edit", "applied": true,
        "duplicate": false, "event_sequence": 43,
        "task": { "id": TASK, "short_ref": "T-31", "revision": 8, "lifecycle": "active", "control": "enabled" }
    })));
    let commands = [
        (
            Command::TaskOwnerCreate(TaskOwnerCreate {
                conversation_id: orkestr_v2_contracts::ConversationId(CONV.parse().unwrap()),
                title: "Review samples".into(),
                done_when: "Two reviews recorded".into(),
                due_ms: Some(12),
                goal_id: None,
                source_message_ids: vec![MESSAGE.parse().unwrap()],
                origin: TaskLinkOrigin::Owner,
                start_now: true,
            }),
            json!({ "kind": "task.owner_create", "conversation_id": CONV, "title": "Review samples",
            "done_when": "Two reviews recorded", "due_ms": 12, "goal_id": null,
            "source_message_ids": [MESSAGE], "origin": "owner", "start_now": true }),
        ),
        (
            Command::TaskOwnerEdit(TaskOwnerEdit {
                task_id: LedgerTaskId(TASK.parse().unwrap()),
                expected_revision: 7,
                title: None,
                status: Some(OwnerTaskStatus::Waiting),
                done_when: None,
                due_ms: Some(None),
                goal_id: None,
            }),
            json!({ "kind": "task.owner_edit", "task_id": TASK, "expected_revision": 7, "status": "waiting", "due_ms": null }),
        ),
        (
            Command::TaskSetGoal(TaskSetGoal {
                task_id: LedgerTaskId(TASK.parse().unwrap()),
                expected_revision: 7,
                goal_id: None,
            }),
            json!({ "kind": "task.set_goal", "task_id": TASK, "expected_revision": 8, "goal_id": null }),
        ),
        (
            Command::TaskLinkMessage(TaskMessageLink {
                task_id: LedgerTaskId(TASK.parse().unwrap()),
                expected_revision: 7,
                message_id: MESSAGE.parse().unwrap(),
            }),
            json!({ "kind": "task.link_message", "task_id": TASK, "expected_revision": 8, "message_id": MESSAGE }),
        ),
        (
            Command::TaskUnlinkMessage(TaskMessageLink {
                task_id: LedgerTaskId(TASK.parse().unwrap()),
                expected_revision: 7,
                message_id: MESSAGE.parse().unwrap(),
            }),
            json!({ "kind": "task.unlink_message", "task_id": TASK, "expected_revision": 8, "message_id": MESSAGE }),
        ),
        (
            Command::TaskNotATask(TaskNotATask {
                task_id: LedgerTaskId(TASK.parse().unwrap()),
                expected_revision: 7,
                source_message_id: None,
            }),
            json!({ "kind": "task.not_a_task", "task_id": TASK, "expected_revision": 8 }),
        ),
    ];
    for (index, (mut command, expected)) in commands.into_iter().enumerate() {
        if index >= 2 {
            set_revision(&mut command, 8);
        }
        let receipt = ready(post(&fixture, "web-fixture", &command)).unwrap();
        assert_eq!(receipt.task.unwrap().revision, 8);
        let calls = fixture.calls.borrow();
        let envelope: LedgerCommandEnvelope = decode(calls[index].2.clone()).unwrap();
        assert!(envelope.is_valid());
        assert_eq!(
            calls[index],
            (
                "POST".into(),
                COMMANDS.into(),
                json!({ "command_id": "web-fixture", "command": expected })
            )
        );
    }
}

#[test]
fn due_dates_round_trip_across_the_transcript_timezone_change() {
    use orkestr_v2_ui::message_time::{date_input, end_of_date, parse};
    for (day, offset) in [
        ("2026-03-28", "+01:00"),
        ("2026-03-29", "+02:00"),
        ("2026-10-25", "+01:00"),
    ] {
        let expected = parse(&format!("{day}T23:59:59.999{offset}"));
        assert_eq!(end_of_date(day), expected);
        assert_eq!(date_input(expected.unwrap()), day);
    }
    assert!(end_of_date("2026-02-31").is_none());
}
