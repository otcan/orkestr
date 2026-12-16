//! An owner-scoped, bounded read. Scheduling, authorization and task state
//! remain with the ledger. A recommendation is never evidence of a run.
use super::{
    task_status::{self, task_display_columns, TaskFacts},
    task_wait_label::{current_wait, task_wait_label},
    *,
};

#[derive(sqlx::FromRow, Default)]
struct Focus {
    id: String,
    title: String,
    next_step: Option<String>,
    fields: Option<String>,
    dependency: Option<String>,
    until_ms: Option<i64>,
    linked: Option<String>,
    control: String,
    created_ms: i64,
    #[sqlx(flatten)]
    facts: TaskFacts,
}
fn short(s: &str) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = line.chars();
    let mut value: String = chars.by_ref().take(200).collect();
    if chars.next().is_some() {
        value.push('…');
    }
    value
}
fn actor(who: &ResponsibleParty, here: &str) -> Option<String> {
    match who {
        ResponsibleParty::Agent { conversation_id }
        | ResponsibleParty::Thread { conversation_id } => Some(
            if conversation_id.to_string() == here {
                "This thread"
            } else {
                "Another thread"
            }
            .into(),
        ),
        ResponsibleParty::Owner => Some("Owner".into()),
        ResponsibleParty::External { label } => Some(short(label)),
        ResponsibleParty::Unknown => None,
    }
}
pub(super) fn date(ms: i64) -> Option<String> {
    jiff::Timestamp::from_millisecond(ms)
        .ok()
        .map(|t| t.strftime("%Y-%m-%d %H:%M UTC").to_string())
}

pub(super) async fn read(
    c: &mut SqliteConnection,
    owner: &str,
    here: &str,
    now: i64,
    goals: &[LedgerGoal],
) -> Result<ThreadBrief> {
    let question:Option<(String,String,Option<String>)>=sqlx::query_as(
        "SELECT r.question,r.after_answer,r.task_id FROM ledger_requests r WHERE r.owner_id=?1 AND r.conversation_id=?2
        AND r.state='open' AND r.blocking=1 AND (r.expires_ms IS NULL OR r.expires_ms>?3)
        AND NOT EXISTS(SELECT 1 FROM ledger_goal_proposals p WHERE p.request_id=r.id)
        ORDER BY r.number LIMIT 1")
        .bind(owner).bind(here).bind(now).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let query = concat!(
        "SELECT t.id,t.title,t.next_step,t.control,t.created_ms,w.fields,d.description AS dependency,d.until_ms,l.goal_id AS linked,",
        task_display_columns!("?4"), "

         FROM ledger_tasks t LEFT JOIN ledger_work_fields w ON w.owner_id=t.owner_id AND w.task_id=t.id
         LEFT JOIN ledger_task_goal_links l ON l.owner_id=t.owner_id AND l.task_id=t.id
         LEFT JOIN ledger_dependencies d ON d.id=(SELECT w.id FROM ledger_dependencies w
           WHERE w.owner_id=t.owner_id AND w.task_id=t.id AND w.state='waiting' AND ", current_wait!(), "
           ORDER BY w.updated_ms DESC LIMIT 1)
         WHERE t.owner_id=?1 AND t.conversation_id=?2 AND t.lifecycle IN ('active','planned')
         ORDER BY t.id IS ?3 DESC,t.control='enabled' DESC,
         EXISTS(SELECT 1 FROM json_each(CASE WHEN json_valid(w.fields) THEN w.fields END,'$.wait.conditions') AS item
                WHERE item.type='object' AND json_extract(item.value,'$.actor.kind') IN ('agent','thread')) DESC,
         (d.id IS NOT NULL OR coalesce(json_extract(CASE WHEN json_valid(w.fields) THEN w.fields END,'$.wait.kind')='conditions',0)) DESC,
         (l.goal_id IS NOT NULL) DESC,t.lifecycle='active' DESC,t.updated_ms DESC,t.id,d.id LIMIT 1");
    let task: Option<Focus> = sqlx::query_as(query)
        .bind(owner)
        .bind(here)
        .bind(question.as_ref().and_then(|q| q.2.as_deref()))
        .bind(now)
        .fetch_optional(&mut *c)
        .await
        .map_err(unavailable)?;
    let active = goals.iter().find(|g| g.state.status == GoalStatus::Active);
    let linked = task
        .as_ref()
        .and_then(|t| t.linked.as_deref())
        .and_then(|id| goals.iter().find(|g| g.id.to_string() == id));
    // Never attribute unrelated work to the first goal on the page.
    let goal = linked.or_else(|| {
        if task.is_none() {
            active.or_else(|| goals.first())
        } else {
            None
        }
    });
    let verified:Option<(String,i64)>=sqlx::query_as(
        "SELECT summary,occurred_ms FROM ledger_progress_marks p WHERE owner_id=?1 AND conversation_id=?2
         AND verified=1 AND occurred_ms<=?3 AND (
           (subject_kind='goal' AND subject_id=?4) OR
           (subject_kind='task' AND (subject_id=?5 OR EXISTS(
             SELECT 1 FROM ledger_task_goal_links l WHERE l.owner_id=p.owner_id AND l.task_id=p.subject_id AND l.goal_id=?4))))
         ORDER BY occurred_ms DESC,sequence DESC LIMIT 1")
        .bind(owner).bind(here).bind(now).bind(goal.map(|g|g.id.to_string())).bind(task.as_ref().map(|t|&t.id))
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    let question_matches = question
        .as_ref()
        .and_then(|q| q.2.as_ref())
        .is_some_and(|id| task.as_ref().is_some_and(|t| t.id == *id));
    let no_focus = goal.is_none() && task.is_none();
    let mut view = project(here, now, goal, task, verified);
    if no_focus {
        let last:Option<(Option<String>,bool)>=sqlx::query_as(
            "SELECT json_extract(completion,'$.summary'),coalesce(length(trim(next_step)),0)>0 FROM ledger_tasks
            WHERE owner_id=?1 AND conversation_id=?2 AND lifecycle='completed' AND json_valid(completion)
            ORDER BY updated_ms DESC,id LIMIT 1")
            .bind(owner).bind(here).fetch_optional(&mut *c).await.map_err(unavailable)?;
        if let Some((summary, follow_up)) = last {
            view.result = summary.as_deref().map(short);
            if follow_up {
                // Stored next_step can describe work already done. Never replay it.
                view.state = "Check follow-up".into();
                view.reason = Some(
                    "The last task listed a next step, but there is no active goal or open task"
                        .into(),
                );
                view.next = Some("Check whether the last result still calls for more work".into());
                view.actor = Some("This thread".into());
                view.attention = true;
            }
        }
    }
    if let Some((question, after, _)) = question {
        if !question_matches {
            view.goal = None;
            view.result = None;
            view.verified_ms = None;
        }
        view.state = "Needs you".into();
        view.owner_action = Some(short(&question));
        view.reason = None;
        view.actor = Some("Owner".into());
        view.check = None;
        view.next = Some(short(&after));
        view.attention = true;
    }
    view.work = super::thread_work::read(c, owner, here, now, goals).await?;
    // A scheduled review on the focused task must not hide a different
    // blocked outcome from the issues list. Keep the focus fields together.
    view.attention |= view.work.iter().any(|row| {
        matches!(
            row.state,
            ThreadWorkState::Blocked | ThreadWorkState::Unknown
        ) || row.state == ThreadWorkState::Idle && row.detail.is_none()
    });
    Ok(view)
}

fn project(
    here: &str,
    now: i64,
    goal: Option<&LedgerGoal>,
    task: Option<Focus>,
    verified: Option<(String, i64)>,
) -> ThreadBrief {
    let fields = task
        .as_ref()
        .and_then(|t| t.fields.as_deref())
        .and_then(|s| serde_json::from_str::<WorkFields>(s).ok());
    let task = task.as_ref();
    let active = goal.filter(|g| g.state.status == GoalStatus::Active);
    let mut view = ThreadBrief {
        work: Vec::new(),
        state: "No active work".into(),
        attention: false,
        goal: goal.map(|g| short(&g.state.title)),
        result: verified
            .as_ref()
            .map(|(s, _)| short(s))
            .or_else(|| goal.and_then(|g| g.state.progress.as_deref()).map(short)),
        verified_ms: verified.map(|(_, ms)| ms),
        next: None,
        reason: None,
        check: None,
        actor: None,
        owner_action: None,
    };
    if let Some(task) = task.filter(|t| !t.facts.lifecycle.is_empty()) {
        let (display, reason) = task_status::derive(&task.facts);
        view.next = task
            .next_step
            .as_deref()
            .map(short)
            .filter(|next| !next.is_empty());
        view.state = if display == DisplayState::Idle {
            orkestr_v2_contracts::task_center::idle_task_label(view.next.as_deref())
        } else {
            display.label().into()
        };
        view.reason = task
            .facts
            .wait_label
            .as_deref()
            .filter(|_| display == DisplayState::Waiting)
            .or(reason)
            .map(short);
        view.check = task
            .until_ms
            .filter(|_| display == DisplayState::Waiting)
            .and_then(date);
        view.actor = fields.as_ref().and_then(|f| actor(&f.responsible, here));
        view.attention = matches!(
            display,
            DisplayState::Unknown | DisplayState::NeedsRecovery | DisplayState::Idle
        ) || display == DisplayState::Waiting && task.until_ms.is_none();
        return view;
    }
    if goal.is_some_and(|g| g.source_failure.is_some() || g.state.status == GoalStatus::Unknown) {
        view.state = "Status unknown".into();
        view.attention = true;
        return view;
    }
    if goal.is_some() && active.is_none()
        || task.is_some_and(|t| t.control != "enabled")
        || goal.is_none() && task.is_none()
    {
        view.state = match goal.map(|g| g.state.status) {
            Some(GoalStatus::Done) => "Completed",
            Some(GoalStatus::Failed) => {
                view.attention = true;
                "Failed"
            }
            Some(GoalStatus::Paused) => "Paused",
            _ if task.is_some() => "Paused",
            _ => "No active work",
        }
        .into();
        return view;
    }
    let task = task.filter(|t| t.control == "enabled");
    let recorded = fields
        .as_ref()
        .filter(|_| task.is_some())
        .into_iter()
        .chain(active.map(|g| &g.work_fields));
    // Keep task-first order for ties, but surface a repair even when an
    // external condition was recorded first.
    let wait = recorded
        .clone()
        .flat_map(|f| match &f.wait {
            RecordedWait::Conditions { conditions } => conditions.as_slice(),
            _ => &[],
        })
        .map(|condition| {
            let internal = matches!(
                condition.actor,
                ResponsibleParty::Agent { .. } | ResponsibleParty::Thread { .. }
            );
            (condition, internal)
        })
        .min_by_key(|(_, internal)| !*internal);
    let mut overdue = task.and_then(|t| t.until_ms).is_some_and(|at| at < now);
    view.check = task.and_then(|t| t.until_ms).and_then(date).or_else(|| {
        recorded.clone().find_map(|f| match &f.next_check {
            AdvisoryCheck::Date { date, timezone, .. } => {
                overdue = jiff::Timestamp::from_millisecond(now)
                    .ok()
                    .and_then(|ts| ts.in_tz(timezone).ok())
                    .zip(date.parse::<jiff::civil::Date>().ok())
                    .is_some_and(|(ts, d)| ts.date() > d);
                Some(format!("{date} ({timezone})"))
            }
            _ => None,
        })
    });
    view.actor = recorded.clone().find_map(|f| actor(&f.responsible, here));
    view.next = task
        .and_then(|t| t.next_step.as_deref())
        .map(short)
        .or_else(|| task.map(|t| short(&t.title)))
        .or_else(|| {
            active
                .and_then(|g| match &g.recorded {
                    Some(original) => original.next_step.as_deref(),
                    None if g.pending_decision.is_none() => g.state.next_recommendation.as_deref(),
                    _ => None,
                })
                .map(short)
        });
    if let Some((wait, internal)) = wait {
        view.reason = Some(short(&wait.reason));
        view.next = Some(short(&wait.condition));
        view.actor = actor(&wait.actor, here).or(view.actor);
        view.attention = internal;
        view.state = if view.attention {
            "Internal blocker"
        } else {
            "Waiting"
        }
        .into();
    } else if let Some(why) = task.and_then(|t| t.dependency.as_deref()) {
        view.reason = Some(short(why));
        view.state = "Waiting".into();
    } else if let Some(status) = active
        .and_then(|g| g.continuous.as_ref())
        .and_then(|s| s.status_line.as_ref())
    {
        view.reason = Some(short(status));
        view.state = "Continuous work".into();
    } else if let Some(hold) = active
        .and_then(|g| g.continuous.as_ref())
        .and_then(|s| s.hold.as_ref())
    {
        view.reason = Some(short(hold));
        view.state = "Follow-up held".into();
        view.attention = true;
    } else if view.check.is_some() {
        view.state = "Review scheduled".into();
    } else if task.is_none() {
        view.state = "Needs follow-up".into();
        view.reason = Some("No open task or recorded review for this goal".into());
        view.actor = Some("This thread".into());
        view.attention = active.is_some_and(|g| {
            g.completion_check.is_some()
                || g.state
                    .as_of_ms
                    .or(g.updated_ms)
                    .is_some_and(|at| now.saturating_sub(at) > 7 * 86_400_000)
        });
    } else {
        view.state = "Work assigned".into();
        let since = view.verified_ms.or_else(|| task.map(|t| t.created_ms));
        if since.is_some_and(|at| at > 0 && now.saturating_sub(at) > 7 * 86_400_000) {
            view.state = "Review progress".into();
            view.attention = true;
            view.reason = Some("No verified result for this work in the past week".into());
        }
    }
    if overdue {
        view.state = "Review overdue".into();
        view.attention = true;
    }
    if view.actor.is_none() {
        view.actor = Some("Unassigned".into());
    }
    view
}

impl Store {
    pub async fn ledger_whatsapp_status(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<Option<String>> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let owner = owner.to_string();
        let adapter:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE token_hash=? AND owner_id=? AND kind IN ('machine','service_browser'))")
            .bind(crate::digest(credential)).bind(&owner).fetch_one(&mut *tx).await.map_err(unavailable)?;
        if !adapter {
            return Err(ResourceError::Unauthorized);
        }
        let here = conversation.to_string();
        if !enrollment::footer_enabled(&mut tx, &owner, &here).await? {
            return Ok(None);
        }
        task_center::visible_conversation(&mut tx, &owner, conversation).await?;
        let now = now_ms();
        let mut goals = goals::list(&mut tx, &owner, &here, now).await?;
        if self.goal_completion_pilot.as_deref() == Some(conversation) && goals.goals_enabled {
            for goal in &mut goals.goals {
                goal_completion::disposition::attach(&mut tx, &owner, &here, goal).await;
            }
        }
        let mut brief = read(&mut tx, &owner, &here, now, &goals.goals).await?;
        if brief.owner_action.is_some() {
            brief.owner_action = Some("Review the current request in the original thread".into());
            brief.next = None;
        }
        let text = brief.lines().join("\n");
        tx.commit().await.map_err(unavailable)?;
        Ok(Some(text))
    }
}

#[cfg(test)]
mod tests;
