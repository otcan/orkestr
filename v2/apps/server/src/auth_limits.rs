//! Independent admission budgets for bootstrap, password and service authentication.
//!
//! An admitted attempt reserves both an attempt and a failure. A successful
//! check returns the failure reservation, so concurrent checks cannot outrun
//! the failure ceiling. Refusals spend neither counter.
use super::*;
use axum::extract::{ConnectInfo, FromRequestParts};
use axum::http::request::Parts;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Mutex as SyncMutex, PoisonError};
use tokio::time::Instant;

#[derive(Clone, Copy)]
struct Rule {
    attempts: u32,
    attempt_window: Duration,
    failures: u32,
    failure_window: Duration,
}

impl Rule {
    fn work_only(self) -> Self {
        Self {
            failures: u32::MAX,
            failure_window: self.attempt_window,
            ..self
        }
    }
}

const MINUTE: Duration = Duration::from_secs(60);
const QUARTER_HOUR: Duration = Duration::from_secs(15 * 60);
const VERIFIED_SOURCE_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const CLIENT: Rule = Rule {
    attempts: 60,
    attempt_window: MINUTE,
    failures: 10,
    failure_window: QUARTER_HOUR,
};
const SOURCE: Rule = Rule {
    attempts: 300,
    attempt_window: MINUTE,
    failures: 30,
    failure_window: QUARTER_HOUR,
};
const SERVER: Rule = Rule {
    attempts: 600,
    attempt_window: MINUTE,
    failures: 120,
    failure_window: MINUTE,
};
const PRUNE_AT: usize = 1024;
const CAPACITY: usize = 8192;

/// Separate maps keep one route class from using another class's capacity.
#[derive(Clone, Default)]
pub(crate) struct AuthBudgets {
    pub(crate) setup_probe: Arc<AuthLimits>,
    pub(crate) setup: Arc<AuthLimits>,
    pub(crate) password: Arc<AuthLimits>,
    pub(crate) service: Arc<AuthLimits>,
    trusted_proxies: Arc<HashSet<IpAddr>>,
}

impl AuthBudgets {
    pub(crate) fn configured(read: impl Fn(&str) -> Option<String>) -> Self {
        let enabled = read("ORKESTR_TRUST_PROXY_HEADERS").or_else(|| read("ORKESTR_TRUST_PROXY"));
        let addresses = read("ORKESTR_TRUSTED_PROXY_IPS");
        let proxies = match (enabled.as_deref(), addresses.as_deref()) {
            (None, None) => HashSet::from([Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into()]),
            (enabled, addresses) => {
                trusted_proxies(enabled.unwrap_or_default(), addresses.unwrap_or_default())
            }
        };
        Self {
            trusted_proxies: Arc::new(proxies),
            ..Self::default()
        }
    }

    pub(crate) fn begin_password(&self, peer: Peer, username: &str) -> Result<Attempt, AuthError> {
        // Loopback, unknown and proxy fallback addresses can represent
        // unrelated clients. Successful passwords do not verify those sources.
        let remember_source =
            matches!(peer, Peer::Address(ip) if !self.trusted_proxies.contains(&ip));
        self.password.admit(
            &Key::password_attempt(peer, username),
            remember_source,
            Instant::now,
        )
    }
}

fn trusted_proxies(enabled: &str, addresses: &str) -> HashSet<IpAddr> {
    if !matches!(
        enabled.trim().to_ascii_lowercase().as_str(),
        "1" | "true" | "yes" | "on" | "enabled"
    ) {
        return HashSet::new();
    }
    addresses
        .split(',')
        .filter_map(|value| value.trim().parse::<IpAddr>().ok())
        .map(|ip| ip.to_canonical())
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Key {
    /// A hashed username shared by all sources.
    Username([u8; 16]),
    UsernameSource(Peer, [u8; 16]),
    /// A stored service credential (active, revoked or expired), by id.
    ServiceCredential(String),
    Source(Peer),
    Server,
    /// Pre-lookup work limits for an attributed source and the whole server.
    ServiceSource(Peer),
    ServiceServer,
}

impl Key {
    pub(crate) fn password_attempt(peer: Peer, username: &str) -> [Self; 4] {
        let digest = Sha256::digest(username.as_bytes());
        let mut key = [0; 16];
        key.copy_from_slice(&digest[..16]);
        [
            Self::Username(key),
            Self::UsernameSource(peer, key),
            Self::Source(peer),
            Self::Server,
        ]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum Peer {
    #[default]
    Unknown,
    Loopback,
    Address(IpAddr),
}

impl Peer {
    fn of(peer: Option<IpAddr>, headers: &HeaderMap, trusted: &HashSet<IpAddr>) -> Self {
        let peer = peer.map(|ip| ip.to_canonical());
        if let Some(ip) = peer.filter(|ip| trusted.contains(ip)) {
            // A trusted proxy must append the address of the client it saw.
            let forwarded = headers
                .get_all("x-forwarded-for")
                .iter()
                .next_back()
                .and_then(|value| value.to_str().ok())
                .and_then(|line| line.rsplit(',').next())
                .and_then(|last| last.trim().parse::<IpAddr>().ok());
            return Self::from_address(Some(forwarded.unwrap_or(ip)));
        }
        Self::from_address(peer)
    }

    fn from_address(ip: Option<IpAddr>) -> Self {
        match ip.map(|ip| ip.to_canonical()) {
            Some(ip) if ip.is_loopback() => Self::Loopback,
            Some(ip) => Self::Address(ip),
            None => Self::Unknown,
        }
    }
}

impl FromRequestParts<AppState> for Peer {
    type Rejection = std::convert::Infallible;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let peer = parts
            .extensions
            .get::<ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip());
        Ok(Self::of(
            peer,
            &parts.headers,
            &state.auth_limits.trusted_proxies,
        ))
    }
}

struct Window {
    started: Instant,
    used: u32,
}

impl Window {
    fn current(&mut self, now: Instant, length: Duration) -> &mut Self {
        if now >= self.started + length {
            self.started = now;
            self.used = 0;
        }
        self
    }

    fn blocked_until(&self, now: Instant, length: Duration, limit: u32) -> Option<Instant> {
        let expires = self.started + length;
        (now < expires && self.used >= limit).then_some(expires)
    }
}

struct Bucket {
    attempts: Window,
    failures: Window,
    verified_until: Option<Instant>,
}

impl Bucket {
    fn new(now: Instant) -> Self {
        Self {
            attempts: Window {
                started: now,
                used: 0,
            },
            failures: Window {
                started: now,
                used: 0,
            },
            verified_until: None,
        }
    }

    fn recently_verified(&self, now: Instant) -> bool {
        self.verified_until.is_some_and(|until| now < until)
    }

    fn blocked_until(&self, now: Instant, rule: Rule) -> Option<Instant> {
        self.attempts
            .blocked_until(now, rule.attempt_window, rule.attempts)
            .max(
                self.failures
                    .blocked_until(now, rule.failure_window, rule.failures),
            )
    }

    fn idle(&self, now: Instant, rule: Rule) -> bool {
        now >= self.attempts.started + rule.attempt_window
            && (self.failures.used == 0 || now >= self.failures.started + rule.failure_window)
            && !self.recently_verified(now)
    }
}

#[derive(Default)]
struct Buckets {
    entries: HashMap<Key, Bucket>,
    next_prune: Option<Instant>,
}

#[derive(Clone, Copy)]
struct Rules {
    client: Rule,
    source: Rule,
    server: Rule,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            client: CLIENT,
            source: SOURCE,
            server: SERVER,
        }
    }
}

impl Rules {
    fn for_key(self, key: &Key) -> Rule {
        match key {
            Key::Username(_) | Key::UsernameSource(..) | Key::ServiceCredential(_) => self.client,
            Key::Source(_) => self.source,
            Key::Server => self.server,
            Key::ServiceSource(_) => self.source.work_only(),
            Key::ServiceServer => self.server.work_only(),
        }
    }
}

#[derive(Default)]
pub(crate) struct AuthLimits {
    buckets: SyncMutex<Buckets>,
    rules: Rules,
}

impl AuthLimits {
    pub(crate) fn begin(self: &Arc<Self>, keys: &[Key]) -> Result<Attempt, AuthError> {
        self.admit(keys, false, Instant::now)
    }

    #[cfg(test)]
    fn begin_at(self: &Arc<Self>, now: Instant, keys: &[Key]) -> Result<Attempt, AuthError> {
        self.admit(keys, false, || now)
    }

    fn admit(
        self: &Arc<Self>,
        keys: &[Key],
        remember_source: bool,
        time: impl FnOnce() -> Instant,
    ) -> Result<Attempt, AuthError> {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        let now = time();
        if buckets.entries.len() >= PRUNE_AT && buckets.next_prune.is_none_or(|next| now >= next) {
            buckets
                .entries
                .retain(|key, bucket| !bucket.idle(now, self.rules.for_key(key)));
            buckets.next_prune = Some(now + MINUTE);
        }
        // An unauthenticated caller can exhaust the account-wide budget.
        // Keep password verification available from a source that proved
        // this account's password in the last day. A shared IP can benefit
        // from that history, so source and server limits still apply. The
        // account counter still records these attempts for unfamiliar sources.
        let recently_verified = remember_source
            && keys.iter().any(|key| {
                matches!(key, Key::UsernameSource(..))
                    && buckets
                        .entries
                        .get(key)
                        .is_some_and(|bucket| bucket.recently_verified(now))
            });
        let mut fresh = 0;
        let mut blocked_until = None;
        for key in keys {
            if let Some(bucket) = buckets.entries.get(key) {
                if !(recently_verified && matches!(key, Key::Username(_))) {
                    blocked_until =
                        blocked_until.max(bucket.blocked_until(now, self.rules.for_key(key)));
                }
            } else {
                fresh += 1;
            }
        }
        if let Some(until) = blocked_until {
            return Err(AuthError::limited(until - now));
        }
        if buckets.entries.len() + fresh > CAPACITY {
            // Preserve active counters during saturation. New keys can be
            // admitted once idle entries are swept.
            return Err(AuthError::limited(MINUTE));
        }
        let mut held = Vec::with_capacity(keys.len());
        for key in keys {
            let rule = self.rules.for_key(key);
            let bucket = buckets
                .entries
                .entry(key.clone())
                .or_insert_with(|| Bucket::new(now));
            bucket.attempts.current(now, rule.attempt_window).used += 1;
            let failures = bucket.failures.current(now, rule.failure_window);
            failures.used += 1;
            held.push((key.clone(), failures.started));
        }
        Ok(Attempt {
            limits: self.clone(),
            held,
            remember_source,
        })
    }
}

/// Dropping an admitted attempt leaves its failure reservation charged.
#[must_use = "an attempt that is dropped counts as a failure"]
pub(crate) struct Attempt {
    limits: Arc<AuthLimits>,
    held: Vec<(Key, Instant)>,
    remember_source: bool,
}

impl Attempt {
    /// Return the failure reservation on success or an unavailable backend.
    pub(crate) fn cleared(self) {
        self.finish(None);
    }

    /// Remember the source only after the password was actually verified.
    pub(crate) fn verified(self) {
        let deadline = self
            .remember_source
            .then(|| Instant::now() + VERIFIED_SOURCE_TTL);
        self.finish(deadline);
    }

    fn finish(self, verified_until: Option<Instant>) {
        let mut buckets = self
            .limits
            .buckets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for (key, started) in &self.held {
            if let Some(bucket) = buckets.entries.get_mut(key) {
                if bucket.failures.started == *started {
                    bucket.failures.used = bucket.failures.used.saturating_sub(1);
                    if matches!(key, Key::UsernameSource(..)) {
                        bucket.verified_until = bucket.verified_until.max(verified_until);
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
pub enum AuthError {
    Request(Error),
    Limited(u64),
}

impl AuthError {
    fn limited(delay: Duration) -> Self {
        Self::Limited(delay.as_secs() + u64::from(delay.subsec_nanos() != 0))
    }
}

impl From<Error> for AuthError {
    fn from(error: Error) -> Self {
        Self::Request(error)
    }
}

impl From<StoreError> for AuthError {
    fn from(error: StoreError) -> Self {
        Self::Request(error.into())
    }
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        match self {
            Self::Request(error) => error.into_response(),
            Self::Limited(seconds) => {
                let mut response = Error(
                    StatusCode::TOO_MANY_REQUESTS,
                    "rate_limited",
                    "Authentication rate limit exceeded",
                )
                .into_response();
                response
                    .headers_mut()
                    .insert(header::RETRY_AFTER, seconds.into());
                response
            }
        }
    }
}

#[cfg(test)]
#[path = "auth_limits_http_tests.rs"]
mod http_tests;
#[cfg(test)]
#[path = "auth_limits_tests.rs"]
mod tests;
