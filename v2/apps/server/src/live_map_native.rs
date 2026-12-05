//! Native live-map fields. Core supplies a single owner snapshot; configured
//! Fast and Worker scopes supply their own authenticated runtime state.
use super::*;
use orkestr_v2_application::runtime::RuntimeStoreError;
use orkestr_v2_contracts::{ExecutionWindowStatus, LiveRole, LiveWindow, LiveWorker};

pub(super) async fn read(
    state: &AppState,
    owner: &OwnerId,
    credential: &str,
) -> Result<(Vec<LiveConversation>, bool), Error> {
    let started = std::time::Instant::now();
    let snapshot = state
        .store
        .live_map_conversations_authenticated(credential, owner)
        .await;
    crate::observability::span("native_core", started);
    let (rows, truncated) = snapshot.map_err(|error| match error {
        RuntimeStoreError::Unauthorized => unauthorized(),
        _ => unavailable(),
    })?;
    let started = std::time::Instant::now();
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        out.push(
            conversation(
                state,
                owner,
                credential,
                row.summary,
                row.window,
                row.execution,
            )
            .await,
        );
    }
    crate::observability::span("native_scopes", started);
    crate::observability::rows(out.len());
    Ok((out, truncated))
}

pub(crate) async fn conversation(
    state: &AppState,
    owner: &OwnerId,
    credential: &str,
    summary: ConversationSummary,
    window: Result<Option<ExecutionWindowStatus>, RuntimeStoreError>,
    deep: Result<Option<ExecutionStatus>, RuntimeStoreError>,
) -> LiveConversation {
    let id = summary.conversation_id;
    let mut partial = false;
    let window = match window {
        Ok(window) => window.map(|w| LiveWindow {
            window_id: w.window_id,
            generation: w.generation,
            state: w.state,
            opened_at_ms: w.opened_at_ms,
            work_deadline_ms: w.work_deadline_ms,
            expires_at_ms: w.expires_at_ms,
        }),
        Err(_) => {
            partial = true;
            None
        }
    };
    let role = |status: ExecutionStatus| LiveRole {
        run_id: status.run_id,
        phase: status.phase,
        observed_at_ms: status.observed_at_ms,
    };
    let deep = match deep {
        Ok(status) => status.filter(|s| s.is_valid()).map(role),
        Err(_) => {
            partial = true;
            None
        }
    };
    let fast = match state.registered_fast_execution_scope(owner, &id) {
        Some(scope) => match scope
            .store
            .execution_fast_status_authenticated(credential, &id)
            .await
        {
            Ok(status) => status.filter(|s| s.is_valid()).map(role),
            Err(_) => {
                partial = true;
                None
            }
        },
        None => None,
    };
    let workers = match state.registered_execution_scope(owner, &id) {
        Some(scope) => match scope
            .store
            .worker_executions_authenticated(credential, &id, None, 100)
            .await
        {
            Ok(page) if page.is_valid() && page.conversation_id == id => page
                .workers
                .into_iter()
                .map(|w| LiveWorker {
                    run_id: w.run_id,
                    session_id: w.session_id,
                    parent_run_id: w.parent_run_id,
                    state: w.state,
                    recovery: w.recovery,
                })
                .collect(),
            _ => {
                partial = true;
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    LiveConversation {
        conversation_id: id,
        name: summary.name,
        window,
        fast,
        deep,
        workers,
        partial,
    }
}
