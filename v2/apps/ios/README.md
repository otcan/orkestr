# Orkestr for iPhone (skeleton)

**Status: skeleton, not built and not accepted on a device.** The Swift has
never been compiled (no Mac was available); nothing is signed and there is
no App Store listing. Linux and Node tests do not compile Swift. This folder prepares the native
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
- **Recovery without the server:** if the saved server cannot be opened
  (down, moved, bad TLS), the app shows its bundled error page with **Try
  again** and **Change server**. The home screen quick action **Change
  server** (press and hold the app icon) works at any time. Neither needs
  any JavaScript from the server.
- **Changing servers (designed, not yet run natively):** changing or
  forgetting the server first takes the live web view off the screen, then
  deletes all web data and every cookie in both cookie stores (WebKit's and
  the native `HTTPCookieStorage` that Capacitor's cookie observer mirrors
  into and can sync back from), and checks both are empty before the new
  server opens. The same host on another port counts as another server.
  Reopening the app on the same server keeps the session. The native
  regression (`-OrkestrCookieSelfTest`, run by `npm run ios:simulator`)
  drives the real `change(to:)` with the app's live bridge and its
  Capacitor cookie observer, waits (bounded) until the old bridge is retired
  and one new bridge serves the intended origin, and fails with the
  lifecycle record on a timeout. It covers a same-server reopen (session
  kept) and A -> B, A -> B -> A and A -> A:8443 (nothing kept). It has **not
  been executed yet**: it needs the macOS build.
- The native `OrkestrServer` plugin offers `get`, `check`, `set`, `retry`
  and `clear`, and answers only the app's own bundled pages, never a page of
  the remote server.

## Layout

| Path | What |
|---|---|
| `package.json` | Capacitor 9.1.0, pinned exactly; `package-lock.json` pins the tree |
| `capacitor.config.json` | app name, **placeholder** app id `org.example.orkestr`, `webDir` |
| `www/` | the start page (`index.html`, `app.mjs`, `start.mjs`) and the error page (`error.html`, `error.mjs`, `recovery.mjs`) |
| `native/` | `CapacitorView.swift` and `SceneDelegate.swift`, copied over the generated files of the same names by `scripts/prepare-ios.mjs` |
| `scripts/` | `prepare-ios.mjs` (prepare the native project, idempotent) and `build-simulator.sh` (unsigned simulator build, macOS only) |
| `tests/` | Node tests (`npm test`): address rule, connect flow, configuration, and a guard against signing material |
| `HEALTHKIT.md` | the HealthKit plan; **not enabled** |

The generated Xcode project (`ios/`) is not committed: it is created on the
Mac and holds per-developer signing settings.

## Preparing and building (one command)

From a clean checkout, on any machine with Node 24:

```sh
cd v2/apps/ios
npm ci
npm run ios:prepare
```

`ios:prepare` creates `ios/` with `cap add ios` (once), runs `cap sync ios`,
copies `native/CapacitorView.swift` and `native/SceneDelegate.swift` over the
generated files of the same names (they are already in the App target, so
the Xcode project file is never edited and `App.swift` is unchanged), adds
export compliance and the **Change server** quick action to `Info.plist`,
and checks the template, the bundle id and that no signing team is set.
Running it again changes nothing.

On a Mac with Xcode, the unsigned simulator build and a smoke screenshot:

```sh
npm run ios:simulator     # xcodebuild for the iOS Simulator, CODE_SIGNING_ALLOWED=NO
```

It writes `build/smoke.png` (the start page) and runs the Debug-only
server-change regression (`build/cookie-selftest.log`, must print
`ORKESTR_COOKIE_SELFTEST PASS`). On Linux it stops with
`BLOCKED: needs macOS with Xcode`. Manual checks in the simulator: the start
page refuses `http://`, paths and non-Orkestr servers; a valid server opens;
an outside link opens in Safari; with the server stopped, the error page
appears and **Change server** returns to the start page; the quick action
does the same; a new server starts without the old server's session.

What is missing for an automatic native build: a macOS machine or runner
with Xcode 16 or newer. A CI job (for example a GitHub `macos-15` runner
running `npm ci && npm run ios:simulator`) needs a workflow change, which
is the owner's decision.

## Signing and uploading to TestFlight (owner, on the Mac)

Everything in this section happens in Xcode on the owner's Mac. Nothing it
produces (team id, certificates, profiles) is committed.

1. **Team and bundle id.** In Xcode, select the **App** target, then
   **Signing & Capabilities**:
   - check **Automatically manage signing** (the generated project uses
     automatic signing);
   - **Team**: the Taraftech UG team (sign in under Xcode > Settings >
     Accounts first);
   - **Bundle Identifier**: replace `org.example.orkestr` with the final id.
     Also change `appId` in `capacitor.config.json` to the same id, so the
     next `cap sync` does not disagree.
2. **Export compliance.** The app uses only standard HTTPS. Add to
   `ios/App/App/Info.plist`:
   ```xml
   <key>ITSAppUsesNonExemptEncryption</key>
   <false/>
   ```
   App Store Connect then stops asking for each build.
3. **Version.** Under **General**, set **Version** (`MARKETING_VERSION`,
   generated as 1.0) and raise **Build** (`CURRENT_PROJECT_VERSION`,
   generated as 1) for every upload.
4. **App icon and launch screen.**
   - Icon: `ios/App/App/Assets.xcassets/AppIcon.appiconset`. Replace
     `AppIcon-512@2x.png` with a 1024x1024 PNG without transparency.
   - Launch screen: `ios/App/App/Base.lproj/LaunchScreen.storyboard`, which
     shows `ios/App/App/Assets.xcassets/Splash.imageset` (three 2732x2732
     images). Replace those images, or edit the storyboard.
   - These files live in the generated `ios/` folder, which is not in Git.
     Keep the originals somewhere safe, and add them again after a fresh
     `npx cap add ios`.
5. **Archive and upload.**
   - Choose **Any iOS Device (arm64)** as the destination.
   - Run **Product > Archive**.
   - When the Organizer opens, choose **Distribute App > App Store Connect**.
   - For TestFlight only, choose **TestFlight Internal Only** where Xcode
     offers it.
   - Xcode uploads the build. It appears in App Store Connect under
     **TestFlight** after processing (usually minutes).
   - The App Store Connect app record (name, bundle id, privacy labels) must
     exist first: owner gate 4.

### Keeping the generated project in step

Run `npm run ios:prepare` after any change in `native/`, `www/` or
`capacitor.config.json`, and after a fresh checkout. It does not touch
signing, the team, the icon or the launch screen.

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
cd v2/apps/ios && npm test
```

They need no dependencies installed and no Mac, and they do not compile
Swift.
