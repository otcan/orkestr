use crate::transport::{self, Failure};
use orkestr_v2_contracts::task_center::{
    GoalListPage, GoalListQuery, GoalRow, TaskCenterSnapshot, TaskListPage, TaskListQuery,
    ThreadListPage, ThreadListQuery,
};
use orkestr_v2_ui::task_center::{Page, TaskFilters};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::fmt::Write;

pub const COUNTERS_PATH: &str = "/api/v2/task-center/counters";

pub trait TaskCenterRead {
    async fn counters(&self) -> Result<TaskCenterSnapshot, Failure>;
    async fn tasks(&self, query: TaskListQuery) -> Result<TaskListPage, Failure>;
    async fn threads(&self, query: ThreadListQuery) -> Result<ThreadListPage, Failure>;
    async fn goals(&self, query: GoalListQuery) -> Result<GoalListPage, Failure>;
}

#[derive(Clone, Copy)]
pub struct BrowserTaskCenter;

impl TaskCenterRead for BrowserTaskCenter {
    async fn counters(&self) -> Result<TaskCenterSnapshot, Failure> {
        get(COUNTERS_PATH).await
    }

    async fn tasks(&self, query: TaskListQuery) -> Result<TaskListPage, Failure> {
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
        let path = page_path(
            "threads",
            if query.without_goals == Some(true) {
                "without_goals=true".into()
            } else {
                String::new()
            },
            query.cursor.as_deref(),
            query.limit,
        );
        get(&path).await
    }

    async fn goals(&self, query: GoalListQuery) -> Result<GoalListPage, Failure> {
        let path = page_path(
            "goals/all",
            String::new(),
            query.cursor.as_deref(),
            query.limit,
        );
        get(&path).await
    }
}

pub async fn get<T: DeserializeOwned>(path: &str) -> Result<T, Failure> {
    transport::request("GET", path, Value::Null, "", "").await
}

fn escaped(value: &str) -> String {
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
) -> Result<Page<orkestr_v2_contracts::task_center::TaskRow>, Failure> {
    let page = client
        .tasks(TaskListQuery {
            status: filters.status,
            conversation: filters.conversation,
            cursor,
            limit: Some(50),
        })
        .await?;
    Ok(Page {
        rows: page.rows,
        next_cursor: page.next_cursor,
        total: page.total,
        truncated: page.truncated,
    })
}

pub async fn threads(
    client: &impl TaskCenterRead,
    cursor: Option<String>,
    without_goals: bool,
) -> Result<Page<orkestr_v2_contracts::task_center::ThreadSummary>, Failure> {
    let page = client
        .threads(ThreadListQuery {
            without_goals: without_goals.then_some(true),
            cursor,
            limit: Some(50),
        })
        .await?;
    Ok(Page {
        rows: page.rows,
        next_cursor: page.next_cursor,
        total: page.total,
        truncated: page.truncated,
    })
}

pub async fn goals(
    client: &impl TaskCenterRead,
    cursor: Option<String>,
) -> Result<Page<GoalRow>, Failure> {
    let page = client
        .goals(GoalListQuery {
            cursor,
            limit: Some(50),
        })
        .await?;
    Ok(Page {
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

        async fn tasks(&self, query: TaskListQuery) -> Result<TaskListPage, Failure> {
            assert_eq!(query.status, Some(TaskCenterState::Unknown));
            assert!(query.conversation.is_some());
            assert_eq!(query.cursor.as_deref(), Some("old+cursor&value"));
            assert_eq!(query.limit, Some(50));
            Ok(TaskListPage {
                rows: vec![],
                next_cursor: None,
                total: 0,
                truncated: false,
            })
        }

        async fn threads(&self, query: ThreadListQuery) -> Result<ThreadListPage, Failure> {
            assert!(query.cursor.is_none());
            Ok(ThreadListPage {
                rows: vec![],
                next_cursor: None,
                total: 0,
                truncated: false,
            })
        }

        async fn goals(&self, query: GoalListQuery) -> Result<GoalListPage, Failure> {
            assert_eq!(query.cursor.as_deref(), Some("old+cursor&value"));
            assert_eq!(query.limit, Some(50));
            Ok(GoalListPage {
                rows: vec![],
                next_cursor: Some("next".into()),
                total: 61,
                truncated: true,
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

    #[test]
    fn goals_forward_the_cursor_and_preserve_the_page_metadata() {
        let fixture = Fixture;
        let mut future = std::pin::pin!(goals(&fixture, Some("old+cursor&value".into())));
        let Poll::Ready(Ok(page)) = future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("fixture should return the goals page immediately");
        };
        assert_eq!(page.total, 61);
        assert!(page.truncated);
        assert_eq!(page.next_cursor.as_deref(), Some("next"));
        assert_eq!(
            page_path(
                "goals/all",
                String::new(),
                Some("old+cursor&value"),
                Some(50)
            ),
            "/api/v2/task-center/goals/all?cursor=old%2Bcursor%26value&limit=50"
        );
    }
}
