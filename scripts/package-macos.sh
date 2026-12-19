#!/bin/sh
# Builds the drag-to-Applications disk image and the full installer for updates.
# Requires Python 3.11+ for the isolated Finder layout tool. Mico.app carries what it needs: lilv for LV2 plugins
# (scripts/macos/build-lilv.sh) and RNNoise next to Mico's own effects. Runs on macOS with the
# Xcode command line tools; downloads pinned sources.
#
#   sh scripts/package-macos.sh [out-dir]        # default: dist
#
# Builds for Apple silicon and Intel and joins them (set MICO_MAC_TARGETS to build fewer).
# Signing: ad hoc unless MICO_SIGN_IDENTITY names a "Developer ID Application" identity;
# MICO_INSTALLER_IDENTITY ("Developer ID Installer") signs the package; MICO_NOTARY_PROFILE (a
# `xcrun notarytool store-credentials` profile) notarizes and staples the image.
set -eu
umask 022
cd "$(dirname "$0")/.."
[ "$(uname -s)" = Darwin ] || { echo "Requires macOS" >&2; exit 1; }
out=${1:-dist}
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
targets=${MICO_MAC_TARGETS:-aarch64-apple-darwin x86_64-apple-darwin}
identity=${MICO_SIGN_IDENTITY:--}

# 1. build each architecture, then join them
for t in $targets; do
    rustup target add "$t" >/dev/null
    CARGO_BUILD_TARGET=$t cargo xtask build app "$stage/build-$t" --release
done
first=$(echo "$targets" | cut -d' ' -f1)
bin=$stage/bin
mkdir -p "$bin/plugins"
for f in mico mico-gui micod micod-coreaudio mico-fx-host MicoMic plugins/mico-input-sensitivity.clap plugins/mico-delay.clap plugins/mico-compressor.clap plugins/mico-voice.clap plugins/mico-noise.clap plugins/mico-eq.clap; do
    set --
    for t in $targets; do set -- "$@" "$stage/build-$t/$f"; done
    if [ $# -gt 1 ]; then lipo -create "$@" -output "$bin/$f"; else cp "$1" "$bin/$f"; fi
done
version=$("$bin/mico" --version | cut -d' ' -f2)
if [ -n "${RELEASE_TAG:-}" ] && [ "$RELEASE_TAG" != "v$version" ]; then
    echo "Tag $RELEASE_TAG does not match Mico v$version" >&2
    exit 1
fi

# 2. Mico.app
app_root=$stage/app-root
app=$app_root/Applications/Mico.app
mkdir -p "$app/Contents/MacOS/plugins" "$app/Contents/Resources" "$app/Contents/Frameworks"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
for f in mico mico-gui micod micod-coreaudio mico-fx-host plugins/mico-input-sensitivity.clap plugins/mico-delay.clap plugins/mico-compressor.clap plugins/mico-voice.clap plugins/mico-noise.clap plugins/mico-eq.clap; do
    cp "$bin/$f" "$app/Contents/MacOS/$f"
done
iconset=$stage/mico.iconset
mkdir "$iconset"
swift scripts/macos/icon.swift crates/mico-gui/assets/mico-logo.png "$stage/dock.png"
for size in 16 32 128 256 512; do
    sips -z $size $size "$stage/dock.png" --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double "$stage/dock.png" --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/mico.icns"
cp LICENSE "$app/Contents/Resources/LICENSE"
mkdir -p "$app/Contents/Resources/licenses"
cp plugins/CREDITS.md crates/mico-gui/assets/emoji/Noto-LICENSE crates/mico-gui/assets/emoji/Unicode-LICENSE \
    "$app/Contents/Resources/licenses/"

# lilv, so LV2 plugins load without Homebrew (the effects host looks in ../Frameworks)
lilv=$(sh scripts/macos/build-lilv.sh "${MICO_MAC_CACHE:-$out/.cache}")
cp "$lilv" "$app/Contents/Frameworks/liblilv-0.0.dylib"
cp "$(dirname "$lilv")/lilv-COPYING" "$app/Contents/Resources/licenses/lilv-COPYING"


# 3. Mico Mic.driver, installed by a package
driver_root=$stage/driver-root
driver="$driver_root/Library/Audio/Plug-Ins/HAL/Mico Mic.driver"
mkdir -p "$driver/Contents/MacOS"
sed "s/@VERSION@/$version/g" packaging/macos/driver-Info.plist > "$driver/Contents/Info.plist"
cp "$bin/MicoMic" "$driver/Contents/MacOS/MicoMic"
mkdir "$stage/scripts"
cp packaging/macos/postinstall "$stage/scripts/postinstall"

# 4. signatures: innermost first
sign() {
    if [ "$identity" = - ]; then
        codesign --force --sign - "$@"
    else
        codesign --force --timestamp --options runtime --sign "$identity" "$@"
    fi
}
# lilv keeps its .dylib extension; the effects below are already named .clap.
sign "$app/Contents/Frameworks/liblilv-0.0.dylib"
for f in "$app"/Contents/MacOS/plugins/*.clap mico mico-fx-host micod micod-coreaudio; do
    case $f in /*) p=$f ;; *) p="$app/Contents/MacOS/$f" ;; esac
    sign --entitlements packaging/macos/entitlements.plist "$p"
done
sign "$driver"
codesign --verify --strict "$driver"

# 5. one installer: the app, then the driver (its script restarts Core Audio and opens Mico).
# A relocatable bundle would "upgrade" any other copy the installer finds (in a build folder,
# say) instead of going to /Applications or /Library/Audio/Plug-Ins/HAL.
component() { # root id scripts out
    plist=$stage/$2.plist
    pkgbuild --analyze --root "$1" "$plist" >/dev/null
    plutil -replace 0.BundleIsRelocatable -bool NO "$plist"
    pkgbuild --root "$1" --component-plist "$plist" --identifier "$2" --version "$version" \
        --install-location / --scripts "$3" "$4"
}
mkdir -p "$stage/pkgs" "$stage/app-scripts" "$stage/dmg"
cp packaging/macos/preinstall "$stage/app-scripts/preinstall"
component "$driver_root" io.github.paoloose.mico.driver "$stage/scripts" "$stage/pkgs/driver.pkg"
# Finder copies only the app. Seal the same driver inside it for first launch.
set -- --package "$stage/pkgs/driver.pkg"
if [ -n "${MICO_INSTALLER_IDENTITY:-}" ]; then
    set -- "$@" --sign "$MICO_INSTALLER_IDENTITY"
fi
productbuild "$@" "$app/Contents/Resources/Install Mico.pkg"
sign --entitlements packaging/macos/entitlements.plist "$app"
codesign --verify --deep --strict "$app"
component "$app_root" io.github.paoloose.mico "$stage/app-scripts" "$stage/pkgs/app.pkg"
sed "s/@VERSION@/$version/g" packaging/macos/distribution.xml > "$stage/distribution.xml"
set -- --distribution "$stage/distribution.xml" --package-path "$stage/pkgs"
if [ -n "${MICO_INSTALLER_IDENTITY:-}" ]; then
    set -- "$@" --sign "$MICO_INSTALLER_IDENTITY"
fi
productbuild "$@" "$stage/dmg/Install Mico.pkg"

# 6. the disk image
cp packaging/macos/README.txt "$stage/dmg/README.txt"
dmg=$out/mico-macos-$version.dmg
rm -f "$dmg"
swift scripts/macos/background.swift "$stage/dmg/Mico.tiff"
python3 -m venv "$stage/layout"
"$stage/layout/bin/pip" install --disable-pip-version-check --only-binary=:all: --require-hashes -r packaging/macos/requirements.txt
"$stage/layout/bin/dmgbuild" -s packaging/macos/dmg.py -D "app=$app" -D "root=$stage/dmg" "Mico $version" "$dmg"
if [ "$identity" != - ]; then
    codesign --force --timestamp --sign "$identity" "$dmg"
fi
if [ -n "${MICO_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$dmg" --keychain-profile "$MICO_NOTARY_PROFILE" --wait
    xcrun stapler staple "$dmg"
fi

# 7. check what users download: mount it, unpack the installer, run the CLI, scan the
# bundled plugins; lilv must load (LV2 is not among the unavailable formats)
mnt=$stage/mnt
mkdir "$mnt"
hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg" >/dev/null
trap 'hdiutil detach "$mnt" >/dev/null 2>&1 || true; rm -rf "$stage"' EXIT
[ "$(readlink "$mnt/Applications")" = /Applications ]
[ -s "$mnt/.DS_Store" ] && [ -s "$mnt/.background.tiff" ] || exit 1
codesign --verify --deep --strict "$mnt/Mico.app"
pkgutil --expand-full "$mnt/Mico.app/Contents/Resources/Install Mico.pkg" "$stage/first-launch"
[ -x "$stage/first-launch/driver.pkg/Payload/Library/Audio/Plug-Ins/HAL/Mico Mic.driver/Contents/MacOS/MicoMic" ]
pkgutil --expand-full "$mnt/Install Mico.pkg" "$stage/expanded"
hdiutil detach "$mnt" >/dev/null
macos=$stage/expanded/app.pkg/Payload/Applications/Mico.app/Contents/MacOS
"$macos/mico" --version
"$macos/micod" --print-backend
codesign --verify --deep --strict "$macos/../.."
for p in mico-input-sensitivity mico-delay mico-compressor mico-voice mico-noise mico-eq; do
    "$macos/mico-fx-host" --scan-file clap "$macos/plugins/$p.clap" |
        grep -q "clap:site.paoloose.apps.mico" ||
        { echo "bundled plugin $p does not scan" >&2; exit 1; }
done
MICO_PLUGIN_PATH="$macos/plugins" MICO_PLUGIN_PATH_ONLY=1 "$macos/mico-fx-host" --scan |
    grep -q '"unavailable":{}' || { echo "the bundled lilv does not load" >&2; exit 1; }
[ -x "$stage/expanded/driver.pkg/Payload/Library/Audio/Plug-Ins/HAL/Mico Mic.driver/Contents/MacOS/MicoMic" ]
(cd "$out" && shasum -a 256 "$(basename "$dmg")" > "$(basename "$dmg").sha256")
echo "Mico $version for macOS: $dmg"
