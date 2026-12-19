#!/usr/bin/env bash
# Adds Chromium to a staged app bundle: the framework and the helper apps Chromium starts its other
# processes from (renderers, GPU, network), all signed. The app's own signature comes after (bundle.sh).
#
#   chromium-bundle.sh APP HELPER_BINARY BUNDLE_ID [SIGNING_IDENTITY]
#
# CEF_PATH is the exported framework folder (default ~/.local/share/cef; made by cef-rs's export-cef-dir,
# the version the `cef` crate in app/Cargo.toml names). Without it the app is bundled with no Chromium and
# the browser tile uses the system's WebKit.
set -euo pipefail
app="$1"; helper_bin="$2"; bundle_id="$3"; identity="${4:--}"
cef="${CEF_PATH:-$HOME/.local/share/cef}"
here="$(cd "$(dirname "$0")" && pwd)"
# cef-dll-sys downloads to a versioned subdirectory on a fresh Mac. Use the
# same version and architecture as Cargo, preferring it to an older flat export.
version=$(awk '/^name = "cef-dll-sys"$/ { getline; split($0, parts, /[+"]/); print parts[3]; exit }' "$here/../Cargo.lock")
arch=$(rustc -vV | awk '/^host: / { split($2, parts, "-"); print parts[1] }')
versioned="$cef/$version/cef_macos_$arch"
if [[ -n "$version" && -d "$versioned/Chromium Embedded Framework.framework" ]]; then
  cef="$versioned"
fi
framework="$cef/Chromium Embedded Framework.framework"
if [[ ! -d "$framework" || ! -x "$helper_bin" ]]; then
  echo "chromium-bundle: no Chromium framework at $cef (or no helper binary); bundling without it" >&2
  exit 0
fi
exec_name=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")
frameworks="$app/Contents/Frameworks"
mkdir -p "$frameworks"
# -c: an APFS clone (instant, no extra disk) where it can be.
cp -Rc "$framework" "$frameworks/" 2> /dev/null || cp -R "$framework" "$frameworks/"
for kind in "" " (GPU)" " (Renderer)" " (Plugin)" " (Alerts)"; do
  name="$exec_name Helper$kind"
  helper="$frameworks/$name.app"
  mkdir -p "$helper/Contents/MacOS"
  cp "$helper_bin" "$helper/Contents/MacOS/$name"
  suffix=$(printf '%s' "$kind" | tr -cd '[:alpha:]' | tr '[:upper:]' '[:lower:]')
  cat > "$helper/Contents/Info.plist" << PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>$name</string>
  <key>CFBundleDisplayName</key><string>$name</string>
  <key>CFBundleIdentifier</key><string>$bundle_id.helper${suffix:+.$suffix}</string>
  <key>CFBundleExecutable</key><string>$name</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>2.0</string>
  <key>CFBundleVersion</key><string>2.0</string>
  <key>LSEnvironment</key><dict><key>MallocNanoZone</key><string>0</string></dict>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>LSUIElement</key><string>1</string>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSBluetoothAlwaysUsageDescription</key><string>A page in Turtwig's browser asked to use a passkey or security key, which can be found over Bluetooth.</string>
  <key>NSCameraUsageDescription</key><string>A page in Turtwig's browser asked to use the camera.</string>
  <key>NSMicrophoneUsageDescription</key><string>A page in Turtwig's browser asked to use the microphone.</string>
  <key>NSLocationUsageDescription</key><string>A page in Turtwig's browser asked for your location.</string>
  <key>NSLocationWhenInUseUsageDescription</key><string>A page in Turtwig's browser asked for your location.</string>
  <key>NSLocalNetworkUsageDescription</key><string>Pages in Turtwig's browser reach servers on your local network, such as dev servers.</string>
  <key>NSWebBrowserPublicKeyCredentialUsageDescription</key><string>A page in Turtwig's browser asked to sign you in with a passkey.</string>
</dict>
</plist>
PLIST
done
# Inside out: the framework's libraries, the framework, then each helper.
find "$frameworks/Chromium Embedded Framework.framework/Libraries" -name '*.dylib' -exec codesign --force --sign "$identity" {} + > /dev/null 2>&1
codesign --force --sign "$identity" "$frameworks/Chromium Embedded Framework.framework" > /dev/null 2>&1
for helper in "$frameworks"/*Helper*.app; do
  codesign --force --sign "$identity" --entitlements "$here/entitlements.plist" "$helper" > /dev/null 2>&1
done
echo "chromium-bundle: Chromium added to $app"
