use super::*;

fn limits() -> Arc<AuthLimits> {
    Arc::new(AuthLimits::default())
}

fn address(value: &str) -> Peer {
    Peer::from_address(Some(value.parse().unwrap()))
}

fn forwarded_peer(budgets: &AuthBudgets, socket: &str, forwarded: &str) -> Peer {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", forwarded.parse().unwrap());
    Peer::of(
        Some(socket.parse().unwrap()),
        &headers,
        &budgets.trusted_proxies,
    )
}

fn sign_in(name: &str, peer: Peer) -> [Key; 4] {
    Key::password_attempt(peer, name)
}

#[test]
fn a_key_renewal_of_many_credentials_is_not_limited() {
    // A nightly renewal, per key: two owner sign-ins, a password-confirmed
    // credential create and a service exchange, all from one loopback source.
    let limits = limits();
    let now = Instant::now();
    let local = address("127.0.0.1");
    for index in 0..16 {
        for _ in 0..3 {
            limits
                .begin_at(now, &sign_in("owner", local))
                .unwrap()
                .cleared();
        }
        limits
            .begin_at(now, &[Key::ServiceCredential(format!("key-{index}"))])
            .unwrap()
            .cleared();
    }
    // Another credential's consumer is unaffected by the renewal.
    assert!(limits
        .begin_at(now, &[Key::ServiceCredential("adapter".into())])
        .is_ok());
}

#[test]
fn distributed_password_failures_share_the_account_budget() {
    let limits = limits();
    let now = Instant::now();
    for index in 1..=10 {
        let peer = address(&format!("192.0.2.{index}"));
        drop(limits.begin_at(now, &sign_in("owner", peer)).unwrap());
    }
    let another_peer = address("198.51.100.1");
    let owner = sign_in("owner", another_peer);
    assert!(matches!(
        limits.begin_at(now, &owner),
        Err(AuthError::Limited(900))
    ));
    assert!(limits
        .begin_at(now, &sign_in("other", another_peer))
        .is_ok());
    assert!(limits
        .begin_at(now, &[Key::ServiceCredential("adapter".into())])
        .is_ok());
    // The lockout ends with the failure window, not with the attempt window.
    assert!(limits.begin_at(now + MINUTE, &owner).is_err());
    assert!(limits.begin_at(now + QUARTER_HOUR, &owner).is_ok());
}

#[test]
fn default_loopback_proxy_keeps_password_failure_budgets_per_client() {
    let budgets = AuthBudgets::configured(|_| None);
    let first = forwarded_peer(&budgets, "127.0.0.1", "192.0.2.1");
    let second = forwarded_peer(&budgets, "127.0.0.1", "192.0.2.2");
    for index in 0..SOURCE.failures {
        drop(
            budgets
                .begin_password(first, &format!("guess-{index}"))
                .unwrap(),
        );
    }
    assert!(budgets.begin_password(first, "owner").is_err());
    assert!(budgets.begin_password(second, "owner").is_ok());
}

#[test]
fn explicit_proxy_opt_out_shares_the_loopback_bucket_and_preserves_the_global_account_cap() {
    let budgets =
        AuthBudgets::configured(|name| (name == "ORKESTR_TRUST_PROXY_HEADERS").then(|| "0".into()));
    let first = forwarded_peer(&budgets, "127.0.0.1", "192.0.2.1");
    let second = forwarded_peer(&budgets, "127.0.0.1", "192.0.2.2");
    assert_eq!(first, Peer::Loopback);
    assert_eq!(second, Peer::Loopback);

    // Both clients share a source when forwarding is off. The username cap
    // also applies to the owner from a source outside that shared bucket.
    let other_source = address("192.0.2.20");
    for _ in 0..CLIENT.failures {
        drop(budgets.begin_password(first, "owner").unwrap());
    }
    assert!(budgets.begin_password(other_source, "owner").is_err());
    for index in CLIENT.failures..SOURCE.failures {
        drop(
            budgets
                .begin_password(first, &format!("guess-{index}"))
                .unwrap(),
        );
    }
    assert!(budgets.begin_password(second, "new-user").is_err());
    assert!(budgets.begin_password(other_source, "new-user").is_ok());
}

#[test]
fn successful_password_verification_without_proxy_trust_grants_loopback_no_bypass() {
    let budgets =
        AuthBudgets::configured(|name| (name == "ORKESTR_TRUST_PROXY_HEADERS").then(|| "0".into()));
    let local = address("127.0.0.1");
    budgets.begin_password(local, "owner").unwrap().verified();
    for index in 1..=CLIENT.failures {
        let peer = address(&format!("192.0.2.{index}"));
        drop(budgets.begin_password(peer, "owner").unwrap());
    }
    assert!(budgets.begin_password(local, "owner").is_err());
}

#[test]
fn ipv4_and_ipv6_loopback_fallbacks_share_one_username_source() {
    let budgets = AuthBudgets::configured(|_| None);
    let v4 = Peer::of(
        Some(Ipv4Addr::LOCALHOST.into()),
        &HeaderMap::new(),
        &budgets.trusted_proxies,
    );
    let v6 = Peer::of(
        Some(Ipv6Addr::LOCALHOST.into()),
        &HeaderMap::new(),
        &budgets.trusted_proxies,
    );
    // The alternate IPv4 loopback address is a fallback even if it supplies
    // forwarding headers. Normalization must happen after the proxy check.
    let alias = forwarded_peer(&budgets, "127.0.0.2", "192.0.2.1");
    assert_eq!(v4, Peer::Loopback);
    assert_eq!(sign_in("owner", v4), sign_in("owner", v6));
    assert_eq!(sign_in("owner", v4), sign_in("owner", alias));
}

#[tokio::test(start_paused = true)]
async fn password_verification_is_remembered_for_one_day_only_for_an_attributed_source() {
    let budgets = AuthBudgets::configured(|name| match name {
        "ORKESTR_TRUST_PROXY_HEADERS" => Some("1".into()),
        "ORKESTR_TRUSTED_PROXY_IPS" => Some("127.0.0.1".into()),
        _ => None,
    });
    let verified = address("192.0.2.20");
    let shared = [Peer::default(), address("127.0.0.1")];
    for peer in [verified, shared[0], shared[1]] {
        budgets.begin_password(peer, "owner").unwrap().verified();
    }

    tokio::time::advance(VERIFIED_SOURCE_TTL - MINUTE).await;
    for index in 1..=CLIENT.failures {
        let peer = address(&format!("192.0.2.{index}"));
        drop(budgets.begin_password(peer, "owner").unwrap());
    }
    for peer in shared {
        assert!(budgets.begin_password(peer, "owner").is_err());
    }
    // Returning a reservation after a backend error does not renew trust.
    budgets.begin_password(verified, "owner").unwrap().cleared();
    tokio::time::advance(MINUTE).await;
    assert!(matches!(
        budgets.begin_password(verified, "owner"),
        Err(AuthError::Limited(840))
    ));
}

#[test]
fn failures_are_counted_more_strictly_than_successes() {
    let limits = limits();
    let now = Instant::now();
    let local = address("127.0.0.1");
    for _ in 0..CLIENT.attempts {
        limits
            .begin_at(now, &sign_in("owner", local))
            .unwrap()
            .cleared();
    }
    // Successes spend the attempt budget only, which a minute restores.
    assert!(limits.begin_at(now, &sign_in("owner", local)).is_err());
    let later = now + MINUTE;
    for _ in 0..CLIENT.failures {
        drop(limits.begin_at(later, &sign_in("owner", local)).unwrap());
    }
    assert!(limits
        .begin_at(later + MINUTE, &sign_in("owner", local))
        .is_err());
}

#[test]
fn parallel_guesses_are_held_as_failures_until_they_clear() {
    let limits = limits();
    let now = Instant::now();
    let peer = address("192.0.2.7");
    let in_flight: Vec<_> = (0..CLIENT.failures)
        .map(|_| limits.begin_at(now, &sign_in("owner", peer)).unwrap())
        .collect();
    assert!(limits.begin_at(now, &sign_in("owner", peer)).is_err());
    for attempt in in_flight {
        attempt.cleared();
    }
    assert!(limits.begin_at(now, &sign_in("owner", peer)).is_ok());
}

#[test]
fn refused_attempts_do_not_extend_a_lockout() {
    let limits = limits();
    let now = Instant::now();
    let peer = address("192.0.2.7");
    for _ in 0..CLIENT.failures {
        drop(limits.begin_at(now, &sign_in("owner", peer)).unwrap());
    }
    for second in 0..900 {
        let at = now + Duration::from_secs(second);
        assert!(limits.begin_at(at, &sign_in("owner", peer)).is_err());
    }
    assert!(limits
        .begin_at(now + CLIENT.failure_window, &sign_in("owner", peer))
        .is_ok());
}

#[test]
fn unknown_tokens_from_one_source_do_not_lock_out_known_credentials() {
    let limits = limits();
    let now = Instant::now();
    let local = address("127.0.0.1");
    let unknown = [Key::Source(local), Key::Server];
    for _ in 0..SOURCE.failures {
        drop(limits.begin_at(now, &unknown).unwrap());
    }
    assert!(limits.begin_at(now, &unknown).is_err());
    // A revoked credential that keeps retrying only locks itself.
    for _ in 0..CLIENT.failures {
        drop(
            limits
                .begin_at(now, &[Key::ServiceCredential("revoked".into())])
                .unwrap(),
        );
    }
    assert!(limits
        .begin_at(now, &[Key::ServiceCredential("revoked".into())])
        .is_err());
    assert!(limits
        .begin_at(now, &[Key::ServiceCredential("active".into())])
        .is_ok());
}

#[test]
fn spraying_usernames_is_bounded_per_source_and_per_server() {
    let limits = limits();
    let now = Instant::now();
    let sprayer = address("192.0.2.7");
    for index in 0..SOURCE.failures {
        drop(
            limits
                .begin_at(now, &sign_in(&format!("guess-{index}"), sprayer))
                .unwrap(),
        );
    }
    assert!(limits
        .begin_at(now, &sign_in("guess-new", sprayer))
        .is_err());
    assert!(limits
        .begin_at(now, &sign_in("owner", address("198.51.100.1")))
        .is_ok());
    // Spread sources meet the server-wide failure ceiling.
    let limits = self::limits();
    for index in 0..SERVER.failures {
        let peer = address(&format!("10.0.{}.{}", index / 256, index % 256));
        drop(
            limits
                .begin_at(now, &sign_in(&format!("guess-{index}"), peer))
                .unwrap(),
        );
    }
    assert!(limits
        .begin_at(now, &sign_in("owner", address("198.51.100.1")))
        .is_err());
    assert!(limits
        .begin_at(
            now + SERVER.failure_window,
            &sign_in("owner", address("198.51.100.1"))
        )
        .is_ok());
}

#[test]
fn a_refused_attempt_charges_no_key() {
    let limits = limits();
    let now = Instant::now();
    let peer = address("192.0.2.7");
    for _ in 0..CLIENT.failures {
        drop(limits.begin_at(now, &sign_in("owner", peer)).unwrap());
    }
    // "owner" is full; the refusal must not spend the source or server budget.
    for _ in 0..1000 {
        assert!(limits.begin_at(now, &sign_in("owner", peer)).is_err());
    }
    let buckets = limits.buckets.lock().unwrap();
    assert_eq!(
        buckets.entries[&Key::Source(peer)].failures.used,
        CLIENT.failures
    );
    assert_eq!(buckets.entries[&Key::Server].failures.used, CLIENT.failures);
}

#[test]
fn a_cleared_attempt_does_not_refund_a_later_window() {
    let limits = limits();
    let now = Instant::now();
    let key = [Key::ServiceCredential("slow".into())];
    let slow = limits.begin_at(now, &key).unwrap();
    let later = now + CLIENT.failure_window;
    drop(limits.begin_at(later, &key).unwrap());
    slow.cleared();
    let buckets = limits.buckets.lock().unwrap();
    assert_eq!(buckets.entries[&key[0]].failures.used, 1);
}

#[test]
fn idle_buckets_are_dropped_and_the_map_is_bounded() {
    let limits = limits();
    let now = Instant::now();
    for index in 0..PRUNE_AT {
        limits
            .begin_at(now, &[Key::ServiceCredential(format!("key-{index}"))])
            .unwrap()
            .cleared();
    }
    limits
        .begin_at(now + MINUTE, &[Key::ServiceCredential("fresh".into())])
        .unwrap()
        .cleared();
    assert_eq!(limits.buckets.lock().unwrap().entries.len(), 1);
}

#[test]
fn capacity_refusal_preserves_active_buckets_and_expires() {
    let limits = limits();
    let now = Instant::now();
    let known = Key::ServiceCredential("known".into());
    let legitimate = [Key::ServiceCredential("new".into())];
    {
        let mut buckets = limits.buckets.lock().unwrap();
        for index in 0..CAPACITY - 1 {
            let mut active = Bucket::new(now);
            active.failures.used = 1;
            buckets
                .entries
                .insert(Key::ServiceCredential(format!("key-{index}")), active);
        }
        buckets.entries.insert(known.clone(), Bucket::new(now));
    }
    assert!(matches!(
        limits.begin_at(now, &legitimate),
        Err(AuthError::Limited(60))
    ));
    assert_eq!(limits.buckets.lock().unwrap().entries.len(), CAPACITY);
    let latest = now + QUARTER_HOUR - MINUTE;
    for _ in 0..CLIENT.failures {
        drop(
            limits
                .begin_at(latest, std::slice::from_ref(&known))
                .unwrap(),
        );
    }
    assert!(limits.begin_at(latest, &legitimate).is_err());
    assert!(limits.begin_at(now + QUARTER_HOUR, &legitimate).is_ok());
    assert!(limits.begin_at(now + QUARTER_HOUR, &[known]).is_err());
}

#[test]
fn username_keys_include_account_and_source() {
    let local = sign_in("owner", address("192.0.2.7"));
    let remote = sign_in("owner", address("192.0.2.8"));
    let different_name = sign_in("Owner", address("192.0.2.7"));
    assert!(matches!(
        local,
        [
            Key::Username(_),
            Key::UsernameSource(..),
            Key::Source(_),
            Key::Server
        ]
    ));
    assert_eq!(local[0], remote[0]);
    assert_ne!(local[1], remote[1]);
    assert_ne!(local[0], different_name[0]);
}

#[test]
fn configured_defaults_to_loopback_only_when_all_proxy_settings_are_unset() {
    let configured = |enable, legacy, allowlist| {
        AuthBudgets::configured(|name| {
            match name {
                "ORKESTR_TRUST_PROXY_HEADERS" => enable,
                "ORKESTR_TRUST_PROXY" => legacy,
                "ORKESTR_TRUSTED_PROXY_IPS" => allowlist,
                _ => None,
            }
            .map(str::to_owned)
        })
    };
    let local = HashSet::from(["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()]);
    assert_eq!(*configured(None, None, None).trusted_proxies, local);
    for (enabled, legacy, allowlist) in [
        (None, None, Some("127.0.0.1")),
        (None, None, Some("")),
        (Some("1"), None, Some("")),
        (Some("1"), None, None),
        (Some("1"), None, Some("not-an-address")),
        (Some("0"), Some("1"), Some("127.0.0.1")),
        (Some(""), None, None),
        (None, Some("0"), None),
    ] {
        assert!(configured(enabled, legacy, allowlist)
            .trusted_proxies
            .is_empty());
    }
    for (enabled, legacy) in [(Some("1"), None), (None, Some("1"))] {
        let budgets = configured(enabled, legacy, Some("::ffff:127.0.0.1, ::1"));
        assert_eq!(*budgets.trusted_proxies, local);
    }
}

#[test]
fn the_source_is_the_last_entry_only_behind_a_trusted_proxy() {
    let forwarded = |values: &[&str]| {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append("x-forwarded-for", value.parse().unwrap());
        }
        headers
    };
    let loopback = Some("127.0.0.1".parse().unwrap());
    let headers = forwarded(&["203.0.113.9", "192.0.2.7"]);
    let disabled = trusted_proxies("", "127.0.0.1");
    assert_eq!(
        Peer::of(loopback, &headers, &disabled),
        address("127.0.0.1")
    );
    let trusted = trusted_proxies("1", "127.0.0.1, ::1, invalid");
    assert_eq!(Peer::of(loopback, &headers, &trusted), address("192.0.2.7"));
    assert_eq!(
        Peer::of(loopback, &forwarded(&["203.0.113.9, 192.0.2.7"]), &trusted),
        address("192.0.2.7")
    );
    assert_eq!(
        Peer::of(loopback, &forwarded(&["203.0.113.9, invalid"]), &trusted),
        address("127.0.0.1")
    );
    assert_eq!(
        Peer::of(
            Some("::ffff:127.0.0.1".parse().unwrap()),
            &headers,
            &trusted
        ),
        address("192.0.2.7")
    );
    assert_eq!(
        Peer::of(Some("172.17.0.1".parse().unwrap()), &headers, &trusted),
        address("172.17.0.1")
    );
    assert_eq!(Peer::of(None, &headers, &trusted), Peer::Unknown);
}
