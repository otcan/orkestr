# Orkestr for iPhone (skeleton)

**Status: skeleton, not built.** Nothing here has been compiled for iOS or
signed, and there is no App Store listing. This folder prepares the native
iPhone app planned in the roadmap (phase 3). The installable web app (PWA)
remains the supported way to use Orkestr on a phone today.

## What the app does

- It is a thin native shell (Capacitor 9) named **Orkestr**.
- It has **no server of its own** and no address preset. On first launch it
  shows a start page (`www/`) where the owner enters the https address of
  their own Orkestr server, for example `https://orkestr.example.com`.
- The address must be https with no path, query or user name (the same rule
  as the server's `ORKESTR_PUBLIC_URL` for https). Before saving, the app
  asks `<address>/api/v2/health` natively, without cookies and without
  following redirects, and accepts only an answer from an Orkestr V2 server.
- Once saved, the app restarts on that server: its origin becomes the app's
  origin and the only host the web view may open. Any other link opens in
  Safari. Signing in, notifications and everything else are the server's own
  web UI.
- The native `OrkestrServer` plugin (`native/`) offers `get`, `check`, `set`
  and `clear`. Only the start page and the owner's own server run inside the
  app, so only they can call it.

## Layout

| Path | What |
|---|---|
| `package.json` | Capacitor 9.1.0, pinned exactly; `package-lock.json` pins the tree |
| `capacitor.config.json` | app name, **placeholder** app id `org.example.orkestr`, `webDir` |
| `www/` | the start page: `index.html`, `app.mjs`, `start.mjs` (address rule and flow) |
| `native/` | Swift to add to the generated Xcode project: `OrkestrViewController.swift`, `OrkestrServerPlugin.swift` |
| `tests/` | Node tests (`npm test`): address rule, connect flow, configuration, and a guard against signing material |
| `HEALTHKIT.md` | the HealthKit plan; **not enabled** |

The generated Xcode project (`ios/`) is not committed: it is created on the
Mac and holds per-developer signing settings.

## Building on a Mac (owner gate 1)

Needs macOS with Xcode, and Node 24.

```sh
cd v2/apps/ios
npm ci
npx cap add ios          # creates ios/ from the pinned @capacitor/ios (Swift Package Manager)
npx cap sync ios
open ios/App/App.xcodeproj
```

Then, in Xcode:

1. Add `native/OrkestrViewController.swift` and
   `native/OrkestrServerPlugin.swift` to the **App** target.
2. In the generated `App/App.swift` (Capacitor 9 uses a SwiftUI app), replace
   `CapacitorView()` with `OrkestrRoot()`.
3. Build for a simulator, enter a test server address, and check: the start
   page refuses `http://`, paths and unknown servers; a valid server opens;
   an outside link opens in Safari; `OrkestrServer.clear()` returns to the
   start page.

These Swift files were written without a Mac and have **never been
compiled**. They were checked by reading the pinned `@capacitor/ios` 9.1.0
sources: `CAPBridgeViewController.instanceDescriptor()` and
`capacitorDidLoad()` are `open`; `InstanceDescriptor.serverURL` and
`allowedNavigationHostnames` are writable; plugins use `CAPBridgedPlugin`
and `registerPluginInstance`. On Linux, `npx cap add ios` with this
configuration generates the project with the placeholder bundle id and no
team. Expect small fixes on the first real build.

## Owner gates before any release

Each is the owner's decision and action. None is prepared here.

1. **Mac build**: compile and test as above.
2. **Signing**: Apple Developer Program membership for **Taraftech UG**, the
   team id, certificates and provisioning profiles. They stay in Xcode or the
   keychain on the owner's Mac and are never committed. This folder's tests
   fail on any signing file or team id.
3. **App identity**: replace the placeholder app id `org.example.orkestr`
   with the final bundle id, and choose the app icon and launch screen.
4. **App Store Connect**: the app record, privacy nutrition labels, export
   compliance (standard HTTPS only), age rating, support URL and privacy
   policy URL.
5. **HealthKit** (see `HEALTHKIT.md`): the entitlement, the
   `NSHealthShareUsageDescription` text, the data types, and Apple's
   additional review for health data. Not enabled in this skeleton.
6. **App Review**: Apple reviews apps that mainly show a website closely
   (guideline 4.2). The native value (HealthKit, notifications) should be in
   place before submitting.

## Tests

```sh
cd v2/apps/ios && node --test tests/*.test.mjs
```

They need no dependencies installed, and need no Mac.
