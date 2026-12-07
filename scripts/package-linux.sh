#!/bin/sh
# Build Linux x86-64 release assets and verify the bytes users will download.
set -eu
umask 022
cd "$(dirname "$0")/.."
[ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] || { echo "Requires Linux x86_64" >&2; exit 1; }
out=$(realpath -m "${1:-dist}")
mkdir -p "$out"
MICO_STAGE=$(mktemp -d)
trap 'rm -rf "$MICO_STAGE"' EXIT
export MICO_STAGE
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}
export SOURCE_DATE_EPOCH

cargo xtask build app "$MICO_STAGE/mico" --release
app=$MICO_STAGE/mico
MICO_VERSION=$("$app/mico" --version | cut -d' ' -f2)
export MICO_VERSION
if [ -n "${RELEASE_TAG:-}" ] && [ "$RELEASE_TAG" != "v$MICO_VERSION" ]; then
    echo "Tag $RELEASE_TAG does not match Mico v$MICO_VERSION" >&2
    exit 1
fi
strip --strip-unneeded "$app"/mico "$app"/mico-gui "$app"/micod "$app"/micod-pipewire "$app"/mico-fx-host "$app"/plugins/*.clap
# Record the actual glibc symbols the built files require, including local builds.
MICO_GLIBC=$(readelf -V "$app"/mico "$app"/mico-gui "$app"/micod "$app"/micod-pipewire "$app"/mico-fx-host "$app"/plugins/*.clap |
    sed -nE 's/.*Name: GLIBC_([0-9]+\.[0-9]+(\.[0-9]+)?).*/\1/p' | sort -Vu | tail -1)
: "${MICO_GLIBC:?no glibc symbols found}"
export MICO_GLIBC
cp LICENSE "$app/LICENSE"
mkdir -p "$app/licenses"
cp crates/mico-gui/assets/emoji/Noto-LICENSE crates/mico-gui/assets/emoji/Unicode-LICENSE "$app/licenses/"
(cd "$app" && sha256sum mico mico-gui micod micod-pipewire mico-fx-host plugins/*.clap LICENSE licenses/* > SHA256SUMS)
find "$app" -exec touch -d "@$SOURCE_DATE_EPOCH" {} +

assets=$MICO_STAGE/assets
mkdir "$assets"
tar --sort=name --mtime="@$SOURCE_DATE_EPOCH" --owner=0 --group=0 --numeric-owner \
    -C "$MICO_STAGE" -czf "$assets/mico-linux-x86_64.tar.gz" mico
# The same pinned tool is used locally and in Actions. NFPM can point to an offline copy.
if [ -z "${NFPM:-}" ]; then
    archive=nfpm_2.43.4_Linux_x86_64.tar.gz
    curl --fail --location --proto '=https' --retry 3 \
        "https://github.com/goreleaser/nfpm/releases/download/v2.43.4/$archive" -o "$MICO_STAGE/$archive"
    (cd "$MICO_STAGE" && echo "cafb544650cb0305d1b164fc0ab261eb77a81af324e18011282d326b326d20fb  $archive" | sha256sum -c -)
    tar -C "$MICO_STAGE" -xzf "$MICO_STAGE/$archive" nfpm
    NFPM=$MICO_STAGE/nfpm
fi
envsubst '${MICO_VERSION} ${MICO_STAGE} ${MICO_GLIBC}' < packaging/linux/nfpm.yaml > "$MICO_STAGE/nfpm.yaml"
"$NFPM" package -f "$MICO_STAGE/nfpm.yaml" -p deb -t "$assets/mico-linux-amd64.deb"
"$NFPM" package -f "$MICO_STAGE/nfpm.yaml" -p rpm -t "$assets/mico-linux-x86_64.rpm"
(cd "$assets" && sha256sum mico-linux-* > SHA256SUMS)

# Extract every format as an ordinary user. Run the packaged CLI and inspect its bundled CLAP.
for format in deb rpm tar; do
    extracted=$MICO_STAGE/check-$format
    mkdir "$extracted"
    case $format in
        deb) dpkg-deb -x "$assets/mico-linux-amd64.deb" "$extracted" ;;
        rpm) bsdtar -xf "$assets/mico-linux-x86_64.rpm" -C "$extracted" ;;
        tar) tar -xzf "$assets/mico-linux-x86_64.tar.gz" -C "$extracted" ;;
    esac
    if [ "$format" = tar ]; then
        bin=$extracted/mico
        cli=$bin/mico
    else
        bin=$extracted/usr/lib/mico
        cli=$extracted/usr/bin/mico
        test -x "$extracted/usr/bin/mico-gui"
        test -f "$extracted/usr/share/icons/hicolor/256x256/apps/mico.png"
        desktop-file-validate "$extracted/usr/share/applications/mico.desktop"
    fi
    (cd "$bin" && sha256sum -c SHA256SUMS)
    test "$("$cli" --version)" = "mico $MICO_VERSION"
    "$bin/mico-fx-host" --scan-file clap "$bin/plugins/mico-input-sensitivity.clap" |
        jq -e '.Ok[] | select(.reference == "clap:site.paoloose.apps.mico.input-sensitivity")' >/dev/null
    "$bin/mico-fx-host" --scan-file clap "$bin/plugins/mico-delay.clap" |
        jq -e '.Ok[] | select(.reference == "clap:site.paoloose.apps.mico.delay")' >/dev/null
done
mv "$assets"/* "$out/"
echo "Verified Linux packages in $out"
