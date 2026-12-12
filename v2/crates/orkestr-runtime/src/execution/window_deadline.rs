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
//!
//! The window's writer extends the deadline while its turn works, up to the
//! window's lifetime ceiling. When the writer reports that ceiling the line
//! names both: the current deadline alone can be seconds away for an input
//! that joins an idle window, and such a turn gave up (2026-12-03).

/// The window's current work deadline and, when the writer can still extend
/// it while the turn works, how far (both Unix ms).
#[derive(Clone, Copy)]
pub(crate) struct Deadline {
    pub(crate) current_ms: i64,
    pub(crate) ceiling_ms: Option<i64>,
}

fn clock(ms: i64) -> String {
    let seconds = ms.div_euclid(1000);
    format!(
        "{:02}:{:02} UTC",
        seconds.rem_euclid(86_400) / 3_600,
        seconds.rem_euclid(3_600) / 60
    )
}

fn left(ms: i64, now_ms: i64) -> String {
    match (ms - now_ms) / 60_000 {
        0 => "less than a minute".to_owned(),
        1 => "about 1 minute".to_owned(),
        n => format!("about {n} minutes"),
    }
}

/// One line for a turn started at `now_ms`; none once the current deadline
/// has passed.
pub(crate) fn line(deadline: Deadline, now_ms: i64) -> Option<String> {
    let current = deadline.current_ms;
    if current <= now_ms {
        return None;
    }
    let bound = match deadline.ceiling_ms.filter(|ceiling| *ceiling > current) {
        Some(ceiling) => format!(
            "while this turn works, the window extends its deadline in steps up to {} ({} from \
             now). Its current deadline is {} ({} from now) and applies only if an extension is \
             refused.",
            clock(ceiling),
            left(ceiling, now_ms),
            clock(current),
            left(current, now_ms)
        ),
        None => format!(
            "this turn must finish by {} ({} from now).",
            clock(current),
            left(current, now_ms)
        ),
    };
    Some(format!(
        "[Orkestr window: {bound} The window then stops the turn; results of host tools still \
         running at that point never reach it. Start long work only if it can return in time, \
         and otherwise say what is left.]"
    ))
}

/// Room kept free in the text for a capacity retry's own note (`capacity.rs`
/// prepends it to this same input), so the line never pushes a retry over.
pub(super) const RETRY_RESERVE: usize = 1024;
/// Largest JSON-escaped input this line may join: the 64 KiB broker frame
/// keeps at least 16 KiB for its envelope (`containment/framing.rs`).
pub(super) const ESCAPED_MAX: usize = 48 * 1024;

/// `text` with the deadline line appended, only when the result still fits
/// `max` bytes plus a retry's note, and its escaped form stays well inside the
/// broker frame. Otherwise the input is unchanged, exactly as before.
pub(crate) fn with_line(text: String, deadline: Deadline, now_ms: i64, max: usize) -> String {
    let Some(line) = line(deadline, now_ms) else {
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

    fn fixed(current_ms: i64) -> Deadline {
        Deadline {
            current_ms,
            ceiling_ms: None,
        }
    }

    #[test]
    fn the_line_names_the_absolute_deadline_and_the_minutes_left() {
        let line = line(fixed(DEADLINE), DEADLINE - 14 * 60_000 - 30_000).unwrap();
        assert!(line.starts_with(
            "[Orkestr window: this turn must finish by 13:30 UTC (about 14 minutes from now)."
        ));
        assert!(line.ends_with(']') && !line.contains('\n'));
        assert!(line.contains("never reach it"));
    }

    #[test]
    fn short_long_and_past_deadlines() {
        assert!(line(fixed(DEADLINE), DEADLINE - 90_000)
            .unwrap()
            .contains("(about 1 minute from now)"));
        assert!(line(fixed(DEADLINE), DEADLINE - 20_000)
            .unwrap()
            .contains("(less than a minute from now)"));
        assert!(line(fixed(DEADLINE), DEADLINE - 4 * 3_600_000)
            .unwrap()
            .contains("(about 240 minutes from now)"));
        assert_eq!(line(fixed(DEADLINE), DEADLINE), None);
        assert_eq!(line(fixed(DEADLINE), DEADLINE + 1), None);
    }

    #[test]
    fn a_turn_joining_an_idle_window_learns_how_far_extension_reaches() {
        // 2026-12-03: dispatched 12 s before the current deadline, 30 minutes
        // before the window's ceiling.
        let deadline = Deadline {
            current_ms: DEADLINE,
            ceiling_ms: Some(DEADLINE + 30 * 60_000),
        };
        let line = line(deadline, DEADLINE - 12_000).unwrap();
        assert!(line.starts_with(
            "[Orkestr window: while this turn works, the window extends its deadline in steps up \
             to 14:00 UTC (about 30 minutes from now). Its current deadline is 13:30 UTC (less \
             than a minute from now) and applies only if an extension is refused."
        ));
        assert!(line.ends_with(']') && !line.contains('\n'));
        // Synthetic providers treat "hold" as a long-turn command.
        assert!(!line.contains("hold"));
        // A ceiling not after the current deadline adds nothing.
        let same = Deadline {
            current_ms: DEADLINE,
            ceiling_ms: Some(DEADLINE),
        };
        assert_eq!(
            super::line(same, DEADLINE - 600_000),
            super::line(fixed(DEADLINE), DEADLINE - 600_000)
        );
        // Past the current deadline the window is already stopping the turn.
        assert_eq!(super::line(deadline, DEADLINE), None);
    }

    #[test]
    fn the_line_follows_the_turn_text_and_never_overflows_the_input_bound() {
        let text = with_line("hello".into(), fixed(DEADLINE), DEADLINE - 600_000, 32_768);
        assert!(text.starts_with("hello\n\n[Orkestr window: this turn must finish by 13:30 UTC"));
        assert_eq!(
            with_line("hello".into(), fixed(DEADLINE), DEADLINE + 1, 32_768),
            "hello"
        );
        let full = "x".repeat(32_700);
        assert_eq!(
            with_line(full.clone(), fixed(DEADLINE), DEADLINE - 600_000, 32_768),
            full
        );
        // A capacity retry's note must still fit after the line.
        let near = "x".repeat(32_768 - 1024 - 200);
        assert_eq!(
            with_line(near.clone(), fixed(DEADLINE), DEADLINE - 600_000, 32_768),
            near
        );
        // Text that escapes large (6 bytes per control character) never gets the line.
        let escapes = "\u{1}".repeat(9_000);
        assert_eq!(
            with_line(escapes.clone(), fixed(DEADLINE), DEADLINE - 600_000, 32_768),
            escapes
        );
    }
}
