#!/usr/bin/env bash
# Build the native app and this Mac's daemon in release mode and install the app as ~/Applications/Turtwig.app.
set -euo pipefail
cd "$(dirname "$0")/.."
export PATH="$HOME/.cargo/bin:$PATH"
cargo build --release -p agent-box-app -p agent-boxd
output=""
if [[ "${1:-}" == "--output" && -n "${2:-}" ]]; then
  output="$2"
elif [[ $# -ne 0 ]]; then
  echo 'usage: bundle.sh [--output /path/to/Turtwig.app]' >&2
  exit 2
fi
parent="${output:-$HOME/Applications/Turtwig.app}"
mkdir -p "$(dirname "$parent")"
stage=$(mktemp -d "$(dirname "$parent")/.turtwig-stage.XXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/Turtwig.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/agent-box "$app/Contents/MacOS/Turtwig"
# The bundle icon comes from the settings' logo, like the Dock icon the running app shows.
iconset=$(mktemp -d)/AppIcon.iconset
"$app/Contents/MacOS/Turtwig" --iconset "$iconset" && iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"
cat > "$app/Contents/Info.plist" << 'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Turtwig</string>
  <key>CFBundleDisplayName</key><string>Turtwig</string>
  <key>CFBundleIdentifier</key><string>com.jarron.turtwig</string>
  <key>CFBundleIconFile</key><string>AppIcon</string>
  <key>CFBundleExecutable</key><string>Turtwig</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>2.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSAppleEventsUsageDescription</key><string>Turtwig agents and terminal commands can ask to control apps such as Google Chrome for tasks you request.</string>
  <key>NSScreenCaptureUsageDescription</key><string>Turtwig agents can view windows to help with desktop tasks you request.</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST
# A real (even self-signed) signature lets macOS show its notifications and Dock badge; ad-hoc can't.
identity=$(security find-identity -p codesigning 2> /dev/null | awk -F'"' '/Turtwig Local Signing/ {print $2; exit}')
# allow-jit lets wasmtime compile scripts to machine code.
codesign --force --sign "${identity:--}" --entitlements app/entitlements.plist "$app" > /dev/null 2>&1
codesign --verify --strict "$app"
# A locked keychain must not silently replace a signed install with an ad-hoc
# build. Check the actual requirement, including the certificate, before install.
installed="${TURTWIG_APP_PATH:-$HOME/Applications/Turtwig.app}"
if [[ -d "$installed" ]]; then
  requirement=$(codesign -dr- "$installed" 2>&1 | sed -n 's/^designated => //p')
  if [[ "$requirement" == *"certificate "* ]]; then
    codesign --verify --strict -R="$requirement" "$app" || {
      echo "Signing identity changed. Check the Turtwig Local Signing key before updating." >&2
      exit 1
    }
  fi
fi
if [[ -n "$output" ]]; then
  [[ ! -e "$output" ]] || { echo "output already exists: $output" >&2; exit 1; }
  mv "$app" "$output"
  echo "staged $output"
else
  python3 ../bin/app-update install --bundle "$app"
fi
