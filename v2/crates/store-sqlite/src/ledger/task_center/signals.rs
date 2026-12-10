//! Owner-only advisory projection. All evidence is read within one SQLite snapshot.
use super::{page::Page, sql, unavailable, Conn, ResourceError, Result};
use crate::production_runtime::cut_release::{occurred_ms, release_stop, CUT_RELEASE_SLACK_MS};
use orkestr_v2_contracts::task_center::{
    NeglectSignal, SignalListPage, SignalListQuery, SignalPreview, SignalState,
};
use sha2::{Digest, Sha256};
use std::future::poll_fn;

#[path = "signals/project.rs"]
mod project;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const OCCURRENCE_GRACE_MS: i64 = 15 * MINUTE;
const OBJECTIVE_GRACE_MS: i64 = 30 * MINUTE;
const STARTING_MS: i64 = 30 * MINUTE;
const CODEX_RUNNING_MS: i64 = 2 * HOUR;
const CLAUDE_RUNNING_MS: i64 = 3 * HOUR;
const OBSERVATION_SPACING_MS: i64 = 2 * MINUTE;
const STALE_ARCHIVE_MS: i64 = 7 * 24 * HOUR;
const PREVIEW_LIMIT: usize = 4;
const EMPTY_CUTS: &str = "[]";

#[derive(sqlx::FromRow)]
struct Candidate {
    code: String,
    scope: String,
    scope_id: String,
    conversation_id: String,
    generation: String,
    source: Option<String>,
    source_id: Option<String>,
    source_ms: i64,
    extra_source: Option<String>,
    extra_id: Option<String>,
    extra_ms: Option<i64>,
    detail: Option<String>,
    fields: Option<String>,
    paused: bool,
    future_wait: bool,
    continuation: bool,
    release_cut: bool,
    runnable: bool,
    live_run: bool,
    timers_paused: bool,
    scheduled_timer: bool,
    pending_timer: bool,
}

// Read each source group in the same transaction. SQLite expands reused
// CTE references at prepare time even for materialized CTEs.
fn statements() -> [String; 6] {
    let release_stop = release_stop("sc");
    let facts = include_str!("signals/facts.sql")
        .replace("{release_stop}", &release_stop)
        .replace("{cut_ms}", &occurred_ms("cut"));
    let runtime = include_str!("signals/runtime.sql")
        .replace("{release_stop}", &release_stop)
        .replace("{input_ms}", &occurred_ms("input"))
        .replace("{failure_ms}", &occurred_ms("failure"));
    let work = include_str!("signals/work.sql");
    let controls = include_str!("signals/task_controls.sql");
    [
        (work, "owner_signals"),
        (work, "wait_signals"),
        (work, "objective_signals"),
        (include_str!("signals/progress.sql"), "progress_signals"),
        (&runtime, "failure_signals"),
        (include_str!("signals/unknown.sql"), "unknown_signals"),
    ].map(|(sources, table)| {
        format!(
            "{facts}{sources}
             SELECT a.*,s.fields,
               coalesce(s.paused,t.control='paused',0) AS paused,
               {controls},
               v.release_cut,v.runnable,v.live_run,v.timers_paused,v.scheduled_timer,v.pending_timer
             FROM {table} a JOIN thread_facts v ON v.conversation_id=a.conversation_id
             LEFT JOIN subjects s ON s.scope=a.scope AND s.scope_id=a.scope_id AND s.conversation_id=a.conversation_id
             LEFT JOIN ledger_tasks t ON a.scope='task' AND t.owner_id=?1 AND t.id=a.scope_id
               AND t.conversation_id=a.conversation_id
             ORDER BY a.conversation_id,a.scope,a.scope_id,a.code,a.generation"
        )
    })
}

#[derive(Default, serde::Serialize)]
struct ConversationScope {
    eligible: Vec<String>,
    visible: Vec<String>,
}

async fn conversation_scope(
    c: &mut Conn,
    owner: &str,
    conversation: Option<&str>,
) -> Result<ConversationScope> {
    let mut scope = ConversationScope::default();
    let has_enrollment: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM ledger_enrollments WHERE owner_id=?1
          AND (?2 IS NULL OR conversation_id=?2))",
    )
    .bind(owner)
    .bind(conversation)
    .fetch_one(&mut *c)
    .await
    .map_err(unavailable)?;
    if !has_enrollment {
        return Ok(scope);
    }
    let sql = sql::visible(
        "SELECT v.conversation_id,
           (n.conversation_id IS NOT NULL AND coalesce(p.opted_out,0)=0
              AND (?2 IS NULL OR v.conversation_id=?2))
         FROM visible v
         LEFT JOIN ledger_enrollments n ON n.owner_id=?1 AND n.conversation_id=v.conversation_id
         LEFT JOIN ledger_enrollment_policy p ON p.owner_id=?1 AND p.conversation_id=v.conversation_id
         LEFT JOIN restricted_threads r ON r.owner_id=?1 AND r.conversation_id=v.conversation_id
         WHERE coalesce(r.enabled,0)=0",
    );
    let mut rows = sqlx::query_as::<_, (String, bool)>(&sql)
        .bind(owner)
        .bind(conversation)
        .fetch(c);
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let (id, eligible) = row.map_err(unavailable)?;
        if eligible {
            scope.eligible.push(id.clone());
        }
        scope.visible.push(id);
    }
    Ok(scope)
}

fn query<'q>(
    statement: &'q str,
    owner: &'q str,
    now: i64,
    scope: &'q str,
    task: Option<&'q str>,
    cuts: &'q str,
) -> sqlx::query::QueryAs<'q, sqlx::Sqlite, Candidate, sqlx::sqlite::SqliteArguments<'q>> {
    let query = sqlx::query_as(statement)
        .bind(owner)
        .bind(now)
        .bind(scope)
        .bind(task)
        .bind(CUT_RELEASE_SLACK_MS)
        .bind(OCCURRENCE_GRACE_MS)
        .bind(OBJECTIVE_GRACE_MS)
        .bind(STARTING_MS)
        .bind(CODEX_RUNNING_MS)
        .bind(CLAUDE_RUNNING_MS)
        .bind(OBSERVATION_SPACING_MS)
        .bind(cuts);
    if statement.contains("?13") {
        query.bind(STALE_ARCHIVE_MS)
    } else {
        query
    }
}

async fn scan(
    c: &mut Conn,
    owner: &str,
    now: i64,
    conversation: Option<&str>,
    task: Option<&str>,
    cuts: &str,
    mut visit: impl FnMut(NeglectSignal) -> Result<()>,
) -> Result<()> {
    let scope = conversation_scope(c, owner, conversation).await?;
    if scope.eligible.is_empty() {
        return Ok(());
    }
    let scope = serde_json::to_string(&scope).map_err(unavailable)?;
    for statement in statements() {
        let mut rows = query(&statement, owner, now, &scope, task, cuts).fetch(&mut *c);
        // SQL orders identical generations together, including multiple
        // evidence routes for a single source.
        let mut previous = None;
        while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            if let Some(signal) = project::signal(row.map_err(unavailable)?, owner, now)? {
                if previous.as_ref() != Some(&signal.key) {
                    previous = Some(signal.key.clone());
                    visit(signal)?;
                }
            }
        }
    }
    Ok(())
}

pub(super) async fn preview(
    c: &mut Conn,
    owner: &str,
    now: i64,
    conversation: &str,
    task: Option<&str>,
    cuts: &str,
) -> Result<SignalPreview> {
    let mut preview = SignalPreview::default();
    scan(c, owner, now, Some(conversation), task, cuts, |signal| {
        if signal.state == SignalState::Raised {
            preview.raised_total += 1;
            if preview.rows.len() < PREVIEW_LIMIT {
                preview.rows.push(signal);
            }
        }
        Ok(())
    })
    .await?;
    Ok(preview)
}

pub(super) async fn hash_raised(
    c: &mut Conn,
    owner: &str,
    now: i64,
    cuts: &str,
    hash: &mut Sha256,
) -> Result<()> {
    scan(c, owner, now, None, None, cuts, |signal| {
        if signal.state == SignalState::Raised {
            hash.update(serde_json::to_vec(&signal).map_err(unavailable)?);
        }
        Ok(())
    })
    .await
}

pub(super) async fn list(
    c: &mut Conn,
    owner: &str,
    now: i64,
    filter: &SignalListQuery,
    cuts: &str,
) -> Result<SignalListPage> {
    let conversation = filter.conversation.as_ref();
    if let Some(id) = conversation {
        if id.0.is_nil() {
            return Err(ResourceError::Invalid);
        }
        super::visible_conversation(c, owner, id).await?;
    }
    let conversation = conversation.map(ToString::to_string);
    let mut page = Page::<String>::new(
        filter.limit,
        filter.cursor.as_deref(),
        owner,
        &format!("signals:v1:{conversation:?}"),
    )?;
    let prior = page.after.as_deref().map(parse_cursor).transpose()?;
    let offset = prior.map_or(0, |(offset, _)| offset);
    let expected = prior.map(|(_, revision)| revision.to_owned());
    let mut revision = Sha256::new();
    let mut total = 0;
    let mut rows = Vec::new();
    let mut full = false;
    scan(
        c,
        owner,
        now,
        conversation.as_deref(),
        None,
        cuts,
        |signal| {
            total += 1;
            revision.update(serde_json::to_vec(&signal).map_err(unavailable)?);
            if total > offset && !full {
                full = !page.fits(rows.len(), &signal)?;
                if !full {
                    rows.push(signal);
                }
            }
            Ok(())
        },
    )
    .await?;
    // Use 128 bits so the cursor fits the neighbouring 160-byte limit.
    let revision = format!("{:x}", revision.finalize());
    let revision = &revision[..32];
    if expected
        .as_deref()
        .is_some_and(|expected| expected != revision)
        || offset > total
    {
        return Err(super::page::STALE);
    }
    let next_cursor = full.then(|| page.next(format!("{}:{revision}", offset + rows.len() as u64)));
    Ok(SignalListPage {
        rows,
        total,
        next_cursor,
        truncated: full,
    })
}

fn parse_cursor(cursor: &str) -> Result<(u64, &str)> {
    let (offset, revision) = cursor.split_once(':').ok_or(super::page::STALE)?;
    let offset = offset.parse().map_err(|_| super::page::STALE)?;
    if offset == 0 || revision.len() != 32 || !revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(super::page::STALE);
    }
    Ok((offset, revision))
}

pub(super) fn cut_json(cuts: &[String]) -> Result<String> {
    if cuts.is_empty() {
        return Ok(EMPTY_CUTS.to_owned());
    }
    serde_json::to_string(cuts).map_err(unavailable)
}

#[cfg(test)]
#[path = "signals/tests.rs"]
mod tests;
