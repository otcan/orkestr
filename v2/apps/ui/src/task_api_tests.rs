use super::*;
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
        "plan": {
            "provider": "claude",
            "updated_ms": 42,
            "items": [{ "text": "Review the first sample", "status": "in_progress" }]
        }
    })
}

#[test]
fn task_center_rows_keep_read_fields_and_conversation_grouping() {
    let page: SnapshotPage =
        decode(json!({ "rows": [row()], "total": 1, "truncated": false })).unwrap();
    let task = page.rows.into_iter().next().unwrap().task();
    assert_eq!(task.status, Status::Stalled);
    assert_eq!(task.t_ref, "T-31");
    assert_eq!(task.linked_message_ids, [MESSAGE]);
    assert_eq!(task.plan.unwrap().steps[0].status, StepStatus::InProgress);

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
            Command::Create {
                conversation_id: CONV.into(),
                title: "Review samples".into(),
                done_when: "Two reviews recorded".into(),
                due_ms: Some(12),
                goal_id: None,
                source_message_ids: vec![MESSAGE.into()],
                start_now: true,
            },
            json!({ "kind": "task.owner_create", "conversation_id": CONV, "title": "Review samples",
            "done_when": "Two reviews recorded", "due_ms": 12, "goal_id": null,
            "source_message_ids": [MESSAGE], "start_now": true }),
        ),
        (
            Command::Edit {
                task_id: TASK.into(),
                expected_revision: 7,
                title: None,
                status: Some(Status::Waiting),
                done_when: None,
                due_ms: Some(None),
            },
            json!({ "kind": "task.owner_edit", "task_id": TASK, "expected_revision": 7, "status": "waiting", "due_ms": null }),
        ),
        (
            Command::SetGoal {
                task_id: TASK.into(),
                expected_revision: 7,
                goal_id: None,
            },
            json!({ "kind": "task.set_goal", "task_id": TASK, "expected_revision": 8, "goal_id": null }),
        ),
        (
            Command::Link {
                task_id: TASK.into(),
                expected_revision: 7,
                message_id: MESSAGE.into(),
            },
            json!({ "kind": "task.link_message", "task_id": TASK, "expected_revision": 8, "message_id": MESSAGE }),
        ),
        (
            Command::Unlink {
                task_id: TASK.into(),
                expected_revision: 7,
                message_id: MESSAGE.into(),
            },
            json!({ "kind": "task.unlink_message", "task_id": TASK, "expected_revision": 8, "message_id": MESSAGE }),
        ),
        (
            Command::NotATask {
                task_id: TASK.into(),
                expected_revision: 7,
            },
            json!({ "kind": "task.not_a_task", "task_id": TASK, "expected_revision": 8 }),
        ),
    ];
    for (index, (mut command, expected)) in commands.into_iter().enumerate() {
        if index >= 2 {
            command.set_revision(8);
        }
        let receipt = ready(post(&fixture, "web-fixture", &json!(command))).unwrap();
        assert_eq!(receipt.task.unwrap().revision, 8);
        assert_eq!(
            fixture.calls.borrow()[index],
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
