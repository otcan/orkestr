//! Web Push delivery (app lane A3e): one payload-free POST to one remembered
//! device's push service. Nothing calls this yet (the "needs you" notifier is
//! the next slice), and push is off unless `ORKESTR_PUSH=on`.
//!
//! Safety rules, in order, for every send:
//! 1. The target must still be the device's current subscription generation
//!    on a live device (checked right before sending).
//! 2. The endpoint is parsed once; that same value is checked against the
//!    current host policy and then contacted.
//! 3. The host is resolved once. If any address is not public (loopback,
//!    private, link-local, shared, multicast, documentation, reserved or an
//!    IPv4 address inside IPv6 that is any of these), nothing is sent. The
//!    connection goes to a resolved address, never to a second lookup, so DNS
//!    rebinding cannot redirect it.
//! 4. TLS verifies the certificate for that host (webpki roots).
//! 5. The request has no body; redirects are never followed; only the status
//!    line is read, with a size limit; the whole send has a time limit.
//! 6. The outcome is recorded for exactly that generation (`Gone` deletes it).
use crate::push_http::{parse_endpoint, Endpoint, Push};
use orkestr_v2_application::StoreError;
use orkestr_v2_contracts::OwnerId;
use orkestr_v2_store_sqlite::{
    push_subscriptions::{DevicePush, PushFailure, PushOutcome},
    Store,
};
use std::{
    future::Future,
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// How long the push service keeps an undelivered push (seconds).
pub const TTL_SECONDS: u32 = 3600;
/// Lifetime of each VAPID authorization (RFC 8292 allows at most 24 h).
pub const AUTHORIZATION_SECONDS: u64 = 12 * 3600;
/// At most this many devices are tried per owner and round.
pub const MAX_TARGETS: usize = 16;

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

type Resolved = Pin<Box<dyn Future<Output = io::Result<Vec<IpAddr>>> + Send>>;
type Connected = Pin<Box<dyn Future<Output = io::Result<Box<dyn Stream>>> + Send>>;
type Resolve = Arc<dyn Fn(String) -> Resolved + Send + Sync>;
type Connect = Arc<dyn Fn(SocketAddr, String) -> Connected + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Name resolution and each TCP+TLS connection.
    pub connect: Duration,
    /// The whole send, from resolution to the status line.
    pub total: Duration,
    /// The longest status line accepted.
    pub max_status_line: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(5),
            total: Duration::from_secs(15),
            max_status_line: 256,
        }
    }
}

/// What happened to one target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Sent (or refused before sending) and recorded for its generation.
    Recorded(PushOutcome),
    /// Not the current subscription any more: nothing sent or recorded.
    Skipped,
    /// The server's own key is unavailable: nothing sent or recorded.
    KeyUnavailable,
}

#[derive(Clone)]
pub struct Sender {
    resolve: Resolve,
    connect: Connect,
    address_allowed: fn(IpAddr) -> bool,
    limits: Limits,
}

impl Sender {
    /// The real network: system resolver, TCP to port 443, TLS with the
    /// webpki roots and the endpoint host as the verified name.
    pub fn new() -> Result<Self, &'static str> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut config = rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .map_err(|_| "push TLS configuration failed")?
        .with_root_certificates(roots)
        .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
        let connect: Connect = Arc::new(move |address, host| {
            let connector = connector.clone();
            Box::pin(async move {
                let name = rustls::pki_types::ServerName::try_from(host)
                    .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "push host"))?;
                let tcp = tokio::net::TcpStream::connect(address).await?;
                let tls = connector.connect(name, tcp).await?;
                Ok(Box::new(tls) as Box<dyn Stream>)
            })
        });
        let resolve: Resolve = Arc::new(|host| {
            Box::pin(async move {
                Ok(tokio::net::lookup_host((host.as_str(), 443))
                    .await?
                    .map(|address| address.ip())
                    .collect())
            })
        });
        Ok(Self {
            resolve,
            connect,
            address_allowed: is_public,
            limits: Limits::default(),
        })
    }

    /// Send to one target and record the outcome for its generation.
    pub async fn deliver(
        &self,
        push: &Push,
        store: &Store,
        owner: &OwnerId,
        target: &DevicePush,
        now_unix: u64,
    ) -> Result<Delivery, StoreError> {
        if !store.push_target_is_current(owner, target).await? {
            return Ok(Delivery::Skipped);
        }
        let Some(outcome) = self.attempt(push, target, now_unix).await else {
            return Ok(Delivery::KeyUnavailable);
        };
        store.record_push_result(target, outcome).await?;
        Ok(Delivery::Recorded(outcome))
    }

    /// One round for an owner: each live device in turn, at most
    /// `MAX_TARGETS`, each bounded by the send limits.
    pub async fn deliver_all(
        &self,
        push: &Push,
        store: &Store,
        owner: &OwnerId,
        now_unix: u64,
    ) -> Result<Vec<Delivery>, StoreError> {
        let mut results = Vec::new();
        for target in store.push_targets(owner).await?.iter().take(MAX_TARGETS) {
            results.push(self.deliver(push, store, owner, target, now_unix).await?);
        }
        Ok(results)
    }

    /// `None` only when the server's own key is unavailable.
    async fn attempt(
        &self,
        push: &Push,
        target: &DevicePush,
        now_unix: u64,
    ) -> Option<PushOutcome> {
        let Some(endpoint) = parse_endpoint(&target.subscription.endpoint) else {
            return Some(PushOutcome::Failed(PushFailure::Rejected));
        };
        if !push.allows(endpoint.host) {
            return Some(PushOutcome::Failed(PushFailure::HostNotAllowed));
        }
        let vapid = push.vapid_key().ok()?;
        let authorization = vapid
            .authorization(
                &format!("https://{}", endpoint.host),
                push.contact(),
                now_unix + AUTHORIZATION_SECONDS,
            )
            .ok()?;
        Some(
            tokio::time::timeout(self.limits.total, self.send(&endpoint, &authorization))
                .await
                .unwrap_or(PushOutcome::Failed(PushFailure::Timeout)),
        )
    }

    async fn send(&self, endpoint: &Endpoint<'_>, authorization: &str) -> PushOutcome {
        let failed = PushOutcome::Failed;
        let addresses = match tokio::time::timeout(
            self.limits.connect,
            (self.resolve)(endpoint.host.to_owned()),
        )
        .await
        {
            Ok(Ok(addresses)) if !addresses.is_empty() => addresses,
            Ok(_) => return failed(PushFailure::Network),
            Err(_) => return failed(PushFailure::Timeout),
        };
        // Any address that is not public refuses the whole host.
        if !addresses
            .iter()
            .all(|address| (self.address_allowed)(*address))
        {
            return failed(PushFailure::HostNotAllowed);
        }
        for address in addresses.into_iter().take(3) {
            let connected = tokio::time::timeout(
                self.limits.connect,
                (self.connect)(SocketAddr::new(address, 443), endpoint.host.to_owned()),
            )
            .await;
            if let Ok(Ok(stream)) = connected {
                return self.exchange(stream, endpoint, authorization).await;
            }
        }
        failed(PushFailure::Network)
    }

    async fn exchange(
        &self,
        mut stream: Box<dyn Stream>,
        endpoint: &Endpoint<'_>,
        authorization: &str,
    ) -> PushOutcome {
        // The endpoint was parsed to printable ASCII without spaces, so it
        // cannot add a header line.
        let request = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nTTL: {TTL_SECONDS}\r\nUrgency: high\r\nAuthorization: {authorization}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            endpoint.path, endpoint.host
        );
        if stream.write_all(request.as_bytes()).await.is_err() || stream.flush().await.is_err() {
            return PushOutcome::Failed(PushFailure::Network);
        }
        let mut line = Vec::new();
        let mut byte = [0_u8; 1];
        while line.len() <= self.limits.max_status_line {
            match stream.read(&mut byte).await {
                Ok(1) if byte[0] == b'\n' => {
                    return status(&line)
                        .map_or(PushOutcome::Failed(PushFailure::Network), outcome);
                }
                Ok(1) => line.push(byte[0]),
                _ => break,
            }
        }
        PushOutcome::Failed(PushFailure::Network)
    }
}

/// The status code of an HTTP/1.x status line (`HTTP/1.1 201 Created\r`).
fn status(line: &[u8]) -> Option<u16> {
    let line = std::str::from_utf8(line).ok()?.strip_suffix('\r')?;
    let rest = line
        .strip_prefix("HTTP/1.1 ")
        .or_else(|| line.strip_prefix("HTTP/1.0 "))?;
    let (code, tail) = rest.split_at_checked(3)?;
    if !code.bytes().all(|b| b.is_ascii_digit()) || !(tail.is_empty() || tail.starts_with(' ')) {
        return None;
    }
    code.parse().ok()
}

/// What a push service's answer means (RFC 8030, RFC 8292). A redirect is
/// never followed and counts as a refusal.
pub(crate) fn outcome(status: u16) -> PushOutcome {
    match status {
        200..=299 => PushOutcome::Delivered,
        404 | 410 => PushOutcome::Gone,
        401 | 403 => PushOutcome::Failed(PushFailure::Unauthorized),
        429 => PushOutcome::Failed(PushFailure::RateLimited),
        500..=599 => PushOutcome::Failed(PushFailure::ServiceError),
        _ => PushOutcome::Failed(PushFailure::Rejected),
    }
}

/// Whether an address may be contacted: a globally routed unicast address.
pub(crate) fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(v4) => public_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public_v4(v4);
            }
            let s = v6.segments();
            // 2000::/3 global unicast only, without the special ranges in it.
            (s[0] & 0xe000) == 0x2000
                && !(s[0] == 0x2001 && s[1] < 0x0200) // IETF protocols, Teredo, benchmarking
                && !(s[0] == 0x2001 && s[1] == 0x0db8) // documentation
                && s[0] != 0x2002 // 6to4 (embeds IPv4)
                && !(s[0] == 0x3fff && s[1] < 0x1000) // documentation
        }
    }
}

fn public_v4(v4: Ipv4Addr) -> bool {
    let [a, b, c, _] = v4.octets();
    !(v4.is_unspecified()
        || v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_multicast()
        || v4.is_documentation()
        || a == 0
        || (a == 100 && (b & 0xc0) == 64) // shared address space
        || (a == 192 && b == 0 && c == 0) // IETF protocol assignments
        || (a == 198 && (b & 0xfe) == 18) // benchmarking
        || a >= 240)
}

#[cfg(test)]
#[path = "push_send_tests.rs"]
pub(crate) mod tests;
