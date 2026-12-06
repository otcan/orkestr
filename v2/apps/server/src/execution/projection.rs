//! Current execution rendering shared by single and batched owner reads.
use super::*;
use crate::execution_registry::ExecutionScope;

/// Sample recovery separately from the execution revision. Only an
/// authenticated exact-run watch wakes reconciliation after a restart.
pub(crate) async fn project_stall_recovery(
    state: &AppState,
    credential: &str,
    mut status: Option<ExecutionStatus>,
    current: bool,
) -> Result<Option<ExecutionStatus>, Error> {
    if let Some(value) = status.as_mut() {
        if let Some(run) = &value.run_id {
            let recovery = state
                .store
                .deep_stall_resume_authenticated(credential, &value.conversation_id, run, current)
                .await
                .map_err(|_| {
                    Error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "store_unavailable",
                        "Execution status unavailable",
                    )
                })?;
            if let Some((recovery, maintenance_pending)) = recovery {
                if !current && (maintenance_pending || recovery.pending) {
                    if let Some(controller) = &state.window_controller {
                        controller.wake_stall_dispatch(credential);
                    }
                }
                value.stall_resume = Some(recovery);
            }
        }
    }
    Ok(status)
}

pub(crate) fn current_status(
    owner: &OwnerId,
    conversation: &ConversationId,
    scope: Option<&ExecutionScope>,
    status: Option<ExecutionStatus>,
) -> Result<Response, Error> {
    match status {
        None => Ok(StatusCode::NO_CONTENT.into_response()),
        Some(mut status) if status.conversation_id == *conversation && status.is_valid() => {
            apply_controls(owner, conversation, scope, &mut status);
            Ok(Json(status).into_response())
        }
        Some(_) => Err(Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "invalid_projection",
            "Execution status unavailable",
        )),
    }
}

pub(super) fn apply_controls(
    owner: &OwnerId,
    conversation: &ConversationId,
    scope: Option<&ExecutionScope>,
    status: &mut ExecutionStatus,
) {
    status.capabilities.stop = status.phase == ExecutionPhase::Running
        && scope
            .and_then(|scope| scope.control.as_ref())
            .is_some_and(|control| {
                status
                    .run_id
                    .as_ref()
                    .is_some_and(|run| control.available(owner, conversation, run))
            });
    status.capabilities.steer = status.phase == ExecutionPhase::Running
        && status.queue_age_ms.is_none()
        && scope
            .and_then(|scope| scope.control.as_ref())
            .is_some_and(|control| {
                status
                    .run_id
                    .as_ref()
                    .is_some_and(|run| control.steering_available(owner, conversation, run))
            });
}
