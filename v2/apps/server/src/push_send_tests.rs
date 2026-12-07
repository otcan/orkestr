//! Delivery against a local synthetic push service (plain TCP on 127.0.0.1
//! behind an injected resolver and connector). No real push service and no
//! network beyond loopback.
use super::*;
use crate::push_vapid::b64url_decode;
use orkestr_v2_store_sqlite::{
    browser_devices::DevicePolicy, push_subscriptions::PushSubscription,
};
use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
use std::{
    net::Ipv6Addr,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    },
};
use tokio::io::{AsyncBufReadExt, BufReader};

const HASH: &str = "synthetic-hash";
pub(crate) const HOST: &str = "push.example.test";
const NOW: u64 = 1_900_000_000;

struct Fixture {
    root: std::path::PathBuf,
    store: Store,
    owner: OwnerId,
    token: String,
    push: Push,
}

async fn fixture(hosts: &str) -> Fixture {
    let root = std::env::temp_dir().join(format!("push-send-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).unwrap();
    let store = Store::open(&root.join("core.sqlite3")).await.unwrap();
    store.setup("synthetic-owner", HASH).await.unwrap();
    let owner = store
        .credentials("synthetic-owner")
        .await
        .unwrap()
        .unwrap()
        .0;
    let token = format!("browser:{}", uuid::Uuid::new_v4().simple());
    store
        .save_verified_device_session(&token, &owner, HASH, "Phone", DevicePolicy::default())
        .await
        .unwrap()
        .unwrap();
    let push = Push::configure(&root, Some("on"), Some(hosts))
        .unwrap()
        .unwrap();
    Fixture {
        root,
        store,
        owner,
        token,
        push,
    }
}

impl Fixture {
    async fn subscribe(&self, path: &str) -> DevicePush {
        let subscription = PushSubscription {
            endpoint: format!("https://{HOST}{path}"),
            p256dh: "synthetic-p256dh".into(),
            auth: "synthetic-auth".into(),
        };
        assert!(self
            .store
            .set_push_subscription(&self.owner, &self.token, &subscription)
            .await
            .unwrap());
        let mut targets = self.store.push_targets(&self.owner).await.unwrap();
        assert_eq!(targets.len(), 1);
        targets.pop().unwrap()
    }
    async fn targets(&self) -> usize {
        self.store.push_targets(&self.owner).await.unwrap().len()
    }
    fn done(self) {
        std::fs::remove_dir_all(self.root).unwrap();
    }
}

/// A synthetic push service: answers each connection with the next reply
/// (`None`: accept and never answer) and records each request head.
pub(crate) async fn service(replies: Vec<Option<&'static str>>) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        for reply in replies {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let mut reader = BufReader::new(socket);
            let mut head = String::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).await.unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                head.push_str(&line);
            }
            log.lock().unwrap().push(head);
            let mut socket = reader.into_inner();
            match reply {
                Some(reply) => {
                    let _ = socket.write_all(reply.as_bytes()).await;
                    let _ = socket.shutdown().await;
                }
                None => {
                    tokio::time::sleep(Duration::from_secs(30)).await;
                }
            }
        }
    });
    (port, seen)
}

pub(crate) struct Probe {
    pub(crate) sender: Sender,
    pub(crate) resolved: Arc<AtomicUsize>,
    pub(crate) connected: Arc<AtomicUsize>,
}

/// `HOST` resolves to `addresses`; every connection goes to the synthetic
/// service on loopback `port`. `loopback_allowed` stands in for a public
/// address so the local service can be reached at all.
pub(crate) fn probe(addresses: Vec<IpAddr>, port: u16, loopback_allowed: bool) -> Probe {
    let resolved = Arc::new(AtomicUsize::new(0));
    let connected = Arc::new(AtomicUsize::new(0));
    let (r, c) = (resolved.clone(), connected.clone());
    let resolve: Resolve = Arc::new(move |host| {
        r.fetch_add(1, Ordering::SeqCst);
        let addresses = addresses.clone();
        Box::pin(async move {
            assert_eq!(host, HOST);
            Ok(addresses)
        })
    });
    let connect: Connect = Arc::new(move |address, host| {
        c.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            assert_eq!((address.port(), host.as_str()), (443, HOST));
            let stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
            Ok(Box::new(stream) as Box<dyn Stream>)
        })
    });
    Probe {
        sender: Sender {
            resolve,
            connect,
            address_allowed: if loopback_allowed {
                |address| address.is_loopback() || is_public(address)
            } else {
                is_public
            },
            limits: Limits {
                connect: Duration::from_millis(500),
                total: Duration::from_millis(800),
                max_status_line: 256,
            },
        },
        resolved,
        connected,
    }
}
pub(crate) const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

#[tokio::test]
async fn a_delivery_is_payload_free_signed_for_the_push_origin_and_recorded() {
    let f = fixture(HOST).await;
    let target = f.subscribe("/send/synthetic-0001?x=1").await;
    let (port, seen) = service(vec![Some(
        "HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n",
    )])
    .await;
    let p = probe(vec![LOOPBACK], port, true);
    let result = p
        .sender
        .deliver(&f.push, &f.store, &f.owner, &target, NOW)
        .await
        .unwrap();
    assert_eq!(result, Delivery::Recorded(PushOutcome::Delivered));
    let head = seen.lock().unwrap()[0].clone();
    let mut lines = head.lines();
    assert_eq!(lines.next(), Some("POST /send/synthetic-0001?x=1 HTTP/1.1"));
    let headers: Vec<(String, String)> = lines
        .map(|line| {
            let (name, value) = line.split_once(": ").unwrap();
            (name.to_ascii_lowercase(), value.to_owned())
        })
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.clone())
    };
    assert_eq!(header("host").as_deref(), Some(HOST));
    assert_eq!(header("ttl").as_deref(), Some("3600"));
    assert_eq!(header("urgency").as_deref(), Some("high"));
    assert_eq!(header("content-length").as_deref(), Some("0"));
    assert_eq!(header("content-encoding"), None, "no payload");
    let authorization = header("authorization").unwrap();
    let (token, key) = authorization
        .strip_prefix("vapid t=")
        .unwrap()
        .split_once(", k=")
        .unwrap();
    let parts: Vec<_> = token.split('.').collect();
    let claims: serde_json::Value =
        serde_json::from_slice(&b64url_decode(parts[1]).unwrap()).unwrap();
    assert_eq!(claims["aud"], format!("https://{HOST}"));
    assert_eq!(claims["exp"], NOW + AUTHORIZATION_SECONDS);
    assert_eq!(claims["sub"], crate::push_http::DEFAULT_CONTACT);
    UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, b64url_decode(key).unwrap())
        .verify(
            format!("{}.{}", parts[0], parts[1]).as_bytes(),
            &b64url_decode(parts[2]).unwrap(),
        )
        .expect("the authorization verifies");
    assert!(!head.contains("synthetic-p256dh") && !head.contains("synthetic-auth"));
    assert_eq!(f.targets().await, 1);
    f.done();
}

#[tokio::test]
async fn gone_deletes_and_a_redirect_is_never_followed() {
    let f = fixture(HOST).await;
    let target = f.subscribe("/send/a").await;
    let (elsewhere, elsewhere_seen) = service(vec![Some("HTTP/1.1 201 Created\r\n\r\n")]).await;
    let redirect: &'static str = Box::leak(
        format!(
            "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://127.0.0.1:{elsewhere}/x\r\n\r\n"
        )
        .into_boxed_str(),
    );
    let (port, seen) = service(vec![Some(redirect)]).await;
    let p = probe(vec![LOOPBACK], port, true);
    let result = p
        .sender
        .deliver(&f.push, &f.store, &f.owner, &target, NOW)
        .await
        .unwrap();
    assert_eq!(
        result,
        Delivery::Recorded(PushOutcome::Failed(PushFailure::Rejected))
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        elsewhere_seen.lock().unwrap().is_empty(),
        "the redirect was followed"
    );
    let (port, _) = service(vec![Some("HTTP/1.1 410 Gone\r\n\r\n")]).await;
    let p = probe(vec![LOOPBACK], port, true);
    let result = p
        .sender
        .deliver(&f.push, &f.store, &f.owner, &target, NOW)
        .await
        .unwrap();
    assert_eq!(result, Delivery::Recorded(PushOutcome::Gone));
    assert_eq!(f.targets().await, 0);
    f.done();
}

#[tokio::test]
async fn an_unanswered_or_garbled_send_is_bounded() {
    let f = fixture(HOST).await;
    let target = f.subscribe("/send/b").await;
    let (port, _) = service(vec![None]).await;
    let p = probe(vec![LOOPBACK], port, true);
    let started = std::time::Instant::now();
    let result = p
        .sender
        .deliver(&f.push, &f.store, &f.owner, &target, NOW)
        .await
        .unwrap();
    assert_eq!(
        result,
        Delivery::Recorded(PushOutcome::Failed(PushFailure::Timeout))
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    let long: &'static str =
        Box::leak(format!("HTTP/1.1 201 {}\r\n\r\n", "x".repeat(400)).into_boxed_str());
    for reply in ["SMTP ready\r\n", long, "HTTP/1.1 20\r\n\r\n"] {
        let (port, _) = service(vec![Some(reply)]).await;
        let p = probe(vec![LOOPBACK], port, true);
        let result = p
            .sender
            .deliver(&f.push, &f.store, &f.owner, &target, NOW)
            .await
            .unwrap();
        assert_eq!(
            result,
            Delivery::Recorded(PushOutcome::Failed(PushFailure::Network)),
            "{reply:?}"
        );
    }
    assert_eq!(f.targets().await, 1);
    f.done();
}

#[tokio::test]
async fn a_host_resolving_to_any_non_public_address_is_never_contacted() {
    let f = fixture(HOST).await;
    let target = f.subscribe("/send/c").await;
    let (port, seen) = service(vec![Some("HTTP/1.1 201 Created\r\n\r\n")]).await;
    let public: IpAddr = "142.250.0.10".parse().unwrap();
    for addresses in [
        vec![LOOPBACK],
        vec!["10.1.2.3".parse().unwrap()],
        vec!["169.254.169.254".parse().unwrap()],
        vec!["100.64.0.1".parse().unwrap()],
        vec!["0.0.0.0".parse().unwrap()],
        vec![IpAddr::V6(Ipv6Addr::LOCALHOST)],
        vec!["fe80::1".parse().unwrap()],
        vec!["fd00::1".parse().unwrap()],
        vec!["::ffff:10.0.0.1".parse().unwrap()],
        vec!["2002:a00:1::1".parse().unwrap()],
        vec![public, "192.168.1.1".parse().unwrap()],
    ] {
        let p = probe(addresses.clone(), port, false);
        let result = p
            .sender
            .deliver(&f.push, &f.store, &f.owner, &target, NOW)
            .await
            .unwrap();
        assert_eq!(
            result,
            Delivery::Recorded(PushOutcome::Failed(PushFailure::HostNotAllowed)),
            "{addresses:?}"
        );
        assert_eq!(p.connected.load(Ordering::SeqCst), 0, "{addresses:?}");
    }
    assert!(seen.lock().unwrap().is_empty());
    f.done();
}

#[tokio::test]
async fn the_current_host_policy_and_generation_are_checked_before_sending() {
    // A subscription stored while its host was allowed, then the operator
    // narrowed the list: nothing is resolved or sent.
    let f = fixture(HOST).await;
    let target = f.subscribe("/send/d").await;
    let narrowed = Push::configure(&f.root, Some("on"), Some("other.example.test"))
        .unwrap()
        .unwrap();
    let (port, seen) = service(vec![Some("HTTP/1.1 201 Created\r\n\r\n")]).await;
    let p = probe(vec![LOOPBACK], port, true);
    let result = p
        .sender
        .deliver(&narrowed, &f.store, &f.owner, &target, NOW)
        .await
        .unwrap();
    assert_eq!(
        result,
        Delivery::Recorded(PushOutcome::Failed(PushFailure::HostNotAllowed))
    );
    assert_eq!(p.resolved.load(Ordering::SeqCst), 0);
    // Replaced after it was read: skipped, nothing sent, the new one untouched.
    let newer = f.subscribe("/send/e").await;
    let result = p
        .sender
        .deliver(&f.push, &f.store, &f.owner, &target, NOW)
        .await
        .unwrap();
    assert_eq!(result, Delivery::Skipped);
    assert_eq!(p.resolved.load(Ordering::SeqCst), 0);
    assert!(seen.lock().unwrap().is_empty());
    assert!(f
        .store
        .push_target_is_current(&f.owner, &newer)
        .await
        .unwrap());
    f.done();
}

#[tokio::test]
async fn one_round_tries_each_live_device_once() {
    let f = fixture(HOST).await;
    f.subscribe("/send/f").await;
    let (port, seen) = service(vec![Some("HTTP/1.1 201 Created\r\n\r\n")]).await;
    let p = probe(vec![LOOPBACK], port, true);
    let results = p
        .sender
        .deliver_all(&f.push, &f.store, &f.owner, NOW)
        .await
        .unwrap();
    assert_eq!(results, [Delivery::Recorded(PushOutcome::Delivered)]);
    assert_eq!(seen.lock().unwrap().len(), 1);
    f.done();
}

#[test]
fn statuses_map_to_fixed_outcomes() {
    for (code, expected) in [
        (201, PushOutcome::Delivered),
        (200, PushOutcome::Delivered),
        (404, PushOutcome::Gone),
        (410, PushOutcome::Gone),
        (401, PushOutcome::Failed(PushFailure::Unauthorized)),
        (403, PushOutcome::Failed(PushFailure::Unauthorized)),
        (400, PushOutcome::Failed(PushFailure::Rejected)),
        (413, PushOutcome::Failed(PushFailure::Rejected)),
        (301, PushOutcome::Failed(PushFailure::Rejected)),
        (429, PushOutcome::Failed(PushFailure::RateLimited)),
        (503, PushOutcome::Failed(PushFailure::ServiceError)),
    ] {
        assert_eq!(outcome(code), expected, "{code}");
    }
    assert_eq!(status(b"HTTP/1.1 201 Created\r"), Some(201));
    assert_eq!(status(b"HTTP/1.0 410\r"), Some(410));
    for line in [
        &b"HTTP/1.1 201 Created"[..],
        b"HTTP/2 201\r",
        b"HTTP/1.1 2O1\r",
        b"HTTP/1.1 2010\r",
    ] {
        assert_eq!(status(line), None);
    }
}

#[test]
fn only_globally_routed_unicast_addresses_are_public() {
    for public in [
        "142.250.0.10",
        "17.0.0.1",
        "2a00:1450:4001::1",
        "2620:149::1",
    ] {
        assert!(is_public(public.parse().unwrap()), "{public}");
    }
    for private in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.0.1",
        "169.254.1.1",
        "100.100.0.1",
        "0.1.2.3",
        "192.0.0.8",
        "192.0.2.1",
        "198.18.0.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "fe80::1",
        "fc00::1",
        "ff02::1",
        "::ffff:127.0.0.1",
        "64:ff9b::a00:1",
        "2001::1",
        "2001:db8::1",
        "2002::1",
        "3fff::1",
    ] {
        assert!(!is_public(private.parse().unwrap()), "{private}");
    }
}

#[test]
fn the_real_sender_builds_its_tls_client() {
    assert!(Sender::new().is_ok());
}
