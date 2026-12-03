//! The window's work deadline, told to the Deep turn it bounds (ORK-860).
//!
//! A window stops a still-running Deep turn at its work deadline. The turn
//! could not know that time, so long host tools started near the end were cut
//! and their results lost (2026-12-02: a PR merge cut mid-work at a 4-hour
//! window deadline). A Deep turn inside a window now ends its input with one
//! closed line: the absolute deadline (UTC) and the minutes left when Core
//! dispatched it. Both inputs come from the dispatch, so every rendering of
//! the same turn (broker validation, native write, retry) is identical.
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

/// Room kept free in the text for a capacity retry's own note (`capacity.rs`
/// prepends it to this same input), so the line never pushes a retry over.
const RETRY_RESERVE: usize = 1024;
/// Largest JSON-escaped input this line may join: the 64 KiB broker frame
/// keeps at least 16 KiB for its envelope (`containment/framing.rs`).
const ESCAPED_MAX: usize = 48 * 1024;

/// `text` with the deadline line appended, only when the result still fits
/// `max` bytes plus a retry's note, and its escaped form stays well inside the
/// broker frame. Otherwise the input is unchanged, exactly as before.
pub(crate) fn with_line(text: String, deadline_ms: i64, now_ms: i64, max: usize) -> String {
    let Some(line) = line(deadline_ms, now_ms) else {
        return text;
    };
    let joined = format!("{text}\n\n{line}");
    let escaped = serde_json::to_string(&joined).map_or(usize::MAX, |s| s.len());
    if joined.len() + RETRY_RESERVE > max || escaped > ESCAPED_MAX {
        return text;
    }
    joined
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
        // A capacity retry's note must still fit after the line.
        let near = "x".repeat(32_768 - 1024 - 200);
        assert_eq!(
            with_line(near.clone(), DEADLINE, DEADLINE - 600_000, 32_768),
            near
        );
        // Text that escapes large (6 bytes per control character) never gets the line.
        let escapes = "\u{1}".repeat(9_000);
        assert_eq!(
            with_line(escapes.clone(), DEADLINE, DEADLINE - 600_000, 32_768),
            escapes
        );
    }
}
