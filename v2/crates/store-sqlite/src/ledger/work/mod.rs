use super::{command::Ctx, *};

mod dependencies;
mod evidence;
mod progress;
mod reads;
mod thread;

pub(super) use evidence::receipt_event;
pub(super) use evidence::record_evidence;
pub(super) use progress::record_progress;
pub(super) use reads::{effective_fields, load_fields, progress_on_subject, summary_fields};

#[derive(sqlx::FromRow)]
pub(super) struct Target {
    pub conversation_id: String,
    pub revision: i64,
    checkpoint: Option<String>,
}

pub(super) async fn target(c: &mut Conn, owner: &str, subject: WorkSubject) -> Result<Target> {
    let query = match subject {
        WorkSubject::Task { .. } => {
            "SELECT conversation_id, revision, checkpoint FROM ledger_tasks WHERE owner_id=? AND id=?"
        }
        WorkSubject::Goal { .. } => {
            "SELECT conversation_id, revision, json_extract(state,'$.progress') AS checkpoint
             FROM ledger_goals WHERE owner_id=? AND id=?"
        }
    };
    sqlx::query_as(query)
        .bind(owner)
        .bind(subject.id().to_string())
        .fetch_optional(c)
        .await
        .map_err(unavailable)?
        .ok_or(ResourceError::NotFound)
}

async fn enter(c: &mut Conn, ctx: &Ctx<'_>, subject: WorkSubject, expected: i64) -> Result<Target> {
    let row = target(c, &ctx.owner, subject).await?;
    ctx.enter(c, &row.conversation_id).await?;
    if matches!(subject, WorkSubject::Goal { .. })
        && matches!(ctx.caller, Caller::Agent { .. })
        && !goals::enabled(c, &ctx.owner, &row.conversation_id).await?
    {
        return Err(ResourceError::Conflict("ledger_goals_disabled"));
    }
    command::check_revision(Some(expected), row.revision)?;
    Ok(row)
}

fn receipt(
    ctx: &Ctx<'_>,
    kind: &str,
    subject: WorkSubject,
    revision: i64,
    evidence_id: Option<Uuid>,
    applied: bool,
) -> LedgerReceipt {
    let mut receipt = ctx.receipt(kind);
    receipt.applied = applied;
    receipt.work = Some(WorkRevision {
        subject,
        revision,
        evidence_id,
    });
    if !applied {
        receipt.note = Some("unchanged".into());
    }
    receipt
}

async fn advance(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    subject: WorkSubject,
    row: &Target,
    event: &str,
    evidence: Option<Uuid>,
) -> Result<LedgerReceipt> {
    let id = subject.id().to_string();
    let revision = row.revision + 1;
    let query = match subject {
        WorkSubject::Task { .. } => "UPDATE ledger_tasks SET revision=? WHERE owner_id=? AND id=?",
        WorkSubject::Goal { .. } => "UPDATE ledger_goals SET revision=? WHERE owner_id=? AND id=?",
    };
    sqlx::query(query)
        .bind(revision)
        .bind(&ctx.owner)
        .bind(&id)
        .execute(&mut *c)
        .await
        .map_err(unavailable)?;
    match subject {
        WorkSubject::Task { .. } => {
            ctx.log()
                .append(c, &row.conversation_id, "task", &id, revision, event)
                .await?;
        }
        WorkSubject::Goal { id } => {
            goals::append(
                c,
                ctx,
                &row.conversation_id,
                Some((id, revision)),
                event,
                None,
            )
            .await?;
        }
    }
    Ok(receipt(ctx, event, subject, revision, evidence, true))
}

pub(super) async fn update_fields(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &WorkFieldsUpdate,
) -> Result<LedgerReceipt> {
    const KIND: &str = "work.fields.update";
    let subject = command.subject;
    let target = enter(c, ctx, subject, command.expected_revision).await?;
    let old = load_fields(c, &ctx.owner, subject).await?;
    let fields = WorkFields {
        responsible: command
            .responsible
            .clone()
            .unwrap_or_else(|| old.responsible.clone()),
        next_check: command
            .next_check
            .clone()
            .unwrap_or_else(|| old.next_check.clone()),
        goal: command.goal.clone().unwrap_or_else(|| old.goal.clone()),
        wait: command.wait.clone().unwrap_or_else(|| old.wait.clone()),
        blockers: command
            .blockers
            .clone()
            .unwrap_or_else(|| old.blockers.clone()),
        gates: command.gates.as_ref().map_or_else(
            || old.gates.clone(),
            |gates| {
                gates
                    .iter()
                    .cloned()
                    .map(|mut gate| {
                        gate.recorded_ms = Some(ctx.now);
                        gate
                    })
                    .collect()
            },
        ),
        superseded_gates: Vec::new(),
    };
    if let Some(AdvisoryCheck::Date { timezone, .. }) = &command.next_check {
        jiff::tz::TimeZone::get(timezone).map_err(|_| ResourceError::Invalid)?;
    }
    if let Some(responsible) = &command.responsible {
        scoped_party(c, ctx, responsible).await?;
    }
    if let Some(RecordedWait::Conditions { conditions }) = &command.wait {
        for condition in conditions {
            scoped_party(c, ctx, &condition.actor).await?;
            for id in &condition.evidence_ids {
                reads::local_evidence(c, &ctx.owner, subject, *id).await?;
            }
        }
    }

    if let Some(GoalLink::Linked { goal_id }) = command.goal {
        if matches!(subject, WorkSubject::Goal { .. }) {
            return Err(ResourceError::Invalid);
        }
        let goal = self::target(c, &ctx.owner, WorkSubject::Goal { id: goal_id }).await?;
        if goal.conversation_id != target.conversation_id {
            return Err(ResourceError::NotFound);
        }
        if !goals::enabled(c, &ctx.owner, &goal.conversation_id).await? {
            return Err(ResourceError::Conflict("ledger_goals_disabled"));
        }
    }
    if fields == old {
        return Ok(receipt(ctx, KIND, subject, target.revision, None, false));
    }
    // Explicit membership changes use the same authority as task.set_goal.
    // The existing work revision check applies to this task; advance once
    // below so one metadata command cannot consume two task revisions.
    if command.goal.is_some() && fields.goal != old.goal {
        let WorkSubject::Task { id } = subject else {
            return Err(ResourceError::Invalid);
        };
        let task = rows::load_task(c, &ctx.owner, id.0).await?;
        let goal = match fields.goal {
            GoalLink::Unknown => None,
            GoalLink::Linked { goal_id } => Some(goal_id),
        };
        task_links::assign_goal(c, ctx, &task, goal).await?;
    }
    if let WorkSubject::Task { id } = subject {
        let changed_wait =
            fields.wait != old.wait && matches!(&fields.wait, RecordedWait::Conditions { .. });
        let changed_check = fields.next_check != old.next_check
            && matches!(&fields.next_check, AdvisoryCheck::Date { .. });
        if changed_wait || changed_check {
            ctx.link(c, id).await?;
        }
    }
    let linked_goal_id = match fields.goal {
        GoalLink::Unknown => None,
        GoalLink::Linked { goal_id } => Some(goal_id.to_string()),
    };
    let (task, goal) = subject_ids(subject);
    sqlx::query("INSERT INTO ledger_work_fields(owner_id,conversation_id,task_id,goal_id,linked_goal_id,fields)
        VALUES(?,?,?,?,?,?) ON CONFLICT DO UPDATE SET linked_goal_id=excluded.linked_goal_id,fields=excluded.fields")
        .bind(&ctx.owner).bind(&target.conversation_id).bind(task).bind(goal).bind(linked_goal_id)
        .bind(serde_json::to_string(&fields).map_err(unavailable)?)
        .execute(&mut *c).await.map_err(unavailable)?;
    advance(c, ctx, subject, &target, KIND, None).await
}

async fn scoped_party(c: &mut Conn, ctx: &Ctx<'_>, party: &ResponsibleParty) -> Result<()> {
    if let ResponsibleParty::Agent { conversation_id }
    | ResponsibleParty::Thread { conversation_id } = party
    {
        if matches!(ctx.caller, Caller::Agent { conversation, .. } if conversation != conversation_id)
        {
            return Err(ResourceError::NotFound);
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM conversations WHERE owner_id=? AND id=?)",
        )
        .bind(&ctx.owner)
        .bind(conversation_id.to_string())
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
        if !exists {
            return Err(ResourceError::NotFound);
        }
    }
    Ok(())
}

pub(super) fn subject_ids(subject: WorkSubject) -> (Option<String>, Option<String>) {
    match subject {
        WorkSubject::Task { id } => (Some(id.to_string()), None),
        WorkSubject::Goal { id } => (None, Some(id.to_string())),
    }
}

/// A fixed SQL fragment selected exclusively from the closed subject enum.
pub(super) fn subject_column(subject: WorkSubject) -> &'static str {
    match subject {
        WorkSubject::Task { .. } => "task_id",
        WorkSubject::Goal { .. } => "goal_id",
    }
}

pub(super) use reads::evidence_page;

pub(super) use dependencies::hash_ask_receipts;
pub(super) use dependencies::{thread as thread_dependencies, ReadScope as DependencyReadScope};
pub(super) use thread::summary as thread_summary;

impl Store {
    pub async fn task_center_work(
        &self,
        credential: &str,
        owner: &OwnerId,
        subject: WorkSubject,
    ) -> Result<WorkDetail> {
        if subject.id().is_nil() {
            return Err(ResourceError::Invalid);
        }
        let mut tx = self
            .ledger_session_scope(credential, owner, false, true)
            .await?;
        let owner = owner.to_string();
        let target = target(&mut tx, &owner, subject).await?;
        let conversation =
            ConversationId(Uuid::parse_str(&target.conversation_id).map_err(unavailable)?);
        task_center::visible_conversation(&mut tx, &owner, &conversation).await?;
        let fields = reads::effective_fields(&mut tx, &owner, subject).await?;
        let (evidence, evidence_total) = evidence_page(&mut tx, &owner, subject).await?;
        let value = WorkDetail {
            subject,
            revision: target.revision,
            fields,
            evidence,
            evidence_total,
            last_reported_progress: progress_on_subject(&mut tx, &owner, subject, false).await?,
            last_verified_progress: progress_on_subject(&mut tx, &owner, subject, true).await?,
            dependencies: dependencies::detail(&mut tx, &owner, subject, now_ms()).await?,
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(value)
    }
}
