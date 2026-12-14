//! Owner-only, read-only plan metadata for a task's latest linked run.
use super::{Deserialize, Serialize};

mod credentials;

pub const AGENT_PLAN_MAX_ITEMS: usize = 32;
pub const AGENT_PLAN_MAX_LABEL_BYTES: usize = 256;
pub const AGENT_PLAN_MAX_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerAgentPlanStatus {
    Pending,
    InProgress,
    Completed,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LedgerAgentPlanItem {
    pub text: String,
    pub status: LedgerAgentPlanStatus,
}

impl LedgerAgentPlanItem {
    /// Also used by the Runtime decoder before letting provider text cross into
    /// the Store. The broker redacts known credential formats, and this
    /// boundary refuses a snapshot if any of that material survives.
    pub fn clean_label(&mut self) -> bool {
        if credentials::contains_credential(&self.text) {
            return false;
        }
        self.text.retain(|c| !hidden_character(c));
        self.is_bounded()
    }

    pub fn is_bounded(&self) -> bool {
        self.text.len() <= AGENT_PLAN_MAX_LABEL_BYTES
            && !self.text.trim().is_empty()
            && !self.text.chars().any(hidden_character)
            && !credentials::contains_credential(&self.text)
    }
}

fn hidden_character(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_labels_strip_directional_marks_and_word_joiner() {
        let mut item = LedgerAgentPlanItem {
            text: "Review\u{200e}\u{200f}\u{061c}\u{2060} sample".into(),
            status: LedgerAgentPlanStatus::Pending,
        };
        assert!(!item.is_bounded());
        assert!(item.clean_label());
        assert_eq!(item.text, "Review sample");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LedgerAgentPlanProvider {
    Codex,
    Claude,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LedgerAgentPlan {
    pub provider: LedgerAgentPlanProvider,
    pub items: Vec<LedgerAgentPlanItem>,
    pub updated_ms: i64,
}

impl std::fmt::Debug for LedgerAgentPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerAgentPlan")
            .field("provider", &self.provider)
            .field("updated_ms", &self.updated_ms)
            .finish_non_exhaustive()
    }
}
