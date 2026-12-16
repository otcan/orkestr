use super::*;

pub(in crate::ledger) async fn authority_source(
    c: &mut Conn,
    owner: &str,
    task: LedgerTaskId,
) -> Result<Option<WorkAuthoritySource>> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT message_id,goal_id FROM ledger_work_authority_sources WHERE owner_id=? AND task_id=?",
    ).bind(owner).bind(task.to_string()).fetch_optional(c).await.map_err(unavailable)?;
    row.map(|(message, goal)| {
        Ok(WorkAuthoritySource {
            message_id: message.parse().map_err(unavailable)?,
            goal_id: LedgerGoalId(goal.parse().map_err(unavailable)?),
        })
    })
    .transpose()
}

pub(in crate::ledger) async fn equivalent_task(
    c: &mut Conn,
    owner: &str,
    here: &str,
    source: Uuid,
    task: &TaskCreate,
    checked_only: bool,
) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT t.id FROM ledger_tasks t
         WHERE t.owner_id=?1 AND t.conversation_id=?2 AND t.task_key<>?3
           AND t.outcome=?4 AND t.acceptance=?5 AND t.parent_task_id IS ?6
           AND ((NOT ?8 AND EXISTS(SELECT 1 FROM ledger_task_message_links m
                        WHERE m.owner_id=t.owner_id AND m.task_id=t.id AND m.message_id=?7)
                )
             OR EXISTS(SELECT 1 FROM ledger_work_authority_sources m
                        WHERE m.owner_id=t.owner_id AND m.task_id=t.id AND m.message_id=?7))
         ORDER BY t.number LIMIT 1",
    )
    .bind(owner)
    .bind(here)
    .bind(&task.task_key)
    .bind(&task.outcome)
    .bind(&task.acceptance)
    .bind(task.parent_task_id.map(|id| id.to_string()))
    .bind(source.to_string())
    .bind(checked_only)
    .fetch_optional(c)
    .await
    .map_err(unavailable)
}

pub(super) async fn follow_on(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    here: &str,
    scope: Uuid,
    change: &WorkFollowOn,
) -> Result<LedgerReceipt> {
    goals::check_enabled(c, ctx).await?;
    let goal_status: Option<String> = sqlx::query_scalar(
        "SELECT json_extract(state,'$.status') FROM ledger_goals WHERE owner_id=? AND conversation_id=? AND id=?",
    ).bind(&ctx.owner).bind(here).bind(change.goal_id.to_string())
        .fetch_optional(&mut *c).await.map_err(unavailable)?;
    match goal_status.as_deref() {
        Some("active") => (),
        Some(_) => return Err(ResourceError::Conflict("ledger_goal_not_active")),
        None => return Err(ResourceError::NotFound),
    }

    let source = change.source_message_id;
    if equivalent_task(c, &ctx.owner, here, source, &change.task, false)
        .await?
        .is_some()
    {
        return Err(ResourceError::Conflict("ledger_task_key_conflict"));
    }

    let create_id = format!("{}:create", ctx.command_id);
    let part = ctx.part(&create_id);
    let created = existing(c, &part, LedgerCommand::TaskCreate(change.task.clone())).await?;
    let id = created.task.ok_or(ResourceError::Unavailable)?.id;
    let task = rows::load_task(c, &ctx.owner, id.0).await?;
    let goal = task_links::goal_for_task(c, &ctx.owner, &id.to_string()).await?;
    let reference = WorkAuthoritySource {
        message_id: source,
        goal_id: change.goal_id,
    };
    let mut receipt = ctx.receipt("work.follow_on");
    receipt.task = Some(rows::ref_of_task(&task));
    if let Some(recorded) = authority_source(c, &ctx.owner, id).await? {
        if recorded != reference || goal != Some(change.goal_id) {
            return Err(ResourceError::Conflict("ledger_work_source_conflict"));
        }
        return Ok(receipt);
    }
    if task.created_by != LedgerActor::Agent || task.control != TaskControl::Enabled {
        return Err(ResourceError::Unauthorized);
    }
    if goal.is_some_and(|id| id != change.goal_id) {
        return Err(ResourceError::Conflict("ledger_work_source_conflict"));
    }
    if source != scope {
        return Err(ResourceError::Conflict("ledger_source_not_current"));
    }
    let owner = source::served_owner_message(c, ctx.caller, here, source).await?;
    source::task_input(c, source, &owner)
        .await?
        .filter(|input| input.accepted_ms.is_some())
        .ok_or(source::NOT_OWNER)?;

    if goal.is_none() {
        task_links::assign_goal(c, ctx, &task, Some(change.goal_id)).await?;
    }
    // Leave an existing source link (and its real author) in place.
    let message_link: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_task_message_links WHERE owner_id=? AND task_id=? AND message_id=?)")
        .bind(&ctx.owner).bind(id.to_string()).bind(source.to_string())
        .fetch_one(&mut *c).await.map_err(unavailable)?;
    if !message_link {
        task_links::change_message(c, ctx, &task, source, Some(TaskLinkOrigin::Agent)).await?;
    }
    sqlx::query("INSERT INTO ledger_work_authority_sources(owner_id,conversation_id,task_id,goal_id,message_id) VALUES(?,?,?,?,?)")
        .bind(&ctx.owner).bind(here).bind(id.to_string()).bind(change.goal_id.to_string())
        .bind(source.to_string()).execute(&mut *c).await.map_err(unavailable)?;
    if created.applied {
        sqlx::query("UPDATE ledger_tasks SET next_step=? WHERE id=?")
            .bind(&change.next_step)
            .bind(id.to_string())
            .execute(&mut *c)
            .await
            .map_err(unavailable)?;
    }
    let task = task_links::record_change(c, ctx, &task, "task.authority_source_linked").await?;
    receipt.task = Some(rows::ref_of_task(&task));
    receipt.applied = true;
    disposition::touch(c, ctx, &receipt).await?;
    Ok(receipt)
}
