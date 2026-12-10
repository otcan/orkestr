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

V2 uses the TCP peer address for authentication limits by default. A reverse
proxy that connects from loopback otherwise puts its clients in a single
source bucket. For a trusted proxy connecting from `127.0.0.1`, set these in the
Rust server's environment:

```dotenv
ORKESTR_TRUST_PROXY_HEADERS=1
ORKESTR_TRUSTED_PROXY_IPS=127.0.0.1
```

In the private selected-service plan, set `"trusted_loopback_proxy": true` to
pass those exact settings to the server through the sealed manager. The
bundled OSS nginx setup uses this configuration and overwrites
`X-Forwarded-For` with its immediate client's address.

The server uses the rightmost `X-Forwarded-For` address only for a listed TCP
peer. The trusted proxy must overwrite the header or append the address of
the client it observes. Keep the upstream listener inaccessible to untrusted
clients that can connect from a listed address. Use the actual immediate
proxy address in the allowlist if running a different topology. Enabling
proxy headers with an empty allowlist still uses the TCP peer.

Password verification normally allows ten failures per username across all
sources in a 15-minute window. An address that successfully verified that
username in the past 24 hours can still attempt verification when only the
account-wide budget is exhausted. This history lives in the server process.
Clients sharing an address can share its history and remain subject to the
source and server limits.

The service-session exchange has a separate global cap of 600 requests per
minute per server process, across all sources and service credentials. This
cap is checked before querying the credential store, so distributed requests
cannot bypass the lookup budget.
