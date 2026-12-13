//! One read-only projection of a thread. These labels confer no authority.
use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadBrief {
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
    pub observed_ms: i64,
}

impl ThreadBrief {
    /// Keep a reply small and avoid letting recorded text create extra fields.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![self.state.clone()];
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
