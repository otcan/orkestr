//! Adopt one already-published, still unanswered information question without
//! creating a second message. The accepted completion event is its identity.
use super::{command::Ctx, rows::load_task, *};

#[cfg(test)]
#[path = "request_adoption_tests.rs"]
mod tests;

pub(super) fn reserved_key(key: &str) -> bool {
    key.starts_with(HISTORICAL_QUESTION_KEY_PREFIX)
}

/// An answer satisfies the information request alone. The task or its goal
/// can still have an independent continuation condition.
pub(super) async fn continuation_wait(
    c: &mut Conn,
    owner: &str,
    task: &LedgerTask,
) -> Result<Option<&'static str>> {
    let task_id = task.id.to_string();
    let conversation = task.conversation_id.to_string();
    if !enrolled(c, owner, &conversation).await? {
        return Ok(Some("waiting_for_task_ledger_enrollment"));
    }
    let dependency: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_dependencies
         WHERE owner_id=? AND conversation_id=? AND task_id=?
           AND state='waiting' AND kind<>'scheduled_time')",
    )
    .bind(owner)
    .bind(&conversation)
    .bind(&task_id)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if dependency {
        return Ok(Some("waiting_on_dependency"));
    }
    if task.next_check_ms.is_some() {
        return Ok(Some("waiting_for_scheduled_check"));
    }
    let fields = work::load_fields(c, owner, WorkSubject::Task { id: task.id }).await?;
    if let Some(wait) = fields_wait(&fields) {
        return Ok(Some(wait));
    }
    let Some(goal) = task_links::goal_for_task(c, owner, &task_id).await? else {
        return Ok(Some("waiting_for_active_goal"));
    };
    if staged_question::active_goal_revision(c, owner, &conversation, goal)
        .await?
        .is_none()
    {
        return Ok(Some("waiting_for_active_goal"));
    }
    let (source_failure, blocked): (bool, bool) = sqlx::query_as(
        "SELECT source_failure IS NOT NULL,
                coalesce(json_array_length(state,'$.blockers'),0)>0
         FROM ledger_goals WHERE owner_id=? AND conversation_id=? AND id=?",
    )
    .bind(owner)
    .bind(&conversation)
    .bind(goal.to_string())
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if source_failure {
        return Ok(Some("waiting_for_goal_recovery"));
    }
    if blocked {
        return Ok(Some("waiting_on_goal_blocker"));
    }
    let fields = work::load_fields(c, owner, WorkSubject::Goal { id: goal }).await?;
    Ok(fields_wait(&fields))
}

fn fields_wait(fields: &WorkFields) -> Option<&'static str> {
    if matches!(fields.wait, RecordedWait::Conditions { .. }) {
        return Some("waiting_on_recorded_condition");
    }
    if matches!(fields.next_check, AdvisoryCheck::Date { .. }) {
        return Some("waiting_for_advisory_check");
    }
    None
}

pub(super) async fn adopt(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    command: &RequestAdoptQuestion,
) -> Result<LedgerReceipt> {
    let Caller::Agent { conversation, .. } = ctx.caller else {
        return Err(ResourceError::Unauthorized);
    };
    let here = conversation.to_string();
    ctx.enter(c, &here).await?;
    let task = load_task(c, &ctx.owner, command.task_id.0).await?;
    if task.conversation_id != conversation.0 {
        return Err(ResourceError::NotFound);
    }

    let (run, source_input_sequence) = source_run(c, ctx, &here, command).await?;
    let run_id = run.parse().map_err(unavailable)?;
    let sources = crate::production_runtime::accepted_question_sources(c, &ctx.owner, &[run_id])
        .await
        .map_err(unavailable)?;
    if !sources
        .get(&run_id)
        .is_some_and(|(source_conversation, source, text)| {
            *source_conversation == conversation.0
                && source == &command.source
                && is_exact_historical_question(text, &command.question)
        })
    {
        return Err(ResourceError::Conflict("ledger_question_source_unverified"));
    }

    let draft = RequestOpen {
        request_key: command.source.historical_request_key(),
        task_id: Some(command.task_id),
        request_kind: RequestKind::Information,
        question: command.question.clone(),
        context: Some(command.context.clone()),
        options: Vec::new(),
        recommended: None,
        after_answer: command.after_answer.clone(),
        blocking: true,
        action: None,
        expires_ms: None,
    };
    let mut receipt = ctx.receipt("request.adopt_question");
    // A prior canonical request already records this run's question, even
    // if later answered or cancelled. Never reopen or create a sibling.
    let existing: Option<String> = sqlx::query_scalar(
        "SELECT id FROM ledger_requests WHERE owner_id=?1 AND conversation_id=?2
         AND (request_key=?3 OR opened_run_id=?4 OR question=?5) ORDER BY request_key=?3 DESC LIMIT 1",
    )
    .bind(&ctx.owner)
    .bind(&here)
    .bind(&draft.request_key)
    .bind(&run)
    .bind(&draft.question)
    .fetch_optional(&mut *c)
    .await
    .map_err(unavailable)?;
    if let Some(id) = existing {
        let prior = rows::load_request(c, &ctx.owner, id.parse().map_err(unavailable)?).await?;
        if prior.request_key != draft.request_key
            || prior.opened_run_id != Some(run_id)
            || prior.delivery != RequestDelivery::WebOnly
            || !request::same_request(&prior, &draft)
        {
            return Err(ResourceError::Conflict("ledger_question_source_conflict"));
        }
        receipt.note = Some("unchanged".into());
        receipt.request = Some(rows::ref_of_request(&prior));
        return Ok(receipt);
    }

    if task.lifecycle.is_closed()
        || task.control != TaskControl::Enabled
        || task.revision != command.expected_task_revision
        || task_links::goal_for_task(c, &ctx.owner, &task.id.to_string()).await?
            != Some(command.goal_id)
        || staged_question::active_goal_revision(c, &ctx.owner, &here, command.goal_id).await?
            != Some(command.expected_goal_revision)
    {
        return Err(ResourceError::Conflict(
            "ledger_question_task_or_goal_changed",
        ));
    }
    // The IMMEDIATE command transaction serializes this read with new inputs
    // and accepted results. A human or unattributed input may already answer
    // the question. A newer final could withdraw it. Refuse ambiguous history.
    if source_superseded(c, ctx, &here, source_input_sequence, &command.source).await? {
        return Err(ResourceError::Conflict("ledger_question_source_superseded"));
    }
    let id = request::insert_adopted(c, ctx, &draft, &here, &run).await?;
    // Historical reconciliation uses the same revision-scoped source as new
    // questions. No transcript message or second question store is created.
    request_source::attach(
        c,
        ctx,
        &RequestAttachSource {
            request_id: id,
            expected_request_revision: 1,
            source: RequestSourceRef {
                kind: RequestSourceKind::Result,
                id: command.source.completion_event_id.0,
            },
            task_id: None,
        },
    )
    .await?;
    ctx.link(c, command.task_id).await?;
    receipt.applied = true;
    receipt.request = Some(rows::ref_of_request(
        &rows::load_request(c, &ctx.owner, id.0).await?,
    ));
    Ok(receipt)
}

async fn source_run(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    command: &RequestAdoptQuestion,
) -> Result<(String, i64)> {
    sqlx::query_as(
        "SELECT r.id,m.sequence FROM production_acceptances a
         JOIN production_runs r ON r.id=a.run_id AND r.owner_id=a.owner_id
           AND r.conversation_id=a.conversation_id
         JOIN messages m ON m.id=r.message_id AND m.owner_id=r.owner_id
           AND m.conversation_id=r.conversation_id
         JOIN ledger_task_runs l ON l.owner_id=r.owner_id AND l.run_id=r.id AND l.task_id=?4
         WHERE a.owner_id=?1 AND a.conversation_id=?2 AND a.completion_event_id=?3
           AND r.role='deep' AND r.deep_slot=0 AND r.state='succeeded'",
    )
    .bind(&ctx.owner)
    .bind(conversation)
    .bind(command.source.completion_event_id.to_string())
    .bind(command.task_id.to_string())
    .fetch_optional(c)
    .await
    .map_err(unavailable)?
    .ok_or(ResourceError::Conflict("ledger_question_source_unverified"))
}

async fn source_superseded(
    c: &mut Conn,
    ctx: &Ctx<'_>,
    conversation: &str,
    source_input_sequence: i64,
    source: &QuestionAnchor,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM messages m
         WHERE m.owner_id=?1 AND m.conversation_id=?2 AND m.sequence>?3
           AND NOT EXISTS(SELECT 1 FROM dormant_timer_inputs t
             JOIN events e ON e.id=t.event_id AND e.message_id=m.id
              AND e.owner_id=m.owner_id AND e.conversation_id=m.conversation_id AND e.sequence=m.sequence
             WHERE t.owner_id=m.owner_id AND t.message_id=m.id))
         OR EXISTS(SELECT 1 FROM production_acceptances a
          JOIN events e ON e.id=a.event_id AND e.owner_id=a.owner_id AND e.conversation_id=a.conversation_id
          WHERE a.owner_id=?1 AND a.conversation_id=?2 AND e.sequence>?4)",
    )
    .bind(&ctx.owner)
    .bind(conversation)
    .bind(source_input_sequence)
    .bind(source.acceptance_sequence)
    .fetch_one(c)
    .await
    .map_err(unavailable)
}
