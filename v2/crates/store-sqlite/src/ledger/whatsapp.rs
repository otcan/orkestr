//! WhatsApp footer rendering and the numbered references it advertises.
use super::{bind::names_request, rows::request, *};
use orkestr_v2_contracts::ledger::{WhatsappLedgerItem, WHATSAPP_LEDGER_ITEMS_MAX};
use serde::Serialize;

const WEB_LINK: &str = "All open: app.orkestr.de › Needs you";
const QUESTION_MAX: usize = 100;
const OPTION_LABEL_MAX: usize = 48;

#[derive(Debug, Serialize)]
pub struct WhatsappLedgerFooter {
    pub text: String,
    /// Never counted as numbered questions or included in answer binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub work: Option<String>,
    /// The exact revisions whose WhatsApp answer forms were shown.
    pub items: Vec<WhatsappLedgerItem>,
}

impl Store {
    /// Read one conversation's current footer for an authenticated adapter.
    pub async fn ledger_whatsapp_footer(
        &self,
        credential: &str,
        owner: &OwnerId,
        conversation: &ConversationId,
        final_text: &str,
    ) -> Result<Option<WhatsappLedgerFooter>> {
        let mut tx = self.ledger_owner_scope(credential, owner, false).await?;
        let owner = owner.to_string();
        let scope = conversation;
        let conversation = scope.to_string();
        require_adapter(&mut tx, credential, &owner).await?;
        let footer = if enrollment::footer_enabled(&mut tx, &owner, &conversation).await? {
            let rows = sqlx::query(
                "SELECT * FROM ledger_requests
                 WHERE owner_id=? AND conversation_id=? AND state='open'
                   AND (expires_ms IS NULL OR expires_ms>?)
                   AND NOT EXISTS (SELECT 1 FROM ledger_goal_proposals p WHERE p.request_id=ledger_requests.id)
                   AND NOT EXISTS (SELECT 1 FROM ledger_request_sources s
                     WHERE s.owner_id=ledger_requests.owner_id AND s.request_id=ledger_requests.id
                       AND s.request_revision=ledger_requests.revision)
                   AND NOT EXISTS (SELECT 1 FROM ledger_work_attention a
                     WHERE a.owner_id=ledger_requests.owner_id AND a.request_id=ledger_requests.id
                       AND a.request_revision=ledger_requests.revision AND a.dormant_ms IS NOT NULL)
                 ORDER BY number",
            )
                .bind(&owner).bind(&conversation).bind(now_ms())
                .fetch_all(&mut *tx).await.map_err(unavailable)?;
            let requests = rows.iter().map(request).collect::<Result<Vec<_>>>()?;
            let mut sourced = std::collections::HashSet::new();
            for request in &requests {
                if super::request_source::source(&mut tx, request, &owner)
                    .await?
                    .is_some()
                {
                    sourced.insert(request.id);
                }
            }
            let mut footer = render(&requests, final_text, &sourced);
            // Optional status must never prevent an answer or approval from
            // reaching the owner. Never include request text in the work list.
            if let Ok(Some(work)) = work_block(&mut tx, &owner, scope).await {
                footer
                    .get_or_insert_with(|| WhatsappLedgerFooter {
                        text: String::new(),
                        items: Vec::new(),
                        work: None,
                    })
                    .work = Some(work);
            }
            footer
        } else {
            None
        };
        tx.commit().await.map_err(unavailable)?;
        Ok(footer)
    }
}

/// Direction requests and recovery notices are visible via the web link.
pub(super) fn answerable(request: &LedgerRequest) -> bool {
    request.delivery != RequestDelivery::WebOnly
        && !request.request_key.starts_with("answer-held:")
        && !request.request_key.starts_with("answer-cut:")
        && matches!(
            request.kind,
            RequestKind::Approval | RequestKind::Choice | RequestKind::Information
        )
}

fn render(
    requests: &[LedgerRequest],
    final_text: &str,
    sourced: &std::collections::HashSet<LedgerRequestId>,
) -> Option<WhatsappLedgerFooter> {
    let normalized = question_words(final_text);
    let mut items = Vec::new();
    let mut lines = Vec::new();
    let mut web_only = false;
    for request in requests {
        let number = parse_request_ref(&request.short_ref)?;
        let question = question_words(&request.question);
        if names_request(final_text, &request.short_ref)
            || (question != "  " && normalized.contains(&question))
        {
            continue;
        }
        if !answerable(request) {
            web_only = true;
            continue;
        }
        if items.len() == WHATSAPP_LEDGER_ITEMS_MAX {
            continue;
        }
        let hint = match request.kind {
            RequestKind::Approval => format!("Reply {number} yes / {number} no"),
            RequestKind::Information if sourced.contains(&request.id) => {
                format!("Reply {number} answer: your answer")
            }
            RequestKind::Information => format!("Reply {number} + answer"),
            RequestKind::Choice => {
                let options = request
                    .options
                    .iter()
                    .map(|option| {
                        if option.key.eq_ignore_ascii_case(&option.label) {
                            format!("{number} {}", option.key)
                        } else {
                            format!(
                                "{number} {} ({})",
                                option.key,
                                short_line(&option.label, OPTION_LABEL_MAX)
                            )
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" / ");
                format!("Reply {options}")
            }
            _ => continue,
        };
        let attribution = if request.asked_by_coordinator {
            " · asked by coordinator"
        } else {
            ""
        };
        lines.push(format!(
            "{number}{attribution} · {} {hint}",
            short_line(&request.question, QUESTION_MAX)
        ));
        items.push(WhatsappLedgerItem {
            number,
            revision: request.revision,
        });
    }
    if lines.is_empty() && !web_only {
        return None;
    }
    if requests.len() > WHATSAPP_LEDGER_ITEMS_MAX || web_only {
        lines.push(WEB_LINK.into());
    }
    Some(WhatsappLedgerFooter {
        work: None,
        text: format!(
            "—\n*Needs you here ({})*\n{}",
            requests.len(),
            lines.join("\n")
        ),
        items,
    })
}

pub(super) fn question_words(text: &str) -> String {
    let words = text
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    format!(" {} ", words.to_lowercase())
}

fn short_line(text: &str, max_chars: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(max_chars) {
        Some((end, _)) => format!("{}…", line[..end].trim_end()),
        None => line,
    }
}

async fn work_block(
    c: &mut SqliteConnection,
    owner: &str,
    scope: &ConversationId,
) -> Result<Option<String>> {
    task_center::visible_conversation(c, owner, scope).await?;
    let here = scope.to_string();
    let now = now_ms();
    let page = goals::list(c, owner, &here, now).await?;
    if !page.goals_enabled && !page.goals.is_empty() {
        return Ok(None);
    }
    let rows = super::thread_work::read(c, owner, &here, now, &page.goals).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let lines = rows
        .iter()
        .map(ThreadWork::line)
        .collect::<Vec<_>>()
        .join("\n");
    Ok(Some(format!("—\n*This thread*\n{lines}")))
}

pub(super) async fn require_adapter(
    c: &mut SqliteConnection,
    credential: &str,
    owner: &str,
) -> Result<()> {
    let adapter: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM auth_sessions WHERE token_hash=? AND owner_id=? AND kind IN ('machine','service_browser'))",
        )
        .bind(crate::digest(credential))
        .bind(owner)
        .fetch_one(c)
        .await
        .map_err(unavailable)?;
    if !adapter {
        return Err(ResourceError::Unauthorized);
    }
    Ok(())
}
