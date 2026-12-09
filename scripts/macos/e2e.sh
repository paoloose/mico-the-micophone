#!/bin/sh
# Mico Mic end to end on a Mac: records Mico Mic twice while the daemon plays a clip, plainly
# and through voice processing as calls do, and prints peak/RMS every half second. Run it
# from a terminal app that has microphone access (System Settings > Privacy & Security >
# Microphone); macOS hands silence to anything else, an SSH session included (`open -na <Terminal> --args sh scripts/macos/e2e.sh` works
# from SSH).
#
#   sh scripts/macos/e2e.sh [bin dir] [clip] [seconds]
#   bin dir: default /Applications/Mico.app/Contents/MacOS; clip: a name in the library
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin=${1:-/Applications/Mico.app/Contents/MacOS}
clip=${2:-}
secs=${3:-6}
tools=${TMPDIR:-/tmp}/mico-macos-tools
mkdir -p "$tools"
[ "$tools/rec" -nt "$here/rec.swift" ] || swiftc -O "$here/rec.swift" -o "$tools/rec"
[ "$tools/vp" -nt "$here/vp.swift" ] || swiftc -O "$here/vp.swift" -o "$tools/vp"
"$tools/rec" mico.virtual-mic "$secs" > "$tools/rec.out" &
rec=$!
"$tools/vp" mico.virtual-mic "$secs" > "$tools/vp.out" &
vp=$!
sleep 1.5
"$bin/mico" status | head -1
if [ -n "$clip" ]; then "$bin/mico" play "$clip"; fi
wait $rec $vp
echo "plain:"
awk 'NR == 1 || NR % 5 == 2' "$tools/rec.out"
echo "voice processing:"
grep rms "$tools/vp.out"
