//! Read-only adapter snapshot. Never infer a completion from a missing lease.
//! Task identity is separate from the short title and the grouped footer.
use super::*;

#[derive(Debug, serde::Serialize)]
pub struct WhatsappActivity {
    task: String,
    #[serde(flatten)]
    work: ThreadWork,
    actor: Option<String>,
    result: Option<String>,
    progress_ms: Option<i64>,
}

fn responsible(row: &Row, goals: &[LedgerGoal], work: &ThreadWork) -> Option<String> {
    use ThreadWorkState::*;
    match work.state {
        Decision => return Some("You".into()),
        Running | Verified => return None,
        Waiting | Blocked => {}
    }
    let fields = row
        .fields
        .as_deref()
        .and_then(|s| serde_json::from_str::<WorkFields>(s).ok());
    let goal = goals.iter().find(|g| Some(g.id.to_string()) == row.goal_id);
    let w = first_wait(fields.iter().chain(goal.map(|g| &g.work_fields)))?;
    if work.detail.as_deref() != Some(&clean(&w.reason, 64)) {
        return None;
    }
    match &w.actor {
        ResponsibleParty::Agent { .. } => Some("Agent".into()),
        ResponsibleParty::Thread { .. } => Some("Assigned thread".into()),
        ResponsibleParty::Owner => Some("You".into()),
        ResponsibleParty::External { label } => Some(clean(label, 36)),
        ResponsibleParty::Unknown => None,
    }
}

impl Store {
    pub async fn ledger_whatsapp_activity(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
    ) -> Result<Option<Vec<WhatsappActivity>>> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let owner = owner.to_string();
        let here = conversation.to_string();
        whatsapp::require_adapter(&mut tx, credential, &owner).await?;
        if !enrollment::footer_enabled(&mut tx, &owner, &here).await? {
            return Ok(None);
        }
        task_center::visible_conversation(&mut tx, &owner, conversation).await?;
        let now = now_ms();
        let page = goals::list(&mut tx, &owner, &here, now).await?;
        if !page.goals_enabled && !page.goals.is_empty() {
            return Ok(None);
        }
        let mut out = Vec::new();
        for row in load(&mut tx, &owner, &here, now).await? {
            let Some(work) = project(&row, &page.goals, now) else {
                continue;
            };
            let actor = responsible(&row, &page.goals, &work);
            let done = row
                .completion
                .as_deref()
                .filter(|_| work.state == ThreadWorkState::Verified)
                .and_then(|text| serde_json::from_str::<TaskCompletion>(text).ok());
            let result = done
                .as_ref()
                .map(|d| clean(&d.summary, 100))
                .filter(|s| !s.is_empty());
            let progress_ms = done.map(|d| d.completed_ms);
            out.push(WhatsappActivity {
                task: row.id,
                actor,
                work,
                result,
                progress_ms,
            });
        }
        out.sort_by_key(|r| r.work.state);
        out.truncate(32);
        for entry in &mut out {
            if entry.work.state != ThreadWorkState::Running {
                continue;
            }
            // Only a verified mark on this task, never another task's result or raw tool output.
            let mark: Option<(i64, String)> = sqlx::query_as(
                "SELECT occurred_ms,summary FROM ledger_progress_marks
                 WHERE owner_id=? AND conversation_id=? AND subject_kind='task' AND subject_id=?
                   AND verified=1 AND occurred_ms<=?
                 ORDER BY occurred_ms DESC,sequence DESC LIMIT 1",
            )
            .bind(&owner)
            .bind(&here)
            .bind(&entry.task)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
            if let Some((at, text)) = mark {
                entry.progress_ms = Some(at);
                entry.result = Some(clean(&text, 100)).filter(|s| !s.is_empty());
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(Some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::tests_fixture::*;

    #[tokio::test]
    async fn whatsapp_activity_scoped_verified_and_no_question_body() {
        let lab = Lab::new().await;
        let first = lab.task("one").await;
        let second = lab.task("two").await;
        lab.open("decision", ask("private-question", Some(first)))
            .await;
        lab.owner("complete", complete(second)).await.unwrap();
        let read = |credential| {
            lab.store()
                .ledger_whatsapp_activity(credential, lab.case.owner(), &lab.c)
        };
        assert!(matches!(
            read(lab.case.browser()).await,
            Err(ResourceError::Unauthorized)
        ));
        let rows = read(lab.case.adapter()).await.unwrap().unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].task, first.to_string());
        assert_eq!(rows[0].work.state, ThreadWorkState::Decision);
        assert_eq!(rows[1].work.state, ThreadWorkState::Verified);
        assert_eq!(rows[1].result.as_deref(), Some("Report published"));
        assert!(!serde_json::to_string(&rows)
            .unwrap()
            .contains("private-question"));
        lab.finish().await;
    }
}
