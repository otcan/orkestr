use super::{
    links::{page_links, RowLinks},
    page::Page,
    snapshot, sql,
    state::{derive_status, owner_status, Status, Subject, TaskFacts},
    unavailable, visible_conversation, Conn, ResourceError, Result,
};
use orkestr_v2_contracts::{
    ledger::{
        task_ref, Evidence, LedgerRequestId, LedgerTaskId, TaskCompletion, TaskLifecycle,
        LEDGER_PAGE_MAX,
    },
    task_center::{
        TaskCenterConversation, TaskCenterState, TaskListPage, TaskListQuery, TaskRow,
        TaskRuntimeObservation,
    },
    ConversationId,
};
use std::{cmp::Reverse, collections::BTreeMap, fmt, str::FromStr};
use uuid::Uuid;

#[derive(sqlx::FromRow)]
struct OpenTaskFacts {
    number: i64,
    #[sqlx(flatten)]
    facts: TaskFacts,
    next_step: Option<String>,
}

pub(in crate::ledger) struct OpenTaskStatus {
    pub state: TaskCenterState,
    pub wait_label: Option<String>,
    pub next_step: Option<String>,
}

pub(in crate::ledger) async fn open_task_statuses(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<BTreeMap<i64, OpenTaskStatus>> {
    let rows: Vec<OpenTaskFacts> = sqlx::query_as(&sql::open_task_facts())
        .bind(owner)
        .bind(now)
        .bind(conversation)
        .fetch_all(c)
        .await
        .map_err(unavailable)?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let status = derive_status(Subject::Task(&row.facts));
            (
                row.number,
                OpenTaskStatus {
                    state: status.state,
                    wait_label: row
                        .facts
                        .wait_label
                        .filter(|_| status.state == TaskCenterState::Waiting),
                    next_step: row.next_step,
                },
            )
        })
        .collect())
}

/// Urgent first, then earliest deadline, then newest update and task number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    priority: Reverse<i64>,
    deadline: (bool, i64),
    updated: Reverse<i64>,
    number: Reverse<i64>,
}

impl From<&snapshot::Task> for Key {
    fn from(task: &snapshot::Task) -> Self {
        Self {
            priority: Reverse(task.priority),
            deadline: (
                task.deadline_ms.is_none(),
                task.deadline_ms.unwrap_or_default(),
            ),
            updated: Reverse(task.updated_ms),
            number: Reverse(task.number),
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let deadline = if self.deadline.0 {
            "none".into()
        } else {
            self.deadline.1.to_string()
        };
        write!(
            formatter,
            "{}:{deadline}:{}:{}",
            self.priority.0, self.updated.0, self.number.0
        )
    }
}

impl FromStr for Key {
    type Err = ();

    fn from_str(value: &str) -> std::result::Result<Self, ()> {
        let mut parts = value.split(':');
        let mut next = || parts.next().ok_or(());
        let priority = next()?.parse().map_err(|_| ())?;
        let deadline = match next()? {
            "none" => (true, 0),
            value => (false, value.parse().map_err(|_| ())?),
        };
        let updated = next()?.parse().map_err(|_| ())?;
        let number = next()?.parse().map_err(|_| ())?;
        if parts.next().is_some() || !(0..=3).contains(&priority) || number <= 0 {
            return Err(());
        }
        Ok(Self {
            priority: Reverse(priority),
            deadline,
            updated: Reverse(updated),
            number: Reverse(number),
        })
    }
}

pub(super) async fn list(
    c: &mut Conn,
    owner: &str,
    now: i64,
    query: &TaskListQuery,
    cuts: &str,
) -> Result<TaskListPage> {
    if let Some(conversation) = &query.conversation {
        if conversation.0.is_nil() {
            return Err(ResourceError::Invalid);
        }
        visible_conversation(c, owner, conversation).await?;
    }
    let conversation = query.conversation.as_ref().map(ToString::to_string);
    let mut page = Page::<Key>::new(
        query.limit,
        query.cursor.as_deref(),
        owner,
        &format!(
            "tasks:priority-deadline-update-number:v1:{:?}:{conversation:?}",
            query.status
        ),
    )?;
    let (total, matches) = if let Some(filter) = query.status {
        let mut matches = BTreeMap::new();
        let mut total = 0;
        snapshot::walk_tasks(c, owner, now, conversation.as_deref(), |task, status| {
            if status.state == filter {
                total += 1;
                let key = Key::from(&task);
                if page.after.is_none_or(|after| key > after) {
                    matches.insert(key, (task, status));
                    if matches.len() > page.candidates() {
                        matches.pop_last();
                    }
                }
            }
        })
        .await?;
        (total, matches.into_iter().collect::<Vec<_>>())
    } else {
        let total: i64 = sqlx::query_scalar(&sql::task_count())
            .bind(owner)
            .bind(&conversation)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
        let candidates: Vec<snapshot::Task> = sqlx::query_as(&sql::task_page())
            .bind(owner)
            .bind(now)
            .bind(&conversation)
            .bind(page.after.map(|key| key.priority.0))
            .bind(page.after.map(|key| key.deadline.0))
            .bind(page.after.map(|key| key.deadline.1))
            .bind(page.after.map(|key| key.updated.0))
            .bind(page.after.map(|key| key.number.0))
            .bind(page.candidates() as i64)
            .fetch_all(&mut *c)
            .await
            .map_err(unavailable)?;
        let rows = candidates
            .into_iter()
            .map(|task| {
                let status = derive_status(Subject::Task(&task.facts));
                (Key::from(&task), (task, status))
            })
            .collect();
        (total as u64, rows)
    };
    let task_ids = matches
        .iter()
        .map(|(_, (task, _))| task.id.as_str())
        .collect::<Vec<_>>();
    let mut links = page_links(c, owner, &task_ids).await?;
    let mut previews = super::signals::previews(
        c,
        owner,
        now,
        matches
            .iter()
            .map(|(_, (task, _))| task.conversation_id.as_str())
            .collect(),
        Some(task_ids),
        cuts,
    )
    .await?;
    let mut rows = Vec::new();
    let mut last = None;
    let mut next_cursor = None;
    let mut truncated = false;
    for (index, (key, candidate)) in matches.into_iter().enumerate() {
        if index == page.candidates() - 1 {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        let task = &candidate.0;
        let (Ok(task_id), Ok(conversation_id)) = (
            Uuid::parse_str(&task.id),
            Uuid::parse_str(&task.conversation_id),
        ) else {
            last = Some(key);
            continue;
        };
        let links = links.remove(&task.id).unwrap_or_default();
        let (mut row, requests_truncated) = project(
            c,
            owner,
            now,
            candidate,
            LedgerTaskId(task_id),
            ConversationId(conversation_id),
            links,
        )
        .await?;
        row.signals = previews.remove(&row.task_id.0).unwrap_or_default();
        if !page.fits(rows.len(), &row)? {
            next_cursor = last.map(|last| page.next(last));
            break;
        }
        truncated |= requests_truncated;
        rows.push(row);
        last = Some(key);
    }
    Ok(TaskListPage {
        rows,
        total,
        truncated: truncated || next_cursor.is_some(),
        next_cursor,
    })
}

#[derive(sqlx::FromRow)]
struct Details {
    title: String,
    outcome: String,
    acceptance: String,
    next_step: Option<String>,
    completion: Option<String>,
    superseded_wait: Option<String>,
    next_check_ms: Option<i64>,
    dependency_evidence: Option<String>,
    conversation_title: String,
    last_progress_ms: Option<i64>,
}

async fn project(
    c: &mut Conn,
    owner: &str,
    now: i64,
    (task, status): (snapshot::Task, Status),
    task_id: LedgerTaskId,
    conversation_id: ConversationId,
    links: RowLinks,
) -> Result<(TaskRow, bool)> {
    let details: Details = sqlx::query_as(&sql::task_details())
        .bind(owner)
        .bind(&task.id)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    let requests: Vec<(String, String, String)> = sqlx::query_as(&sql::task_requests())
        .bind(owner)
        .bind(now)
        .bind(&task.id)
        .bind(&task.conversation_id)
        .bind(i64::from(LEDGER_PAGE_MAX) + 1)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;
    let request_ids = requests
        .iter()
        .take(LEDGER_PAGE_MAX as usize)
        .map(|(id, _, _)| {
            Uuid::parse_str(id)
                .map(LedgerRequestId)
                .map_err(unavailable)
        })
        .collect::<Result<Vec<_>>>()?;
    let completion: Option<TaskCompletion> = if task.facts.has_completion {
        decode(details.completion.as_deref())?
    } else {
        None
    };
    let evidence: Option<Vec<Evidence>> = match completion {
        Some(completion) => Some(completion.evidence),
        None => decode(details.dependency_evidence.as_deref())?,
    };
    let asking_owner = matches!(
        status.state,
        TaskCenterState::NeedsYou | TaskCenterState::ReadyForReview
    );
    let primary_request = if asking_owner { requests.first() } else { None };
    let waiting_for = primary_request
        .map(|(_, question, _)| question.clone())
        .or_else(|| match status.state {
            TaskCenterState::Waiting => task.facts.wait_label.clone(),
            TaskCenterState::Stalled => status.reason.map(str::to_owned),
            _ => None,
        });
    let subject = orkestr_v2_contracts::ledger::WorkSubject::Task { id: task_id };
    let work_fields = super::super::work::summary_fields(c, owner, subject).await?;
    let last_verified_progress =
        super::super::work::progress_on_subject(c, owner, subject, true).await?;
    let work_disposition =
        super::super::disposition::task_view(c, owner, &task.id, task.revision).await?;
    let recorded_task = work_disposition
        .as_ref()
        .and_then(|view| view.task.as_ref());
    let responsible = primary_request.map(|_| "owner".to_owned()).or_else(|| {
        if work_disposition
            .as_ref()
            .is_some_and(|view| view.status == "unreconciled")
        {
            return Some("thread agent".into());
        }
        recorded_task.map(|item| match &item.responsible {
            orkestr_v2_contracts::ledger::ResponsibleParty::Owner => "owner".into(),
            orkestr_v2_contracts::ledger::ResponsibleParty::Agent { .. } => "thread agent".into(),
            orkestr_v2_contracts::ledger::ResponsibleParty::Thread { .. } => "this thread".into(),
            orkestr_v2_contracts::ledger::ResponsibleParty::External { label } => label.clone(),
            orkestr_v2_contracts::ledger::ResponsibleParty::Unknown => {
                "agent reconciliation needed".into()
            }
        })
    });
    let next_action = if status.state == TaskCenterState::Idle {
        details.next_step.filter(|action| !action.trim().is_empty())
    } else {
        primary_request
            .map(|(_, _, step)| step.clone())
            .or_else(|| recorded_task.and_then(|item| item.next_action.clone()))
            .or(details.next_step)
    };
    let direction_proposal =
        (status.state == TaskCenterState::Idle && status.reason.is_none() && next_action.is_none())
            .then(|| {
                format!(
                    "Review the task against the completion criteria: {}",
                    details.acceptance
                )
            });
    let work_turn = super::super::work_turn::card(c, owner, &task.id, now).await?;
    let active_run_id = task
        .facts
        .active_run_id
        .as_deref()
        .map(Uuid::parse_str)
        .transpose()
        .map_err(unavailable)?;
    let linked_runtime = if active_run_id.is_some() {
        Some(TaskRuntimeObservation::Running)
    } else if task.facts.queued {
        Some(TaskRuntimeObservation::Queued)
    } else if task.facts.latest_run.as_deref() == Some("awaiting_acceptance") {
        Some(TaskRuntimeObservation::AwaitingAcceptance)
    } else {
        (status.state == TaskCenterState::Idle || work_turn.continuing.is_some())
            .then_some(TaskRuntimeObservation::Idle)
    };
    Ok((
        TaskRow {
            conversation: TaskCenterConversation {
                id: conversation_id,
                title: Some(details.conversation_title),
            },
            task_id,
            task_number: task.number,
            state: status.state,
            display: Some(super::super::task_status::derive(&task.facts).0),
            lifecycle: TaskLifecycle::parse(&task.facts.lifecycle),
            request_ids,
            revision: task.revision,
            objective: Some(details.outcome),
            current_task: Some(details.title),
            status: status.reason.map(str::to_owned),
            runtime_state: task.facts.latest_run.clone(),
            active_run_id,
            work_disposition,
            waiting_for,
            superseded_wait: details.superseded_wait,
            responsible,
            next_action,
            direction_proposal,
            last_progress_ms: details.last_progress_ms,
            next_check_ms: details.next_check_ms,
            evidence,
            completion_criteria: Some(details.acceptance),
            t_ref: task_ref(task.number),
            goal_id: links.goal_id,
            goal_context: links.goal_context,
            linked_message_ids: links.message_ids,
            linked_messages_truncated: links.truncated,
            owner_status: owner_status(&task.facts, status),
            due_ms: task.deadline_ms,
            work_fields,
            last_verified_progress,
            work_turn_repair: work_turn.repair,
            internal_work: work_turn.continuing,
            linked_runtime,
            signals: Default::default(),
        },
        requests.len() > LEDGER_PAGE_MAX as usize,
    ))
}

fn decode<T: serde::de::DeserializeOwned>(value: Option<&str>) -> Result<Option<T>> {
    value
        .map(serde_json::from_str)
        .transpose()
        .map_err(unavailable)
}
