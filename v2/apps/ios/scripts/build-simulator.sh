#!/usr/bin/env bash
# Unsigned iOS Simulator build and smoke check. macOS with Xcode only; it
# never signs and needs no Apple account.
#
#   cd v2/apps/ios && npm ci && npm run ios:simulator
#
# Output: build/ (derived data), build/smoke.png (start page screenshot),
# build/cookie-selftest.log (native server-change regression, must PASS).
set -euo pipefail
cd "$(dirname "$0")/.."
[[ $(uname) == Darwin ]] || { echo 'BLOCKED: needs macOS with Xcode (xcodebuild, simctl)' >&2; exit 2; }
node scripts/prepare-ios.mjs
xcodebuild -project ios/App/App.xcodeproj -scheme App -configuration Debug \
  -sdk iphonesimulator -destination 'generic/platform=iOS Simulator' \
  -derivedDataPath build CODE_SIGNING_ALLOWED=NO build
app=$(find build/Build/Products/Debug-iphonesimulator -maxdepth 1 -name '*.app' | head -1)
[[ -n $app ]] || { echo 'No .app produced' >&2; exit 1; }
device=$(xcrun simctl list devices available | sed -n 's/^ *iPhone[^(]*(\([0-9A-F-]*\)).*/\1/p' | head -1)
[[ -n $device ]] || { echo 'No available iPhone simulator' >&2; exit 1; }
xcrun simctl boot "$device" 2>/dev/null || true
xcrun simctl install "$device" "$app"
bundle=$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Info.plist")
xcrun simctl launch "$device" "$bundle"
sleep 5
xcrun simctl io "$device" screenshot build/smoke.png
# Server-change regression (Debug only): seeds both cookie stores, changes
# A -> B, A -> B -> A and A -> A:8443, runs the cookie sync, inspects both.
xcrun simctl terminate "$device" "$bundle" 2>/dev/null || true
xcrun simctl launch --console-pty "$device" "$bundle" -OrkestrCookieSelfTest > build/cookie-selftest.log 2>&1 &
launcher=$!
# Up to 5 server changes, each bounded by the wipe deadline (10 s) plus 15 s.
for _ in $(seq 1 180); do grep -q ORKESTR_COOKIE_SELFTEST build/cookie-selftest.log && break; sleep 1; done
kill "$launcher" 2>/dev/null || true
grep ORKESTR_COOKIE_SELFTEST build/cookie-selftest.log || { echo 'Cookie self-test did not report' >&2; exit 1; }
grep -q 'ORKESTR_COOKIE_SELFTEST PASS' build/cookie-selftest.log || { echo 'Cookie self-test failed' >&2; exit 1; }
echo "Built $app; start page screenshot: build/smoke.png; cookie self-test PASS"
