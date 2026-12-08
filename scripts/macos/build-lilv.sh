#!/bin/sh
# Builds the lilv that Mico.app ships in Contents/Frameworks, so LV2 plugins work without
# Homebrew: one liblilv-0.0.dylib with serd, sord, sratom and zix compiled in, only lilv's API
# exported. Sources are pinned by SHA-256. The result is cached in the output folder.
#
#   sh scripts/macos/build-lilv.sh <out-dir>    # prints the library's path
#
# MICO_MAC_TARGETS (Rust target triples) picks the architectures, as in package-macos.sh.
set -eu
[ "$(uname -s)" = Darwin ] || { echo "Requires macOS" >&2; exit 1; }
out=$1
mkdir -p "$out"
out=$(cd "$out" && pwd)

lilv=0.24.26 serd=0.32.4 sord=0.16.18 sratom=0.6.18 zix=0.6.2 lv2=1.18.10
targets=${MICO_MAC_TARGETS:-aarch64-apple-darwin x86_64-apple-darwin}
archs=
for t in $targets; do archs="$archs -arch ${t%%-*}"; done
archs=$(echo "$archs" | sed 's/aarch64/arm64/g')
key=lilv-$lilv-$(echo "$archs" | tr -d ' -')
lib=$out/$key/liblilv-0.0.dylib
if [ -f "$lib" ]; then
    echo "$lib"
    exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
fetch() {
    file=$work/$(basename "$1")
    curl --fail --silent --show-error --location --proto =https --output "$file" "$1"
    echo "$2  $file" | shasum -a 256 -c - >/dev/null ||
        { echo "checksum mismatch: $1" >&2; exit 1; }
    tar -xf "$file" -C "$work"
}
fetch https://download.drobilla.net/lilv-$lilv.tar.xz 22feed30bc0f952384a25c2f6f4b04e6d43836408798ed65a8a934c055d5d8ac
fetch https://download.drobilla.net/serd-$serd.tar.xz cbefb569e8db686be8c69cb3866a9538c7cb055e8f24217dd6a4471effa7d349
fetch https://download.drobilla.net/sord-$sord.tar.xz 4f398b635894491a4774b1498959805a08e11734c324f13d572dea695b13d3b3
fetch https://download.drobilla.net/sratom-$sratom.tar.xz 4c6a6d9e0b4d6c01cc06a8849910feceb92e666cb38779c614dd2404a9931e92
fetch https://download.drobilla.net/zix-$zix.tar.xz 4bc771abf4fcf399ea969a1da6b375f0117784f8fd0e2db356a859f635f616a7
fetch https://lv2plug.in/spec/lv2-$lv2.tar.xz 78c51bcf21b54e58bb6329accbb4dae03b2ed79b520f9a01e734bd9de530953f

w=$work
z=$w/zix-$zix s=$w/serd-$serd o=$w/sord-$sord r=$w/sratom-$sratom l=$w/lilv-$lilv
lv2_path='~/.lv2:~/Library/Audio/Plug-Ins/LV2:/usr/local/lib/lv2:/usr/lib/lv2:/Library/Audio/Plug-Ins/LV2'
mkdir -p "$out/$key"
# the dependencies are static (their API stays hidden); lilv is the library's API
# shellcheck disable=SC2086
cc $archs -mmacosx-version-min=11.0 -std=c99 -O2 -fPIC -fvisibility=hidden -w \
    -D_DARWIN_C_SOURCE -DHAVE_POSIX_FADVISE=0 -DZIX_STATIC -DSERD_STATIC -DSORD_STATIC -DSRATOM_STATIC \
    -DLILV_INTERNAL -DLILV_VERSION="\"$lilv\"" -DLILV_DEFAULT_LV2_PATH="\"$lv2_path\"" \
    -I"$z/include" -I"$z/src" -I"$s/include" -I"$s/src" -I"$o/include" -I"$o/src" \
    -I"$r/include" -I"$l/include" -I"$l/src" -I"$w/lv2-$lv2/include" \
    "$z"/src/*.c "$z"/src/posix/environment_posix.c "$z"/src/posix/filesystem_posix.c \
    "$z"/src/posix/system_posix.c "$z"/src/posix/thread_posix.c "$z"/src/darwin/sem_darwin.c \
    "$s"/src/base64.c "$s"/src/byte_source.c "$s"/src/env.c "$s"/src/n3.c "$s"/src/node.c \
    "$s"/src/reader.c "$s"/src/string.c "$s"/src/system.c "$s"/src/uri.c "$s"/src/writer.c \
    "$o"/src/sord.c "$o"/src/syntax.c "$r"/src/sratom.c "$l"/src/*.c \
    -dynamiclib -install_name @rpath/liblilv-0.0.dylib -Wl,-exported_symbol,_lilv_\* -o "$lib.tmp"
mv "$lib.tmp" "$lib"
for f in COPYING; do cp "$l/$f" "$out/$key/lilv-$f"; done
echo "$lib"
