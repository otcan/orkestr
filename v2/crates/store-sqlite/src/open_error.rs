use crate::{store_diagnostics, StoreError};
use std::any::Any;

pub(super) type OpenResult<T> = Result<T, OpenError>;

/// Keep the reason for retrying until the startup policy has made its decision.
#[derive(Debug)]
pub(super) enum OpenError {
    Transient,
    Refused(StoreError),
}

impl OpenError {
    pub(super) fn db(error: impl Any) -> Self {
        Self::from_source(error, concat!(module_path!(), "::db"))
    }

    pub(super) fn from_source(error: impl Any, site: &'static str) -> Self {
        match store_diagnostics::record_unavailable(&error, site) {
            "busy" | "locked" | "pool_timeout" => Self::Transient,
            _ => Self::Refused(StoreError::Unavailable),
        }
    }

    pub(super) fn into_store_error(self) -> StoreError {
        match self {
            Self::Transient => StoreError::Unavailable,
            Self::Refused(error) => error,
        }
    }
}

impl From<StoreError> for OpenError {
    fn from(error: StoreError) -> Self {
        Self::Refused(error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store_diagnostics::SqliteCode;
    use sqlx::{migrate::MigrateError, Error};
    use std::io;

    #[test]
    fn contention_and_pool_timeout_are_retryable() {
        for code in [5, 6, 517, 262] {
            assert!(matches!(
                OpenError::db(SqliteCode(code)),
                OpenError::Transient
            ));
        }
        assert!(matches!(
            OpenError::db(Error::PoolTimedOut),
            OpenError::Transient
        ));
        assert!(matches!(
            OpenError::db(MigrateError::Execute(Error::PoolTimedOut)),
            OpenError::Transient
        ));
    }

    #[test]
    fn permanent_failures_keep_their_public_results() {
        for code in [8, 10, 11, 14, 19, 26] {
            assert!(matches!(
                OpenError::db(SqliteCode(code)),
                OpenError::Refused(StoreError::Unavailable)
            ));
        }
        for error in [
            Error::PoolClosed,
            Error::Io(io::ErrorKind::PermissionDenied.into()),
        ] {
            assert!(matches!(
                OpenError::db(error),
                OpenError::Refused(StoreError::Unavailable)
            ));
        }
        for error in [StoreError::Invalid, StoreError::Unavailable] {
            assert!(matches!(OpenError::from(error), OpenError::Refused(_)));
        }
    }
}
