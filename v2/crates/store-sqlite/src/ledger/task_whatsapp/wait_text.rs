const MAX_CHARS: usize = 100;

pub(super) fn sanitize(text: &str) -> Option<String> {
    let clean: String = text
        .chars()
        .filter_map(|ch| match ch {
            '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            ch if ch.is_whitespace() => Some(' '),
            ch if ch.is_control() => None,
            ch => Some(ch),
        })
        .collect();
    let redacted = redact_credentials(&clean);
    let mut line: String = redacted
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .map(literal_punctuation)
        .collect();
    neutralize_line_prefix(&mut line);
    let mut chars = line.char_indices();
    if let (Some((end, _)), Some(_)) = (chars.nth(MAX_CHARS - 1), chars.next()) {
        line.truncate(line[..end].trim_end().len());
        line.push('…');
    }
    (!line.is_empty()).then_some(line)
}

// Quote and list markers have meaning only at the start of the detail.
fn neutralize_line_prefix(line: &mut String) {
    let Some((marker, _)) = line.split_once(' ') else {
        return;
    };
    let (index, literal) = match marker {
        ">" => (0, "＞"),
        "-" => (0, "－"),
        _ if marker
            .strip_suffix('.')
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|ch| ch.is_ascii_digit())) =>
        {
            (marker.len() - 1, "．")
        }
        _ => return,
    };
    line.replace_range(index..=index, literal);
}

fn literal_punctuation(ch: char) -> char {
    match ch {
        '*' => '＊',
        '_' => '＿',
        '~' => '～',
        '`' => '｀',
        '@' => '＠',
        _ => ch,
    }
}

fn redact_credentials(text: &str) -> String {
    let mut cleaned = String::with_capacity(text.len());
    let mut after_bearer = false;
    for segment in text.split_inclusive(token_separator) {
        let token = segment.trim_end_matches(token_separator);
        if !token.is_empty() {
            let redact = after_bearer || looks_like_credential(token);
            after_bearer = !redact && token.eq_ignore_ascii_case("bearer");
            cleaned.push_str(if redact { "[redacted]" } else { token });
        }
        cleaned.push_str(&segment[token.len()..]);
    }
    cleaned
}

fn token_separator(ch: char) -> bool {
    !(ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '+' | '/' | '.'))
}

fn looks_like_credential(token: &str) -> bool {
    token.split(['/', '.']).any(|part| {
        part.starts_with("sk-")
            || part.starts_with("ghp_")
            || (part.len() >= 24 && part.bytes().all(|ch| ch.is_ascii_hexdigit()))
    }) || token.split('.').any(|part| {
        part.len() >= 32
            && (part.bytes().any(|ch| ch.is_ascii_digit())
                || (part.bytes().any(|ch| ch.is_ascii_uppercase())
                    && part.bytes().any(|ch| ch.is_ascii_lowercase())))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_control_and_format_characters_and_neutralizes_markup() {
        let mut text = String::from("  *ré\u{001f}view*  _sample_ ~later~ `code` @123");
        text.extend('\u{200b}'..='\u{200f}');
        text.extend('\u{2028}'..='\u{202e}');
        text.extend('\u{2066}'..='\u{2069}');
        text.push_str("\u{0085}   ");
        assert_eq!(
            sanitize(&text).as_deref(),
            Some("＊réview＊ ＿sample＿ ～later～ ｀code｀ ＠123")
        );
    }

    #[test]
    fn redacts_credential_like_values_before_formatting_and_truncating() {
        let openai = ["sk-", "mock"].concat();
        let github = ["ghp_", "mock"].concat();
        let hex = "ab12".repeat(7);
        let base64 = "aB3+/".repeat(7);
        let text = format!("*{openai}*, {github}; bearer\nfake.jwt.token; {hex} {base64}");
        assert_eq!(
            sanitize(&text).as_deref(),
            Some("＊[redacted]＊, [redacted]; bearer [redacted]; [redacted] [redacted]")
        );
    }

    #[test]
    fn neutralizes_an_initial_quote_or_list_marker() {
        assert_eq!(sanitize(" > Review").as_deref(), Some("＞ Review"));
        assert_eq!(sanitize("- Review").as_deref(), Some("－ Review"));
        assert_eq!(sanitize("10. Review").as_deref(), Some("10． Review"));
        assert_eq!(sanitize("v1.0 - Review").as_deref(), Some("v1.0 - Review"));
    }

    #[test]
    fn truncates_at_utf8_boundaries_with_room_for_the_ellipsis() {
        let text = "é".repeat(MAX_CHARS);
        assert_eq!(sanitize(&text).as_deref(), Some(text.as_str()));
        assert_eq!(
            sanitize(&format!("{text}é")),
            Some(format!("{}…", "é".repeat(MAX_CHARS - 1)))
        );
    }
}
