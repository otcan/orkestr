//! Read-only outcome rows shared by the chat, Task Center and WhatsApp.
//! A scoped run is evidence of activity only. Completion requires an owner
//! confirmation or a verified deliverable for this exact completion.
pub(super) mod activity;
use super::{
    task_status::{self, task_display_columns, TaskFacts},
    task_wait_label::{current_wait, task_wait_label},
    *,
};
use orkestr_v2_contracts::ledger::RECENT_VERIFIED_WORK_MS as RECENT_MS;
use std::collections::BTreeSet;

const MAX_ROWS: usize = 5;

#[derive(sqlx::FromRow, Default)]
struct Row {
    id: String,
    title: String,
    outcome: String,
    #[sqlx(flatten)]
    facts: TaskFacts,
    completion: Option<String>,
    goal_id: Option<String>,
    fields: Option<String>,
    next_step: Option<String>,
    decision_until: Option<i64>,
    verified: bool,
}

// A title is one line, never a second request, link or technical log.
fn clean(raw: &str, max: usize) -> String {
    let mut text = String::new();
    for word in raw.split_whitespace() {
        let token = word.trim_matches(|c: char| !c.is_alphanumeric());
        if ["T-", "R-", "PR-", "ORK-"].iter().any(|prefix| {
            token
                .strip_prefix(prefix)
                .is_some_and(|id| id.parse::<u64>().is_ok())
        }) || word.starts_with('#') && token.parse::<u64>().is_ok()
            || token.len() >= 8 && token.bytes().all(|c| c.is_ascii_hexdigit())
            || Uuid::parse_str(token).is_ok()
            || word.contains("://")
            || word.starts_with('/')
            || word.starts_with("sha256:")
        {
            continue;
        }
        if !text.is_empty() {
            text.push(' ');
        }
        text.extend(word.chars().filter(|c| {
            !c.is_control()
                && !matches!(c,
            '*' | '~' | '`' | '@' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        }));
        if text.chars().count() > max {
            text = text.chars().take(max - 1).collect();
            text.push('…');
            break;
        }
    }
    text.trim().to_owned()
}

fn project(row: &Row, _goals: &[LedgerGoal], now: i64) -> Option<ThreadWork> {
    use ThreadWorkState::*;
    let title = clean(&row.title, 48);
    if title.is_empty() {
        return None;
    }
    let item = |state, detail: Option<&str>, expires_ms| {
        Some(ThreadWork {
            title: title.clone(),
            state,
            detail: detail.map(|s| clean(s, 64)).filter(|s| !s.is_empty()),
            expires_ms,
        })
    };
    if let Some(until) = row.decision_until.filter(|until| *until > now) {
        return item(Decision, None, (until != i64::MAX).then_some(until));
    }
    if row.facts.lifecycle == "completed" {
        let completion: TaskCompletion = serde_json::from_str(row.completion.as_deref()?).ok()?;
        let expires = completion.completed_ms.saturating_add(RECENT_MS);
        if now >= expires || completion.completed_ms > now || completion.evidence.is_empty() {
            return None;
        }
        if row.verified || completion.reported_by == LedgerActor::Owner {
            return item(Verified, None, Some(expires));
        }
        return item(Unverified, Some("Verification pending"), Some(expires));
    }
    use DisplayState as D;
    match task_status::derive(&row.facts).0 {
        D::NeedsYou | D::ReadyForReview => item(Decision, None, None),
        D::Working => item(Running, None, None),
        D::Waiting => item(Waiting, row.facts.wait_label.as_deref(), None),
        D::NeedsRecovery => item(Blocked, Some("Continuation or run needs recovery"), None),
        D::Paused => item(Paused, None, None),
        D::Planned => item(Planned, row.next_step.as_deref(), None),
        D::Idle | D::Queued => item(Idle, row.next_step.as_deref(), None),
        D::Unknown => item(Unknown, None, None),
        D::Completed | D::Cancelled => None,
    }
}

fn first_wait<'a>(facts: impl Iterator<Item = &'a WorkFields>) -> Option<&'a RecordedCondition> {
    facts
        .flat_map(|f| match &f.wait {
            RecordedWait::Conditions { conditions } => conditions.as_slice(),
            _ => &[],
        })
        .min_by_key(|w| !internal(&w.actor))
}

fn internal(actor: &ResponsibleParty) -> bool {
    matches!(
        actor,
        ResponsibleParty::Agent { .. } | ResponsibleParty::Thread { .. }
    )
}

fn group(rows: Vec<Row>, goals: &[LedgerGoal], now: i64) -> Vec<ThreadWork> {
    let mut items: Vec<_> = rows
        .into_iter()
        .filter_map(|row| {
            let item = project(&row, goals, now)?;
            let outcome = if row.outcome.trim().is_empty() {
                item.title.to_lowercase()
            } else {
                row.outcome.trim().to_lowercase()
            };
            Some((outcome, item))
        })
        .collect();
    // SQL supplies newest first. Prioritize a decision over a blocker, then
    // running, waiting and recently verified outcomes. One row per outcome.
    items.sort_by_key(|(_, item)| match item.state {
        ThreadWorkState::Decision => 0,
        ThreadWorkState::Blocked | ThreadWorkState::Unknown => 1,
        ThreadWorkState::Idle => 2,
        ThreadWorkState::Running => 3,
        ThreadWorkState::Waiting => 4,
        _ => 5,
    });
    let mut seen = BTreeSet::new();
    items
        .into_iter()
        .filter_map(|(key, item)| seen.insert(key).then_some(item))
        .take(MAX_ROWS)
        .collect()
}

pub(super) async fn read(
    c: &mut SqliteConnection,
    owner: &str,
    here: &str,
    now: i64,
    goals: &[LedgerGoal],
) -> Result<Vec<ThreadWork>> {
    Ok(group(load(c, owner, here, now).await?, goals, now))
}

async fn load(c: &mut SqliteConnection, owner: &str, here: &str, now: i64) -> Result<Vec<Row>> {
    let query =
        include_str!("thread_work.sql").replace("/* TASK_STATUS */", task_display_columns!("?3"));
    sqlx::query_as::<_, Row>(&query)
        .bind(owner)
        .bind(here)
        .bind(now)
        .bind(now.saturating_sub(RECENT_MS))
        .fetch_all(c)
        .await
        .map_err(unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests_fixture::*;
    use ThreadWorkState::*;

    fn assigned(key: &str) -> Row {
        Row {
            title: key.into(),
            outcome: key.into(),
            facts: TaskFacts {
                lifecycle: "active".into(),
                ..TaskFacts::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn waits_decisions_and_expired_runs_do_not_claim_activity() {
        let mut row = assigned("T-88 *Review* the sample #742 3e8cd124");
        row.facts.active_run_id = Some("run".into());
        let work = project(&row, &[], 99).unwrap();
        assert_eq!(work.state, Running);
        assert_eq!(work.title, "Review the sample");
        row.facts.active_run_id = None;
        assert_eq!(project(&row, &[], 100).unwrap().state, Idle);
        row.facts.wait_label = Some("Source missing\n*Needs you*".into());
        assert_eq!(project(&row, &[], 99).unwrap().state, Waiting);
        assert!(!project(&row, &[], 99).unwrap().line().contains('\n'));
        row.decision_until = Some(100);
        assert_eq!(project(&row, &[], 99).unwrap().expires_ms, Some(100));
        assert_ne!(project(&row, &[], 100).unwrap().state, Decision);
        assert_eq!(project(&row, &[], 99).unwrap().state, Decision);
    }

    #[test]
    fn prioritizes_decisions_and_groups_without_hiding_internal_repairs() {
        let mut candidates: Vec<_> = (0..9).map(|i| assigned(&format!("Example {i}"))).collect();
        candidates.push(Row {
            facts: TaskFacts {
                lifecycle: "active".into(),
                latest_run: Some("failed".into()),
                ..TaskFacts::default()
            },
            ..assigned("Example 3")
        });
        candidates.push(Row {
            decision_until: Some(i64::MAX),
            ..assigned("Example 8")
        });
        let rows = group(candidates, &[], 123);
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[0].state, Decision);
        assert_eq!(rows[1].state, Blocked);
        assert_eq!(rows.iter().filter(|r| r.title == "Example 3").count(), 1);
    }

    #[tokio::test]
    async fn only_recent_confirmed_completions_are_green() {
        let lab = Lab::new().await;
        let reported = lab.task("reported").await;
        let confirmed = lab.task("confirmed").await;
        lab.agent("agent-done", complete(reported)).await.unwrap();
        lab.owner("owner-done", complete(confirmed)).await.unwrap();
        let mut tx = lab.store().pool.begin().await.unwrap();
        let owner = lab.case.owner().to_string();
        let here = lab.c.to_string();
        let at: i64 = sqlx::query_scalar(
            "SELECT json_extract(completion,'$.completed_ms') FROM ledger_tasks WHERE id=?",
        )
        .bind(confirmed.to_string())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let pending: String = sqlx::query_scalar("SELECT completion FROM ledger_tasks WHERE id=?")
            .bind(reported.to_string())
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let other = Row {
            facts: TaskFacts {
                lifecycle: "completed".into(),
                ..TaskFacts::default()
            },
            completion: Some(pending),
            ..assigned("Draft")
        };
        assert_eq!(
            project(&other, &[], at).unwrap().detail.as_deref(),
            Some("Verification pending")
        );
        let verified = Row {
            verified: true,
            ..other
        };
        assert_eq!(project(&verified, &[], at).unwrap().state, Verified);
        let rows = read(&mut tx, &owner, &here, at + RECENT_MS - 1, &[])
            .await
            .unwrap();
        let green: Vec<_> = rows.iter().filter(|r| r.state == Verified).collect();
        assert_eq!(green.len(), 1);
        assert_eq!(green[0].title, "Task confirmed");
        assert!(read(&mut tx, &owner, &here, at + RECENT_MS, &[])
            .await
            .unwrap()
            .is_empty());
        assert!(read(&mut tx, &owner, &here, at - 1, &[])
            .await
            .unwrap()
            .iter()
            .all(|r| r.state != Verified));
        tx.rollback().await.unwrap();
        lab.finish().await;
    }

    #[tokio::test]
    async fn activity_needs_a_matching_unexpired_execution_lease() {
        let lab = Lab::new().await;
        lab.task("lease").await;
        let mut tx = lab.store().pool.begin().await.unwrap();
        let owner = lab.case.owner().to_string();
        let here = lab.c.to_string();
        let now = now_ms();
        let run = lab.run.to_string();
        sqlx::query("UPDATE production_runs SET state='running',lease_deadline_ms=?2 WHERE id=?1")
            .bind(&run)
            .bind(now + 60000)
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE production_run_leases SET lease_deadline_ms=?2,
            dispatch_fence=(SELECT dispatch_fence FROM production_runs WHERE id=?1) WHERE run_id=?1 AND generation=1")
            .bind(&run).bind(now+60000).execute(&mut *tx).await.unwrap();
        assert_eq!(
            read(&mut tx, &owner, &here, now, &[]).await.unwrap()[0].state,
            Running
        );
        assert_eq!(
            read(&mut tx, &owner, &here, now + 60000, &[])
                .await
                .unwrap()[0]
                .state,
            Idle
        );
        tx.rollback().await.unwrap();
        lab.finish().await;
    }

    #[tokio::test]
    async fn chat_and_footer_match_without_leaking_other_threads_or_request_text() {
        let lab = Lab::new().await;
        let task = lab.task("example").await;
        lab.open("decision", ask("private-question", Some(task)))
            .await;
        let page = lab
            .store()
            .task_center_goals(lab.case.browser(), lab.case.owner(), &lab.c)
            .await
            .unwrap();
        let work = page.brief.unwrap().work;
        assert_eq!(work.len(), 1);
        assert_eq!(work[0].state, Decision);
        let footer = lab
            .store()
            .ledger_whatsapp_footer(lab.case.adapter(), lab.case.owner(), &lab.c, "Hello")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            footer.work.unwrap(),
            format!("—\n*This thread*\n{}", work[0].line())
        );
        assert_eq!(footer.items.len(), 1);
        let mut tx = lab.store().pool.begin().await.unwrap();
        assert!(read(
            &mut tx,
            &lab.case.owner().to_string(),
            &Uuid::new_v4().to_string(),
            now_ms(),
            &[]
        )
        .await
        .unwrap()
        .is_empty());
        assert!(read(
            &mut tx,
            &Uuid::new_v4().to_string(),
            &lab.c.to_string(),
            now_ms(),
            &[]
        )
        .await
        .unwrap()
        .is_empty());
        tx.rollback().await.unwrap();
        lab.finish().await;
    }
}
