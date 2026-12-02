//! The window's work deadline, told to the Deep turn it bounds (ORK-860).
//!
//! A window stops a still-running Deep turn at its work deadline. The turn
//! could not know that time, so long host tools started near the end were cut
//! and their results lost (2026-12-02: a PR merge cut mid-work at a 4-hour
//! window deadline). A Deep turn inside a window now ends its input with one
//! closed line: the absolute deadline (UTC) and the minutes left at turn start.
//! Context only: nothing here changes, extends or enforces the deadline.

/// One line for a turn started at `now_ms` in a window whose work ends at
/// `deadline_ms`; none once the deadline has passed.
pub(crate) fn line(deadline_ms: i64, now_ms: i64) -> Option<String> {
    if deadline_ms <= now_ms {
        return None;
    }
    let seconds = deadline_ms.div_euclid(1000);
    let (hour, minute) = (
        seconds.rem_euclid(86_400) / 3_600,
        seconds.rem_euclid(3_600) / 60,
    );
    let minutes = (deadline_ms - now_ms) / 60_000;
    let left = match minutes {
        0 => "less than a minute".to_owned(),
        1 => "about 1 minute".to_owned(),
        n => format!("about {n} minutes"),
    };
    Some(format!(
        "[Orkestr window: this turn must finish by {hour:02}:{minute:02} UTC ({left} from now). \
         The window then stops the turn; results of host tools still running at that point never \
         reach it. Start long work only if it can return in time, and otherwise say what is left.]"
    ))
}

/// `text` with the deadline line appended, when it still fits `max` bytes.
pub(crate) fn with_line(text: String, deadline_ms: i64, now_ms: i64, max: usize) -> String {
    match line(deadline_ms, now_ms) {
        Some(line) if text.len() + 2 + line.len() <= max => format!("{text}\n\n{line}"),
        _ => text,
    }
}

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEADLINE: i64 = 1_796_218_231_000; // 2026-12-02T13:30:31Z

    #[test]
    fn the_line_names_the_absolute_deadline_and_the_minutes_left() {
        let line = line(DEADLINE, DEADLINE - 14 * 60_000 - 30_000).unwrap();
        assert!(line.starts_with(
            "[Orkestr window: this turn must finish by 13:30 UTC (about 14 minutes from now)."
        ));
        assert!(line.ends_with(']') && !line.contains('\n'));
        assert!(line.contains("never reach it"));
    }

    #[test]
    fn short_long_and_past_deadlines() {
        assert!(line(DEADLINE, DEADLINE - 90_000)
            .unwrap()
            .contains("(about 1 minute from now)"));
        assert!(line(DEADLINE, DEADLINE - 20_000)
            .unwrap()
            .contains("(less than a minute from now)"));
        assert!(line(DEADLINE, DEADLINE - 4 * 3_600_000)
            .unwrap()
            .contains("(about 240 minutes from now)"));
        assert_eq!(line(DEADLINE, DEADLINE), None);
        assert_eq!(line(DEADLINE, DEADLINE + 1), None);
    }

    #[test]
    fn the_line_follows_the_turn_text_and_never_overflows_the_input_bound() {
        let text = with_line("hello".into(), DEADLINE, DEADLINE - 600_000, 32_768);
        assert!(text.starts_with("hello\n\n[Orkestr window: this turn must finish by 13:30 UTC"));
        assert_eq!(
            with_line("hello".into(), DEADLINE, DEADLINE + 1, 32_768),
            "hello"
        );
        let full = "x".repeat(32_700);
        assert_eq!(
            with_line(full.clone(), DEADLINE, DEADLINE - 600_000, 32_768),
            full
        );
    }
}
