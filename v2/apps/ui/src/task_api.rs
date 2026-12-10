//! Owner task wire adapter. Keep the new ledger fields and routes here until
//! this UI can use the shared task-owner contract.
use crate::transport::{self, Failure};
use orkestr_v2_contracts::task_center::{TaskCenterState, TaskRow};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

mod commands;
pub use commands::{applied_revision, send, Command};
#[cfg(test)]
use commands::{post, COMMANDS};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Planned,
    Active,
    Waiting,
    Stalled,
    Done,
    Dropped,
}

impl Status {
    pub const ALL: [Self; 6] = [
        Self::Planned,
        Self::Active,
        Self::Waiting,
        Self::Stalled,
        Self::Done,
        Self::Dropped,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Planned => "Planned",
            Self::Active => "Active",
            Self::Waiting => "Waiting",
            Self::Stalled => "Stalled",
            Self::Done => "Done",
            Self::Dropped => "Dropped",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Stalled => "stalled",
            Self::Done => "done",
            Self::Dropped => "dropped",
        }
    }

    pub fn is_open(self) -> bool {
        !matches!(self, Self::Done | Self::Dropped)
    }
}

/// The existing Task Center row and PR A's additions are served together in
/// both the global Task Center page and the conversation groups.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SnapshotRow {
    #[serde(flatten)]
    pub ledger: TaskRow,
    #[serde(default)]
    pub t_ref: String,
    goal_id: Option<String>,
    due_ms: Option<i64>,
    owner_status: Option<Status>,
    #[serde(default)]
    linked_message_ids: Vec<String>,
    #[serde(default)]
    linked_messages_truncated: bool,
    #[serde(alias = "agent_plan")]
    plan: Option<Plan>,
    created_ms: Option<i64>,
}

impl SnapshotRow {
    pub fn short_ref(&self) -> String {
        if self.t_ref.is_empty() {
            format!("T-{}", self.ledger.task_number)
        } else {
            self.t_ref.clone()
        }
    }

    pub(crate) fn task(self) -> Task {
        let t_ref = self.short_ref();
        let owner_status = self.owner_status.unwrap_or_default();
        let status = match self.ledger.state {
            TaskCenterState::Stalled if owner_status.is_open() => Status::Stalled,
            _ => owner_status,
        };
        let evidence = self
            .ledger
            .evidence
            .filter(|items| !items.is_empty())
            .map(|items| {
                items
                    .into_iter()
                    .map(|item| format!("{} · {}", item.reference, item.validation))
                    .collect::<Vec<_>>()
                    .join(" · ")
            });
        Task {
            task_id: self.ledger.task_id.to_string(),
            t_ref,
            title: self.ledger.current_task.unwrap_or_default(),
            status,
            revision: self.ledger.revision,
            goal_id: self.goal_id,
            done_when: self.ledger.completion_criteria.unwrap_or_default(),
            due_ms: self.due_ms,
            linked_message_ids: self.linked_message_ids,
            linked_messages_truncated: self.linked_messages_truncated,
            plan: self.plan,
            evidence,
            created_ms: self.created_ms,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SnapshotPage {
    pub rows: Vec<SnapshotRow>,
    pub next_cursor: Option<String>,
    pub total: u64,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub task_id: String,
    pub t_ref: String,
    pub title: String,
    pub status: Status,
    pub revision: i64,
    pub goal_id: Option<String>,
    pub done_when: String,
    pub due_ms: Option<i64>,
    pub linked_message_ids: Vec<String>,
    pub linked_messages_truncated: bool,
    pub plan: Option<Plan>,
    pub evidence: Option<String>,
    pub created_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Goal {
    pub id: String,
    pub number: i64,
    pub title: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoalGroup {
    pub goal: Goal,
    pub tasks: Vec<Task>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThreadTasks {
    pub goals: Vec<GoalGroup>,
    pub no_goal: Vec<Task>,
}

impl ThreadTasks {
    pub fn for_goal(&self, goal_id: &str) -> &[Task] {
        self.goals
            .iter()
            .find(|group| group.goal.id == goal_id)
            .map_or(&[], |group| group.tasks.as_slice())
    }

    pub fn open_count(&self) -> usize {
        self.tasks().filter(|task| task.status.is_open()).count()
    }

    pub fn tasks(&self) -> impl Iterator<Item = &Task> {
        self.goals
            .iter()
            .flat_map(|group| &group.tasks)
            .chain(&self.no_goal)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Plan {
    pub provider: PlanProvider,
    pub updated_ms: i64,
    #[serde(rename = "items", alias = "steps")]
    pub steps: Vec<PlanStep>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanProvider {
    #[serde(alias = "claude_code")]
    Claude,
    Codex,
}

impl PlanProvider {
    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct PlanStep {
    pub text: String,
    pub status: StepStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    #[serde(alias = "planned")]
    Pending,
    #[serde(alias = "active")]
    InProgress,
    #[serde(alias = "done")]
    Completed,
}

#[derive(Deserialize)]
struct ConversationPage {
    groups: Vec<Group>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct Group {
    goal_id: Option<String>,
    goal_n: Option<i64>,
    title: String,
    tasks: Vec<SnapshotRow>,
}

#[derive(Deserialize)]
struct MessagesPage {
    messages: Vec<MessageResult>,
}

#[derive(Deserialize)]
struct MessageResult {
    message_id: String,
    tasks: Vec<Chip>,
    truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct Chip {
    pub task_id: String,
    pub t_ref: String,
    pub title: String,
}

pub type MessageTasks = BTreeMap<String, (Vec<Chip>, bool)>;

pub trait TaskClient {
    async fn request(&self, method: &str, path: &str, body: Value) -> Result<Value, Failure>;
}

pub struct BrowserTasks<'a>(pub &'a str);

impl TaskClient for BrowserTasks<'_> {
    async fn request(&self, method: &str, path: &str, body: Value) -> Result<Value, Failure> {
        transport::request(method, path, body, self.0, "").await
    }
}

const MAX_THREAD_TASK_PAGES: usize = 20;

pub async fn thread(client: &impl TaskClient, conversation: &str) -> Result<ThreadTasks, Failure> {
    let path = format!("/api/v2/ledger/conversations/{conversation}/tasks");
    let mut snapshot = ThreadTasks::default();
    let mut cursor: Option<String> = None;
    let mut visited = BTreeSet::new();
    let mut task_ids = BTreeSet::new();
    for _ in 0..MAX_THREAD_TASK_PAGES {
        let page_path = cursor.as_deref().map_or_else(
            || path.clone(),
            |cursor| {
                format!(
                    "{path}?cursor={}",
                    crate::task_center_client::escaped(cursor)
                )
            },
        );
        let page: ConversationPage = decode(client.request("GET", &page_path, Value::Null).await?)?;
        for group in page.groups {
            if group
                .tasks
                .iter()
                .any(|row| row.ledger.conversation.id.to_string() != conversation)
            {
                return Err("Task page belongs to a different conversation."
                    .to_string()
                    .into());
            }
            let tasks = group
                .tasks
                .into_iter()
                .map(SnapshotRow::task)
                .filter(|task| task_ids.insert(task.task_id.clone()));
            if let Some((id, number)) = group.goal_id.zip(group.goal_n) {
                if let Some(current) = snapshot
                    .goals
                    .iter_mut()
                    .find(|current| current.goal.id == id)
                {
                    current.tasks.extend(tasks);
                } else {
                    snapshot.goals.push(GoalGroup {
                        goal: Goal {
                            id,
                            number,
                            title: group.title,
                        },
                        tasks: tasks.collect(),
                    });
                }
            } else {
                snapshot.no_goal.extend(tasks);
            }
        }
        let Some(next) = page.next_cursor else {
            return Ok(snapshot);
        };
        if !visited.insert(next.clone()) {
            return Err("Task page returned a repeated cursor.".to_string().into());
        }
        cursor = Some(next);
    }
    Err("Too many task pages to load for this conversation."
        .to_string()
        .into())
}

/// The plan-mirror lane currently publishes this on the owner task detail.
#[derive(Deserialize)]
pub struct TaskMeta {
    task: Option<Created>,
    pub agent_plan: Option<Plan>,
}

#[derive(Deserialize)]
struct Created {
    created_ms: i64,
}

impl TaskMeta {
    pub fn created_ms(&self) -> Option<i64> {
        self.task.as_ref().map(|task| task.created_ms)
    }
}

pub async fn meta(client: &impl TaskClient, task_id: &str) -> Result<TaskMeta, Failure> {
    let path = format!("/api/v2/ledger/tasks/{task_id}");
    decode(client.request("GET", &path, Value::Null).await?)
}

pub async fn for_messages(
    client: &impl TaskClient,
    conversation: &str,
    message_ids: &[String],
) -> Result<MessageTasks, Failure> {
    let path = format!("/api/v2/ledger/conversations/{conversation}/tasks-for-messages");
    let mut linked = MessageTasks::new();
    for batch in message_ids.chunks(100) {
        let result: MessagesPage = decode(
            client
                .request("POST", &path, json!({ "message_ids": batch }))
                .await?,
        )?;
        linked.extend(
            result
                .messages
                .into_iter()
                .map(|item| (item.message_id, (item.tasks, item.truncated))),
        );
    }
    Ok(linked)
}

fn decode<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, Failure> {
    serde_json::from_value(value).map_err(|_| "Unexpected task API contract".to_string().into())
}

#[cfg(test)]
#[path = "task_api_tests.rs"]
mod tests;
