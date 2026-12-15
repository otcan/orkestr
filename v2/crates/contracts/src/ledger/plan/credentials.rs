//! Reject the same high-signal credential families as the broker projection.

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, 'İ' | 'ı' | 'ſ' | 'K')
}

fn word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

pub(super) fn contains_credential(label: &str) -> bool {
    if label.match_indices("-----BEGIN ").any(|(offset, prefix)| {
        let body = &label[offset + prefix.len()..];
        body.match_indices("PRIVATE KEY").any(|(key, marker)| {
            let (kind, suffix) = (&body[..key], &body[key + marker.len()..]);
            kind.bytes().all(|c| c.is_ascii_uppercase() || c == b' ')
                && (suffix.starts_with("-----") || suffix.starts_with(" BLOCK-----"))
        })
    }) {
        return true;
    }
    let lower = label.to_ascii_lowercase();
    let mut previous_is_word = false;
    for (offset, c) in lower.char_indices() {
        let is_word = word_char(c);
        if is_word && !previous_is_word && credential_at_word_start(&lower[offset..]) {
            return true;
        }
        previous_is_word = is_word;
    }
    false
}

fn credential_at_word_start(text: &str) -> bool {
    if text.starts_with("secret://") {
        return true;
    }
    if let Some(after) = text.strip_prefix("bearer") {
        let token =
            after.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '\x1c'..='\x1f'));
        if token.len() != after.len()
            && token
                .bytes()
                .take(8)
                .filter(|c| c.is_ascii_alphanumeric() || b"._~+/-".contains(c))
                .count()
                == 8
        {
            return true;
        }
    }
    // Prefix, minimum body length, and extra allowed body characters.
    const FORMATS: &[(&str, usize, &str)] = &[
        ("sk-", 20, "_-"),
        ("ghp_", 36, ""),
        ("gho_", 36, ""),
        ("ghu_", 36, ""),
        ("ghs_", 36, ""),
        ("ghr_", 36, ""),
        ("github_pat_", 60, "_"),
        ("akia", 16, ""),
        ("asia", 16, ""),
        ("gocspx-", 10, "_-"),
        ("aiza", 30, "_-"),
        ("xoxb-", 12, "-"),
        ("xoxa-", 12, "-"),
        ("xoxp-", 12, "-"),
        ("xoxr-", 12, "-"),
        ("xoxs-", 12, "-"),
        ("ya29.", 20, "_-"),
    ];
    FORMATS.iter().any(|&(prefix, min_len, extra)| {
        text.strip_prefix(prefix).is_some_and(|body| {
            body.chars()
                .take_while(|&c| token_char(c) || extra.contains(c))
                .take(min_len)
                .count()
                == min_len
        })
    })
}
