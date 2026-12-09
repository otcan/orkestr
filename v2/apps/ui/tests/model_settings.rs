use orkestr_v2_contracts::{ConversationProvider, ConversationSettings};
use orkestr_v2_ui::model_settings::{
    heading_label, heading_title, model_suggestions, observed_model, same_model, RoleModel,
};
use serde_json::json;

fn deep(model: Option<&str>, effort: Option<&str>) -> ConversationSettings {
    serde_json::from_value(json!({
        "schema_version": 1, "conversation_id": "00000000-0000-4000-8000-000000000001", "revision": 4,
        "provider": "codex", "model": model, "reasoning_effort": effort, "honor_no_reply": true,
        "reply_prefix": null, "reply_footer": null, "provider_generation": 0, "updated_at_ms": 1
    }))
    .unwrap()
}

#[test]
fn coordinator_heading_uses_the_server_label_and_restores_the_model() {
    let mut response = serde_json::to_value(deep(None, Some("high"))).unwrap();
    response["default_model"] = json!("gpt-6.2-sol");
    response["coordinator_attached"] = json!("Coordinator · Example");
    let settings: ConversationSettings = serde_json::from_value(response).unwrap();
    let role = RoleModel::from_settings(&settings, None);
    let (label, tooltip) = heading_label(&role, settings.coordinator_attached.as_deref());
    assert_eq!(label, "Coordinator · Example");
    assert_eq!(tooltip, label);
    assert_eq!(
        heading_label(&role, None),
        ("gpt-6.2-sol (default) · high".into(), heading_title(&role))
    );
}

#[test]
fn an_unset_model_names_what_the_last_reply_used() {
    let role = RoleModel::from_settings(&deep(None, None), Some("gpt-6.1-terra".into()));
    assert_eq!(role.model_text(), "gpt-6.1-terra (default)");
    assert_eq!(role.effort_text(), "default");
    assert_eq!(role.short(), "gpt-6.1-terra");
    assert_eq!(role.drift(), None, "the installation decides; no drift");
    let unknown = RoleModel::from_settings(&deep(None, None), None);
    assert_eq!(unknown.model_text(), "installation default");
    assert_eq!(unknown.last_text(), "not reported yet");
    assert_eq!(unknown.short(), "default");
}

#[test]
fn the_heading_shows_the_full_configured_default_for_an_unset_model() {
    let mut response = serde_json::to_value(deep(None, Some("high"))).unwrap();
    response["default_model"] = json!("gpt-6.2-sol");
    let settings = serde_json::from_value(response).unwrap();
    let role = RoleModel::from_settings(&settings, Some("gpt-6.1-sol".into()));
    assert_eq!(role.short(), "gpt-6.2-sol (default) · high");
    assert_eq!(role.last_text(), "gpt-6.1-sol");
    assert!(heading_title(&role).contains("model gpt-6.2-sol (default)"));
}

#[test]
fn a_chosen_model_is_shown_and_a_different_last_reply_is_flagged() {
    let role = RoleModel::from_settings(
        &deep(Some("gpt-6.1-sol"), Some("high")),
        Some("gpt-6.1-terra".into()),
    );
    assert_eq!(
        (role.model_text(), role.effort_text(), role.short()),
        (
            "gpt-6.1-sol".to_owned(),
            "high".to_owned(),
            "gpt-6.1-sol · high".to_owned()
        )
    );
    assert_eq!(
        role.drift().as_deref(),
        Some("The last reply used gpt-6.1-terra; the next turn asks for gpt-6.1-sol.")
    );
    let settled =
        RoleModel::from_settings(&deep(Some("gpt-6.1-sol"), None), Some("gpt-6.1-sol".into()));
    assert_eq!(settled.drift(), None);
}

#[test]
fn a_family_alias_matches_its_reported_model() {
    assert!(same_model("opus", "claude-opus-5-5"));
    assert!(same_model("gpt-6.1-sol", "gpt-6.1-sol"));
    assert!(!same_model("gpt-6-sol", "gpt-6.1-sol"));
    assert!(!same_model("sol", "gpt-6.1-solar"));
    let mut claude = deep(Some("opus"), Some("max"));
    claude.provider = ConversationProvider::Claude;
    let role = RoleModel::from_settings(&claude, Some("claude-opus-5-5".into()));
    assert_eq!(role.drift(), None);
}

#[test]
fn the_heading_names_model_and_effort_in_short_and_in_words() {
    let role = RoleModel::from_settings(&deep(Some("gpt-6.1-sol"), Some("high")), None);
    assert_eq!(role.short(), "gpt-6.1-sol · high");
    assert_eq!(
        heading_title(&role),
        "codex, model gpt-6.1-sol, reasoning effort high. Open chat settings to change."
    );
}

#[test]
fn the_reported_model_prefers_the_answer_and_ignores_refusals() {
    assert_eq!(
        observed_model(
            &json!({"models": {"resolved_model": "a-model", "actual_model": "b-model"}})
        )
        .as_deref(),
        Some("b-model")
    );
    assert_eq!(
        observed_model(&json!({"models": {"resolved_model": "a-model"}})).as_deref(),
        Some("a-model")
    );
    assert_eq!(
        observed_model(&json!({"models": {"refused_model": "c-model"}})),
        None
    );
    assert_eq!(observed_model(&json!({"phase": "completed"})), None);
    assert_eq!(observed_model(&serde_json::Value::Null), None);
    assert_eq!(
        observed_model(&json!({"models": {"actual_model": "bad model"}})),
        None
    );
}

#[test]
fn model_suggestions_follow_the_provider_and_lead_with_sol() {
    assert_eq!(
        model_suggestions(ConversationProvider::Codex)[0],
        "gpt-6.1-sol"
    );
    assert!(model_suggestions(ConversationProvider::Claude).contains(&"opus"));
    assert!(!model_suggestions(ConversationProvider::Claude).contains(&"gpt-6.1-sol"));
}
