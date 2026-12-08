//! Task Ledger waits, dependencies and automatic continuations (ORK-896):
//! the owner-facing wording of who unblocked what, why and when, for the
//! task detail. Times are shown in UTC with the timezone they were given in.
use orkestr_v2_contracts::ledger::{
    DependencyKind, DependencyState, LedgerActor, LedgerDependency, LedgerSystemContinuation,
    SystemCause, SystemClosed, SystemContinuationState, SystemDeferral,
};

/// `2026-12-10 08:00 UTC` from epoch milliseconds (UTC, no time zone data).
pub fn utc_label(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let minutes = ms.rem_euclid(86_400_000) / 60_000;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        minutes / 60,
        minutes % 60
    )
}

fn short(id: impl std::fmt::Display) -> String {
    id.to_string().chars().take(8).collect()
}

/// One dependency: what the task waits for, or who met it and why.
pub fn dependency_line(d: &LedgerDependency) -> String {
    let zone = d.timezone.as_deref().unwrap_or("UTC");
    match (d.kind, d.state) {
        (DependencyKind::ScheduledTime, DependencyState::Waiting) => format!(
            "Waits until {} ({zone}): {}",
            utc_label(d.until_ms.unwrap_or_default()),
            d.description
        ),
        (DependencyKind::ScheduledTime, DependencyState::Satisfied) => format!(
            "Wait reached {}: {}",
            utc_label(d.satisfied_ms.unwrap_or_default()),
            d.description
        ),
        (_, DependencyState::Waiting) => {
            format!("Waits for {}: {}", d.dependency_key, d.description)
        }
        (_, DependencyState::Satisfied) => {
            let by = match (d.satisfied_by, d.satisfied_run_id.as_ref()) {
                (Some(LedgerActor::Agent), Some(run)) => {
                    format!("this conversation's agent (run {})", short(run))
                }
                (Some(actor), _) => actor.as_str().to_owned(),
                (None, _) => "unknown".to_owned(),
            };
            let reason = d
                .satisfied_reason
                .as_deref()
                .unwrap_or("no reason recorded");
            let chained = if d.satisfied_system_id.is_some() {
                ", in an automatic continuation"
            } else {
                ""
            };
            format!(
                "{} met by {by}{chained}: {reason} ({} evidence)",
                d.dependency_key,
                d.evidence.len()
            )
        }
        (_, state) => format!("{} {}: {}", d.dependency_key, state.as_str(), d.description),
    }
}

fn deferral_label(deferral: SystemDeferral) -> &'static str {
    match deferral {
        SystemDeferral::Paused => "task paused",
        SystemDeferral::NotEnrolled => "conversation not enrolled",
        SystemDeferral::ConversationUnavailable => "conversation unavailable",
        SystemDeferral::TimersPaused => "timers paused",
        SystemDeferral::HourlyLimit => "hourly limit reached",
        SystemDeferral::DailyLimit => "daily limit reached",
        SystemDeferral::QueueFull => "execution queue full",
        SystemDeferral::NeedsDirection => "waiting for your direction",
        SystemDeferral::Carried => "another continuation of the task is queued",
        SystemDeferral::Disabled => "turned off for this conversation",
    }
}

/// One automatic continuation: its cause, chain hop and what became of it.
pub fn system_line(k: &LedgerSystemContinuation) -> String {
    let cause = match k.cause {
        SystemCause::WaitElapsed => "wait reached",
        SystemCause::DependencySatisfied => "dependency met",
    };
    let state = match (k.state, k.deferral, k.closed) {
        (SystemContinuationState::Scheduled, Some(deferral), _) => format!(
            "held ({}), retried {}",
            deferral_label(deferral),
            utc_label(k.retry_ms.unwrap_or(k.due_ms))
        ),
        (SystemContinuationState::Scheduled, None, _) => format!("due {}", utc_label(k.due_ms)),
        (SystemContinuationState::Admitted, _, _) => format!(
            "started as a system turn {}",
            utc_label(k.admitted_ms.unwrap_or(k.due_ms))
        ),
        (_, _, Some(SystemClosed::OwnerStop)) => "cancelled by your Stop".to_owned(),
        (_, _, Some(SystemClosed::TaskClosed)) => "cancelled: the task closed".to_owned(),
        (_, _, Some(SystemClosed::Replaced)) => "replaced by a newer one".to_owned(),
        (state, _, None) => state.as_str().to_owned(),
    };
    format!("Automatic continuation ({cause}, hop {}): {state}", k.hop)
}
