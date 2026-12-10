//! Operator alerts and the owner-wide live snapshot used by both counters.
use crate::{
    ledger_controller::{LedgerRequests, LedgerState},
    live, transport,
};
use dioxus::prelude::*;
use orkestr_v2_contracts::operator_alerts::{AlertSnapshot, AlertState, OperatorAlert, PATH};
use orkestr_v2_ui::{ledger, session_scope::SessionScope};
use serde_json::Value;
use std::{cmp::Reverse, collections::BTreeMap};

const WATCH_RETRY_MS: u32 = 60_000;

pub fn use_alerts(
    mut requests: LedgerRequests,
    scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) -> Callback<()> {
    let generation = scope.peek().generation();
    let mut waiting = use_signal(|| None::<document::Eval>);
    let stop_wait = move || {
        if let Some(wait) = waiting.peek().as_ref() {
            let _ = wait.send(Value::Null);
        }
    };
    use_drop(move || {
        stop_wait();
        requests.alerts.set(None);
        requests.alerts_error.set(String::new());
    });
    use_future(move || async move {
        let mut since = Some(0);
        loop {
            let result =
                transport::request::<AlertSnapshot>("GET", PATH, Value::Null, "", "").await;
            if !scope.peek().is_current(generation) {
                return;
            }
            match result {
                Ok(snapshot) => {
                    requests.alerts.set(Some(snapshot));
                    requests.alerts_error.set(String::new());
                }
                Err(error) if error.status == 401 => {
                    onexpired.call(());
                    return;
                }
                Err(_) => requests
                    .alerts_error
                    .set("Alert updates are unavailable.".into()),
            }
            loop {
                let wait = live::watch_only(PATH, since);
                waiting.set(Some(wait));
                let wake = wait.join::<live::Wake>().await;
                waiting.set(None);
                let Ok(wake) = wake else {
                    transport::sleep(WATCH_RETRY_MS).await;
                    continue;
                };
                since = Some(wake.version);
                if matches!(wake.reason.as_str(), "changed" | "aborted" | "retry")
                    || (wake.reason == "recovered" && !requests.alerts_error.peek().is_empty())
                {
                    break;
                }
            }
        }
    });
    use_callback(move |()| stop_wait())
}

pub fn needs_you_count(requests: u64, alerts: Option<&AlertSnapshot>) -> u64 {
    requests.saturating_add(alerts.map_or(0, |snapshot| u64::from(snapshot.totals.firing_action)))
}

fn groups(alerts: &[OperatorAlert], state: AlertState) -> Vec<(&str, Vec<&OperatorAlert>)> {
    let mut by_source = BTreeMap::<&str, Vec<&OperatorAlert>>::new();
    for alert in alerts.iter().filter(|alert| alert.state == state) {
        by_source.entry(&alert.source).or_default().push(alert);
    }
    let mut groups: Vec<_> = by_source.into_iter().collect();
    for (_, rows) in &mut groups {
        rows.sort_by_key(|row| (Reverse(row.last_seen), row.name.as_str()));
    }
    groups.sort_by_key(|(source, rows)| (Reverse(rows[0].last_seen), *source));
    groups
}

#[component]
pub fn Alerts(now_ms: i64) -> Element {
    let ledger = use_context::<LedgerState>();
    let requests = ledger.requests;
    let snapshot = requests.alerts.read();
    let error = requests.alerts_error.read();
    rsx! {
        section { class: "ledger-section operator-alerts", "aria-labelledby": "operator-alerts-title",
            h2 { id: "operator-alerts-title", "Alerts" }
            if !error.is_empty() {
                p { class: "ledger-error", role: "alert", "{error}" }
                button { r#type: "button", class: "task-center-more",
                    onclick: move |_| ledger.retry_alerts.call(()), "Retry alerts" }
            }
            if let Some(snapshot) = snapshot.as_ref() {
                ul { class: "operator-alert-totals task-center-thread-counts", "aria-label": "Alert totals",
                    li { "{snapshot.totals.firing_action} firing action items" }
                    li { "{snapshot.totals.firing} firing" }
                    li { "{snapshot.totals.resolved} resolved" }
                }
                if snapshot.totals.firing == 0 {
                    p { class: "ledger-status", "No firing alerts." }
                }
                if snapshot.truncated {
                    p { class: "ledger-status", "Showing the most recent alerts. Some alerts are omitted." }
                }
                {render_groups(&snapshot.alerts, AlertState::Firing, now_ms)}
                if snapshot.totals.resolved > 0 {
                    details { class: "operator-alerts-resolved",
                        summary { "Resolved ({snapshot.totals.resolved})" }
                        if !snapshot.alerts.iter().any(|alert| alert.state == AlertState::Resolved) {
                            p { class: "ledger-status", "Resolved alerts are omitted from this view." }
                        }
                        {render_groups(&snapshot.alerts, AlertState::Resolved, now_ms)}
                    }
                }
            } else if error.is_empty() {
                p { class: "ledger-status", role: "status", "Loading alerts…" }
            }
        }
    }
}

fn render_groups(alerts: &[OperatorAlert], state: AlertState, now_ms: i64) -> Element {
    rsx! {
        for (source, alerts) in groups(alerts, state) {
            section { class: "ledger-group operator-alert-group", key: "{source}",
                h3 { "{source}" }
                ul { class: "ledger-cards",
                    for alert in alerts {
                        li { class: "operator-alert", key: "{alert.id}",
                            h4 { "{alert.name}" }
                            p { class: "operator-alert-title", "{alert.title}" }
                            div { class: "operator-alert-meta",
                                span { class: "operator-alert-badge", "data-severity": alert.severity.as_str(), "{alert.severity.as_str()}" }
                                if alert.action_item && alert.state == AlertState::Firing {
                                    span { class: "operator-alert-badge", "action item" }
                                }
                                if alert.state == AlertState::Resolved {
                                    span { class: "operator-alert-badge", "resolved" }
                                }
                                span { "× {alert.count}" }
                                span { "Last seen {ledger::ago(now_ms, alert.last_seen)}" }
                                if let Some(case) = &alert.case_id {
                                    span { "{case}" }
                                }
                            }
                            if let Some(what) = &alert.what {
                                p { "{what}" }
                            }
                            if let Some(impact) = &alert.impact {
                                p { strong { "Impact " } "{impact}" }
                            }
                            if let Some(action) = &alert.action {
                                p { strong { "Action " } "{action}" }
                            }
                            if let Some(link) = alert.link.as_ref().filter(|url| url.starts_with("https://")) {
                                a { href: "{link}", target: "_blank", rel: "noopener noreferrer", "aria-label": "Alert details for {alert.name}", "Alert details" }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orkestr_v2_contracts::operator_alerts::AlertTotals;

    #[test]
    fn needs_you_uses_exact_firing_action_total_even_with_a_truncated_list() {
        let snapshot = AlertSnapshot {
            alerts: Vec::new(),
            totals: AlertTotals {
                firing_action: 4,
                firing: 350,
                resolved: 90,
            },
            truncated: true,
        };
        assert_eq!(needs_you_count(3, Some(&snapshot)), 7);
        assert_eq!(needs_you_count(3, None), 3);
    }
}
