use super::*;
use crate::ledger::task_wait_label::current_wait;
use sqlx::Row;

mod handoff_hash;
mod scope;

const DETAIL_LIMIT: i64 = 50;
const THREAD_LIMIT: i64 = 4;

#[derive(Clone, Copy)]
pub(in crate::ledger) enum ReadScope {
    Owner,
    Agent,
}

pub(super) async fn detail(
    c: &mut Conn,
    owner: &str,
    subject: WorkSubject,
    now: i64,
) -> Result<WorkDependencies> {
    let scope = scope::for_subject(c, owner, subject).await?;
    let fields = load_fields(c, owner, subject).await?;
    let mut result = project(c, owner, now, &scope, DETAIL_LIMIT, ReadScope::Owner).await?;
    result.traversal_truncated = scope.truncated;
    result.cycle_detected = scope.cycle;
    if result.blockers == BlockerKnowledge::Unknown
        && !scope.truncated
        && matches!(fields.wait, RecordedWait::NoBlocker)
    {
        result.blockers = BlockerKnowledge::NoBlocker;
    }
    Ok(result)
}

pub(in crate::ledger) async fn thread(
    c: &mut Conn,
    owner: &str,
    conversation: &str,
    now: i64,
    read_scope: ReadScope,
) -> Result<WorkDependencies> {
    project(
        c,
        owner,
        now,
        &scope::for_thread(conversation),
        THREAD_LIMIT,
        read_scope,
    )
    .await
}

async fn project(
    c: &mut Conn,
    owner: &str,
    now: i64,
    scope: &scope::Scope,
    limit: i64,
    read_scope: ReadScope,
) -> Result<WorkDependencies> {
    let sources = SOURCES.replace("/* CURRENT_WAIT */", current_wait!());
    let with = format!("WITH {} {sources}", scope.ctes);
    let counts = format!("{with} SELECT count(*), coalesce(max(blocking),0) FROM candidates");
    let (total, blocking): (i64, bool) = sqlx::query_as(&counts)
        .bind(owner)
        .bind(&scope.key)
        .bind(now)
        .fetch_one(&mut *c)
        .await
        .map_err(unavailable)?;
    let selection = format!(
        "{with} SELECT * FROM candidates
        ORDER BY blocking DESC, rank, subject_kind, subject_id, id, sort_key LIMIT ?4"
    );
    let rows = sqlx::query(&selection)
        .bind(owner)
        .bind(&scope.key)
        .bind(now)
        .bind(limit)
        .fetch_all(&mut *c)
        .await
        .map_err(unavailable)?;
    let mut projected = Vec::with_capacity(rows.len());
    for row in rows {
        if let Some(dependency) = decode(c, owner, &row, read_scope).await? {
            projected.push(dependency);
        }
    }
    Ok(WorkDependencies {
        blockers: if blocking {
            BlockerKnowledge::Waiting
        } else {
            BlockerKnowledge::Unknown
        },
        rows: projected,
        total: total as u64,
        rows_truncated: total > limit,
        ..WorkDependencies::default()
    })
}

// Common owner-scoped sources. Thread summaries display live edges and
// inferred edges for review. Detail also includes historical dispositions.
const SOURCES: &str = r#",
m2_edges AS (
 SELECT w.*, (/* CURRENT_WAIT */) AS current
 FROM ledger_dependencies w JOIN subjects s ON s.kind='task' AND s.id=w.task_id
 WHERE w.owner_id=?1
),
m2 AS (
 SELECT 'task' AS subject_kind,d.task_id AS subject_id,d.id,d.description AS condition,
   CASE WHEN d.state='waiting' AND NOT d.current THEN 'superseded' ELSE d.state END AS state,
   d.satisfied_reason AS reason, (d.state='waiting' AND d.current) AS blocking,
   'm2' AS source,0 AS rank,0 AS sort_key,up.conversation_id AS actor_id,
   NULL AS aux,NULL AS marker,NULL AS other
 FROM m2_edges d
 LEFT JOIN ledger_tasks up ON up.owner_id=d.owner_id AND up.id=d.upstream_task_id
 WHERE d.owner_id=?1 AND (d.upstream_task_id IS NULL OR up.id IS NOT NULL)
   AND ((SELECT detail FROM mode) OR (d.state='waiting' AND d.current))
),
requests AS (
 SELECT s.kind,s.id,r.id,r.question,
   CASE WHEN r.state IN ('open','response_received') AND r.expires_ms<=?3 THEN 'expired' ELSE r.state END,
   r.after_answer,
   (r.blocking=1 AND r.state IN ('open','response_received')
      AND (r.expires_ms IS NULL OR r.expires_ms>?3)),
   'request',1,0,NULL,r.answer_response_id,r.blocking,NULL
 FROM subjects s JOIN ledger_requests r ON s.kind='task' AND r.task_id=s.id AND r.owner_id=?1
 WHERE (SELECT detail FROM mode)
    OR (r.state IN ('open','response_received')
       AND (r.expires_ms IS NULL OR r.expires_ms>?3))
 UNION ALL
 SELECT 'goal',p.goal_id,r.id,r.question,
   CASE WHEN r.state IN ('open','response_received') AND r.expires_ms<=?3 THEN 'expired' ELSE r.state END,
   r.after_answer,
   r.state IN ('open','response_received')
      AND (r.expires_ms IS NULL OR r.expires_ms>?3),
   'request',1,0,NULL,r.answer_response_id,r.blocking,NULL
 FROM subjects s JOIN ledger_goal_proposals p ON s.kind='goal' AND p.goal_id=s.id
 JOIN ledger_requests r ON r.owner_id=?1 AND r.id=p.request_id
 WHERE (SELECT detail FROM mode)
    OR (r.state IN ('open','response_received')
       AND (r.expires_ms IS NULL OR r.expires_ms>?3))
 UNION ALL
 SELECT 'thread',r.conversation_id,r.id,r.question,r.state,r.after_answer,r.blocking,
    'request',1,0,NULL,r.answer_response_id,r.blocking,NULL
 FROM ledger_requests r
 WHERE NOT (SELECT detail FROM mode) AND r.owner_id=?1 AND r.conversation_id=?2
   AND r.task_id IS NULL AND r.state IN ('open','response_received')
   AND (r.expires_ms IS NULL OR r.expires_ms>?3)
   AND NOT EXISTS(SELECT 1 FROM ledger_goal_proposals p WHERE p.request_id=r.id)
),
field_subjects AS (
 SELECT 'task' AS kind,s.id,f.fields FROM subjects s JOIN ledger_work_fields f
   ON f.owner_id=?1 AND f.task_id=s.id WHERE s.kind='task'
 UNION ALL
 SELECT 'goal',s.id,f.fields FROM subjects s JOIN ledger_work_fields f
   ON f.owner_id=?1 AND f.goal_id=s.id WHERE s.kind='goal'
),
conditions AS (
 SELECT f.kind,f.id,f.id,json_extract(CASE WHEN j.type='object' THEN j.value END,'$.condition'),
    'waiting',json_extract(CASE WHEN j.type='object' THEN j.value END,'$.reason'),1,'recorded',2,j.key,NULL,
    j.value,NULL,NULL
 FROM field_subjects f JOIN json_each(CASE WHEN json_valid(f.fields) THEN f.fields END,'$.wait.conditions') j
 WHERE j.type='object' AND json_type(CASE WHEN j.type='object' THEN j.value END,'$.condition')='text'
 UNION ALL
 SELECT 'goal',s.id,s.id,CASE WHEN j.type='object' THEN json_extract(j.value,'$.text') ELSE j.value END,
    'reported','Reported in goal state',0,'recorded',3,j.key,NULL,NULL,NULL,NULL
 FROM subjects s JOIN ledger_goals g ON s.kind='goal' AND g.id=s.id AND g.owner_id=?1
 JOIN json_each(g.state,'$.blockers') j
 UNION ALL
 SELECT f.kind,f.id,f.id,CASE WHEN j.type='object' THEN json_extract(j.value,'$.text') ELSE j.value END,
    'reported','Reported in task state',0,'recorded',3,j.key,NULL,NULL,NULL,NULL
 FROM field_subjects f JOIN json_each(CASE WHEN json_valid(f.fields) THEN f.fields END,'$.blockers') j
 WHERE j.type IN ('object','text')
),
ask_evidence AS (
 SELECT e.* FROM subjects s JOIN ledger_evidence_refs e
   ON e.owner_id=?1 AND e.task_id=s.id WHERE s.kind='task' AND e.kind IN ('thread_ask','message')
 UNION ALL
 SELECT e.* FROM subjects s JOIN ledger_evidence_refs e
   ON e.owner_id=?1 AND e.goal_id=s.id WHERE s.kind='goal' AND e.kind IN ('thread_ask','message')
),
exact_ask_links AS (
 SELECT e.task_id,e.goal_id,a.id,e.sequence FROM ask_evidence e JOIN thread_asks a
  ON a.owner_id=e.owner_id AND a.source_conversation_id=e.conversation_id
    AND a.id=e.source_id WHERE e.kind='thread_ask'
 UNION ALL
 SELECT e.task_id,e.goal_id,a.id,e.sequence FROM ask_evidence e JOIN thread_asks a
  ON a.owner_id=e.owner_id AND a.source_conversation_id=e.conversation_id
    AND a.reply_message_id=e.source_id WHERE e.kind='message'
),
ask_links AS (
 SELECT task_id,goal_id,id,max(sequence) AS evidence_seq
 FROM exact_ask_links GROUP BY task_id,goal_id,id
),
asks AS (
 SELECT CASE WHEN l.task_id IS NULL THEN 'goal' ELSE 'task' END,coalesce(l.task_id,l.goal_id),
   a.id,'Reply from the requested thread',coalesce(a.outcome,'waiting'),
   coalesce(a.outcome_detail,'Review the exact thread-ask receipt'),0,'thread_ask',4,0,
   a.target_conversation_id,e.id,a.return_path,json_array(a.reply_message_id,a.collected_run_id)
 FROM ask_links l JOIN thread_asks a ON a.owner_id=?1 AND a.id=l.id
 JOIN ledger_evidence_refs e ON e.owner_id=a.owner_id AND e.sequence=l.evidence_seq
 WHERE NOT EXISTS(SELECT 1 FROM thread_ask_handoffs h WHERE h.ask_id=a.id AND h.owner_id=a.owner_id)
),
handoffs AS (
 SELECT 'task',h.source_task_id,a.id,h.desired_result,
   coalesce(h.decision,'proposed'),h.reason,0,'thread_handoff',4,0,
   CASE WHEN h.decision='accepted' THEN a.target_conversation_id ELSE a.source_conversation_id END,
   NULL,h.revision,NULL
 FROM subjects s JOIN thread_ask_handoffs h ON s.kind='task' AND h.source_task_id=s.id AND h.owner_id=?1
 JOIN thread_asks a ON a.id=h.ask_id AND a.owner_id=h.owner_id
),
holds AS (
 SELECT 'task',c.task_id,c.id,'Continuation held',c.state,c.hold,1,'continuation',3,0,
   NULL,c.message_id,0,NULL
 FROM subjects s JOIN ledger_continuations c ON s.kind='task' AND c.task_id=s.id
 WHERE c.owner_id=?1 AND c.state='held' AND c.hold IS NOT NULL
 UNION ALL
 SELECT 'task',d.task_id,d.id,'System continuation deferred',d.state,d.deferral,1,
   'continuation',3,0,NULL,d.message_id,1,NULL
 FROM subjects s JOIN ledger_system_continuations d ON s.kind='task' AND d.task_id=s.id
 WHERE d.owner_id=?1 AND d.state='scheduled' AND d.deferral IS NOT NULL
),
candidates AS (
 SELECT * FROM m2 UNION ALL SELECT * FROM requests UNION ALL SELECT * FROM holds
 UNION ALL SELECT * FROM conditions UNION ALL SELECT * FROM asks UNION ALL SELECT * FROM handoffs
)"#;

async fn decode(
    c: &mut Conn,
    owner: &str,
    row: &sqlx::sqlite::SqliteRow,
    read_scope: ReadScope,
) -> Result<Option<WorkDependency>> {
    let get = |col| row.try_get::<String, _>(col).map_err(unavailable);
    let optional = |col| row.try_get::<Option<String>, _>(col).map_err(unavailable);
    let uuid = |value: &str| Uuid::parse_str(value).map_err(unavailable);
    let Ok(subject_id) = Uuid::parse_str(&get("subject_id")?) else {
        return Ok(None);
    };
    let subject = match get("subject_kind")?.as_str() {
        "task" => DependencySubject::Task {
            id: LedgerTaskId(subject_id),
        },
        "goal" => DependencySubject::Goal {
            id: LedgerGoalId(subject_id),
        },
        "thread" => DependencySubject::Thread {
            id: ConversationId(subject_id),
        },
        _ => return Err(ResourceError::Unavailable),
    };
    let mut actor = optional("actor_id")?
        .as_deref()
        .map(uuid)
        .transpose()?
        .map_or(ResponsibleParty::Unknown, |id| ResponsibleParty::Thread {
            conversation_id: ConversationId(id),
        });
    let mut evidence = Vec::new();
    let mut state = get("state")?;
    let mut reason = optional("reason")?;
    let source = match get("source")?.as_str() {
        "m2" => {
            let dependency =
                sqlx::query("SELECT * FROM ledger_dependencies WHERE owner_id=? AND id=?")
                    .bind(owner)
                    .bind(get("id")?)
                    .fetch_one(&mut *c)
                    .await
                    .map_err(unavailable)?;
            let mut dependency = rows::dependency(&dependency)?;
            if get("state")? == "superseded" {
                dependency.state = DependencyState::Superseded;
            }
            WorkDependencySource::M2 {
                dependency: Box::new(dependency),
            }
        }
        "request" => {
            actor = ResponsibleParty::Owner;
            WorkDependencySource::Request {
                id: LedgerRequestId(uuid(&get("id")?)?),
                blocking: row.try_get("marker").map_err(unavailable)?,
                response_id: optional("aux")?
                    .as_deref()
                    .map(uuid)
                    .transpose()?
                    .map(LedgerResponseId),
            }
        }
        "continuation" => WorkDependencySource::Continuation {
            id: LedgerContinuationId(uuid(&get("id")?)?),
            system: row.try_get("marker").map_err(unavailable)?,
        },
        "recorded" => {
            if let Some(raw) = optional("aux")? {
                let Ok(condition) = serde_json::from_str::<RecordedCondition>(&raw) else {
                    return Ok(None);
                };
                actor = condition.actor;
                for id in condition.evidence_ids {
                    evidence.extend(dependency_evidence(c, owner, &subject, id).await?);
                }
            }
            WorkDependencySource::Recorded
        }
        "thread_ask" => {
            evidence.extend(dependency_evidence(c, owner, &subject, uuid(&get("aux")?)?).await?);
            let (reply_message_id, collected_run_id) =
                serde_json::from_str(&get("other")?).map_err(unavailable)?;
            WorkDependencySource::ThreadAsk {
                id: uuid(&get("id")?)?,
                returned: optional("marker")?,
                reply_message_id,
                collected_run_id,
            }
        }
        "thread_handoff" => {
            use orkestr_v2_contracts::ThreadHandoffState;
            let id = uuid(&get("id")?)?;
            let Some(handoff) = Store::thread_handoff_projection(
                c,
                owner,
                id,
                matches!(read_scope, ReadScope::Agent),
            )
            .await?
            else {
                return Ok(None);
            };
            actor = ResponsibleParty::Thread {
                conversation_id: handoff.responsible_conversation_id,
            };
            state = match handoff.state {
                ThreadHandoffState::Proposed => "proposed",
                ThreadHandoffState::Declined => "declined",
                ThreadHandoffState::Unavailable => "unavailable",
                ThreadHandoffState::Accepted => match handoff.receiver_task_lifecycle {
                    Some(TaskLifecycle::Completed) => "fulfilled",
                    Some(TaskLifecycle::Cancelled) => "cancelled",
                    _ => "accepted",
                },
            }
            .into();
            reason = handoff.reason;
            for evidence_id in handoff.evidence_ids {
                evidence.extend(dependency_evidence(c, owner, &subject, evidence_id).await?);
            }
            WorkDependencySource::ThreadHandoff {
                id,
                revision: handoff.revision,
                receiver_task_id: handoff.receiver_task_id,
                decision_run_id: handoff.decision_run_id,
            }
        }
        _ => return Err(ResourceError::Unavailable),
    };
    Ok(Some(WorkDependency {
        subject,
        condition: get("condition")?,
        reason,
        state,
        actor,
        inferred: matches!(source, WorkDependencySource::ThreadAsk { .. }),
        evidence,
        source,
    }))
}

async fn dependency_evidence(
    c: &mut Conn,
    owner: &str,
    subject: &DependencySubject,
    id: Uuid,
) -> Result<Option<EvidenceRef>> {
    let subject = match *subject {
        DependencySubject::Task { id } => WorkSubject::Task { id },
        DependencySubject::Goal { id } => WorkSubject::Goal { id },
        DependencySubject::Thread { .. } => return Err(ResourceError::Unavailable),
    };
    reads::summary_evidence(c, owner, subject, id).await
}

pub(in crate::ledger) async fn hash_ask_receipts(
    c: &mut Conn,
    owner: &str,
    hash: &mut sha2::Sha256,
) -> Result<()> {
    use sha2::Digest;

    let mut after = String::new();
    loop {
        let rows: Vec<(String, String, String, String)> = sqlx::query_as(
            "SELECT a.id,coalesce(a.outcome,''),coalesce(a.outcome_detail,''),coalesce(a.return_path,'')
             FROM thread_asks a WHERE a.owner_id=?1 AND a.id>?2 AND EXISTS(
              SELECT 1 FROM ledger_evidence_refs e
              WHERE e.owner_id=a.owner_id AND e.conversation_id=a.source_conversation_id
                AND ((e.kind='thread_ask' AND e.source_id=a.id)
                  OR (e.kind='message' AND e.source_id=a.reply_message_id)))
             ORDER BY a.id LIMIT 512",
        ).bind(owner).bind(&after).fetch_all(&mut *c).await.map_err(unavailable)?;
        let done = rows.len() < 512;
        for (id, outcome, reason, return_path) in rows {
            for value in [&id, &outcome, &reason, &return_path] {
                hash.update(value.as_bytes());
                hash.update([0]);
            }
            after = id;
        }
        if done {
            break;
        }
    }
    handoff_hash::update(c, owner, hash).await
}
