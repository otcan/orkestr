//! Durable Stop provenance in the existing cancellation request key.
use orkestr_v2_contracts::RunId;
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StopMode {
    Hold,
    PreserveQueue,
    ReleaseTrain,
}

// Public request keys exclude '/'. Keep the caller's key intact after the
// prefix so existing and new receipts can both replay without a migration.
const RELEASE_TRAIN: &str = "release_train/";
const GUARDED_STOP: &str = "guarded_stop/";

pub(super) fn recorded_key<'a>(
    key: &'a str,
    run: &RunId,
    guarded: bool,
    mode: StopMode,
) -> Cow<'a, str> {
    if mode == StopMode::ReleaseTrain {
        format!("{RELEASE_TRAIN}{key}").into()
    } else if guarded && legacy_release(key, &run.to_string()) {
        // A new ordinary Stop cannot opt into the legacy key convention.
        format!("{GUARDED_STOP}{key}").into()
    } else {
        key.into()
    }
}

pub(super) fn request_key(recorded: &str) -> &str {
    recorded
        .strip_prefix(RELEASE_TRAIN)
        .or_else(|| recorded.strip_prefix(GUARDED_STOP))
        .unwrap_or(recorded)
}

fn legacy_release(key: &str, run: &str) -> bool {
    key.strip_prefix("release-")
        .and_then(|tail| tail.strip_suffix(run))
        .and_then(|head| head.strip_suffix('-'))
        .is_some_and(|head| {
            (7..=40).contains(&head.len()) && head.bytes().all(|b| b.is_ascii_hexdigit())
        })
}

pub(super) fn platform_cut(guarded: bool, key: &str, run: &str) -> bool {
    key.starts_with(RELEASE_TRAIN)
        || if guarded {
            legacy_release(key, run)
        } else {
            matches!(
                key,
                "execution-window-work-deadline" | "isolated-runtime-shutdown"
            )
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn only_proven_platform_cuts_can_release_cross_run_holds() {
        let run = RunId(Uuid::new_v4());
        let id = run.to_string();
        let legacy = format!("release-0123456789ab-{id}");
        for key in [
            "execution-window-work-deadline",
            "isolated-runtime-shutdown",
        ] {
            assert!(platform_cut(false, key, &id));
            assert!(!platform_cut(true, key, &id));
        }
        assert!(platform_cut(true, &legacy, &id));
        assert!(!platform_cut(true, &legacy, &Uuid::new_v4().to_string()));
        assert!(!platform_cut(true, "release-db-synthetic", &id));
        assert!(!platform_cut(false, "execution-run-budget-expired", &id));
        let owner = recorded_key(&legacy, &run, true, StopMode::Hold);
        assert!(!platform_cut(true, &owner, &id));
        assert_eq!(request_key(&owner), legacy);
        let release = recorded_key("synthetic-release", &run, true, StopMode::ReleaseTrain);
        assert!(platform_cut(true, &release, &id));
        assert_eq!(request_key(&release), "synthetic-release");
    }
}
