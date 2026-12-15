use orkestr_v2_contracts::task_center::{Counters, TaskCenterState::*, TaskRow};
use orkestr_v2_ui::{
    route::Route,
    task_center::{counter_unit, counts, groups, requires_owner, Page, TaskFilters},
};
use serde_json::json;

#[test]
fn reminders_follow_required_question_state_not_the_goal_category() {
    use orkestr_v2_contracts::ledger::{NeedsYouRequest, RequestState};
    let mut item: NeedsYouRequest = serde_json::from_value(json!({
        "request": {
            "id": "00000000-0000-4000-8000-000000000001", "short_ref": "R-1",
            "conversation_id": "00000000-0000-4000-8000-00000000000a", "request_key": "scope-review",
            "kind": "choice", "question": "Approve the scope?", "after_answer": "Continue the work",
            "blocking": true, "state": "open", "revision": 1, "delivery": "web_only",
            "created_ms": 1, "updated_ms": 1, "expires_ms": 200
        },
        "goal_review": { "goal_id": "00000000-0000-4000-8000-000000000002" }
    })).unwrap();
    assert!(
        requires_owner(&item, 100),
        "required goal decisions remain visible"
    );
    item.request.blocking = false;
    assert!(
        !requires_owner(&item, 100),
        "a suggestion has no attention badge"
    );
    item.request.blocking = true;
    assert!(
        !requires_owner(&item, 200),
        "expired questions do not keep asking"
    );
    for state in [
        RequestState::ResponseReceived,
        RequestState::Satisfied,
        RequestState::Cancelled,
    ] {
        item.request.state = state;
        assert!(!requires_owner(&item, 100), "{state:?}");
    }
}

fn row(number: i64, state: orkestr_v2_contracts::task_center::TaskCenterState) -> TaskRow {
    serde_json::from_value(json!({
        "conversation": { "id": "00000000-0000-4000-8000-00000000000a" },
        "task_id": format!("00000000-0000-4000-8000-{number:012}"),
        "task_number": number,
        "state": state,
        "request_ids": [],
        "revision": 1,
    }))
    .unwrap()
}

#[test]
fn groups_keep_status_order_and_preserve_order_within_a_status() {
    let rows = [
        row(3, Working),
        row(2, Unknown),
        row(1, NeedsYou),
        row(4, Working),
    ];
    let groups: Vec<_> = groups(&rows)
        .map(|(state, tasks)| {
            (
                state,
                tasks
                    .iter()
                    .map(|task| task.task_number)
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    assert_eq!(
        groups,
        [
            (NeedsYou, vec![1]),
            (Working, vec![3, 4]),
            (Unknown, vec![2])
        ]
    );
    assert!(rows[1].responsible.is_none());
}

#[test]
fn counters_keep_card_counts_distinct_and_hide_zero_unknowns() {
    let mut totals = Counters {
        needs_you: 4,
        working: 14_000,
        ready_for_review: 1,
        total: 14_002,
        exact: true,
        ..Default::default()
    };
    assert_eq!(counter_unit(NeedsYou, totals.needs_you), "cards");
    assert_eq!(counter_unit(NeedsYou, 1), "card");
    assert_eq!(counter_unit(Working, totals.working), "tasks");
    assert_eq!(
        counter_unit(ReadyForReview, totals.ready_for_review),
        "task"
    );
    let entries: Vec<_> = counts(&totals).collect();
    assert_eq!(
        entries,
        [
            (NeedsYou, 4),
            (Working, 14_000),
            (Waiting, 0),
            (ReadyForReview, 1),
            (Stalled, 0),
            (Completed, 0)
        ]
    );
    totals.unknown = 2;
    assert_eq!(counts(&totals).last(), Some((Unknown, 2)));
}

#[test]
fn task_center_bookmarks_round_trip_status_and_thread_filters() {
    let filtered =
        "#ledger/all?status=ready_for_review&conversation=00000000-0000-4000-8000-00000000000a";
    for hash in [
        "#ledger",
        "#ledger/all",
        "#ledger/threads",
        "#ledger/goals",
        "#ledger/coverage",
        filtered,
    ] {
        let route = Route::parse(hash).unwrap();
        assert!(route.is_task_center());
        assert_eq!(route.hash(), hash);
    }
    let Some(Route::LedgerAll(filters)) = Route::parse(filtered) else {
        panic!("expected All tasks with filters");
    };
    assert_eq!(filters.status, Some(ReadyForReview));
    assert!(filters.conversation.is_some());
    assert_eq!(
        TaskFilters::from_query("conversation=bad&status=bad"),
        TaskFilters::default()
    );
}

#[test]
fn paging_retains_unique_rows_and_replaces_the_server_total_and_cursor() {
    let mut first = Page {
        goal_counts: None,
        rows: vec![row(1, NeedsYou), row(2, Working)],
        next_cursor: Some("page+2&fixture".into()),
        total: 10,
        truncated: true,
    };
    first.append(
        Page {
            goal_counts: None,
            rows: vec![row(2, Working), row(3, Unknown)],
            next_cursor: Some("next".into()),
            total: 9,
            truncated: true,
        },
        |row| row.task_id,
    );
    assert_eq!(
        first
            .rows
            .iter()
            .map(|row| row.task_number)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(first.total, 9);
    assert_eq!(first.next_cursor.as_deref(), Some("next"));
    first.append(
        Page {
            goal_counts: None,
            rows: vec![],
            next_cursor: Some("next".into()),
            total: 9,
            truncated: true,
        },
        |row| row.task_id,
    );
    assert!(first.next_cursor.is_none());
    assert!(first.truncated);
}
