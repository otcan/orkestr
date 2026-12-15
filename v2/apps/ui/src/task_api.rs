//! Owner task reads and presentation models.
use crate::transport::{self, Failure};
use orkestr_v2_contracts::{
    ledger::{
        task_ref, DisplayState, LedgerGoalId, LedgerTaskDetail, LedgerTaskId, OwnerTaskStatus,
        ProgressMark, TaskLifecycle, WorkFields,
    },
    task_center::{
        ConversationTaskPage, TaskCenterState, TaskRow, TaskRuntimeObservation,
        TasksForMessagesPage, TasksForMessagesQuery,
    },
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

mod commands;
pub use commands::{applied_revision, send, set_revision, Command};
#[cfg(test)]
use commands::{post, COMMANDS};
pub use orkestr_v2_contracts::task_center::LinkedTaskChip as Chip;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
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

    pub fn owner_status(self) -> Option<OwnerTaskStatus> {
        match self {
            Self::Planned => Some(OwnerTaskStatus::Planned),
            Self::Active => Some(OwnerTaskStatus::Active),
            Self::Waiting => Some(OwnerTaskStatus::Waiting),
            Self::Done => Some(OwnerTaskStatus::Done),
            Self::Dropped => Some(OwnerTaskStatus::Dropped),
            Self::Stalled => None,
        }
    }
}

impl From<OwnerTaskStatus> for Status {
    fn from(status: OwnerTaskStatus) -> Self {
        match status {
            OwnerTaskStatus::Planned => Self::Planned,
            OwnerTaskStatus::Active => Self::Active,
            OwnerTaskStatus::Waiting => Self::Waiting,
            OwnerTaskStatus::Done => Self::Done,
            OwnerTaskStatus::Dropped => Self::Dropped,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub task_id: LedgerTaskId,
    pub t_ref: String,
    pub title: String,
    pub status: Status,
    pub task_center_state: TaskCenterState,
    pub revision: i64,
    pub goal_id: Option<String>,
    pub done_when: String,
    pub due_ms: Option<i64>,
    pub linked_message_ids: Vec<String>,
    pub linked_messages_truncated: bool,
    pub evidence: Option<String>,
    pub work: TaskOverview,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskOverview {
    pub display: Option<DisplayState>,
    pub lifecycle: Option<TaskLifecycle>,
    pub runtime: Option<TaskRuntimeObservation>,
    pub active_run_id: Option<Uuid>,
    pub reason: Option<String>,
    pub next_action: Option<String>,
    pub responsible: Option<String>,
    pub waiting_for: Option<String>,
    pub next_check_ms: Option<i64>,
    pub fields: WorkFields,
    pub verified_progress: Option<ProgressMark>,
}

pub(crate) fn short_ref(row: &TaskRow) -> String {
    if row.t_ref.is_empty() {
        task_ref(row.task_number)
    } else {
        row.t_ref.clone()
    }
}

impl From<TaskRow> for Task {
    fn from(row: TaskRow) -> Self {
        let t_ref = short_ref(&row);
        let mut status = Status::from(row.owner_status);
        if row.state == TaskCenterState::Stalled && status.is_open() {
            status = Status::Stalled;
        }
        let evidence = row.evidence.filter(|items| !items.is_empty()).map(|items| {
            items
                .into_iter()
                .map(|item| format!("{} · {}", item.reference, item.validation))
                .collect::<Vec<_>>()
                .join(" · ")
        });
        Self {
            task_id: row.task_id,
            t_ref,
            title: row.current_task.unwrap_or_default(),
            status,
            task_center_state: row.state,
            revision: row.revision,
            goal_id: row.goal_id.map(|id| id.to_string()),
            done_when: row.completion_criteria.unwrap_or_default(),
            due_ms: row.due_ms,
            linked_message_ids: row
                .linked_message_ids
                .into_iter()
                .map(|id| id.to_string())
                .collect(),
            linked_messages_truncated: row.linked_messages_truncated,
            evidence,
            work: TaskOverview {
                display: row.display,
                lifecycle: row.lifecycle,
                runtime: row.linked_runtime,
                active_run_id: row.active_run_id,
                reason: row.status,
                next_action: row.next_action,
                responsible: row.responsible,
                waiting_for: row.waiting_for,
                next_check_ms: row.next_check_ms,
                fields: row.work_fields,
                verified_progress: row.last_verified_progress,
            },
        }
    }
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TaskCounts {
    pub open: usize,
    pub waiting: usize,
}

impl ThreadTasks {
    pub fn for_goal(&self, goal_id: &str) -> &[Task] {
        self.goals
            .iter()
            .find(|group| group.goal.id == goal_id)
            .map_or(&[], |group| group.tasks.as_slice())
    }

    pub fn counts(&self) -> TaskCounts {
        let mut counts = TaskCounts::default();
        for task in self.tasks() {
            counts.open += usize::from(task.status.is_open());
            counts.waiting += usize::from(task.task_center_state == TaskCenterState::Waiting);
        }
        counts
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
        let page: ConversationTaskPage =
            decode(client.request("GET", &page_path, Value::Null).await?)?;
        for group in page.groups {
            if group
                .tasks
                .iter()
                .any(|row| row.conversation.id.to_string() != conversation)
            {
                return Err("Task page belongs to a different conversation."
                    .to_string()
                    .into());
            }
            let tasks = group
                .tasks
                .into_iter()
                .map(Task::from)
                .filter(|task| task_ids.insert(task.task_id));
            if let Some((id, number)) = group.goal_id.zip(group.goal_n) {
                let id = id.to_string();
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

/// Task detail with the optional plan-mirroring extension.
#[derive(Deserialize)]
pub struct TaskMeta {
    #[serde(flatten)]
    detail: LedgerTaskDetail,
    pub agent_plan: Option<Plan>,
}

impl TaskMeta {
    pub fn turn_dispositions(&self) -> &[orkestr_v2_contracts::ledger::LedgerTurnDisposition] {
        &self.detail.turn_dispositions
    }
    pub fn created_ms(&self) -> i64 {
        self.detail.task.created_ms
    }
}

pub async fn meta(client: &impl TaskClient, task_id: LedgerTaskId) -> Result<TaskMeta, Failure> {
    let path = format!("/api/v2/ledger/tasks/{task_id}");
    decode(client.request("GET", &path, Value::Null).await?)
}

pub fn message_id(value: &str) -> Result<Uuid, Failure> {
    Uuid::parse_str(value).map_err(|_| "Invalid task message ID.".to_string().into())
}

pub fn goal_id(value: &str) -> Result<Option<LedgerGoalId>, Failure> {
    if value.is_empty() {
        return Ok(None);
    }
    Uuid::parse_str(value)
        .map(|id| Some(LedgerGoalId(id)))
        .map_err(|_| "Invalid task goal ID.".to_string().into())
}

pub async fn for_messages(
    client: &impl TaskClient,
    conversation: &str,
    message_ids: &[String],
) -> Result<MessageTasks, Failure> {
    let path = format!("/api/v2/ledger/conversations/{conversation}/tasks-for-messages");
    let mut linked = MessageTasks::new();
    for batch in message_ids.chunks(100) {
        let query = TasksForMessagesQuery {
            message_ids: batch
                .iter()
                .map(|id| message_id(id))
                .collect::<Result<_, _>>()?,
        };
        let result: TasksForMessagesPage =
            decode(client.request("POST", &path, json!(query)).await?)?;
        linked.extend(
            result
                .messages
                .into_iter()
                .map(|item| (item.message_id.to_string(), (item.tasks, item.truncated))),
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
