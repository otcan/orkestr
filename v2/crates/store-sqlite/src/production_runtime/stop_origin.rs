//! Durable Stop provenance in the existing cancellation request key.
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StopMode {
    Hold,
    PreserveQueue,
    Platform,
    ReleaseTrain,
}

// Public request keys exclude '/'. Keep the caller's key intact after the
// prefix so existing and new receipts can both replay without a migration.
const RELEASE_TRAIN: &str = "release_train/";
const PLATFORM: &str = "platform/";
const GUARDED_STOP: &str = "guarded_stop/";

pub(super) fn recorded_key(key: &str, mode: StopMode) -> Cow<'_, str> {
    match mode {
        StopMode::ReleaseTrain => format!("{RELEASE_TRAIN}{key}").into(),
        StopMode::Platform => format!("{PLATFORM}{key}").into(),
        StopMode::Hold | StopMode::PreserveQueue => key.into(),
    }
}

pub(super) fn request_key(recorded: &str) -> &str {
    recorded
        .strip_prefix(RELEASE_TRAIN)
        .or_else(|| recorded.strip_prefix(PLATFORM))
        .or_else(|| recorded.strip_prefix(GUARDED_STOP))
        .unwrap_or(recorded)
}

pub(super) fn platform_cut(key: &str) -> bool {
    key.starts_with(RELEASE_TRAIN) || key.starts_with(PLATFORM)
}

/// SQL twin of [`platform_cut`] for a `production_cancellations` row aliased
/// `sc`. GLOB, not LIKE: LIKE's `_` would match any character.
pub(crate) const PLATFORM_CUT_SQL: &str =
    "(sc.request_key GLOB 'release_train/*' OR sc.request_key GLOB 'platform/*')";

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_proven_platform_cuts_can_release_cross_run_holds() {
        let legacy = "release-0123456789ab-00000000-0000-4000-8000-000000000001";
        for key in [
            legacy,
            "execution-window-work-deadline",
            "isolated-runtime-shutdown",
            "execution-run-budget-expired",
        ] {
            assert!(!platform_cut(key));
            assert!(!platform_cut(&recorded_key(key, StopMode::Hold)));
            assert!(!platform_cut(&recorded_key(key, StopMode::PreserveQueue)));
            let internal = recorded_key(key, StopMode::Platform);
            assert!(platform_cut(&internal));
            assert_eq!(request_key(&internal), key);
        }
        let release = recorded_key("synthetic-release", StopMode::ReleaseTrain);
        assert!(platform_cut(&release));
        assert_eq!(request_key(&release), "synthetic-release");
    }

    #[tokio::test]
    async fn sql_twin_decides_like_platform_cut() {
        let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let statement = format!("SELECT {PLATFORM_CUT_SQL} FROM (SELECT ? AS request_key) sc");
        for key in [
            "owner-stop",
            "isolated-runtime-shutdown",
            "release-0123456789ab-00000000-0000-4000-8000-000000000001",
            "guarded_stop/owner-stop",
            "platform/isolated-runtime-shutdown",
            "release_train/synthetic-release",
            "releaseXtrain/synthetic-release",
            "Platform/isolated-runtime-shutdown",
            "x-platform/isolated-runtime-shutdown",
            "platform",
        ] {
            let cut: i64 = sqlx::query_scalar(&statement)
                .bind(key)
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(cut != 0, platform_cut(key), "{key}");
        }
        pool.close().await;
    }
}
