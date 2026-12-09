use sqlx::{error::DatabaseError, migrate::MigrateError, sqlite::SqliteError, Error};
use std::{
    any::Any,
    collections::HashMap,
    io,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Keys are limited to the error classes and eviction reasons defined here.
fn should_log(key: &'static str) -> bool {
    static LAST: LazyLock<Mutex<HashMap<&'static str, Instant>>> = LazyLock::new(Mutex::default);
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    allow_log(&mut last, key, Instant::now())
}

fn allow_log(last: &mut HashMap<&'static str, Instant>, key: &'static str, now: Instant) -> bool {
    if last
        .get(key)
        .is_some_and(|previous| now.duration_since(*previous) < LOG_INTERVAL)
    {
        return false;
    }
    last.insert(key, now);
    true
}

pub(crate) enum EvictionReason {
    InTransaction,
    DepthNonzero,
}

pub(crate) fn connection_evicted(reason: EvictionReason) {
    let reason = match reason {
        EvictionReason::InTransaction => "in_transaction",
        EvictionReason::DepthNonzero => "depth_nonzero",
    };
    if should_log(reason) {
        eprintln!("ALERT orkestr-v2-server store_connection_evicted reason={reason}");
    }
}

pub(crate) fn coordinator_input_retired(conversation: &crate::ConversationId) {
    if should_log("coordinator_attached") {
        eprintln!("orkestr-v2-server owner_input_retired reason=coordinator_attached conversation={conversation}");
    }
}

#[cfg(unix)]
pub(crate) fn coordinator_pin_invalid() {
    if should_log("coordinator_pin_invalid") {
        eprintln!("orkestr-v2-server coordinator_pin_invalid (requires a numeric heartbeat_uid)");
    }
}

pub(crate) fn unavailable(error: &dyn Any, site: &'static str) {
    let (class, sqlite_code) = classify(error);
    if should_log(class) {
        eprintln!("{}", unavailable_line(class, sqlite_code, site));
    }
}

fn unavailable_line(class: &'static str, sqlite_code: Option<u32>, site: &'static str) -> String {
    let sqlite_code = sqlite_code.map_or_else(|| "none".into(), |code| code.to_string());
    format!("ALERT orkestr-v2-server store_unavailable class={class} sqlite_code={sqlite_code} site={site}")
}

fn classify(error: &dyn Any) -> (&'static str, Option<u32>) {
    if let Some(error) = error.downcast_ref::<Error>() {
        return classify_sqlx(error);
    }
    if let Some(error) = error.downcast_ref::<MigrateError>() {
        return classify_migration(error);
    }
    if error.is::<io::Error>() {
        return ("Io", None);
    }
    ("Other", None)
}

fn classify_sqlx(error: &Error) -> (&'static str, Option<u32>) {
    let class = match error {
        Error::Database(error) => {
            let code = error
                .try_downcast_ref::<SqliteError>()
                .and_then(DatabaseError::code)
                .and_then(|code| code.parse().ok());
            return ("Database", code);
        }
        Error::Migrate(error) => return classify_migration(error),
        Error::Configuration(_) => "Configuration",
        Error::InvalidArgument(_) => "InvalidArgument",
        Error::Io(_) => "Io",
        Error::Tls(_) => "Tls",
        Error::Protocol(_) => "Protocol",
        Error::RowNotFound => "RowNotFound",
        Error::TypeNotFound { .. } => "TypeNotFound",
        Error::ColumnIndexOutOfBounds { .. } => "ColumnIndexOutOfBounds",
        Error::ColumnNotFound(_) => "ColumnNotFound",
        Error::ColumnDecode { .. } => "ColumnDecode",
        Error::Encode(_) => "Encode",
        Error::Decode(_) => "Decode",
        Error::AnyDriverError(_) => "AnyDriverError",
        Error::PoolTimedOut => "PoolTimedOut",
        Error::PoolClosed => "PoolClosed",
        Error::WorkerCrashed => "WorkerCrashed",
        Error::InvalidSavePointStatement => "InvalidSavePointStatement",
        Error::BeginFailed => "BeginFailed",
        _ => "Other",
    };
    (class, None)
}

fn classify_migration(error: &MigrateError) -> (&'static str, Option<u32>) {
    match error {
        MigrateError::Execute(error) | MigrateError::ExecuteMigration(error, _) => {
            classify_sqlx(error)
        }
        _ => ("Migrate", None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation_resources::tests_settings::Case;

    fn line(error: &dyn Any) -> String {
        let (class, code) = classify(error);
        unavailable_line(class, code, "test_site")
    }

    #[test]
    fn alerts_are_rate_limited_per_class() {
        let mut last = HashMap::new();
        let now = Instant::now();
        assert!(allow_log(&mut last, "Database", now));
        let almost = now + Duration::from_secs(9);
        assert!(!allow_log(&mut last, "Database", almost));
        assert!(allow_log(&mut last, "PoolClosed", almost));
        assert!(allow_log(
            &mut last,
            "Database",
            now + Duration::from_secs(10)
        ));
    }

    #[test]
    fn unavailable_class_omits_error_payloads() {
        assert_eq!(
            line(&Error::Protocol("fixture SQL and row data".into())),
            "ALERT orkestr-v2-server store_unavailable class=Protocol sqlite_code=none site=test_site"
        );
        assert_eq!(
            line(&Error::Io(io::Error::other("/fixture/private.sqlite3"))),
            "ALERT orkestr-v2-server store_unavailable class=Io sqlite_code=none site=test_site"
        );
        for (error, expected) in [
            (Error::PoolTimedOut, "PoolTimedOut"),
            (Error::PoolClosed, "PoolClosed"),
            (Error::WorkerCrashed, "WorkerCrashed"),
            (
                Error::InvalidSavePointStatement,
                "InvalidSavePointStatement",
            ),
            (Error::BeginFailed, "BeginFailed"),
        ] {
            assert_eq!(classify(&error), (expected, None));
        }
    }

    #[tokio::test]
    async fn unavailable_class_preserves_extended_sqlite_code() {
        let case = Case::new().await;
        let error = sqlx::query("INSERT INTO auth_sessions SELECT * FROM auth_sessions")
            .execute(&case.store.pool)
            .await
            .unwrap_err();
        assert_eq!(
            line(&MigrateError::Execute(error)),
            "ALERT orkestr-v2-server store_unavailable class=Database sqlite_code=1555 site=test_site"
        );
        case.finish().await;
    }
}
