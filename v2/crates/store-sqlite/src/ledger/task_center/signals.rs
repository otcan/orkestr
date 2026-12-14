//! Owner-only advisory projection. All evidence is read within one SQLite snapshot.
use super::{page::Page, sql, unavailable, Conn, ResourceError, Result};
use crate::production_runtime::cut_release::{occurred_ms, release_stop, CUT_RELEASE_SLACK_MS};
use orkestr_v2_contracts::task_center::{
    NeglectSignal, SignalListPage, SignalListQuery, SignalPreview, SignalScope, SignalState,
};
use sha2::{Digest, Sha256};
use sqlx::FromRow;
use std::{
    collections::{BTreeSet, HashMap},
    future::poll_fn,
    sync::OnceLock,
};
use uuid::Uuid;

#[path = "signals/cache.rs"]
pub(super) mod cache;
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
// Conversation-level Worker failures are advisory for up to one day.
const WORKER_FAILURE_HORIZON_MS: i64 = 24 * HOUR;
const STALE_ARCHIVE_MS: i64 = 7 * 24 * HOUR;
const PREVIEW_LIMIT: usize = 4;
const EMPTY_CUTS: &str = "[]";
const CANDIDATE_ORDER: &str = "ORDER BY a.conversation_id,a.scope,a.scope_id,a.code,a.generation,
    a.source,a.source_id,a.source_ms,a.extra_source,a.extra_id,a.extra_ms,a.detail";
type CandidateQuery<'q> = sqlx::query::Query<'q, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'q>>;

#[derive(sqlx::FromRow)]
struct Candidate {
    code: String,
    scope: String,
    scope_id: String,
    conversation_id: String,
    generation: String,
    source: Option<String>,
    source_id: Option<String>,
    source_ms: Option<i64>,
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
fn statements() -> &'static [String; 6] {
    static STATEMENTS: OnceLock<[String; 6]> = OnceLock::new();
    STATEMENTS.get_or_init(build_statements)
}

fn build_statements() -> [String; 6] {
    let release_stop = release_stop("sc");
    let facts = include_str!("signals/facts.sql")
        .replace("{release_stop}", &release_stop)
        .replace("{cut_ms}", &occurred_ms("cut"));
    let runtime = include_str!("signals/runtime.sql")
        .replace("{release_stop}", &release_stop)
        .replace("{input_ms}", &occurred_ms("input"))
        .replace("{failure_ms}", &occurred_ms("failure"))
        .replace("{recovery_ms}", &occurred_ms("accepted"));
    let work = include_str!("signals/work.sql").replace("{accepted_ms}", &occurred_ms("e"));
    let controls = include_str!("signals/task_controls.sql");
    [
        (work.as_str(), "owner_signals"),
        (work.as_str(), "wait_signals"),
        (work.as_str(), "objective_signals"),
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
             {CANDIDATE_ORDER}"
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
    conversations: Option<&BTreeSet<&str>>,
) -> Result<ConversationScope> {
    let mut scope = ConversationScope::default();
    let has_enrollment: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM ledger_enrollments WHERE owner_id=?1)")
            .bind(owner)
            .fetch_one(&mut *c)
            .await
            .map_err(unavailable)?;
    if !has_enrollment {
        return Ok(scope);
    }
    let sql = sql::visible(
        "SELECT v.conversation_id,
           (n.conversation_id IS NOT NULL AND coalesce(p.opted_out,0)=0)
         FROM visible v
         LEFT JOIN ledger_enrollments n ON n.owner_id=?1 AND n.conversation_id=v.conversation_id
         LEFT JOIN ledger_enrollment_policy p ON p.owner_id=?1 AND p.conversation_id=v.conversation_id
         LEFT JOIN restricted_threads r ON r.owner_id=?1 AND r.conversation_id=v.conversation_id
         WHERE coalesce(r.enabled,0)=0",
    );
    let mut rows = sqlx::query_as::<_, (String, bool)>(&sql)
        .bind(owner)
        .fetch(c);
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let (id, eligible) = match row {
            Ok(row) => row,
            Err(error) if row_decode_error(&error) => continue,
            Err(error) => return Err(unavailable(error)),
        };
        if eligible && conversations.is_none_or(|ids| ids.contains(id.as_str())) {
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
    task_ids: Option<&'q str>,
    cuts: &'q str,
) -> CandidateQuery<'q> {
    let query = sqlx::query(statement)
        .bind(owner)
        .bind(now)
        .bind(scope)
        .bind(task_ids)
        .bind(CUT_RELEASE_SLACK_MS)
        .bind(OCCURRENCE_GRACE_MS)
        .bind(OBJECTIVE_GRACE_MS)
        .bind(STARTING_MS)
        .bind(CODEX_RUNNING_MS)
        .bind(CLAUDE_RUNNING_MS)
        .bind(OBSERVATION_SPACING_MS)
        .bind(cuts);
    if statement.contains("?14") {
        query.bind(STALE_ARCHIVE_MS).bind(WORKER_FAILURE_HORIZON_MS)
    } else if statement.contains("?13") {
        query.bind(STALE_ARCHIVE_MS)
    } else {
        query
    }
}

async fn scan(
    c: &mut Conn,
    owner: &str,
    now: i64,
    scope: ConversationScope,
    task_ids: Option<&str>,
    cuts: &str,
    mut visit: impl FnMut(NeglectSignal) -> Result<()>,
) -> Result<()> {
    if scope.eligible.is_empty() {
        return Ok(());
    }
    let scope = serde_json::to_string(&scope).map_err(unavailable)?;
    for statement in statements() {
        let query = query(statement, owner, now, &scope, task_ids, cuts);
        read_candidates(c, query, owner, now, &mut visit).await?;
    }
    Ok(())
}

async fn read_candidates(
    c: &mut Conn,
    query: CandidateQuery<'_>,
    owner: &str,
    now: i64,
    mut visit: impl FnMut(NeglectSignal) -> Result<()>,
) -> Result<()> {
    let mut rows = query.fetch(c);
    // SQL orders identical generations together, including multiple
    // evidence routes for a single source.
    let mut previous = None;
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let row = row.map_err(unavailable)?;
        let candidate = match Candidate::from_row(&row) {
            Ok(candidate) => candidate,
            Err(error) if row_decode_error(&error) => continue,
            Err(error) => return Err(unavailable(error)),
        };
        if let Some(signal) = project::signal(candidate, owner, now) {
            if previous.as_ref() != Some(&signal.key) {
                previous = Some(signal.key.clone());
                visit(signal)?;
            }
        }
    }
    Ok(())
}

fn row_decode_error(error: &sqlx::Error) -> bool {
    matches!(
        error,
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Decode(_)
    )
}

pub(super) async fn previews(
    c: &mut Conn,
    owner: &str,
    now: i64,
    conversations: BTreeSet<&str>,
    task_ids: Option<Vec<&str>>,
    cuts: &str,
) -> Result<HashMap<Uuid, SignalPreview>> {
    let mut previews = HashMap::<_, SignalPreview>::new();
    if conversations.is_empty() {
        return Ok(previews);
    }
    let scope = conversation_scope(c, owner, Some(&conversations)).await?;
    let task_json = task_ids
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(unavailable)?;
    scan(c, owner, now, scope, task_json.as_deref(), cuts, |signal| {
        if signal.state == SignalState::Raised {
            let id = match (&signal.scope, &task_ids) {
                (SignalScope::Task { id }, Some(_)) => id.0,
                (_, None) => signal.conversation_id.0,
                _ => return Ok(()),
            };
            let preview = previews.entry(id).or_default();
            preview.raised_total += 1;
            if preview.rows.len() < PREVIEW_LIMIT {
                preview.rows.push(signal);
            }
        }
        Ok(())
    })
    .await?;
    Ok(previews)
}

async fn raised_digest(c: &mut Conn, owner: &str, now: i64, cuts: &str) -> Result<[u8; 32]> {
    let scope = conversation_scope(c, owner, None).await?;
    let mut hash = Sha256::new();
    scan(c, owner, now, scope, None, cuts, |signal| {
        if signal.state == SignalState::Raised {
            hash.update(serde_json::to_vec(&signal).map_err(unavailable)?);
        }
        Ok(())
    })
    .await?;
    Ok(hash.finalize().into())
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
    }
    let conversation = conversation.map(ToString::to_string);
    let selected = conversation.as_deref().map(|id| BTreeSet::from([id]));
    let scope = conversation_scope(c, owner, selected.as_ref()).await?;
    if selected.is_some() && scope.eligible.is_empty() {
        return Err(ResourceError::NotFound);
    }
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
    scan(c, owner, now, scope, None, cuts, |signal| {
        total += 1;
        revision.update(serde_json::to_vec(&signal).map_err(unavailable)?);
        if total > offset && !full {
            full = !page.fits(rows.len(), &signal)?;
            if !full {
                rows.push(signal);
            }
        }
        Ok(())
    })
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
