//! Which model a native chat answers with, shown in the chat heading and in
//! chat settings. Presentation only: the server validates and revision-guards
//! every update, and a change applies from the next turn, never to a running
//! one.
use orkestr_v2_contracts::{valid_observed_model, ConversationProvider, ConversationSettings};
use serde_json::Value;

/// Suggested models for a provider; any other valid name may be typed.
pub fn model_suggestions(provider: ConversationProvider) -> &'static [&'static str] {
    match provider {
        ConversationProvider::Codex => &[
            "gpt-6.1-sol",
            "gpt-6-sol",
            "gpt-6-astra",
            "gpt-6.1-terra",
            "gpt-6-luna",
        ],
        ConversationProvider::Claude => &["opus", "sonnet"],
    }
}

/// The model a role's latest run reported: the answering model, else the
/// one the native initialized with. A refusal is not an answer.
pub fn observed_model(status: &Value) -> Option<String> {
    let models = status.get("models")?;
    ["actual_model", "resolved_model"]
        .into_iter()
        .find_map(|field| models.get(field).and_then(Value::as_str))
        .filter(|model| valid_observed_model(model))
        .map(str::to_owned)
}

/// Whether a reported model is the selected one. A one-word alias names
/// its family (`opus` answers as `claude-opus-5-5`).
pub fn same_model(selected: &str, reported: &str) -> bool {
    selected == reported
        || (!selected.contains(['-', '.', ':', '/'])
            && reported
                .split(['-', '.', ':', '/'])
                .any(|part| part == selected))
}

/// The chat's model selection as the owner sees it.
#[derive(Clone, Debug, PartialEq)]
pub struct RoleModel {
    pub provider: ConversationProvider,
    /// The owner's choice; `None` means the default applies.
    pub model: Option<String>,
    /// What an unset model means, when Orkestr fixes it. `None`: the
    /// installation's provider decides.
    pub default_model: Option<String>,
    pub effort: Option<String>,
    pub default_effort: Option<&'static str>,
    /// The model the role's latest run reported, if any.
    pub last: Option<String>,
}

impl RoleModel {
    pub fn from_settings(settings: &ConversationSettings, last: Option<String>) -> Self {
        Self {
            provider: settings.provider,
            model: settings.model.clone(),
            default_model: settings.default_model.clone(),
            effort: settings.reasoning_effort.clone(),
            default_effort: None,
            last,
        }
    }

    /// The model the next turn requests: the owner's choice, else the known
    /// default. `None` when the installation decides.
    pub fn next_model(&self) -> Option<&str> {
        self.model.as_deref().or(self.default_model.as_deref())
    }

    pub fn model_text(&self) -> String {
        match (&self.model, &self.default_model, &self.last) {
            (Some(model), _, _) => model.clone(),
            (None, Some(default), _) => format!("{default} (default)"),
            (None, None, Some(last)) => format!("{last} (default)"),
            (None, None, None) => "installation default".into(),
        }
    }

    pub fn effort_text(&self) -> String {
        match (&self.effort, self.default_effort) {
            (Some(effort), _) => effort.clone(),
            (None, Some(default)) => format!("{default} (default)"),
            (None, None) => "default".into(),
        }
    }

    pub fn last_text(&self) -> String {
        self.last
            .clone()
            .unwrap_or_else(|| "not reported yet".into())
    }

    /// The short heading form: the model, and the effort when it was chosen.
    pub fn short(&self) -> String {
        let model = if self.next_model().is_some() {
            self.model_text()
        } else {
            self.last.as_deref().unwrap_or("default").to_owned()
        };
        match &self.effort {
            Some(effort) => format!("{model} · {effort}"),
            None => model,
        }
    }

    /// Set when the latest run answered with another model than the next
    /// turn will request (a changed selection, or a native fallback).
    pub fn drift(&self) -> Option<String> {
        let (next, last) = (self.next_model()?, self.last.as_deref()?);
        (!same_model(next, last))
            .then(|| format!("The last reply used {last}; the next turn asks for {next}."))
    }
}

/// Heading tooltip: provider, model and reasoning effort in words.
pub fn heading_title(role: &RoleModel) -> String {
    format!(
        "{}, model {}, reasoning effort {}. Open chat settings to change.",
        role.provider.as_str(),
        role.model_text(),
        role.effort_text()
    )
}

pub fn heading_label(role: &RoleModel, coordinator_attached: Option<&str>) -> (String, String) {
    if let Some(label) = coordinator_attached {
        (label.into(), label.into())
    } else {
        (role.short(), heading_title(role))
    }
}
