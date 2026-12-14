use super::*;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskGoalGroup {
    pub goal_id: Option<LedgerGoalId>,
    pub goal_n: Option<i64>,
    pub title: String,
    pub tasks: Vec<TaskRow>,
}

/// A conversation-scoped slice of the task page, grouped by canonical goal.
/// Each page repeats the conversation's goal groups, even when a group has
/// no tasks on that page. Merge pages by goal ID using the same query scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationTaskPage {
    pub groups: Vec<TaskGoalGroup>,
    pub next_cursor: Option<String>,
    pub total: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TasksForMessagesQuery {
    pub message_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkedTaskChip {
    pub task_id: LedgerTaskId,
    pub t_ref: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasksForMessage {
    pub message_id: Uuid,
    pub tasks: Vec<LinkedTaskChip>,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TasksForMessagesPage {
    pub messages: Vec<TasksForMessage>,
}
