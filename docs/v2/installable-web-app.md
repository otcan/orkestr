# Installable web app (service worker)

The V2 UI bundle includes a web app manifest, icons and a service worker
(`v2/apps/ui/scripts/pwa_assets.mjs`, run by `bundle.sh`). Installing needs a
secure context: https, or `http://127.0.0.1`. For another address see
[another address](public-address.md).

The worker caches only the two content-versioned bundle files of its own release.
It stores a file only when its SHA-256 matches the version in its URL. It never
handles `/api`, the live channel, pages, other origins or non-GET requests.

## Turning it off

- **For one browser:** open Orkestr with `?nosw=1`, for example
  `https://orkestr.example.com/?nosw=1`. The page unregisters every worker of the
  site and deletes the `orkestr-ui-*` caches instead of registering a new one.
  Reload without the parameter to register again.
- **For everyone (kill switch):** rebuild the UI with
  `ORKESTR_UI_SERVICE_WORKER=off` and deploy it. The bundle then ships a
  tombstone `sw.js` that deletes the `orkestr-ui-*` caches and unregisters
  itself, and the page never registers a worker. Browsers pick this up on their
  next `sw.js` update check. `sw.js` is never HTTP-cached (`no-cache`), so this
  happens on the next page load. The setting accepts only `on` (the default) or
  `off`; any other value fails the build.
