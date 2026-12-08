#!/bin/sh
# Builds the macOS disk image: Mico.app, "Install Mico Mic.pkg" (the virtual microphone
# driver) and a short read-me. Runs on macOS with the Xcode command line tools.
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
for f in mico mico-gui micod micod-coreaudio mico-fx-host MicoMic plugins/mico-input-sensitivity.clap plugins/mico-delay.clap; do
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
app=$stage/dmg/Mico.app
mkdir -p "$app/Contents/MacOS/plugins" "$app/Contents/Resources"
sed "s/@VERSION@/$version/g" packaging/macos/Info.plist > "$app/Contents/Info.plist"
for f in mico mico-gui micod micod-coreaudio mico-fx-host plugins/mico-input-sensitivity.clap plugins/mico-delay.clap; do
    cp "$bin/$f" "$app/Contents/MacOS/$f"
done
iconset=$stage/mico.iconset
mkdir "$iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size packaging/linux/mico.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double packaging/linux/mico.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/mico.icns"
cp LICENSE "$app/Contents/Resources/LICENSE"
mkdir -p "$app/Contents/Resources/licenses"
cp crates/mico-gui/assets/emoji/Noto-LICENSE crates/mico-gui/assets/emoji/Unicode-LICENSE \
    "$app/Contents/Resources/licenses/"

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
for f in "$app"/Contents/MacOS/plugins/*.clap mico mico-fx-host micod micod-coreaudio; do
    case $f in /*) p=$f ;; *) p="$app/Contents/MacOS/$f" ;; esac
    sign --entitlements packaging/macos/entitlements.plist "$p"
done
sign --entitlements packaging/macos/entitlements.plist "$app"
sign "$driver"
codesign --verify --deep --strict "$app"
codesign --verify --strict "$driver"

# a relocatable bundle would "upgrade" any other copy of the driver the installer finds
# (in a build folder, say) instead of going to /Library/Audio/Plug-Ins/HAL
components=$stage/components.plist
pkgbuild --analyze --root "$driver_root" "$components" >/dev/null
plutil -replace 0.BundleIsRelocatable -bool NO "$components"
set -- --root "$driver_root" --component-plist "$components" \
    --identifier io.github.paoloose.mico.driver --version "$version" \
    --install-location / --scripts "$stage/scripts"
if [ -n "${MICO_INSTALLER_IDENTITY:-}" ]; then
    set -- "$@" --sign "$MICO_INSTALLER_IDENTITY"
fi
pkgbuild "$@" "$stage/dmg/Install Mico Mic.pkg"

# 5. the disk image
cp packaging/macos/README.txt "$stage/dmg/Read me.txt"
ln -s /Applications "$stage/dmg/Applications"
dmg=$out/mico-macos-$version.dmg
rm -f "$dmg"
hdiutil create -volname "Mico $version" -srcfolder "$stage/dmg" -fs HFS+ -format UDZO "$dmg"
if [ "$identity" != - ]; then
    codesign --force --timestamp --sign "$identity" "$dmg"
fi
if [ -n "${MICO_NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$dmg" --keychain-profile "$MICO_NOTARY_PROFILE" --wait
    xcrun stapler staple "$dmg"
fi

# 6. check what users download: mount it, run the CLI, scan the bundled plugins
mnt=$stage/mnt
mkdir "$mnt"
hdiutil attach -nobrowse -readonly -mountpoint "$mnt" "$dmg" >/dev/null
trap 'hdiutil detach "$mnt" >/dev/null 2>&1 || true; rm -rf "$stage"' EXIT
macos=$mnt/Mico.app/Contents/MacOS
"$macos/mico" --version
"$macos/micod" --print-backend
for p in mico-input-sensitivity mico-delay; do
    "$macos/mico-fx-host" --scan-file clap "$macos/plugins/$p.clap" |
        grep -q "clap:site.paoloose.apps.mico" ||
        { echo "bundled plugin $p does not scan" >&2; exit 1; }
done
pkgutil --payload-files "$mnt/Install Mico Mic.pkg" | grep -q 'Mico Mic.driver/Contents/MacOS/MicoMic'
hdiutil detach "$mnt" >/dev/null
(cd "$out" && shasum -a 256 "$(basename "$dmg")" > "$(basename "$dmg").sha256")
echo "Mico $version for macOS: $dmg"
