use super::*;

fn line(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.len() <= max
        && !text
            .chars()
            .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
}

pub(super) fn validate(event: &AlertEvent, now: i64) -> Result<bool> {
    let case = |value: &str| {
        value.len() <= 32
            && value.strip_prefix("#C-").is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit())
            })
    };
    let link = |value: &str| {
        line(value, 1024)
            && value
                .strip_prefix("https://")
                .is_some_and(|rest| !rest.starts_with('/') && !rest.contains('\\'))
            && !value.chars().any(char::is_whitespace)
            && url::Url::parse(value).is_ok_and(|url| {
                url.host().is_some() && url.username().is_empty() && url.password().is_none()
            })
    };
    if line(&event.source, 128)
        && line(&event.name, 192)
        && line(&event.event_id, 128)
        && line(&event.title, 256)
        && [&event.what, &event.impact, &event.action]
            .into_iter()
            .all(|field| field.as_deref().is_none_or(|value| line(value, 512)))
        && event.case_id.as_deref().is_none_or(case)
        && event.link.as_deref().is_none_or(link)
        && event
            .occurred_at
            .is_none_or(|at| (1..=now + 60_000).contains(&at))
        && event
            .first_seen
            .is_none_or(|first| (1..=event.occurred_at.unwrap_or(now)).contains(&first))
    {
        Ok(event.action_item && event.severity != Severity::Ok)
    } else {
        Err(StoreError::Invalid)
    }
}
