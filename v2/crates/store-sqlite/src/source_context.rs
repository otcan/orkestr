//! Trusted source identity for a new decision. No adapter-side Core SQL.
use super::*;

pub(crate) mod owner_retry;

impl Store {
    pub async fn source_context(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        query: &SourceContextQuery,
    ) -> Result<SourceContextProof> {
        if query.source_run_id.0.is_nil() || query.source_message_id.0.is_nil() {
            return Err(StoreError::Invalid);
        }
        let mut tx = self.pool.begin().await.map_err(db)?;
        let valid:i64=sqlx::query_scalar("SELECT count(*) FROM auth_sessions WHERE token_hash=? AND owner_id=? AND expires_at>unixepoch()")
            .bind(digest(credential)).bind(owner.to_string()).fetch_one(&mut *tx).await.map_err(db)?;
        if valid != 1 {
            return Err(StoreError::NotFound);
        }
        let row=sqlx::query("SELECT r.native_session_id,r.provider_kind,r.binding_generation,COALESCE(s.provider_generation,0) AS provider_generation FROM production_runs r JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id AND b.role='deep' LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.message_id=? AND r.role='deep'")
            .bind(query.source_run_id.to_string()).bind(owner.to_string()).bind(conversation.to_string())
            .bind(query.source_message_id.to_string()).fetch_optional(&mut *tx).await.map_err(db)?.ok_or(StoreError::NotFound)?;
        let eligible =
            source_binding_is_current(&mut tx, owner, conversation, &query.source_run_id).await?;
        let successor = if eligible {
            None
        } else {
            current_successor(&mut tx, owner, conversation, &query.source_run_id).await?
        };
        let proof = SourceContextProof {
            schema_version: 1,
            owner_id: owner.clone(),
            conversation_id: conversation.clone(),
            source_run_id: query.source_run_id.clone(),
            source_message_id: query.source_message_id.clone(),
            source_native_session_id: row.get("native_session_id"),
            source_provider: crate::source_receipts::provider(row.get("provider_kind"))?,
            provider_generation: row.get("provider_generation"),
            binding_generation: row.get("binding_generation"),
            eligible_for_continuation: eligible,
            successor,
        };
        tx.commit().await.map_err(db)?;
        Ok(proof)
    }
}

/// The latest Deep run started after `source` that continues the source's own
/// session: the same binding (`session_id`), native session and provider, on
/// the canonical writer (`deep_slot=0`, never a read-only parallel slot). It is
/// named only when it is itself eligible for continuation under the rule below
/// (binding, native session, provider and provider generation still current),
/// and never for a source the owner himself stopped (`stop_origin` below; a
/// release, operator or internal Stop keeps the successor). A result of the
/// superseded
/// source is handed to this run as an input; Core's fence then applies to it
/// exactly as to any other continuation. A reset, replaced or handed-off
/// session, or a later run that is not current, names none.
async fn current_successor(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    source: &RunId,
) -> Result<Option<orkestr_v2_contracts::SourceSuccessor>> {
    let latest: Option<(String, String)> = sqlx::query_as("SELECT l.id,l.message_id FROM production_runs l JOIN production_runs r ON r.owner_id=l.owner_id AND r.conversation_id=l.conversation_id AND r.session_id=l.session_id AND r.native_session_id=l.native_session_id AND r.provider_kind=l.provider_kind WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.role='deep' AND r.deep_slot=0 AND l.role='deep' AND l.deep_slot=0 AND l.id!=r.id AND l.scope_sequence>r.scope_sequence ORDER BY l.scope_sequence DESC LIMIT 1")
        .bind(source.to_string()).bind(owner.to_string()).bind(conversation.to_string())
        .fetch_optional(&mut *tx).await.map_err(db)?;
    let Some((run, message)) = latest else {
        return Ok(None);
    };
    // A source the owner himself stopped has no successor (stop_origin below).
    let stopped: Option<(Option<i64>, String)> = sqlx::query_as(
        "SELECT request_revision,request_key FROM production_cancellations WHERE run_id=?",
    )
    .bind(source.to_string())
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    if stopped.is_some_and(|(revision, key)| stop_origin(revision.is_some(), &key) == "owner") {
        return Ok(None);
    }
    let run = RunId(uuid::Uuid::parse_str(&run).map_err(|_| StoreError::Invalid)?);
    let message = orkestr_v2_contracts::MessageId(
        uuid::Uuid::parse_str(&message).map_err(|_| StoreError::Invalid)?,
    );
    if !source_binding_is_current(tx, owner, conversation, &run).await? {
        return Ok(None);
    }
    Ok(Some(orkestr_v2_contracts::SourceSuccessor {
        run_id: run,
        message_id: message,
    }))
}

/// SQL twin of the `stop_origin` results below that are not the owner (`internal`,
/// `release`, `operator`) for a `production_cancellations` row aliased `sc`.
/// Durable timers (ORK-878) count every other Stop as the owner's, `other`
/// included: an owner Stop from a client without a canonical UUID key must
/// still hold them. `request_revision` is set only by the guarded public Stop
/// route, so `internal` cannot be forged; a public key can read like a runtime
/// key and still counts as the owner's.
pub(crate) const NOT_OWNER_STOP_SQL: &str = "(sc.request_revision IS NULL OR sc.request_key GLOB 'release-*' OR sc.request_key GLOB 'forced-release*' OR sc.request_key GLOB 'lead-*' OR sc.request_key GLOB 'lead:*')";

/// Who asked for a run's Stop, from its cancellation record. Only `owner`
/// ends a superseded run's successors. The release train and operators stop
/// through the same guarded route as the owner, so the guard alone
/// (`request_revision`) cannot tell them apart; the request keys each caller
/// uses do, and anything unknown is not the owner:
///
/// - `internal`: an unguarded Stop (deadline, budget, shutdown, worker);
/// - `release`: the release train, `release-<head>-<run>` (also `release-db…`)
///   or `forced-release…`;
/// - `operator`: an operator Stop, `lead-…` or `lead:…`;
/// - `owner`: the owner's web UI Stop button, whose key is its
///   `crypto.randomUUID()` (apps/ui transport::key), a canonical lowercase
///   UUID; WhatsApp has no V2 Stop;
/// - `other`: any other guarded key.
pub(crate) fn stop_origin(guarded: bool, key: &str) -> &'static str {
    if !guarded {
        "internal"
    } else if key.starts_with("release-") || key.starts_with("forced-release") {
        "release"
    } else if key.starts_with("lead-") || key.starts_with("lead:") {
        "operator"
    } else if uuid::Uuid::parse_str(key).is_ok_and(|id| id.hyphenated().to_string() == key) {
        "owner"
    } else {
        "other"
    }
}

/// Acceptance releases the exact occupied binding and advances its generation
/// once in the same transaction. Only that recorded completion can explain a
/// ready binding one generation ahead; reuse, replacement or retirement cannot.
///
/// ORK-843: a run is also still current while its session has only continued
/// it. A turn may file several host requests and end; the first result starts
/// a follow-up turn fenced to that same run, and a later result of the same
/// turn used to be refused as "moved on" by that follow-up. So the source run
/// R stays current when R succeeded and was accepted, every later run on its
/// session took as its input a message fenced to R (under the provider
/// generation that is still current), and the latest of those runs meets the
/// rule above on the same binding, native session and provider. Any other
/// later run (an owner message, a timer firing, a continuation of another
/// run) still ends R's continuations, and so does a retired, reset or
/// replaced binding.
pub(super) async fn source_binding_is_current(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
) -> Result<bool> {
    let valid: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs r JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.role='deep' AND b.role='deep' AND b.provider_kind=r.provider_kind AND b.native_session_id=r.native_session_id AND r.provider_kind=COALESCE(s.provider,'codex') AND ((b.state='busy' AND b.generation=r.binding_generation) OR (b.state='ready' AND b.generation=r.binding_generation+1 AND r.state='succeeded' AND EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=r.id AND a.owner_id=r.owner_id AND a.conversation_id=r.conversation_id))) AND NOT EXISTS(SELECT 1 FROM production_runs other WHERE other.session_id=r.session_id AND other.id!=r.id AND other.binding_generation>=r.binding_generation)")
        .bind(run.to_string()).bind(owner.to_string()).bind(conversation.to_string())
        .fetch_one(&mut *tx).await.map_err(db)?;
    if valid == 1 {
        return Ok(true);
    }
    source_binding_only_continued(tx, owner, conversation, run).await
}

/// ORK-843: `r` is the source run and `l` the latest later run on its
/// session. `l` must be fenced to `r`, be the only run at or above its own
/// generation, and hold the binding exactly as the rule above requires of a
/// current run; no later run may lack a fence to `r` under the current
/// provider generation.
async fn source_binding_only_continued(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
) -> Result<bool> {
    let valid: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs r JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id JOIN production_runs l ON l.session_id=r.session_id AND l.owner_id=r.owner_id AND l.conversation_id=r.conversation_id AND l.id!=r.id AND l.binding_generation>r.binding_generation JOIN source_admission_fences lf ON lf.message_id=l.message_id AND lf.source_run_id=r.id WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.role='deep' AND l.role='deep' AND b.role='deep' AND r.state='succeeded' AND EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=r.id AND a.owner_id=r.owner_id AND a.conversation_id=r.conversation_id) AND b.provider_kind=r.provider_kind AND b.native_session_id=r.native_session_id AND r.provider_kind=COALESCE(s.provider,'codex') AND l.provider_kind=r.provider_kind AND l.native_session_id=r.native_session_id AND lf.expected_provider_generation=COALESCE(s.provider_generation,0) AND ((b.state='busy' AND b.generation=l.binding_generation) OR (b.state='ready' AND b.generation=l.binding_generation+1 AND l.state='succeeded' AND EXISTS(SELECT 1 FROM production_acceptances a WHERE a.run_id=l.id AND a.owner_id=l.owner_id AND a.conversation_id=l.conversation_id))) AND NOT EXISTS(SELECT 1 FROM production_runs other WHERE other.session_id=r.session_id AND other.id!=l.id AND other.binding_generation>=l.binding_generation) AND NOT EXISTS(SELECT 1 FROM production_runs other WHERE other.session_id=r.session_id AND other.id!=r.id AND other.binding_generation>=r.binding_generation AND NOT EXISTS(SELECT 1 FROM source_admission_fences f WHERE f.message_id=other.message_id AND f.source_run_id=r.id AND f.expected_provider_generation=COALESCE(s.provider_generation,0)))")
        .bind(run.to_string()).bind(owner.to_string()).bind(conversation.to_string())
        .fetch_one(&mut *tx).await.map_err(db)?;
    Ok(valid == 1)
}

/// A Deep run cut by a Root-recorded release interruption (ORK-792): Stop
/// cancelled it and released its binding to `ready` one generation ahead, so
/// `source_binding_is_current` refuses its continuation. The server presents a
/// grant only for an unexpired Root record naming this exact run, conversation
/// and provider generation. Exactly one continuation after the cut: the first
/// admission's fence consumes it, and any later run on the same native session
/// refuses it. Fences admitted while the run was still live (a host tool's
/// result, admitted while its binding was busy) are ordinary continuations of
/// that live run: they neither consume the release continuation nor dispatch
/// through it. "After the cut" means a message sequence above the run's
/// terminal evidence event; a run without terminal evidence keeps the strict
/// rule (every fence counts).
/// `holder` is None at admission (no post-cut fence may exist yet) and the
/// admitted message at its own dispatch-time revalidation (it must be the
/// only post-cut fence, itself admitted after the cut).
pub struct ReleasedContinuation {
    pub source_run_id: orkestr_v2_contracts::RunId,
    pub provider_generation: i64,
}

pub(super) async fn source_binding_released_once(
    tx: &mut sqlx::SqliteConnection,
    owner: &OwnerId,
    conversation: &ConversationId,
    run: &RunId,
    holder: Option<&orkestr_v2_contracts::MessageId>,
) -> Result<bool> {
    let holder = holder.map(|m| m.to_string()).unwrap_or_default();
    let valid: i64 = sqlx::query_scalar("SELECT count(*) FROM production_runs r JOIN session_bindings b ON b.id=r.session_id AND b.owner_id=r.owner_id AND b.conversation_id=r.conversation_id LEFT JOIN conversation_settings s ON s.owner_id=r.owner_id AND s.conversation_id=r.conversation_id WHERE r.id=? AND r.owner_id=? AND r.conversation_id=? AND r.role='deep' AND r.state='cancelled' AND b.role='deep' AND b.provider_kind=r.provider_kind AND b.native_session_id=r.native_session_id AND r.provider_kind=COALESCE(s.provider,'codex') AND b.state='ready' AND b.generation=r.binding_generation+1 AND NOT EXISTS(SELECT 1 FROM production_runs other WHERE other.session_id=r.session_id AND other.id!=r.id AND other.binding_generation>=r.binding_generation) AND NOT EXISTS(SELECT 1 FROM source_admission_fences f JOIN messages m ON m.id=f.message_id WHERE f.source_run_id=r.id AND f.message_id<>? AND m.sequence>COALESCE((SELECT max(e.sequence) FROM production_terminal_evidence t JOIN events e ON e.id=t.event_id WHERE t.run_id=r.id),-1)) AND (?='' OR EXISTS(SELECT 1 FROM messages h WHERE h.id=? AND h.owner_id=r.owner_id AND h.conversation_id=r.conversation_id AND h.sequence>COALESCE((SELECT max(e.sequence) FROM production_terminal_evidence t JOIN events e ON e.id=t.event_id WHERE t.run_id=r.id),-1)))")
        .bind(run.to_string()).bind(owner.to_string()).bind(conversation.to_string())
        .bind(&holder).bind(&holder).bind(&holder)
        .fetch_one(&mut *tx).await.map_err(db)?;
    if valid == 1 {
        return Ok(true);
    }
    // ORK-886: task ledger answers fenced to the cut run neither take nor end
    // its one release continuation.
    crate::ledger::fence::released_once_past_answers(tx, owner, conversation, run, &holder).await
}

#[cfg(test)]
mod stop_origin_tests {
    use super::stop_origin;

    #[test]
    fn only_the_web_ui_key_is_the_owner_and_unknown_is_not() {
        for (guarded, key, origin) in [
            (false, "6f9619ff-8b86-4011-b42d-00c04fc964ff", "internal"),
            (false, "execution-run-budget-expired", "internal"),
            (
                true,
                "release-043be0906976-6f9619ff-8b86-4011-b42d-00c04fc964ff",
                "release",
            ),
            (true, "release-db-synthetic", "release"),
            (true, "forced-release-synthetic", "release"),
            (true, "lead-stop-academic", "operator"),
            (true, "lead:force-deploy-stop:5", "operator"),
            (true, "6f9619ff-8b86-4011-b42d-00c04fc964ff", "owner"),
            (true, "6F9619FF-8B86-4011-B42D-00C04FC964FF", "other"),
            (true, "6f9619ff8b864011b42d00c04fc964ff", "other"),
            (true, "stop:1", "other"),
            (true, "", "other"),
        ] {
            assert_eq!(stop_origin(guarded, key), origin, "{key}");
        }
    }

    #[tokio::test]
    async fn sql_twin_names_the_same_non_owner_stops() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let statement = format!(
            "SELECT {} FROM (SELECT ? AS request_key,? AS request_revision) sc",
            super::NOT_OWNER_STOP_SQL
        );
        for guarded in [false, true] {
            for key in [
                "6f9619ff-8b86-4011-b42d-00c04fc964ff",
                "6F9619FF-8B86-4011-B42D-00C04FC964FF",
                "isolated-runtime-shutdown",
                "execution-window-work-deadline",
                "execution-run-budget-expired",
                "platform/isolated-runtime-shutdown",
                "release_train/synthetic-release",
                "release-043be0906976-6f9619ff-8b86-4011-b42d-00c04fc964ff",
                "release-db-synthetic",
                "forced-release-20261111-synthetic",
                "lead-stop-academic",
                "lead:force-deploy-stop:5",
                "xrelease-synthetic",
                "leadx",
                "stop:1",
            ] {
                let revision = guarded.then_some(0_i64);
                let not_owner: i64 = sqlx::query_scalar(&statement)
                    .bind(key)
                    .bind(revision)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
                let origin = stop_origin(guarded, key);
                assert_eq!(
                    not_owner != 0,
                    matches!(origin, "internal" | "release" | "operator"),
                    "{guarded} {key}"
                );
            }
        }
        pool.close().await;
    }
}
