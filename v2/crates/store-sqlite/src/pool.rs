use crate::{
    store_diagnostics::{self, EvictionReason},
    ChangeFeed,
};
use sqlx::{
    sqlite::{SqlitePoolOptions, SqliteTransactionManager},
    SqliteConnection, TransactionManager,
};

pub(crate) fn options(changes: &ChangeFeed) -> SqlitePoolOptions {
    let hooks = changes.clone();
    SqlitePoolOptions::new()
        .max_connections(6)
        .after_connect(move |connection, _| {
            let hooks = hooks.clone();
            Box::pin(async move { hooks.install(connection).await })
        })
        // The transaction probe already verifies that the worker responds.
        .test_before_acquire(false)
        .before_acquire(|connection, _| Box::pin(reusable(connection)))
        .after_release(|connection, _| Box::pin(reusable(connection)))
}

async fn reusable(connection: &mut SqliteConnection) -> Result<bool, sqlx::Error> {
    // The worker processes earlier commands first, including rollback queued by
    // Transaction::drop. Reading the depth before that could evict healthy connections.
    let in_transaction = connection.in_transaction().await.inspect_err(|error| {
        store_diagnostics::unavailable(error, concat!(module_path!(), "::reusable"));
    });
    let depth = SqliteTransactionManager::get_transaction_depth(connection);
    let reason = match (in_transaction, depth) {
        (Ok(true), _) => EvictionReason::InTransaction,
        (_, 1..) => EvictionReason::DepthNonzero,
        (result, 0) => return result.map(|_| true),
    };
    store_diagnostics::connection_evicted(reason);
    Ok(false)
}

#[cfg(test)]
mod tests;
