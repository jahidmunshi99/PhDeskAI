#!/usr/bin/env bash
#
# Builds the macOS release on THIS Mac: PhDeskAI.app for Apple silicon (the engines use Metal; Intel Macs are
# not supported), signed with $PHDESKAI_MAC_IDENTITY (a persistent self-signed certificate keeps the Microphone
# permission across updates) or, when that is not set, ad-hoc ("-"). Neither is notarised by Apple.
# survives updates, wrapped as a branded .pkg and a .dmg.
#
# Needs the engines first: scripts/build-engine.sh (llama-server, whisper-cli, sd-cli, phdeskai-chrome-bridge).
# Usage: scripts/release-macos.sh [out-dir]      (default: dist/)

set -euo pipefail
HERE=$(cd "$(dirname "$0")/.." && pwd)
OUT=${1:-"$HERE/dist"}
IDENTITY="${PHDESKAI_MAC_IDENTITY:--}"
BUNDLE_ID=io.github.jahidmunshi99.phdeskai
TRIPLE=aarch64-apple-darwin

for b in llama-server whisper-cli whisper-quantize sd-cli phdeskai-chrome-bridge phdeskai-ocr phdeskai-pdf phdeskai-control tesseract; do
  [ -x "$HERE/app/src-tauri/binaries/$b-$TRIPLE" ] || { echo "missing engine $b: run scripts/build-engine.sh" >&2; exit 1; }
done

# Few parallel jobs, low priority: an unlimited build froze a 24 GB Mac (2026-12-09).
export CARGO_BUILD_JOBS="${PHDESKAI_BUILD_JOBS:-4}"
# Never publish this Mac's folder paths (user name, folder layout): Rust records source paths for error
# messages; map the home folder to a neutral name.
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build"
cd "$HERE/app"
nice -n 10 npx tauri build --target "$TRIPLE" --bundles app
APP="$HERE/target.noindex/$TRIPLE/release/bundle/macos/PhDeskAI.app"
[ -d "$APP" ] || { echo "no app bundle at $APP" >&2; exit 1; }

for b in phdeskai llama-server whisper-cli whisper-quantize sd-cli phdeskai-chrome-bridge phdeskai-ocr phdeskai-pdf phdeskai-control tesseract; do
  [ -x "$APP/Contents/MacOS/$b" ] || { echo "bundle lacks $b" >&2; exit 1; }
done

# Release gate: nothing in the bundle may carry this Mac's home folder or user name.
LEAKS=$(/usr/bin/grep -rlaF -e "$HOME" -e "/Users/$(/usr/bin/id -un)/" "$APP" || true)
if [ -n "$LEAKS" ]; then
  echo "refusing to package: these files contain $HOME:" >&2
  echo "$LEAKS" >&2
  exit 1
fi
[ -f "$APP/Contents/Resources/chrome-extension/manifest.json" ] || { echo "bundle lacks the Chrome extension" >&2; exit 1; }
[ -f "$APP/Contents/Resources/licenses/NOTICE.txt" ] || { echo "bundle lacks the licences" >&2; exit 1; }
[ -f "$APP/Contents/Resources/tessdata/ben.traineddata" ] || { echo "bundle lacks the Bangla text data" >&2; exit 1; }

# Hardened runtime (no injected libraries, no debugger attach), each binary signed on its own, the app last.
ENT="$HERE/app/src-tauri/Entitlements.plist"
for b in llama-server whisper-cli whisper-quantize sd-cli phdeskai-chrome-bridge phdeskai-ocr phdeskai-pdf phdeskai-control tesseract; do
  codesign --force --options runtime --sign "$IDENTITY" --identifier "io.github.jahidmunshi99.phdeskai.$b" --timestamp=none "$APP/Contents/MacOS/$b"
done
codesign --force --options runtime --entitlements "$ENT" --sign "$IDENTITY" --identifier "$BUNDLE_ID" --timestamp=none "$APP"
codesign --verify --deep --strict "$APP"
# (Read into a variable first: "grep -q" closing a pipe early fails the pipeline under pipefail.)
SIGINFO=$(codesign -d --verbose=2 "$APP" 2>&1)
# (Ad-hoc signatures read "flags=0x10002(adhoc,runtime)", certificate ones "flags=0x10000(runtime)".)
[[ "$SIGINFO" =~ flags=0x[0-9a-f]+\(([a-z-]+,)*runtime(,[a-z-]+)*\) ]] || { echo "hardened runtime missing" >&2; echo "$SIGINFO" >&2; exit 1; }
REQ=$(codesign -d -r- "$APP" 2>&1)
if [ "$IDENTITY" != "-" ]; then
  echo "$REQ" | grep -q 'certificate leaf' || { echo "signature does not use the certificate:"; echo "$REQ"; exit 1; } >&2
  echo "$REQ" | grep -q 'cdhash' && { echo "ad-hoc signature (cdhash) although $IDENTITY was asked for" >&2; exit 1; }
else
  echo "note: ad-hoc signed (no PHDESKAI_MAC_IDENTITY); macOS asks for 'Open Anyway' once, and the Microphone permission is asked again after each update" >&2
fi

VERSION=$(/usr/libexec/PlistBuddy -c 'Print CFBundleShortVersionString' "$APP/Contents/Info.plist")
echo "==> PhDeskAI $VERSION (Apple silicon), signed with $IDENTITY"
mkdir -p "$OUT"

# .pkg -- quits a running copy first and reopens it after (app/packaging/pkg-scripts).
PKGROOT=$(mktemp -d); PKGTMP=$(mktemp -d); DMGSRC=$(mktemp -d)
trap 'rm -rf "$PKGROOT" "$PKGTMP" "$DMGSRC"' EXIT
mkdir -p "$PKGROOT/Applications" "$PKGTMP/res"
cp -R "$APP" "$PKGROOT/Applications/"
sed "s/__VERSION__/$VERSION/g" "$HERE/app/packaging/welcome.html"    > "$PKGTMP/res/welcome.html"
sed "s/__VERSION__/$VERSION/g" "$HERE/app/packaging/conclusion.html" > "$PKGTMP/res/conclusion.html"
# Not relocatable: an update always lands in /Applications, never in some other copy of PhDeskAI.app.
pkgbuild --analyze --root "$PKGROOT" "$PKGTMP/component.plist"
# The key may be missing (missing = relocatable): set it, or add it.
/usr/libexec/PlistBuddy -c 'Set :0:BundleIsRelocatable false' "$PKGTMP/component.plist" 2>/dev/null \
  || /usr/libexec/PlistBuddy -c 'Add :0:BundleIsRelocatable bool false' "$PKGTMP/component.plist"
[ "$(/usr/libexec/PlistBuddy -c 'Print :0:BundleIsRelocatable' "$PKGTMP/component.plist")" = false ] || { echo "pkg still relocatable" >&2; exit 1; }
pkgbuild --root "$PKGROOT" --component-plist "$PKGTMP/component.plist" --install-location / --identifier "$BUNDLE_ID" --version "$VERSION" \
  --scripts "$HERE/app/packaging/pkg-scripts" --ownership recommended "$PKGTMP/component.pkg"
cat > "$PKGTMP/distribution.xml" <<XML
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="1">
  <title>PhDeskAI</title>
  <welcome file="welcome.html" mime-type="text/html"/>
  <conclusion file="conclusion.html" mime-type="text/html"/>
  <volume-check><allowed-os-versions><os-version min="13.3"/></allowed-os-versions></volume-check>
  <options customize="never" require-scripts="false" hostArchitectures="arm64"/>
  <choices-outline><line choice="default"/></choices-outline>
  <choice id="default"><pkg-ref id="$BUNDLE_ID"/></choice>
  <pkg-ref id="$BUNDLE_ID" version="$VERSION">component.pkg</pkg-ref>
</installer-gui-script>
XML
PKG="$OUT/PhDeskAI-$VERSION.pkg"
rm -f "$PKG"
productbuild --distribution "$PKGTMP/distribution.xml" --resources "$PKGTMP/res" --package-path "$PKGTMP" "$PKG"

# .dmg -- the app and an Applications shortcut to drag it onto.
cp -R "$APP" "$DMGSRC/"
ln -s /Applications "$DMGSRC/Applications"
DMG="$OUT/PhDeskAI-$VERSION.dmg"
rm -f "$DMG"
# hdiutil fails now and then with "Resource busy" (Spotlight/XProtect scanning the new image): retry.
for try in 1 2 3 4 5; do
  hdiutil create -quiet -volname "PhDeskAI $VERSION" -srcfolder "$DMGSRC" -fs HFS+ -format UDZO "$DMG" && break
  [ "$try" = 5 ] && { echo "hdiutil failed 5 times" >&2; exit 1; }
  echo "hdiutil failed (try $try), retrying" >&2; rm -f "$DMG"; sleep $((try * 10))
done

# Update signatures (the app's updater refuses an installer without one). In CI the release job signs every
# file centrally from SHA256SUMS (see .github/workflows/release.yml); here only when a local key exists.
KEY="${PHDESKAI_UPDATE_KEY:-$HOME/.phdeskai-release/update-signing.key}"
if [ -f "$KEY" ]; then
  (cd "$HERE" && nice -n 10 cargo run -q --release -p phdeskai-core --example release_sign -- sign "$KEY" "$PKG" "$DMG")
else
  echo "note: no update-signing key at $KEY; installers are not signed for the updater (CI signs them)" >&2
fi
(cd "$OUT" && shasum -a 256 "PhDeskAI-$VERSION.pkg" "PhDeskAI-$VERSION.dmg" > "PhDeskAI-$VERSION.sha256")
ls -lh "$PKG" "$DMG"
