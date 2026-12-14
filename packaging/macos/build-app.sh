#!/usr/bin/env bash
# Build "rpt-rs Report Exporter.app" for Apple Silicon (aarch64-apple-darwin).
#
# Run ON A MAC, from anywhere in the checkout. Needs Xcode Command Line Tools (xcode-select --install)
# and rustup. The resulting app needs none of that: it is two self-contained Rust binaries
# (the GUI and the bundled rpt-render) linked only against macOS system libraries.
#
#   packaging/macos/build-app.sh
#
# Optional environment:
#   BUNDLE_ID          CFBundleIdentifier (default: org.rpt-rs.report-exporter)
#   CODESIGN_IDENTITY  e.g. "Developer ID Application: Your Name (TEAMID)". Unset = ad-hoc signature,
#                      which runs on this Mac but is blocked by Gatekeeper when downloaded elsewhere.
#   NOTARY_PROFILE     a `xcrun notarytool store-credentials` profile name; with CODESIGN_IDENTITY,
#                      the app is notarized and the ticket stapled.
#
# Output: dist/rpt-rs Report Exporter.app and dist/rpt-rs-Report-Exporter-<version>-macos-arm64.zip
set -euo pipefail

cd "$(dirname "$0")/../.."

if [[ "$(uname -s)" != "Darwin" ]]; then
  echo "error: build-app.sh must run on macOS (it needs the macOS SDK, codesign and notarytool)." >&2
  exit 1
fi

TARGET=aarch64-apple-darwin
# The oldest macOS the app supports (Info.plist LSMinimumSystemVersion). rustc defaults to 11.0 for
# this target, but C code built by build scripts (ring, SQLite) would otherwise target the build
# machine's SDK version and fail to load on older Macs.
export MACOSX_DEPLOYMENT_TARGET=11.0
APP_NAME="rpt-rs Report Exporter"
BUNDLE_ID="${BUNDLE_ID:-org.rpt-rs.report-exporter}"
VERSION="$(awk -F'"' '/^\[workspace\.package\]/{f=1} f && /^version/{print $2; exit}' Cargo.toml)"
DIST=dist
APP="$DIST/$APP_NAME.app"
ZIP="$DIST/rpt-rs-Report-Exporter-$VERSION-macos-arm64.zip"

echo "==> Building $APP_NAME $VERSION for $TARGET"
rustup target add "$TARGET" >/dev/null
cargo build --release --target "$TARGET" -p rpt-gui -p rpt-render-cli
BIN="target/$TARGET/release"

echo "==> Assembling $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN/rpt-gui" "$BIN/rpt-render" "$APP/Contents/MacOS/"
# The release profile keeps line tables for backtraces; the app ships without them.
strip -x "$APP/Contents/MacOS/rpt-gui" "$APP/Contents/MacOS/rpt-render"
sed -e "s/@VERSION@/$VERSION/g" -e "s/@BUNDLE_ID@/$BUNDLE_ID/g" \
  packaging/macos/Info.plist >"$APP/Contents/Info.plist"
plutil -lint "$APP/Contents/Info.plist" >/dev/null
# The icon: every size macOS asks for, cut from the 1024 px source (packaging/macos/make-icon.ps1
# draws it). sips and iconutil ship with macOS.
ICONSET="$(mktemp -d)/AppIcon.iconset"
mkdir -p "$ICONSET"
for s in 16 32 128 256 512; do
  sips -z "$s" "$s" packaging/macos/AppIcon.png --out "$ICONSET/icon_${s}x${s}.png" >/dev/null
  sips -z "$((s * 2))" "$((s * 2))" packaging/macos/AppIcon.png --out "$ICONSET/icon_${s}x${s}@2x.png" >/dev/null
done
iconutil -c icns "$ICONSET" -o "$APP/Contents/Resources/AppIcon.icns"
rm -rf "$(dirname "$ICONSET")"
cp LICENSE "$APP/Contents/Resources/"
[[ -f THIRD-PARTY-NOTICES.md ]] && cp THIRD-PARTY-NOTICES.md "$APP/Contents/Resources/"

echo "==> Minimum macOS of each binary (expect 11.0)"
for b in rpt-gui rpt-render; do
  minos="$(otool -l "$APP/Contents/MacOS/$b" | awk '/LC_BUILD_VERSION/{f=1} f && /minos/{print $2; exit}')"
  echo "    $b: $minos"
  if [[ "$minos" != "$MACOSX_DEPLOYMENT_TARGET" ]]; then
    echo "error: $b requires macOS $minos, expected $MACOSX_DEPLOYMENT_TARGET" >&2
    exit 1
  fi
done

echo "==> Linked libraries (expect only /usr/lib and /System/Library entries)"
for b in rpt-gui rpt-render; do
  otool -L "$APP/Contents/MacOS/$b" | tail -n +2
  if otool -L "$APP/Contents/MacOS/$b" | tail -n +2 | grep -vqE '^[[:space:]]*(/usr/lib/|/System/Library/)'; then
    echo "error: $b links a library outside the OS; it would not run on a clean Mac." >&2
    exit 1
  fi
done

# Sign inside-out: the helper binary first, then the bundle (never --deep).
if [[ -n "${CODESIGN_IDENTITY:-}" ]]; then
  echo "==> Signing with $CODESIGN_IDENTITY (hardened runtime)"
  SIGN=(codesign --force --timestamp --options runtime --sign "$CODESIGN_IDENTITY")
else
  echo "==> Ad-hoc signing (no CODESIGN_IDENTITY): fine on this Mac, blocked by Gatekeeper elsewhere"
  SIGN=(codesign --force --sign -)
fi
"${SIGN[@]}" "$APP/Contents/MacOS/rpt-render"
"${SIGN[@]}" "$APP"
codesign --verify --strict --verbose=2 "$APP"

rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"

if [[ -n "${CODESIGN_IDENTITY:-}" && -n "${NOTARY_PROFILE:-}" ]]; then
  echo "==> Notarizing (this waits for Apple)"
  xcrun notarytool submit "$ZIP" --keychain-profile "$NOTARY_PROFILE" --wait
  xcrun stapler staple "$APP"
  spctl --assess --type execute --verbose "$APP"
  # Re-zip so the archive carries the stapled ticket.
  rm -f "$ZIP"
  ditto -c -k --keepParent "$APP" "$ZIP"
fi

echo "==> Done"
echo "    $APP"
echo "    $ZIP"
