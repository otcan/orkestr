use sqlx::{error::DatabaseError, migrate::MigrateError, sqlite::SqliteError, Error};
use std::{
    any::Any,
    collections::HashMap,
    io,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const LOG_INTERVAL: Duration = Duration::from_secs(10);

/// Boundaries that turn store errors into startup or runtime refusals.
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
pub enum Operation {
    Startup,
    ManagedRunOpen,
    ManagedRenewal,
    ManagedLaunch,
    WorkspaceReattach,
    #[cfg(test)]
    PreflightCurrentOpen,
}

impl Operation {
    fn label(self) -> &'static str {
        match self {
            Self::Startup => "startup",
            Self::ManagedRunOpen => "managed_run_open",
            Self::ManagedRenewal => "managed_renewal",
            Self::ManagedLaunch => "managed_launch",
            Self::WorkspaceReattach => "workspace_reattach",
            #[cfg(test)]
            Self::PreflightCurrentOpen => "preflight_current_open",
        }
    }

    pub async fn scope<T>(self, action: impl std::future::Future<Output = T>) -> T {
        OPERATION.scope(self, action).await
    }

    pub fn sync_scope<T>(self, action: impl FnOnce() -> T) -> T {
        OPERATION.sync_scope(self, action)
    }
}

tokio::task_local! {
    static OPERATION: Operation;
}

pub(crate) fn operation() -> Option<Operation> {
    OPERATION.try_with(|operation| *operation).ok()
}

type LogKey = (&'static str, Option<Operation>);

/// Keys are limited to the error classes and eviction reasons defined here.
fn should_log(class: &'static str, operation: Option<Operation>) -> bool {
    static LAST: LazyLock<Mutex<HashMap<LogKey, Instant>>> = LazyLock::new(Mutex::default);
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    allow_log(&mut last, (class, operation), Instant::now())
}

fn allow_log(last: &mut HashMap<LogKey, Instant>, key: LogKey, now: Instant) -> bool {
    if last
        .get(&key)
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
    if should_log(reason, None) {
        eprintln!("ALERT orkestr-v2-server store_connection_evicted reason={reason}");
    }
}

pub(crate) fn coordinator_input_retired(conversation: &crate::ConversationId) {
    if should_log("coordinator_attached", None) {
        eprintln!("orkestr-v2-server owner_input_retired reason=coordinator_attached conversation={conversation}");
    }
}

#[cfg(unix)]
pub(crate) fn coordinator_pin_invalid() {
    if should_log("coordinator_pin_invalid", None) {
        eprintln!("orkestr-v2-server coordinator_pin_invalid (requires a numeric heartbeat_uid)");
    }
}

pub(crate) fn unavailable(error: &dyn Any, site: &'static str) {
    record_unavailable(error, site);
}

pub(crate) fn record_unavailable(error: &dyn Any, site: &'static str) -> &'static str {
    let (class, sqlite_code) = classify(error);
    log_unavailable(class, sqlite_code, site);
    class
}

#[derive(Debug)]
pub(crate) struct SqliteCode(pub u32);

fn log_unavailable(class: &'static str, sqlite_code: Option<u32>, site: &'static str) {
    let operation = operation();
    if should_log(class, operation) {
        eprintln!("{}", unavailable_line(class, sqlite_code, site, operation));
    }
}

fn unavailable_line(
    class: &'static str,
    sqlite_code: Option<u32>,
    site: &'static str,
    operation: Option<Operation>,
) -> String {
    let sqlite_code = sqlite_code.map_or_else(|| "none".into(), |code| code.to_string());
    let operation = operation.map_or("none", Operation::label);
    format!("ALERT orkestr-v2-server store_unavailable class={class} sqlite_code={sqlite_code} site={site} operation={operation}")
}

fn classify_code(code: Option<u32>) -> (&'static str, Option<u32>) {
    let class = match code.map(|code| code & 0xff) {
        Some(5) => "busy",
        Some(6) => "locked",
        Some(10 | 14) => "io",      // IOERR or CANTOPEN
        Some(11 | 26) => "corrupt", // CORRUPT or NOTADB
        _ => "Database",
    };
    (class, code)
}

fn classify(error: &dyn Any) -> (&'static str, Option<u32>) {
    if let Some(error) = error.downcast_ref::<Error>() {
        return classify_sqlx(error);
    }
    if let Some(error) = error.downcast_ref::<MigrateError>() {
        return classify_migration(error);
    }
    if let Some(code) = error.downcast_ref::<SqliteCode>() {
        return classify_code(Some(code.0));
    }
    if error.is::<io::Error>() {
        return ("io", None);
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
            return classify_code(code);
        }
        Error::Migrate(error) => return classify_migration(error),
        Error::Configuration(_) => "Configuration",
        Error::InvalidArgument(_) => "InvalidArgument",
        Error::Io(_) => "io",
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
        Error::PoolTimedOut => "pool_timeout",
        Error::PoolClosed => "pool_closed",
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
        unavailable_line(class, code, "test_site", operation())
    }

    #[test]
    fn alerts_are_rate_limited_per_class_and_operation() {
        let mut last = HashMap::new();
        let now = Instant::now();
        let background = ("busy", None);
        let startup = ("busy", Some(Operation::Startup));
        assert!(allow_log(&mut last, background, now));
        let almost = now + Duration::from_secs(9);
        assert!(!allow_log(&mut last, background, almost));
        assert!(allow_log(&mut last, startup, almost));
        assert!(allow_log(&mut last, ("locked", None), almost));
        assert!(allow_log(
            &mut last,
            background,
            now + Duration::from_secs(10)
        ));
    }

    #[test]
    fn sqlite_busy_includes_extended_codes() {
        assert_eq!(classify_code(Some(5)), ("busy", Some(5)));
        assert_eq!(classify_code(Some(517)), ("busy", Some(517)));
    }

    #[test]
    fn sqlite_locked_includes_extended_codes() {
        assert_eq!(classify_code(Some(6)), ("locked", Some(6)));
        assert_eq!(classify_code(Some(262)), ("locked", Some(262)));
    }

    #[test]
    fn sqlite_corruption_includes_malformed_databases() {
        for code in [11, 267, 26] {
            assert_eq!(classify_code(Some(code)), ("corrupt", Some(code)));
        }
    }

    #[test]
    fn io_covers_sqlx_native_and_extended_sqlite_errors() {
        let io = || io::Error::other("/fixture/private.sqlite3");
        assert_eq!(classify(&io()), ("io", None));
        assert_eq!(classify(&Error::Io(io())), ("io", None));
        for code in [10, 522, 14] {
            assert_eq!(classify_code(Some(code)), ("io", Some(code)));
        }
    }

    #[test]
    fn pool_timeout_has_a_distinct_class() {
        assert_eq!(classify(&Error::PoolTimedOut), ("pool_timeout", None));
    }

    #[test]
    fn closed_pool_has_a_distinct_class() {
        assert_eq!(classify(&Error::PoolClosed), ("pool_closed", None));
    }

    #[tokio::test]
    async fn log_format_omits_error_payloads_and_names_scoped_operation() {
        let protocol = Error::Protocol("fixture SQL and row data".into());
        let message = Operation::Startup
            .scope(async {
                tokio::task::yield_now().await;
                line(&protocol)
            })
            .await;
        assert_eq!(
            message,
            "ALERT orkestr-v2-server store_unavailable class=Protocol sqlite_code=none site=test_site operation=startup"
        );
        let sync = Operation::ManagedRunOpen.sync_scope(|| line(&SqliteCode(517)));
        assert_eq!(
            sync,
            "ALERT orkestr-v2-server store_unavailable class=busy sqlite_code=517 site=test_site operation=managed_run_open"
        );
        assert!(operation().is_none());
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
            "ALERT orkestr-v2-server store_unavailable class=Database sqlite_code=1555 site=test_site operation=none"
        );
        case.finish().await;
    }
}
