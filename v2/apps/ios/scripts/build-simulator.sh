#!/usr/bin/env bash
# Unsigned iOS Simulator build and smoke check. macOS with Xcode only; it
# never signs and needs no Apple account.
#
#   cd v2/apps/ios && npm ci && npm run ios:simulator
#
# Output: build/ (derived data), build/smoke.png (start page screenshot).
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
xcrun simctl launch "$device" "$(/usr/libexec/PlistBuddy -c 'Print CFBundleIdentifier' "$app/Info.plist")"
sleep 5
xcrun simctl io "$device" screenshot build/smoke.png
echo "Built $app; start page screenshot: build/smoke.png"
