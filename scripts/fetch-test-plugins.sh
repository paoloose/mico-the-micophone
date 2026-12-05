#!/bin/sh
# Downloads third-party plugins and test audio used by the optional "real plugin" tests into
# target/test-plugins/ (never into the repository or your plugin folders). Checksums are pinned:
# a changed download is refused.
#
#   sh scripts/fetch-test-plugins.sh
#
# - noise-suppression-for-voice v1.22 (RNNoise; GPL-3.0) by werman
# - a public-domain speech recording (US House of Representatives floor speech, Wikimedia Commons)
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
dest="$root/target/test-plugins"
mkdir -p "$dest"

fetch() { # url file sha256
    if [ -f "$2" ] && echo "$3  $2" | sha256sum -c --status; then
        return 0
    fi
    echo "downloading $(basename "$2")"
    curl -sSfL -A "mico-tests/0.1" -o "$2.part" "$1"
    if ! echo "$3  $2.part" | sha256sum -c --status; then
        echo "checksum mismatch for $1" >&2
        rm -f "$2.part"
        exit 1
    fi
    mv "$2.part" "$2"
}

r="$dest/rnnoise-1.22"
mkdir -p "$r"
fetch https://github.com/werman/noise-suppression-for-voice/releases/download/v1.22/linux-rnnoise.zip \
    "$r/linux-rnnoise.zip" df97df45a4ce81709ec20db75d3f771e4fcad33c5b863d1c29a87e9a49f186aa
rm -rf "$r/extracted"
unzip -q "$r/linux-rnnoise.zip" -d "$r/extracted"

s="$dest/speech/src"
mkdir -p "$s"
fetch "https://commons.wikimedia.org/wiki/Special:FilePath/Rep._Carolyn_McCarthy_Speaks_in_Support_of_Legislation_to_Prevent_Child_Abuse_in_Residential_Programs.ogg" \
    "$s/speech.ogg" 0259077b5c19dddc7a98eb38660911bb61359dd6d7b2d62b3ffaf3fcef9b19c9

echo "ok: $dest"
echo "  LADSPA: $r/extracted/linux-rnnoise/ladspa"
echo "  LV2:    $r/extracted/linux-rnnoise (rnnoise_mono.lv2, rnnoise_stereo.lv2)"
