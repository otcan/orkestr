use super::*;

pub(in crate::ledger) async fn brief(
    c: &mut Conn,
    owner: &str,
    here: &str,
) -> Result<Option<WorkBrief>> {
    let row: Option<(Option<String>, Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT approach,lesson,constraints FROM ledger_work_briefs WHERE owner_id=? AND conversation_id=?",
    ).bind(owner).bind(here).fetch_optional(c).await.map_err(unavailable)?;
    Ok(row.map(|(approach, lesson, constraints)| WorkBrief {
        approach,
        lesson,
        constraints,
    }))
}

pub(super) async fn update_brief(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    here: &str,
    change: &WorkBriefUpdate,
) -> Result<LedgerReceipt> {
    let old = brief(c, &ctx.owner, here).await?.unwrap_or_default();
    let next = WorkBrief {
        approach: patch(&old.approach, &change.approach),
        lesson: patch(&old.lesson, &change.lesson),
        constraints: patch(&old.constraints, &change.constraints),
    };
    let mut receipt = ctx.receipt("work.brief.update");
    if old != next {
        sqlx::query("INSERT INTO ledger_work_briefs(owner_id,conversation_id,revision,approach,lesson,constraints)
           VALUES(?,?,1,?,?,?) ON CONFLICT(owner_id,conversation_id) DO UPDATE SET
           approach=excluded.approach,lesson=excluded.lesson,constraints=excluded.constraints,
           revision=ledger_work_briefs.revision+1")
            .bind(&ctx.owner).bind(here).bind(next.approach).bind(next.lesson).bind(next.constraints)
            .execute(c).await.map_err(unavailable)?;
        receipt.applied = true;
    }
    Ok(receipt)
}

pub(super) async fn update_attention(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    here: &str,
    change: &WorkAttentionUpdate,
) -> Result<LedgerReceipt> {
    let request = rows::load_request(c, &ctx.owner, change.request_id.0).await?;
    if request.conversation_id.to_string() != here {
        return Err(ResourceError::NotFound);
    }
    command::check_revision(Some(change.expected_request_revision), request.revision)?;
    if !request.state.is_unresolved() || request.expires_ms.is_some_and(|at| at <= ctx.now) {
        return Err(ResourceError::Conflict("ledger_request_closed"));
    }
    let old = attention::read(c, &ctx.owner, &request)
        .await?
        .unwrap_or_default();
    let next = WorkAttention {
        affected_action: patch(&old.affected_action, &change.affected_action),
        resurface_when: patch(&old.resurface_when, &change.resurface_when),
        ..old.clone()
    };
    let mut receipt = ctx.receipt("work.attention.update");
    let id = request.id.to_string();
    if let Some(presentation) = &change.presentation {
        receipt.applied = attention::change(c, ctx, &request, presentation).await?;
    }
    if old != next {
        sqlx::query("INSERT INTO ledger_work_attention(owner_id,request_id,request_revision,affected_action,resurface_when)
           VALUES(?,?,?,?,?) ON CONFLICT(owner_id,request_id,request_revision) DO UPDATE SET
           affected_action=excluded.affected_action,resurface_when=excluded.resurface_when")
            .bind(&ctx.owner).bind(&id).bind(request.revision).bind(next.affected_action)
            .bind(next.resurface_when).execute(&mut *c).await.map_err(unavailable)?;
        receipt.applied = true;
    }
    if receipt.applied {
        ctx.log()
            .append(
                c,
                here,
                "request",
                &id,
                request.revision,
                "request.attention_updated",
            )
            .await?;
    }
    receipt.request = Some(rows::ref_of_request(&request));
    Ok(receipt)
}

fn patch(old: &Option<String>, change: &Option<String>) -> Option<String> {
    match change {
        Some(value) if value.is_empty() => None,
        Some(value) => Some(value.clone()),
        None => old.clone(),
    }
}
