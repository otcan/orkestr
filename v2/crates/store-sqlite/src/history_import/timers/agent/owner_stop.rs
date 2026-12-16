use super::*;
use crate::history_import::timers::input::{stop_current, stop_revoked};
use unicase::UniCase;
use unicode_normalization::{char::is_combining_mark, UnicodeNormalization};

fn label_key(label: &str) -> String {
    let normalized: String = label.trim().nfkc().collect();
    let folded = UniCase::new(normalized).to_folded_case();
    let compact: String = folded
        .chars()
        .filter(|c| c.is_alphanumeric() || is_combining_mark(*c))
        .collect();
    if compact.is_empty() {
        folded
    } else {
        compact
    }
}

fn instruction_key(instruction: &str) -> String {
    let body = instruction
        .strip_prefix("[Orkestr timer \"")
        .and_then(|text| text.split_once(INSTRUCTION_SUFFIX))
        .map_or(instruction, |(_, body)| body);
    authority::instruction_digest(body.trim())
}

type WorkKeys = Vec<(String, String)>;

async fn run_work(tx: &mut Transaction<'_, Sqlite>, run: &str) -> Step<WorkKeys> {
    sqlx::query_as(include_str!("run_work.sql"))
        .bind(run)
        .fetch_all(&mut **tx)
        .await
        .map_err(db)
}

pub(super) async fn check_replacement(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    new: &AgentTimerNew<'_>,
) -> Step<()> {
    let revoked = stop_revoked("t.owner_id", "t.conversation_id", "g.stop_sequence");
    let stopped: Vec<(String, Option<String>, String)> = sqlx::query_as(&format!(
        "SELECT target.label,
            COALESCE((SELECT u.instruction FROM agent_timer_instruction_updates u
                      WHERE u.owner_id=t.owner_id AND u.namespace=t.namespace AND u.generation=d.generation
                      ORDER BY u.sequence DESC LIMIT 1), d.instruction),
            a.created_run_id
         FROM agent_timers a
         JOIN dormant_timers t ON t.owner_id=a.owner_id AND t.namespace=a.namespace
         JOIN dormant_timer_targets target ON target.owner_id=t.owner_id AND target.namespace=t.namespace
         LEFT JOIN dormant_timer_input_guards g ON g.owner_id=t.owner_id AND g.namespace=t.namespace
            AND g.generation=t.generation AND g.conversation_id=t.conversation_id
         LEFT JOIN durable_timer_authorities d ON d.owner_id=t.owner_id AND d.namespace=t.namespace
            AND d.generation=(SELECT max(x.generation) FROM durable_timer_authorities x
                              WHERE x.owner_id=t.owner_id AND x.namespace=t.namespace)
         WHERE a.owner_id=? AND a.conversation_id=? AND t.conversation_id=a.conversation_id
           AND (t.state='stopped' OR (t.state IN ('enabled','exhausted') AND {revoked}))"
    ))
    .bind(owner.to_string())
    .bind(conversation.to_string())
    .fetch_all(&mut **tx)
    .await
    .map_err(db)?;
    let label = label_key(new.label);
    let instruction = instruction_key(&new.instruction);
    let work = run_work(tx, new.run_id).await?;
    for (old_label, old_instruction, created_run) in stopped {
        if label == label_key(&old_label)
            || old_instruction.is_some_and(|text| instruction == instruction_key(&text))
            || (!work.is_empty()
                && run_work(tx, &created_run)
                    .await?
                    .iter()
                    .any(|key| work.contains(key)))
        {
            return Err(AgentTimerRefusal::OwnerStopped);
        }
    }
    Ok(())
}

pub(super) async fn check_generation(
    tx: &mut Transaction<'_, Sqlite>,
    owner: &OwnerId,
    conversation: &ConversationId,
    namespace: Uuid,
    generation: i64,
) -> Step<()> {
    if !stop_current(tx, owner, namespace, generation, conversation).await? {
        return Err(AgentTimerRefusal::OwnerStopped);
    }
    Ok(())
}
