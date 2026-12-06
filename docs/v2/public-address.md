# Open Orkestr at another address (port, tunnel, reverse proxy)

**Unreleased source change.** The published `v2.0.0-beta.6` image does not
have this setting yet. With beta.6, open Orkestr only at
`http://127.0.0.1:19822`, as the README says.

Orkestr accepts a browser sign-in only from the exact address the browser
shows: its Origin and Host must match. This blocks cross-site request forgery
and DNS rebinding. By default that address is `http://127.0.0.1:19822`.
If you open Orkestr anywhere else, sign-in fails with **Browser request
rejected**. That happens with another local port, an SSH tunnel to another
local port, or a reverse proxy with its own name. Tell Orkestr the address
people open with one setting, `ORKESTR_PUBLIC_URL`:

| You open Orkestr at | Publish the container with | Set |
|---|---|---|
| `http://127.0.0.1:19822` (default) | `-p 127.0.0.1:19822:19823` | nothing |
| another local port, e.g. `http://127.0.0.1:8080` | `-p 127.0.0.1:8080:19823` | `-e ORKESTR_PUBLIC_URL=http://127.0.0.1:8080` |
| an SSH tunnel `ssh -L 8080:127.0.0.1:19822 server` | `-p 127.0.0.1:19822:19823` on the server | `-e ORKESTR_PUBLIC_URL=http://127.0.0.1:8080` |
| a TLS reverse proxy at `https://orkestr.example.com` | `-p 127.0.0.1:19822:19823`; the proxy forwards to it and keeps the `Host` header | `-e ORKESTR_PUBLIC_URL=https://orkestr.example.com` |

For example, on port 8080:

```sh
docker run -d --name orkestr --cap-add SYS_PTRACE -p 127.0.0.1:8080:19823 \
  -e ORKESTR_PUBLIC_URL=http://127.0.0.1:8080 \
  -v orkestr-state:/state -v orkestr-credentials:/credentials \
  <image>
```

Rules, checked when the container starts (an invalid value stops it with a
message naming `ORKESTR_PUBLIC_URL`):

- Only `http://127.0.0.1:<port>` or `https://<host>[:<port>]` are accepted, with
  no path, user name, query or fragment. A trailing `/` is ignored. `:443` on
  https is dropped, because browsers leave it out.
- Plain `http` works only on `127.0.0.1`, so a password never crosses a network
  unencrypted. Use `127.0.0.1`, not `localhost`. Port 80 is refused, because
  browsers drop it from the address.
- Token-free local account setup (`ORKESTR_OSS_LOCAL_SETUP=1`, see
  [local account setup](local-docker-account-setup.md)) needs a `127.0.0.1`
  address. Behind a reverse proxy, use the first-time setup token instead.
- A reverse proxy must forward the original `Host` header (in nginx,
  `proxy_set_header Host $http_host;`, which keeps a non-default port), should pass WebSocket upgrades and should not
  buffer streamed responses. It is
  responsible for TLS and for who can reach it. Orkestr is a single-owner
  application; do not expose it publicly without the proxy's own access
  control.

Docker Compose: add `ORKESTR_PUBLIC_URL` under `environment:` and change the
`ports:` line to match. For any non-`127.0.0.1` address, also set
`ORKESTR_OSS_LOCAL_SETUP: "0"`.
