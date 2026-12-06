//! Display-only V1 inventory. Lease and ownership checks call V1 directly.
use crate::{desktop_broker::Broker, desktop_inventory_http, observability};
use orkestr_v2_contracts::DesktopResource;
use std::{
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{sync::watch, time::Instant};

const FRESH: Duration = Duration::from_secs(8);
const MAX_AGE: Duration = Duration::from_secs(60);

pub(crate) struct Sample {
    pub(crate) resources: Vec<DesktopResource>,
    pub(crate) observed_at_ms: i64,
    observed: Instant,
    generation: u64,
}

type Refresh = watch::Receiver<Option<Result<Arc<Sample>, ()>>>;

#[derive(Default)]
pub(crate) struct InventoryCache(Mutex<State>);

#[derive(Default)]
struct State {
    sample: Option<Arc<Sample>>,
    refresh: Option<Refresh>,
    generation: u64,
}

impl InventoryCache {
    pub(crate) fn invalidate(&self) {
        let mut state = self.0.lock().unwrap();
        state.generation = state.generation.wrapping_add(1);
        state.sample = None;
    }

    pub(crate) fn is_current(&self, sample: &Sample) -> bool {
        let state = self.0.lock().unwrap();
        state.generation == sample.generation && sample.observed.elapsed() < MAX_AGE
    }

    pub(crate) async fn read(
        broker: &Arc<Broker>,
        refresh_now: bool,
    ) -> Result<Arc<Sample>, crate::Error> {
        let cache = &broker.inventory;
        loop {
            let (mut refresh, generation) = {
                let mut state = cache.0.lock().unwrap();
                let sample = state
                    .sample
                    .as_ref()
                    .filter(|s| !refresh_now && s.observed.elapsed() < MAX_AGE);
                if let Some(sample) = sample.filter(|s| s.observed.elapsed() < FRESH) {
                    return Ok(sample.clone());
                }
                let stale = sample.cloned();
                let generation = state.generation;
                let refresh = state
                    .refresh
                    .get_or_insert_with(|| {
                        let (result, receiver) = watch::channel(None);
                        let broker = Arc::clone(broker);
                        let context = stale.is_none().then(observability::current).flatten();
                        // Own the refresh independently of any request's deadline.
                        tokio::spawn(async move {
                            let fetched =
                                observability::scoped(context, fetch(&broker, generation)).await;
                            let mut state = broker.inventory.0.lock().unwrap();
                            // A read begun before a mutation cannot refill the cache.
                            let value = if state.generation == generation {
                                if let Ok(sample) = &fetched {
                                    state.sample = Some(sample.clone());
                                }
                                Some(fetched)
                            } else {
                                None
                            };
                            state.refresh = None;
                            result.send_replace(value);
                        });
                        receiver
                    })
                    .clone();
                if let Some(sample) = stale {
                    return Ok(sample);
                }
                (refresh, generation)
            };
            // A closed channel with no result means the refresh crossed an
            // invalidation. Retry in the new generation.
            let value = refresh
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|v| v.clone());
            if cache.0.lock().unwrap().generation == generation {
                match value {
                    Some(Ok(sample)) if sample.observed.elapsed() < MAX_AGE => return Ok(sample),
                    Some(Err(())) => return Err(desktop_inventory_http::unavailable()),
                    _ => {}
                }
            }
        }
    }
}

async fn fetch(broker: &Broker, generation: u64) -> Result<Arc<Sample>, ()> {
    let (status, value) = broker
        .read("/api/browser-sessions?inventory=owner", 1024 * 1024)
        .await
        .map_err(|_| ())?;
    if status != 200 {
        return Err(());
    }
    let resources = desktop_inventory_http::project(&value).map_err(|_| ())?;
    let observed_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?
        .as_millis() as i64;
    Ok(Arc::new(Sample {
        resources,
        observed_at_ms,
        observed: Instant::now(),
        generation,
    }))
}

/// Invalidate on completion, including an uncertain response or a dropped
/// request. A concurrent inventory refresh may have seen the old V1 state.
pub(crate) struct InvalidateOnDrop<'a>(pub(crate) &'a InventoryCache);

impl Drop for InvalidateOnDrop<'_> {
    fn drop(&mut self) {
        self.0.invalidate();
    }
}

pub(crate) fn mutates_inventory(method: &str, path: &str) -> bool {
    if method != "POST" {
        return false;
    }
    let mut parts = path.split('/');
    matches!(
        (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next()
        ),
        (
            Some(""),
            Some("api"),
            Some("browsers"),
            Some(_),
            Some("start" | "stop" | "restart"),
            None
        ) | (
            Some(""),
            Some("api"),
            Some("desktops"),
            Some(_),
            Some("acquire" | "release" | "share" | "share-if-absent"),
            None
        ) | (
            Some(""),
            Some("api"),
            Some("desktop-shares"),
            Some(_),
            Some("revoke"),
            None
        )
    )
}

#[cfg(test)]
#[path = "desktop_inventory_cache_tests.rs"]
mod tests;
