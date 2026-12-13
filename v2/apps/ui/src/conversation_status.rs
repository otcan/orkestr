//! Per-conversation list badges from read-only execution and queue observations.
//! A badge is presentation only; it never admits, stops or accepts work.
use orkestr_v2_contracts::{
    ExecutionPhase, ExecutionStatus, ExecutionWindowQueue, QueuedWindowState,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Working,
    Queued,
    Attention,
}
impl Tone {
    pub fn class(self) -> &'static str {
        match self {
            Tone::Working => "status-working",
            Tone::Queued => "status-queued",
            Tone::Attention => "status-attention",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowStatus {
    pub label: String,
    pub tone: Tone,
}

/// Owner-wide slot usage reported by any conversation's queue read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slots {
    pub capacity: u32,
    pub active: u32,
    pub queued: u32,
}
impl Slots {
    pub fn label(&self) -> String {
        let mut text = format!(
            "{} of {} work slots in use",
            self.active.min(self.capacity),
            self.capacity
        );
        if self.queued > 0 {
            text.push_str(&format!(" · {} queued", self.queued));
        }
        text
    }
}

pub fn valid_queue(queue: &ExecutionWindowQueue, id: &str) -> bool {
    queue.conversation_id.to_string() == id
        && (1..=64).contains(&queue.capacity)
        && queue.entries.len() <= 256
        && queue
            .entries
            .iter()
            .all(|e| e.conversation_id == queue.conversation_id)
}

pub fn valid_execution(status: &ExecutionStatus, id: &str) -> bool {
    status.conversation_id.to_string() == id && status.is_valid()
}

/// The single most relevant badge; `None` means idle or unknown.
pub fn row_status(
    execution: Option<&ExecutionStatus>,
    queue: Option<&ExecutionWindowQueue>,
) -> Option<RowStatus> {
    let waiting = queue.map(|q| {
        q.entries
            .iter()
            .filter(|e| e.state == QueuedWindowState::Queued)
            .filter_map(|e| e.position)
            .min()
    });
    let queued = queue.is_some_and(|q| {
        q.entries
            .iter()
            .any(|e| e.state == QueuedWindowState::Queued)
    });
    let phase = execution.map(|s| s.phase);
    let (label, tone) = match phase {
        Some(ExecutionPhase::AwaitingAcceptance) => ("Reply ready".to_string(), Tone::Attention),
        Some(ExecutionPhase::Blocked) => ("Needs attention".into(), Tone::Attention),
        Some(ExecutionPhase::Failed) => ("Failed".into(), Tone::Attention),
        Some(ExecutionPhase::Running) => ("Working".into(), Tone::Working),
        Some(ExecutionPhase::Starting) => ("Starting".into(), Tone::Working),
        Some(ExecutionPhase::CancelRequested) => ("Stopping".into(), Tone::Working),
        _ if queued => (
            match waiting.flatten() {
                Some(position) => format!("Queued #{position}"),
                None => "Queued".into(),
            },
            Tone::Queued,
        ),
        Some(ExecutionPhase::Queued) => ("Waiting".into(), Tone::Queued),
        _ => return None,
    };
    Some(RowStatus { label, tone })
}

/// Match the server's status request cap. Keep the recent set live and
/// refresh the rest in bounded batches without growing the live watch URL.
pub const STATUS_BATCH: usize = 50;

pub fn status_groups(ids: impl IntoIterator<Item = String>) -> [Vec<String>; 2] {
    let mut seen = std::collections::BTreeSet::new();
    let mut recent = Vec::new();
    for id in ids {
        if seen.insert(id.clone()) {
            recent.push(id);
        }
    }
    let mut rest = recent.split_off(recent.len().min(STATUS_BATCH));
    // Reordering a conversation within a group needn't restart its poll.
    recent.sort_unstable();
    rest.sort_unstable();
    [recent, rest]
}
