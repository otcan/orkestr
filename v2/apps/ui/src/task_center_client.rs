use crate::{
    task_api::{SnapshotPage, SnapshotRow},
    transport::{self, Failure},
};
use orkestr_v2_contracts::task_center::{
    TaskCenterSnapshot, TaskListQuery, ThreadListPage, ThreadListQuery,
};
use orkestr_v2_ui::task_center::{Page, TaskFilters};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fmt::Write;

pub const COUNTERS_PATH: &str = "/api/v2/task-center/counters";

pub trait TaskCenterRead {
    async fn counters(&self) -> Result<TaskCenterSnapshot, Failure>;
    async fn tasks(&self, query: TaskListQuery) -> Result<SnapshotPage, Failure>;
    async fn threads(&self, query: ThreadListQuery) -> Result<ThreadListPage, Failure>;
}

#[derive(Clone, Copy)]
pub struct BrowserTaskCenter;

impl TaskCenterRead for BrowserTaskCenter {
    async fn counters(&self) -> Result<TaskCenterSnapshot, Failure> {
        get(COUNTERS_PATH).await
    }

    async fn tasks(&self, query: TaskListQuery) -> Result<SnapshotPage, Failure> {
        let filters = TaskFilters {
            status: query.status,
            conversation: query.conversation,
        };
        let path = page_path(
            "tasks",
            filters.query(),
            query.cursor.as_deref(),
            query.limit,
        );
        get(&path).await
    }

    async fn threads(&self, query: ThreadListQuery) -> Result<ThreadListPage, Failure> {
        use orkestr_v2_contracts::task_center::GoalThreadFilter;
        let mut filters = Vec::new();
        if query.without_goals == Some(true) {
            filters.push("without_goals=true".into());
        }
        if let Some(goals) = query.goals {
            let mode = match goals {
                GoalThreadFilter::All => "all",
                GoalThreadFilter::WithGoals => "with_goals",
                GoalThreadFilter::DecisionNeeded => "decision_needed",
                GoalThreadFilter::NoGoalYet => "no_goal_yet",
            };
            filters.push(format!("goals={mode}"));
        }
        if let Some(search) = query.search {
            filters.push(format!("search={}", escaped(&search)));
        }
        get(&page_path(
            "threads",
            filters.join("&"),
            query.cursor.as_deref(),
            query.limit,
        ))
        .await
    }
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, Failure> {
    transport::request("GET", path, Value::Null, "", "").await
}

pub(crate) fn escaped(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

fn page_path(route: &str, filters: String, cursor: Option<&str>, limit: Option<u32>) -> String {
    let mut path = format!("/api/v2/task-center/{route}");
    let query: Vec<_> = [
        (!filters.is_empty()).then_some(filters),
        cursor.map(|cursor| format!("cursor={}", escaped(cursor))),
        limit.map(|limit| format!("limit={limit}")),
    ]
    .into_iter()
    .flatten()
    .collect();
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query.join("&"));
    }
    path
}

pub async fn tasks(
    client: &impl TaskCenterRead,
    filters: TaskFilters,
    cursor: Option<String>,
) -> Result<Page<SnapshotRow>, Failure> {
    let page = client
        .tasks(TaskListQuery {
            status: filters.status,
            conversation: filters.conversation,
            cursor,
            limit: Some(50),
        })
        .await?;
    Ok(Page {
        goal_counts: None,
        rows: page.rows,
        next_cursor: page.next_cursor,
        total: page.total,
        truncated: page.truncated,
    })
}

pub async fn threads(
    client: &impl TaskCenterRead,
    query: ThreadListQuery,
) -> Result<Page<orkestr_v2_contracts::task_center::ThreadSummary>, Failure> {
    let page = client.threads(query).await?;
    Ok(Page {
        goal_counts: page.goal_counts,
        rows: page.rows,
        next_cursor: page.next_cursor,
        total: page.total,
        truncated: page.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::task_center::TaskCenterState;
    use std::{
        future::Future,
        task::{Context, Poll, Waker},
    };

    struct Fixture;

    impl TaskCenterRead for Fixture {
        async fn counters(&self) -> Result<TaskCenterSnapshot, Failure> {
            Ok(TaskCenterSnapshot {
                counters: orkestr_v2_contracts::task_center::Counters {
                    exact: true,
                    ..Default::default()
                },
                snapshot_revision: "fixture".into(),
            })
        }

        async fn tasks(&self, query: TaskListQuery) -> Result<SnapshotPage, Failure> {
            assert_eq!(query.status, Some(TaskCenterState::Unknown));
            assert!(query.conversation.is_some());
            assert_eq!(query.cursor.as_deref(), Some("old+cursor&value"));
            assert_eq!(query.limit, Some(50));
            Ok(SnapshotPage {
                rows: vec![],
                next_cursor: None,
                total: 0,
                truncated: false,
            })
        }

        async fn threads(&self, query: ThreadListQuery) -> Result<ThreadListPage, Failure> {
            assert!(query.cursor.is_none());
            Ok(ThreadListPage {
                goal_counts: None,
                rows: vec![],
                next_cursor: None,
                total: 0,
                truncated: false,
            })
        }
    }

    #[test]
    fn typed_filters_and_opaque_cursor_reach_the_client() {
        let filters = TaskFilters::from_query(
            "status=unknown&conversation=00000000-0000-4000-8000-00000000000a",
        );
        let fixture = Fixture;
        let mut future = std::pin::pin!(tasks(
            &fixture,
            filters.clone(),
            Some("old+cursor&value".into())
        ));
        let Poll::Ready(Ok(page)) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("fixture should return the filtered page immediately");
        };
        assert_eq!(page.total, 0);
        assert_eq!(
            page_path("tasks", filters.query(), Some("old+cursor&value"), Some(50)),
            "/api/v2/task-center/tasks?status=unknown&conversation=00000000-0000-4000-8000-00000000000a&cursor=old%2Bcursor%26value&limit=50"
        );
    }
}
