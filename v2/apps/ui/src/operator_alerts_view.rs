//! Needs you uses the page's existing live channel to follow alert snapshots.
use crate::{ledger_controller::LedgerRequests, transport};
use dioxus::prelude::*;
use orkestr_v2_contracts::operator_alerts::{AlertSnapshot, AlertState, OperatorAlert, PATH};
use orkestr_v2_ui::{ledger, session_scope::SessionScope};
use serde_json::Value;
use std::{cmp::Reverse, collections::BTreeMap};

const FALLBACK_MS: u32 = 60_000;

pub fn use_alerts(
    mut requests: LedgerRequests,
    scope: Signal<SessionScope>,
    onexpired: EventHandler<()>,
) {
    let generation = scope.peek().generation();
    use_drop(move || {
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
            if requests.alerts_error.peek().is_empty() {
                since = Some(crate::live::wait(PATH, since, FALLBACK_MS).await.version);
            } else {
                since = crate::live::waiting_with_retry(PATH, since, FALLBACK_MS)
                    .join::<crate::live::Wake>()
                    .await
                    .ok()
                    .map(|wake| wake.version);
                if since.is_none() {
                    transport::sleep(FALLBACK_MS).await;
                }
            }
        }
    });
}

pub fn header_count(requests: u64, alerts: Option<&AlertSnapshot>) -> u64 {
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
    let requests = use_context::<LedgerRequests>();
    let snapshot = requests.alerts.read();
    let error = requests.alerts_error.read();
    rsx! {
        section { class: "ledger-section operator-alerts", "aria-labelledby": "operator-alerts-title",
            h2 { id: "operator-alerts-title", "Alerts" }
            if !error.is_empty() {
                p { class: "ledger-error", role: "alert", "{error}" }
            }
            if let Some(snapshot) = snapshot.as_ref() {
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
    fn header_uses_exact_firing_action_total_even_with_a_truncated_list() {
        let snapshot = AlertSnapshot {
            alerts: Vec::new(),
            totals: AlertTotals {
                firing_action: 4,
                firing: 350,
                resolved: 90,
            },
            truncated: true,
        };
        assert_eq!(header_count(3, Some(&snapshot)), 7);
        assert_eq!(header_count(3, None), 3);
    }
}
