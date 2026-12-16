//! One read-only projection of a thread. These labels confer no authority.
use super::*;

pub const RECENT_VERIFIED_WORK_MS: i64 = 2 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadBrief {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub work: Vec<ThreadWork>,
    pub state: String,
    pub attention: bool,
    pub goal: Option<String>,
    pub result: Option<String>,
    pub verified_ms: Option<i64>,
    pub reason: Option<String>,
    pub next: Option<String>,
    pub actor: Option<String>,
    pub check: Option<String>,
    pub owner_action: Option<String>,
}

impl ThreadBrief {
    /// Keep a reply small and avoid letting recorded text create extra fields.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.state.clone()];
        lines.extend(self.work.iter().map(ThreadWork::line));
        let mut add = |label: &str, value: &Option<String>| {
            if let Some(value) = value {
                lines.push(format!("{label} · {value}"));
            }
        };
        add("Goal", &self.goal);
        add(
            if self.verified_ms.is_some() {
                "Verified"
            } else {
                "Reported"
            },
            &self.result,
        );
        add("Why", &self.reason);
        add("Next", &self.next);
        add("Responsible", &self.actor);
        add("Check", &self.check);
        add("Needs you", &self.owner_action);
        lines
    }
}

/// Only presentation data. Neither a work row nor a reply to it is an approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadWorkState {
    Decision,
    Blocked,
    Unknown,
    Running,
    Waiting,
    Idle,
    Paused,
    Planned,
    Unverified,
    Verified,
}

impl ThreadWorkState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Decision => "🟠 Needs you",
            Self::Blocked => "🔴 Blocked",
            Self::Running => "🔵 Working",
            Self::Waiting => "🟡 Waiting",
            Self::Verified => "🟢 Verified",
            Self::Idle => "Idle",
            Self::Paused => "Paused",
            Self::Planned => "Planned",
            Self::Unknown => "Unknown",
            Self::Unverified => "Verification pending",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadWork {
    pub state: ThreadWorkState,
    pub title: String,
    pub detail: Option<String>,
    /// Expire a completion even while a page stays open without ledger writes.
    pub expires_ms: Option<i64>,
}

impl ThreadWork {
    pub fn line(&self) -> String {
        if self.state == ThreadWorkState::Idle {
            return format!(
                "{} · {}",
                crate::task_center::idle_task_label(self.detail.as_deref()),
                self.title
            );
        }
        let detail = self
            .detail
            .as_ref()
            .map(|s| format!(" · {s}"))
            .unwrap_or_default();
        format!("{} · {}{}", self.state.label(), self.title, detail)
    }
}
