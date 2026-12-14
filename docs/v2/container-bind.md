# Container listener opt-in

Native startup defaults to `127.0.0.1:19822`. `ORKESTR_V2_BIND` continues
to support native IPv4 and IPv6 loopback listeners.

A bridge-network container may explicitly set:

```text
ORKESTR_V2_BIND=0.0.0.0:19822
ORKESTR_V2_CONTAINER_BIND=1
ORKESTR_V2_ORIGIN=https://app.example.test
```

The origin must be the exact browser-facing HTTP or HTTPS origin, without
a path or trailing slash. It is never derived from the wildcard listener.
Only the exact opt-in value `1` is accepted. IPv6 wildcard and specific
nonloopback addresses are refused, including when opted in.

This configures the listener only. Existing Host, Origin, authentication,
and CSRF checks continue to apply. Container publishing and reverse-proxy
configuration must preserve the configured browser-facing authority.

## Authentication behind a reverse proxy

With the proxy environment settings unset, V2 trusts the rightmost
`X-Forwarded-For` entry from TCP peers `127.0.0.1` and `::1`. A local proxy
that already sets or appends the client address it observes needs no plan
key or environment setting. Keep the upstream listener inaccessible to
untrusted clients that can connect from a trusted address.

Set `ORKESTR_TRUST_PROXY_HEADERS=0` to always use the TCP peer. To specify
an allowlist, set both variables in the Rust server's environment. Use the
address of the immediate proxy, as in this example:

```dotenv
ORKESTR_TRUST_PROXY_HEADERS=1
ORKESTR_TRUSTED_PROXY_IPS=127.0.0.1
```

Explicit settings, including the legacy `ORKESTR_TRUST_PROXY` toggle,
replace the default. Enabling proxy headers with an empty allowlist still
uses the TCP peer. The selected-service plan's optional
`"trusted_loopback_proxy": true` passes the example settings to the Rust
server. Bundled OSS nginx overwrites `X-Forwarded-For` with the address of
its immediate client.

When forwarding is off or no usable forwarded address arrives, TCP peers
in `127.0.0.0/8` and `::1` share one loopback bucket. Clients using this bucket
can all be throttled after 30 failed password checks in 15 minutes. A
successful password check from loopback earns no verification history.

Password verification normally allows ten failures per username across all
sources in a 15-minute window. An address that successfully verified that
username in the past 24 hours can still attempt verification when only the
account-wide budget is exhausted. This history applies to attributable
non-loopback addresses and lives in the server process.
Clients sharing an address can share its history and remain subject to the
source and server limits.

The service-session exchange has a separate global cap of 600 requests per
minute per server process, across all sources and service credentials. The
server checks it before querying the credential store. Loopback shares this
global limit and is subject to per-credential limits. Other sources also
have a separate pre-lookup cap of 300 requests per minute.
