//! Task Center read models shared by navigation and rendering.
use orkestr_v2_contracts::{
    ledger::{NeedsYouRequest, RequestState},
    task_center::{Counters, TaskCenterState, TaskRow},
    ConversationId,
};
use std::collections::HashSet;

use TaskCenterState::*;

/// A reminder is earned by a current, required question. Suggestions and
/// answers already being checked stay available in the thread without badges.
pub fn requires_owner(item: &NeedsYouRequest, now_ms: i64) -> bool {
    item.request.blocking
        && item.request.state == RequestState::Open
        && item
            .request
            .expires_ms
            .is_none_or(|expires| expires > now_ms)
}

pub const STATES: [TaskCenterState; 8] = [
    NeedsYou,
    Working,
    Waiting,
    Idle,
    ReadyForReview,
    Stalled,
    Completed,
    Unknown,
];

pub fn state_label(state: TaskCenterState) -> &'static str {
    match state {
        NeedsYou => "Needs you",
        Working => "Working",
        Waiting => "Waiting",
        Idle => "Idle",
        ReadyForReview => "Ready for review",
        Stalled => "Stalled",
        Completed => "Completed",
        Unknown => "Unknown",
    }
}

pub fn state_slug(state: TaskCenterState) -> &'static str {
    match state {
        NeedsYou => "needs_you",
        Working => "working",
        Waiting => "waiting",
        Idle => "idle",
        ReadyForReview => "ready_for_review",
        Stalled => "stalled",
        Completed => "completed",
        Unknown => "unknown",
    }
}

pub fn state_from_slug(slug: &str) -> Option<TaskCenterState> {
    STATES.into_iter().find(|&state| state_slug(state) == slug)
}

pub fn counter_unit(state: TaskCenterState, count: u64) -> &'static str {
    match (state, count) {
        (NeedsYou, 1) => "card",
        (NeedsYou, _) => "cards",
        (_, 1) => "task",
        _ => "tasks",
    }
}

pub fn counts(counters: &Counters) -> impl Iterator<Item = (TaskCenterState, u64)> {
    STATES
        .into_iter()
        .zip([
            counters.needs_you,
            counters.working,
            counters.waiting,
            counters.idle,
            counters.ready_for_review,
            counters.stalled,
            counters.completed,
            counters.unknown,
        ])
        .filter(|&(state, count)| !matches!(state, Unknown | Idle) || count > 0)
}

pub fn groups(rows: &[TaskRow]) -> impl Iterator<Item = (TaskCenterState, Vec<&TaskRow>)> {
    STATES.into_iter().filter_map(|state| {
        let group: Vec<_> = rows.iter().filter(|row| row.state == state).collect();
        (!group.is_empty()).then_some((state, group))
    })
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskFilters {
    pub status: Option<TaskCenterState>,
    pub conversation: Option<ConversationId>,
}

impl TaskFilters {
    pub fn from_query(query: &str) -> Self {
        let mut filters = Self::default();
        for (key, value) in query.split('&').filter_map(|item| item.split_once('=')) {
            match key {
                "status" => filters.status = state_from_slug(value),
                "conversation" => filters.conversation = conversation_id(value),
                _ => {}
            }
        }
        filters
    }

    pub fn query(&self) -> String {
        let mut query = Vec::new();
        if let Some(state) = self.status {
            query.push(format!("status={}", state_slug(state)));
        }
        if let Some(id) = &self.conversation {
            query.push(format!("conversation={id}"));
        }
        query.join("&")
    }
}

pub fn conversation_id(value: &str) -> Option<ConversationId> {
    let id: ConversationId = serde_json::from_value(value.into()).ok()?;
    (!id.0.is_nil()).then_some(id)
}

pub struct Page<T> {
    pub goal_counts: Option<orkestr_v2_contracts::task_center::GoalThreadCounts>,
    pub rows: Vec<T>,
    pub next_cursor: Option<String>,
    pub total: u64,
    pub truncated: bool,
}

impl<T> Page<T> {
    /// Keep a single keyed row if adjacent reads overlap.
    pub fn append<K: Eq + std::hash::Hash>(&mut self, next: Self, key: impl Fn(&T) -> K) {
        let mut seen: HashSet<_> = self.rows.iter().map(&key).collect();
        self.rows
            .extend(next.rows.into_iter().filter(|row| seen.insert(key(row))));
        self.next_cursor = next
            .next_cursor
            .filter(|cursor| Some(cursor) != self.next_cursor.as_ref());
        self.total = next.total;
        self.goal_counts = next.goal_counts;
        self.truncated = next.truncated;
    }
}
