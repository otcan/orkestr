use super::*;
use orkestr_v2_contracts::ledger::VERIFIED_OUTCOME_WINDOW_MS;

pub(in crate::ledger) struct ThreadWork {
    pub dependencies: WorkDependencies,
    pub next_check: AdvisoryCheck,
    pub last_verified_progress: Option<ProgressMark>,
    pub outcome_before_checkpoint: Option<ProgressMark>,
}

pub(in crate::ledger) async fn summary(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
) -> Result<ThreadWork> {
    let mut dependencies =
        dependencies::thread(c, owner, conversation, now, dependencies::ReadScope::Owner).await?;
    let (subjects, no_blocker, no_check): (i64, i64, i64) = sqlx::query_as(&format!(
        "{FIELDS} SELECT count(*),
        coalesce(sum(wait='no_blocker'),0), coalesce(sum(json_extract(next_check,'$.kind')='no_check_needed'),0)
        FROM active"
    )).bind(owner).bind(conversation).fetch_one(&mut *c).await.map_err(unavailable)?;
    if dependencies.blockers == BlockerKnowledge::Unknown && subjects > 0 && subjects == no_blocker
    {
        dependencies.blockers = BlockerKnowledge::NoBlocker;
    }
    let raw: Option<String> = sqlx::query_scalar(&format!(
        "{FIELDS} SELECT next_check FROM active WHERE json_extract(next_check,'$.kind')='date'
         ORDER BY json_extract(next_check,'$.date'),json_extract(next_check,'$.timezone'),id LIMIT 1"
    )).bind(owner).bind(conversation).fetch_optional(&mut *c).await.map_err(unavailable)?;
    let next_check = match raw {
        Some(value) => serde_json::from_str(&value).unwrap_or_default(),
        None if subjects > 0 && subjects == no_check => AdvisoryCheck::NoCheckNeeded,
        None => AdvisoryCheck::Unknown,
    };
    let last_verified_progress = reads::progress_in_thread(c, owner, conversation, None).await?;
    let since = now.saturating_sub(VERIFIED_OUTCOME_WINDOW_MS - 1);
    let outcome_before_checkpoint = if last_verified_progress.as_ref().is_some_and(|mark| {
        mark.progress_kind == ProgressKind::Checkpoint && mark.occurred_ms >= since
    }) {
        reads::progress_in_thread(c, owner, conversation, Some(since)).await?
    } else {
        None
    };
    Ok(ThreadWork {
        dependencies,
        next_check,
        last_verified_progress,
        outcome_before_checkpoint,
    })
}

const FIELDS: &str = "
 WITH active(id,next_check,wait) AS (
   SELECT t.id,CASE WHEN json_valid(f.fields) THEN f.fields -> '$.next_check' END,json_extract(CASE WHEN json_valid(f.fields) THEN f.fields END,'$.wait.kind')
   FROM ledger_tasks t LEFT JOIN ledger_work_fields f ON f.owner_id=t.owner_id AND f.task_id=t.id
   WHERE t.owner_id=?1 AND t.conversation_id=?2 AND t.lifecycle IN ('active','planned')
   UNION ALL
   SELECT g.id,CASE WHEN json_valid(f.fields) THEN f.fields -> '$.next_check' END,json_extract(CASE WHEN json_valid(f.fields) THEN f.fields END,'$.wait.kind')
   FROM ledger_goals g LEFT JOIN ledger_work_fields f ON f.owner_id=g.owner_id AND f.goal_id=g.id
   WHERE g.owner_id=?1 AND g.conversation_id=?2 AND json_extract(g.state,'$.status') NOT IN ('done','failed')
 )";
