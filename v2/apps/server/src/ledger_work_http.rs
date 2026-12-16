//! The agent-facing read uses the canonical current-work projection.
use super::*;
use orkestr_v2_contracts::ledger::{CurrentWorkFocus, LedgerGoalId, LedgerRequestId};

pub(super) fn router() -> Router<AppState> {
    Router::new().route("/api/v2/conversations/{id}/ledger/work", get(read))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Focus {
    task: Option<String>,
    goal: Option<String>,
    request: Option<String>,
}

impl Focus {
    fn parse(self) -> Result<Option<CurrentWorkFocus>, Error> {
        Ok(Some(match (self.task, self.goal, self.request) {
            (None, None, None) => return Ok(None),
            (Some(id), None, None) => CurrentWorkFocus::Task(task_id(&id)?),
            (None, Some(id), None) => CurrentWorkFocus::Goal(LedgerGoalId(task_id(&id)?.0)),
            (None, None, Some(id)) => CurrentWorkFocus::Request(LedgerRequestId(task_id(&id)?.0)),
            _ => return Err(invalid()),
        }))
    }
}

async fn read(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    query: Result<Query<Focus>, QueryRejection>,
) -> Result<Response, Error> {
    let grant = grant(&headers)?;
    let Query(query) = query.map_err(|_| invalid())?;
    let work = state
        .store
        .ledger_agent_work(&grant, &conversation(&id)?, query.parse()?)
        .await
        .map_err(failure)?;
    Ok(Json(work).into_response())
}
