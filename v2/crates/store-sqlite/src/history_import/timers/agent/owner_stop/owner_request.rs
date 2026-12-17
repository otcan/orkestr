use super::*;

pub(super) struct OwnerRequest {
    sequence: i64,
    subject: String,
}

impl OwnerRequest {
    pub(super) fn authorizes(&self, timer: &Timer, boundary: i64) -> bool {
        self.sequence > boundary
            && (matches_subject(&self.subject, &timer.label)
                || matches_subject(&self.subject, &timer.namespace))
    }
}

fn matches_subject(subject: &str, timer: &str) -> bool {
    let key = label_key(timer);
    [Some(subject), subject.strip_suffix(" again")]
        .into_iter()
        .flatten()
        .any(|subject| {
            let bare = subject.strip_prefix("the ").unwrap_or(subject);
            [
                Some(subject),
                Some(bare),
                bare.strip_prefix("timer "),
                bare.strip_suffix(" timer"),
            ]
            .into_iter()
            .flatten()
            .any(|name| label_key(name) == key)
        })
}

fn please(text: &str) -> &str {
    text.strip_prefix("please ")
        .or_else(|| text.strip_prefix("please, "))
        .unwrap_or(text)
}

/// Parse an explicit command or a polite request for one timer. The whole
/// remaining phrase must match the target before it can grant authority.
fn subject(text: &str) -> Option<String> {
    let folded = fold_text(text);
    let normalized = folded.split_whitespace().collect::<Vec<_>>().join(" ");
    let start = please(&normalized);
    let modal = ["can you ", "could you ", "would you "]
        .into_iter()
        .find_map(|prefix| start.strip_prefix(prefix));
    let command = please(modal.unwrap_or(start));
    let go_ahead = command.strip_prefix("go ahead and ");
    let polite = start != normalized || modal.is_some() || go_ahead.is_some();
    let command = go_ahead.unwrap_or(command);
    let command = match command.strip_suffix('?') {
        Some(text) if polite => text.trim_end(),
        Some(_) => return None,
        None => command.trim_end_matches(['.', '!']).trim_end(),
    };
    let subject = [
        "resume ",
        "restart ",
        "re-enable ",
        "enable ",
        "start ",
        "run ",
        "create ",
        "turn on ",
        "set up ",
    ]
    .into_iter()
    .find_map(|verb| command.strip_prefix(verb))
    .or_else(|| command.strip_prefix("do ")?.strip_suffix(" again"))?;
    let subject = subject.strip_prefix("again ").unwrap_or(subject);
    (!subject.is_empty() && !subject.contains(['?', '!', ';']) && !subject.contains(". "))
        .then(|| subject.to_owned())
}

/// Only a trusted owner input actually served by this run can lift a Stop.
/// Exclude generated inputs and messages since replaced by an edit or delete.
pub(super) async fn owner_request(
    tx: &mut Transaction<'_, Sqlite>,
    run: &str,
) -> Step<Option<OwnerRequest>> {
    let message: Option<(i64, String, String)> = sqlx::query_as(
        "SELECT m.sequence,m.text,m.request_key
         FROM production_runs r
         JOIN messages m ON m.id=r.message_id AND m.owner_id=r.owner_id
            AND m.conversation_id=r.conversation_id
         JOIN message_authors a ON a.message_id=m.id AND a.author='owner'
         LEFT JOIN message_request_sources s ON s.message_id=m.id AND s.owner_id=m.owner_id
         WHERE r.id=? AND m.actor_kind='owner' AND substr(m.request_key,1,7)!='ledger:'
           AND COALESCE(s.owner_input_source,'')!='whatsapp_adapter'
           AND COALESCE(s.session_kind,'')!='service_browser' AND s.service_credential_id IS NULL
           AND NOT EXISTS(SELECT 1 FROM ledger_system_continuations l WHERE l.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM source_admission_fences f WHERE f.message_id=m.id)
           AND NOT EXISTS(SELECT 1 FROM message_revisions v WHERE v.target_message_id=m.id)",
    )
    .bind(run)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db)?;
    let Some((sequence, text, key)) = message else {
        return Ok(None);
    };
    if !matches!(crate::intake::message_origin(&key), "web" | "api") {
        return Ok(None);
    }
    Ok(subject(&text).map(|subject| OwnerRequest { sequence, subject }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn watcher() -> Timer {
        Timer {
            namespace: "7ccd2588-267d-4c0d-aa82-2bb2111311af".into(),
            label: "Daily check".into(),
            state: "stopped".into(),
            instruction: None,
            schedule_json: String::new(),
            created_run: None,
            stop_cut: None,
            terminal_cut: Some(5),
            legacy_activity_cut: None,
        }
    }

    #[test]
    fn natural_commands_name_one_timer() {
        let timer = watcher();
        for text in [
            "Resume Daily check.",
            "Please restart the Daily check timer.",
            "Can you re-enable Daily check?",
            "Could you enable the timer Daily check again?",
            "Would you start Daily check again?",
            "Go ahead and run Daily check.",
            "Please, create the Daily check.",
            "Turn on Daily check again!",
            "Could you please\n\nset up the Daily\ncheck timer?",
            "Do the Daily check again.",
            "Could you do the Daily check again?",
            "Run again the Daily check.",
            "Please restart 7ccd2588-267d-4c0d-aa82-2bb2111311af?",
        ] {
            let request = OwnerRequest {
                sequence: 6,
                subject: subject(text).unwrap_or_else(|| panic!("missing subject: {text}")),
            };
            assert!(request.authorizes(&timer, 5), "{text}");
            assert!(!request.authorizes(&timer, 6), "{text}");
        }
        assert!(matches_subject(
            &subject("Restart the Study timer.").unwrap(),
            "Study timer"
        ));
    }

    #[test]
    fn questions_discussion_and_other_timers_do_not_authorize() {
        let timer = watcher();
        for text in [
            "What is the status of Daily check?",
            "Could you tell me whether Daily check is running?",
            "Can you check the status of Daily check?",
            "Daily check should be restarted eventually.",
            "Restart Daily check?",
            "Don't restart Daily check.",
            "If needed, restart Daily check.",
            "Restart Daily check if it stopped.",
            "Restart Daily check.\nActually, keep it stopped.",
            "Restart Daily check and Weekly check.",
            "Please restart the Weekly check timer.",
            "Forwarded message:\nRestart Daily check.",
        ] {
            let authorized = subject(text).is_some_and(|subject| {
                OwnerRequest {
                    sequence: 6,
                    subject,
                }
                .authorizes(&timer, 5)
            });
            assert!(!authorized, "{text}");
        }
    }
}
